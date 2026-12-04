//! Asynchronous spell icon loading and DX12 ImGui texture cache.
//!
//! Architecture:
//! - [`IconCache<T>`] is a pure, platform-independent state machine tested on Linux and Windows.
//!   It deduplicates icon requests, bounds per-frame GPU texture uploads, negatively caches
//!   missing icons, and cleanly re-queues cached RGBA buffers when `hudhook` recreates the
//!   DX12 `TextureHeap` (swapchain resize / HDR toggle / device reset).
//! - On Windows, [`IconTextureManager`] spawns a single background worker thread that lazily
//!   resolves Elden Ring's `00_solo` icon archive (checking loose overrides first, then loose
//!   `menu/low/00_solo.tpfbhd`, then `Data0.bhd` / `Data0.bdt`) so `GameFlowStep` and DX12
//!   `Present` never block on disk I/O or DDS decompression.

use std::collections::{HashMap, HashSet, VecDeque};

/// Target maximum pixel dimension for uploaded overlay spell icons (`128x128` RGBA8 = 64 KiB).
pub const ICON_MAX_DIM: u32 = 128;

/// Maximum GPU texture uploads performed per DX12 `before_render` frame to prevent frame hitches.
pub const MAX_GPU_UPLOADS_PER_FRAME: usize = 2;

/// Cap on unique icons cached in CPU/GPU memory per session (comfortably covers attuned spells,
/// equipped Quick Items including flask fill-state variants, recent-acquisition Hardswaps
/// weapons, and frequent Site of Grace swaps).
pub const MAX_CACHED_ICONS: usize = 160;

/// Decoded spell icon ready for DX12 texture upload.
#[derive(Debug, Clone)]
pub struct DecodedIcon {
    pub icon_id: u16,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Result sent from the background icon loader thread back to the render thread.
#[derive(Debug, Clone)]
pub enum IconLoadOutcome {
    Loaded(DecodedIcon),
    Missing(u16),
}

/// Lightweight telemetry snapshot for the in-game diagnostics panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IconCacheStats {
    pub gpu_loaded: usize,
    pub cpu_decoded: usize,
    pub pending_upload: usize,
    pub missing: usize,
}

/// Generic icon texture cache state machine (`T` = `hudhook::imgui::TextureId` on Windows).
pub struct IconCache<T> {
    requested: HashSet<u16>,
    decoded: HashMap<u16, DecodedIcon>,
    missing: HashSet<u16>,
    gpu: HashMap<u16, T>,
    pending_upload: VecDeque<u16>,
}

impl<T> Default for IconCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> IconCache<T> {
    pub fn new() -> Self {
        Self {
            requested: HashSet::new(),
            decoded: HashMap::new(),
            missing: HashSet::new(),
            gpu: HashMap::new(),
            pending_upload: VecDeque::new(),
        }
    }

    /// Returns any newly requested `icon_id`s that are not already tracked.
    pub fn queue_needed(&mut self, icon_ids: &[u16]) -> Vec<u16> {
        let mut to_fetch = Vec::new();
        for &id in icon_ids {
            if self.requested.contains(&id) {
                continue;
            }
            if self.requested.len() >= MAX_CACHED_ICONS {
                break;
            }
            self.requested.insert(id);
            to_fetch.push(id);
        }
        to_fetch
    }

    /// Incorporates an asynchronous decode outcome from the worker thread.
    pub fn ingest_outcome(&mut self, outcome: IconLoadOutcome) {
        match outcome {
            IconLoadOutcome::Loaded(icon) => {
                let id = icon.icon_id;
                self.missing.remove(&id);
                let already_queued = self.pending_upload.contains(&id);
                self.decoded.insert(id, icon);
                if !self.gpu.contains_key(&id) && !already_queued {
                    self.pending_upload.push_back(id);
                }
            }
            IconLoadOutcome::Missing(id) => {
                self.missing.insert(id);
            }
        }
    }

    /// Uploads up to `max_uploads` decoded icons using the provided GPU upload callback.
    /// Never re-uploads an already-uploaded icon (`hudhook` leaks staging buffers on upload
    /// and its `replace_texture` lacks a DX12 resource barrier, so we use `load_texture` once).
    pub fn upload_pending<F, E>(&mut self, max_uploads: usize, mut upload: F) -> usize
    where
        F: FnMut(&DecodedIcon) -> Result<T, E>,
    {
        let mut uploaded = 0usize;
        while uploaded < max_uploads {
            let Some(id) = self.pending_upload.pop_front() else {
                break;
            };
            if self.gpu.contains_key(&id) {
                continue;
            }
            let Some(icon) = self.decoded.get(&id) else {
                continue;
            };
            match upload(icon) {
                Ok(handle) => {
                    self.gpu.insert(id, handle);
                    uploaded += 1;
                }
                Err(_) => {
                    self.decoded.remove(&id);
                    self.missing.insert(id);
                }
            }
        }
        uploaded
    }

    /// Invalidates all GPU handles after a DX12 swapchain/device reset (`ImguiRenderLoop::initialize`)
    /// and re-queues all CPU-decoded icons so they re-upload without hitting disk again.
    pub fn on_renderer_reset(&mut self) {
        self.gpu.clear();
        self.pending_upload.clear();
        let mut ids: Vec<u16> = self.decoded.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            self.pending_upload.push_back(id);
        }
    }

    pub fn get(&self, icon_id: u16) -> Option<&T> {
        self.gpu.get(&icon_id)
    }

    pub fn stats(&self) -> IconCacheStats {
        IconCacheStats {
            gpu_loaded: self.gpu.len(),
            cpu_decoded: self.decoded.len(),
            pending_upload: self.pending_upload.len(),
            missing: self.missing.len(),
        }
    }
}

#[cfg(windows)]
mod runtime {
    use std::collections::HashMap;
    use std::ffi::{OsString, c_void};
    use std::fs::{self, File};
    use std::io::{Read, Seek, SeekFrom};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender};

    use hudhook::RenderContext;
    use hudhook::imgui::TextureId;
    use tracing::{debug, info, warn};
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleA, GetProcAddress, LoadLibraryW,
    };
    use windows::core::{PCSTR, PCWSTR, s};

    use crate::bhd::{
        Bhd5Archive, DcxPayload, MAX_DCX_UNCOMPRESSED_BYTES, SoloEntry, decode_dds_rgba,
        decode_png_rgba,
        decrypt_bhd5, decompress_dcx_deflate, extract_rsa_keys_from_reader, extract_tpf_dds,
        parse_bhf4_knowledge_index, parse_dcx,
    };

    use super::{
        DecodedIcon, ICON_MAX_DIM, IconCache, IconCacheStats, IconLoadOutcome,
        MAX_GPU_UPLOADS_PER_FRAME,
    };

    /// Windows DX12 spell icon texture manager owned by [`crate::overlay::SpellWheelOverlay`].
    pub struct IconTextureManager {
        cache: IconCache<TextureId>,
        req_tx: Mutex<Sender<u16>>,
        res_rx: Mutex<Receiver<IconLoadOutcome>>,
    }

    impl IconTextureManager {
        pub fn new(dll_dir: PathBuf) -> Self {
            let (req_tx, req_rx) = mpsc::channel::<u16>();
            let (res_tx, res_rx) = mpsc::channel::<IconLoadOutcome>();

            let spawn_res = std::thread::Builder::new()
                .name("er-sc-icons".to_string())
                .spawn(move || icon_worker_loop(dll_dir, req_rx, res_tx));
            if let Err(e) = spawn_res {
                warn!("Failed to spawn spell icon worker thread: {e}");
            }

            Self {
                cache: IconCache::new(),
                req_tx: Mutex::new(req_tx),
                res_rx: Mutex::new(res_rx),
            }
        }

        /// Must be called from `ImguiRenderLoop::initialize` because `hudhook` destroys and
        /// recreates its DX12 `TextureHeap` on swapchain/HDR/device reset.
        pub fn on_renderer_reset(&mut self) {
            self.cache.on_renderer_reset();
        }

        /// Synchronizes attuned spell icon requests, drains decoded buffers from the background
        /// thread, and uploads up to [`MAX_GPU_UPLOADS_PER_FRAME`] textures via `load_texture`.
        pub fn sync(&mut self, attuned_icon_ids: &[u16], render_context: &mut dyn RenderContext) {
            let new_ids = self.cache.queue_needed(attuned_icon_ids);
            if !new_ids.is_empty()
                && let Ok(tx) = self.req_tx.lock()
            {
                for id in new_ids {
                    let _ = tx.send(id);
                }
            }
            if let Ok(rx) = self.res_rx.lock() {
                while let Ok(outcome) = rx.try_recv() {
                    self.cache.ingest_outcome(outcome);
                }
            }
            self.cache.upload_pending(MAX_GPU_UPLOADS_PER_FRAME, |icon| {
                render_context
                    .load_texture(&icon.rgba, icon.width, icon.height)
                    .map_err(|e| {
                        warn!(
                            icon_id = icon.icon_id,
                            width = icon.width,
                            height = icon.height,
                            "DX12 load_texture failed: {e:?}"
                        );
                    })
            });
        }

        pub fn texture_for(&self, icon_id: Option<u16>) -> Option<TextureId> {
            icon_id.and_then(|id| self.cache.get(id).copied())
        }

        pub fn stats(&self) -> IconCacheStats {
            self.cache.stats()
        }
    }

    type OodleDecompressFn = unsafe extern "C" fn(
        comp_buf: *const c_void,
        comp_buf_size: isize,
        raw_buf: *mut c_void,
        raw_len: isize,
        fuzz_safe: i32,
        check_crc: i32,
        verbosity: i32,
        dec_buf_base: *mut c_void,
        dec_buf_size: isize,
        cb: *mut c_void,
        cb_user: *mut c_void,
        tlm_decoder: *mut c_void,
        scratch_size: isize,
        thread_phase: i32,
    ) -> isize;

    pub(crate) struct OodleDecompressor {
        func: OodleDecompressFn,
    }

    impl OodleDecompressor {
        pub(crate) fn load(game_dir: Option<&Path>) -> Option<Self> {
            let loaded_names = [
                s!("oo2core_6_win64.dll"),
                s!("oo2core_8_win64.dll"),
                s!("oo2core_9_win64.dll"),
            ];
            for name in loaded_names {
                if let Ok(module) = unsafe { GetModuleHandleA(name) }
                    && let Some(sym) =
                        unsafe { GetProcAddress(module, PCSTR(c"OodleLZ_Decompress".as_ptr().cast())) }
                {
                    let func: OodleDecompressFn = unsafe { std::mem::transmute(sym) };
                    return Some(Self { func });
                }
            }

            if let Some(dir) = game_dir {
                for filename in [
                    "oo2core_6_win64.dll",
                    "oo2core_8_win64.dll",
                    "oo2core_9_win64.dll",
                ] {
                    let path = dir.join(filename);
                    if !path.is_file() {
                        continue;
                    }
                    let wide: Vec<u16> = path
                        .as_os_str()
                        .encode_wide()
                        .chain(std::iter::once(0))
                        .collect();
                    if let Ok(module) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
                        && let Some(sym) = unsafe {
                            GetProcAddress(module, PCSTR(c"OodleLZ_Decompress".as_ptr().cast()))
                        }
                    {
                        let func: OodleDecompressFn = unsafe { std::mem::transmute(sym) };
                        return Some(Self { func });
                    }
                }
            }

            None
        }

        pub(crate) fn decompress(
            &self,
            compressed: &[u8],
            uncompressed_size: usize,
        ) -> Result<Vec<u8>, String> {
            let mut out = vec![0u8; uncompressed_size];
            let written = unsafe {
                (self.func)(
                    compressed.as_ptr().cast(),
                    compressed.len() as isize,
                    out.as_mut_ptr().cast(),
                    uncompressed_size as isize,
                    1, // OodleLZ_FuzzSafe_Yes
                    0, // OodleLZ_CheckCRC_No
                    0, // OodleLZ_Verbosity_None
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    0, // OodleLZ_Decode_Unthreaded
                )
            };
            if written <= 0 || (written as usize) > uncompressed_size {
                return Err(format!(
                    "OodleLZ_Decompress returned {written} (expected {uncompressed_size})"
                ));
            }
            out.truncate(written as usize);
            Ok(out)
        }
    }

    struct SoloArchiveSource {
        bdt_file: File,
        tpfbdt_base_offset: u64,
        index: HashMap<u16, SoloEntry>,
        oodle: Option<OodleDecompressor>,
    }

    impl SoloArchiveSource {
        fn open(game_dir: &Path) -> Result<Self, String> {
            let oodle = OodleDecompressor::load(Some(game_dir));
            if oodle.is_none() {
                warn!("oo2core_*_win64.dll not found; KRAK-compressed spell icons unavailable");
            }

            // 1. Prefer loose or me3-redirected `menu/low/00_solo.tpfbhd` + `.tpfbdt` (or `hi`).
            for tier in ["low", "hi"] {
                let bhd_path = game_dir.join("menu").join(tier).join("00_solo.tpfbhd");
                let bdt_path = game_dir.join("menu").join(tier).join("00_solo.tpfbdt");
                if let (Ok(bhf4_bytes), Ok(bdt_file)) = (fs::read(&bhd_path), File::open(&bdt_path))
                    && let Ok(index) = parse_bhf4_knowledge_index(&bhf4_bytes)
                    && !index.is_empty()
                {
                    info!(
                        tier,
                        icons = index.len(),
                        "Opened loose/me3 00_solo spell icon archive"
                    );
                    return Ok(Self {
                        bdt_file,
                        tpfbdt_base_offset: 0,
                        index,
                        oodle,
                    });
                }
            }

            // 2. Fall back to Elden Ring's packed `Data0.bhd` + `Data0.bdt`.
            let exe_path = resolve_exe_path()
                .ok_or_else(|| "could not resolve eldenring.exe path".to_string())?;
            let exe_file =
                File::open(&exe_path).map_err(|e| format!("open eldenring.exe failed: {e}"))?;
            let keys = extract_rsa_keys_from_reader(exe_file)?;
            if keys.is_empty() {
                return Err("no RSA public keys found in eldenring.exe".to_string());
            }

            let bhd_raw = fs::read(game_dir.join("Data0.bhd"))
                .map_err(|e| format!("read Data0.bhd failed: {e}"))?;
            let bhd_dec = decrypt_bhd5(&bhd_raw, &keys)?;
            let archive = Bhd5Archive::parse(bhd_dec)?;
            let mut bdt_file = File::open(game_dir.join("Data0.bdt"))
                .map_err(|e| format!("open Data0.bdt failed: {e}"))?;

            for tier in ["low", "hi"] {
                let bhd_vpath = format!("/menu/{tier}/00_solo.tpfbhd");
                let bdt_vpath = format!("/menu/{tier}/00_solo.tpfbdt");
                let (Some(bhd_entry), Some(bdt_entry)) =
                    (archive.find_entry(&bhd_vpath), archive.find_entry(&bdt_vpath))
                else {
                    continue;
                };
                if bdt_entry.aes_offset != 0 {
                    warn!(
                        tier,
                        "Skipping encrypted 00_solo.tpfbdt archive entry"
                    );
                    continue;
                }
                let bhf4_bytes = archive.read_entry(&mut bdt_file, &bhd_entry)?;
                let index = parse_bhf4_knowledge_index(&bhf4_bytes)?;
                if !index.is_empty() {
                    info!(
                        tier,
                        icons = index.len(),
                        "Indexed Elden Ring Data0 00_solo spell icons"
                    );
                    return Ok(Self {
                        bdt_file,
                        tpfbdt_base_offset: bdt_entry.file_offset,
                        index,
                        oodle,
                    });
                }
            }

            Err("could not locate 00_solo.tpfbhd / 00_solo.tpfbdt in Data0".to_string())
        }

        fn load_icon(&mut self, icon_id: u16) -> Result<Option<DecodedIcon>, String> {
            let Some(&entry) = self.index.get(&icon_id) else {
                return Ok(None);
            };
            if entry.size == 0 || entry.size > MAX_DCX_UNCOMPRESSED_BYTES {
                return Err(format!(
                    "icon {icon_id} entry size {} out of bounds",
                    entry.size
                ));
            }
            let seek_pos = self
                .tpfbdt_base_offset
                .checked_add(entry.data_offset)
                .ok_or_else(|| "tpfbdt seek offset overflow".to_string())?;
            self.bdt_file
                .seek(SeekFrom::Start(seek_pos))
                .map_err(|e| format!("seek icon {icon_id} failed: {e}"))?;
            let mut raw = vec![0u8; entry.size];
            self.bdt_file
                .read_exact(&mut raw)
                .map_err(|e| format!("read icon {icon_id} failed: {e}"))?;

            let tpf_owned: Vec<u8>;
            let tpf_bytes: &[u8] = match parse_dcx(&raw)? {
                DcxPayload::Raw(slice) => slice,
                DcxPayload::Deflate {
                    uncompressed_size,
                    compressed,
                } => {
                    tpf_owned = decompress_dcx_deflate(compressed, uncompressed_size)?;
                    &tpf_owned
                }
                DcxPayload::Kraken {
                    uncompressed_size,
                    compressed,
                } => {
                    let oodle = self
                        .oodle
                        .as_ref()
                        .ok_or_else(|| "Oodle decompressor unavailable for KRAK icon".to_string())?;
                    tpf_owned = oodle.decompress(compressed, uncompressed_size)?;
                    &tpf_owned
                }
            };

            let dds_bytes = extract_tpf_dds(tpf_bytes)?;
            let decoded = decode_dds_rgba(dds_bytes, ICON_MAX_DIM)?;
            Ok(Some(DecodedIcon {
                icon_id,
                width: decoded.width,
                height: decoded.height,
                rgba: decoded.rgba,
            }))
        }
    }

    fn icon_worker_loop(
        dll_dir: PathBuf,
        req_rx: Receiver<u16>,
        res_tx: Sender<IconLoadOutcome>,
    ) {
        let icons_dir = dll_dir.join("icons");
        let game_dir = resolve_exe_path().and_then(|p| p.parent().map(PathBuf::from));
        let mut archive: Option<Option<SoloArchiveSource>> = None;

        while let Ok(icon_id) = req_rx.recv() {
            if let Some(icon) = try_load_loose_override(&icons_dir, icon_id) {
                debug!(icon_id, w = icon.width, h = icon.height, "Loaded loose spell icon override");
                let _ = res_tx.send(IconLoadOutcome::Loaded(icon));
                continue;
            }

            let source = archive.get_or_insert_with(|| match game_dir.as_deref() {
                Some(dir) => match SoloArchiveSource::open(dir) {
                    Ok(src) => Some(src),
                    Err(e) => {
                        warn!("Native spell icon archive unavailable (using text fallback): {e}");
                        None
                    }
                },
                None => {
                    warn!("Could not locate Elden Ring game directory for spell icons");
                    None
                }
            });

            let outcome = match source {
                Some(src) => match src.load_icon(icon_id) {
                    Ok(Some(icon)) => {
                        debug!(
                            icon_id,
                            w = icon.width,
                            h = icon.height,
                            "Decoded native spell icon"
                        );
                        IconLoadOutcome::Loaded(icon)
                    }
                    Ok(None) => {
                        debug!(icon_id, "Spell icon_id not found in 00_solo archive");
                        IconLoadOutcome::Missing(icon_id)
                    }
                    Err(e) => {
                        warn!(icon_id, "Failed decoding native spell icon: {e}");
                        IconLoadOutcome::Missing(icon_id)
                    }
                },
                None => IconLoadOutcome::Missing(icon_id),
            };

            if res_tx.send(outcome).is_err() {
                break;
            }
        }
    }

    fn try_load_loose_override(icons_dir: &Path, icon_id: u16) -> Option<DecodedIcon> {
        if !icons_dir.is_dir() {
            return None;
        }
        let stems = [format!("{icon_id}"), format!("{icon_id:05}")];
        for stem in &stems {
            let dds_path = icons_dir.join(format!("{stem}.dds"));
            if let Ok(bytes) = fs::read(&dds_path) {
                match decode_dds_rgba(&bytes, ICON_MAX_DIM) {
                    Ok(img) => {
                        return Some(DecodedIcon {
                            icon_id,
                            width: img.width,
                            height: img.height,
                            rgba: img.rgba,
                        });
                    }
                    Err(e) => warn!(path = %dds_path.display(), "Ignoring invalid loose DDS icon: {e}"),
                }
            }
            let png_path = icons_dir.join(format!("{stem}.png"));
            if let Ok(bytes) = fs::read(&png_path) {
                match decode_png_rgba(&bytes, ICON_MAX_DIM) {
                    Ok(img) => {
                        return Some(DecodedIcon {
                            icon_id,
                            width: img.width,
                            height: img.height,
                            rgba: img.rgba,
                        });
                    }
                    Err(e) => warn!(path = %png_path.display(), "Ignoring invalid loose PNG icon: {e}"),
                }
            }
        }
        None
    }

    pub(crate) fn resolve_exe_path() -> Option<PathBuf> {
        let mut buf = vec![0u16; 32_768];
        let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&buf[..len])))
    }
}

#[cfg(windows)]
pub use runtime::IconTextureManager;
#[cfg(windows)]
pub(crate) use runtime::{OodleDecompressor, resolve_exe_path};

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_icon(id: u16) -> DecodedIcon {
        DecodedIcon {
            icon_id: id,
            width: 4,
            height: 4,
            rgba: vec![255; 4 * 4 * 4],
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_deduplicates_requests_and_respects_upload_budget() {
        let mut cache = IconCache::<u64>::new();

        // Duplicate requests are deduplicated cleanly.
        let batch1 = cache.queue_needed(&[6000, 6001, 6000, 6002]);
        assert_eq!(batch1, vec![6000, 6001, 6002]);
        assert!(cache.queue_needed(&[6000, 6001, 6002]).is_empty());

        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(6000)));
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(6001)));
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(6002)));

        let mut next_handle = 10u64;
        let uploaded1 = cache.upload_pending(2, |_| -> Result<u64, ()> {
            let h = next_handle;
            next_handle += 1;
            Ok(h)
        });
        assert_eq!(uploaded1, 2);
        assert_eq!(cache.get(6000), Some(&10));
        assert_eq!(cache.get(6001), Some(&11));
        assert_eq!(cache.get(6002), None);
        assert_eq!(cache.stats().pending_upload, 1);

        let uploaded2 = cache.upload_pending(2, |_| -> Result<u64, ()> {
            let h = next_handle;
            next_handle += 1;
            Ok(h)
        });
        assert_eq!(uploaded2, 1);
        assert_eq!(cache.get(6002), Some(&12));
        assert_eq!(cache.stats().pending_upload, 0);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_renderer_reset_invalidates_gpu_handles_and_requeues_decoded_icons() {
        let mut cache = IconCache::<u64>::new();
        let _ = cache.queue_needed(&[6010, 6020, 6099]);
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(6010)));
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(6020)));
        cache.ingest_outcome(IconLoadOutcome::Missing(6099));

        let mut next_handle = 1u64;
        cache.upload_pending(4, |_| -> Result<u64, ()> {
            let h = next_handle;
            next_handle += 1;
            Ok(h)
        });
        assert_eq!(cache.get(6010), Some(&1));
        assert_eq!(cache.get(6020), Some(&2));
        assert_eq!(cache.stats().missing, 1);

        // Simulate DX12 swapchain / HDR reset (hudhook calls initialize() again).
        cache.on_renderer_reset();
        assert_eq!(cache.get(6010), None);
        assert_eq!(cache.get(6020), None);
        assert_eq!(cache.stats().gpu_loaded, 0);
        assert_eq!(cache.stats().cpu_decoded, 2);
        assert_eq!(cache.stats().pending_upload, 2);
        // Already-known icons are not re-fetched from disk.
        assert!(cache.queue_needed(&[6010, 6020, 6099]).is_empty());

        // Re-uploading produces fresh GPU handles cleanly.
        let mut fresh_handle = 100u64;
        let reuploaded = cache.upload_pending(4, |_| -> Result<u64, ()> {
            let h = fresh_handle;
            fresh_handle += 1;
            Ok(h)
        });
        assert_eq!(reuploaded, 2);
        assert_eq!(cache.get(6010), Some(&100));
        assert_eq!(cache.get(6020), Some(&101));
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn icon_cache_marks_failed_gpu_upload_missing_without_retry_loop() {
        let mut cache = IconCache::<u64>::new();
        let _ = cache.queue_needed(&[6123]);
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(6123)));

        let uploaded = cache.upload_pending(2, |_| -> Result<u64, ()> { Err(()) });
        assert_eq!(uploaded, 0);
        assert_eq!(cache.get(6123), None);
        assert_eq!(cache.stats().pending_upload, 0);
        assert_eq!(cache.stats().cpu_decoded, 0);
        assert_eq!(cache.stats().missing, 1);

        // Renderer reset must not re-queue a permanently failed GPU upload.
        cache.on_renderer_reset();
        assert_eq!(cache.stats().pending_upload, 0);
        assert_eq!(cache.stats().missing, 1);
    }
}
