//! Asynchronous wheel icon loading (spells, Quick Items, Hardswaps weapons) and DX12 ImGui
//! texture cache.
//!
//! Architecture:
//! - [`IconCache<T>`] is a pure, platform-independent state machine tested on Linux and Windows.
//!   It deduplicates icon requests, caps live entries at [`MAX_CACHED_ICONS`] with
//!   least-recently-requested eviction, bounds per-frame GPU texture uploads, negatively caches
//!   missing icons, and re-uploads cached RGBA buffers when `hudhook` recreates the DX12
//!   `TextureHeap` (swapchain resize / HDR toggle / device reset).
//! - On Windows, [`IconTextureManager`] spawns a single background worker thread that lazily
//!   resolves Elden Ring's `00_solo` icon archive (checking loose overrides first, then loose
//!   `menu/low/00_solo.tpfbhd`, then `Data0.bhd` / `Data0.bdt`) so `GameFlowStep` and DX12
//!   `Present` never block on disk I/O or DDS decompression.

use std::collections::{HashMap, HashSet, VecDeque};

/// Target maximum pixel dimension for uploaded overlay spell icons (`128x128` RGBA8 = 64 KiB).
pub const ICON_MAX_DIM: u32 = 128;

/// Maximum GPU texture uploads performed per DX12 `before_render` frame to prevent frame hitches.
pub const MAX_GPU_UPLOADS_PER_FRAME: usize = 2;

/// Cap on live icon cache entries (in flight, decoded, or known missing). When a new icon is
/// needed at the cap, a settled entry outside the current request set is evicted, least
/// recently requested first. Entries holding a GPU texture are not evicted until the next
/// renderer reset, because `hudhook` can neither free textures nor safely replace them, so this
/// also bounds the textures created per `TextureHeap`.
pub const MAX_CACHED_ICONS: usize = 160;

/// Decoded icon ready for DX12 texture upload.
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
    /// Live entries, mapped to the [`Self::queue_needed`] call that last requested them.
    last_requested: HashMap<u16, u64>,
    /// Number of [`Self::queue_needed`] calls so far; the current request set is every entry
    /// whose `last_requested` equals this.
    request_generation: u64,
    decoded: HashMap<u16, DecodedIcon>,
    missing: HashSet<u16>,
    gpu: HashMap<u16, T>,
    pending_upload: VecDeque<u16>,
    cap_blocked: bool,
    cap_block_reported: bool,
}

impl<T> Default for IconCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> IconCache<T> {
    pub fn new() -> Self {
        Self {
            last_requested: HashMap::new(),
            request_generation: 0,
            decoded: HashMap::new(),
            missing: HashSet::new(),
            gpu: HashMap::new(),
            pending_upload: VecDeque::new(),
            cap_blocked: false,
            cap_block_reported: false,
        }
    }

    /// Marks `icon_ids` as the current request set and returns the ids that must be fetched
    /// from disk. Decoded icons without a GPU texture (after a renderer reset) are queued for
    /// upload again. At [`MAX_CACHED_ICONS`], new ids evict older entries or, if nothing can be
    /// evicted, are not loaded this call.
    pub fn queue_needed(&mut self, icon_ids: &[u16]) -> Vec<u16> {
        self.request_generation += 1;
        let generation = self.request_generation;
        let mut new_ids = Vec::new();
        for &id in icon_ids {
            if let Some(last) = self.last_requested.get_mut(&id) {
                *last = generation;
                if self.decoded.contains_key(&id)
                    && !self.gpu.contains_key(&id)
                    && !self.pending_upload.contains(&id)
                {
                    self.pending_upload.push_back(id);
                }
            } else if !new_ids.contains(&id) {
                new_ids.push(id);
            }
        }
        // Textures cannot be freed, so never upload an icon the wheels stopped drawing.
        self.pending_upload
            .retain(|id| self.last_requested.get(id) == Some(&generation));

        let mut to_fetch = Vec::new();
        for id in new_ids {
            if self.last_requested.len() >= MAX_CACHED_ICONS && !self.evict_one() {
                self.cap_blocked = true;
                break;
            }
            self.last_requested.insert(id, generation);
            to_fetch.push(id);
        }
        to_fetch
    }

    /// Evicts the least recently requested entry that is outside the current request set,
    /// settled (decoded or missing, not in flight), and holds no GPU texture.
    fn evict_one(&mut self) -> bool {
        let victim = self
            .last_requested
            .iter()
            .filter(|&(id, &last)| {
                last != self.request_generation
                    && !self.gpu.contains_key(id)
                    && (self.decoded.contains_key(id) || self.missing.contains(id))
            })
            .min_by_key(|&(&id, &last)| (last, id))
            .map(|(&id, _)| id);
        let Some(id) = victim else {
            return false;
        };
        self.last_requested.remove(&id);
        self.decoded.remove(&id);
        self.missing.remove(&id);
        self.pending_upload.retain(|&queued| queued != id);
        true
    }

    /// Returns `true` once per renderer lifetime: the first time the cap blocked a load because
    /// every entry was in the current request set, in flight, or holding a GPU texture.
    pub fn take_cap_block_report(&mut self) -> bool {
        let report = self.cap_blocked && !self.cap_block_reported;
        self.cap_block_reported |= report;
        report
    }

    /// Incorporates an asynchronous decode outcome from the worker thread.
    /// Entries in flight are never evicted, so every outcome belongs to a live entry. Only icons
    /// in the current request set are queued for upload; others wait for a new request.
    pub fn ingest_outcome(&mut self, outcome: IconLoadOutcome) {
        match outcome {
            IconLoadOutcome::Loaded(icon) => {
                let id = icon.icon_id;
                self.missing.remove(&id);
                let already_queued = self.pending_upload.contains(&id);
                self.decoded.insert(id, icon);
                if !self.gpu.contains_key(&id)
                    && !already_queued
                    && self.last_requested.get(&id) == Some(&self.request_generation)
                {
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

    /// Invalidates all GPU handles after a DX12 swapchain/device reset (`ImguiRenderLoop::initialize`).
    /// Decoded icons stay cached on the CPU; the next [`Self::queue_needed`] re-queues only the
    /// requested ones for upload, so nothing is re-read from disk. GPU-backed entries become
    /// evictable again, so a later cap block is reported again.
    pub fn on_renderer_reset(&mut self) {
        self.gpu.clear();
        self.pending_upload.clear();
        self.cap_blocked = false;
        self.cap_block_reported = false;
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
        DecodedIcon, ICON_MAX_DIM, IconCache, IconCacheStats, IconLoadOutcome, MAX_CACHED_ICONS,
        MAX_GPU_UPLOADS_PER_FRAME,
    };

    /// Windows DX12 icon texture manager owned by [`crate::overlay::SpellWheelOverlay`].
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

        /// Sets the icons the wheels can currently draw, drains decoded buffers from the
        /// background thread, and uploads up to [`MAX_GPU_UPLOADS_PER_FRAME`] textures via
        /// `load_texture`.
        pub fn sync(&mut self, icon_ids: &[u16], render_context: &mut dyn RenderContext) {
            let new_ids = self.cache.queue_needed(icon_ids);
            if self.cache.take_cap_block_report() {
                warn!(
                    cap = MAX_CACHED_ICONS,
                    "Icon cache is full of icons in use or on the GPU; new icons show as text until the next renderer reset"
                );
            }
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
                        "Opened loose/me3 00_solo icon archive"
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

            // Try each tier in turn; a failure in `low` falls through to `hi`.
            let mut failures = Vec::new();
            for tier in ["low", "hi"] {
                let bhd_vpath = format!("/menu/{tier}/00_solo.tpfbhd");
                let bdt_vpath = format!("/menu/{tier}/00_solo.tpfbdt");
                let (Some(bhd_entry), Some(bdt_entry)) =
                    (archive.find_entry(&bhd_vpath), archive.find_entry(&bdt_vpath))
                else {
                    failures.push(format!("{tier}: entries not found"));
                    continue;
                };
                // Icons are read straight from the `.tpfbdt` range without AES decryption.
                if bdt_entry.aes_offset != 0 {
                    failures.push(format!("{tier}: .tpfbdt entry has an AES key record"));
                    continue;
                }
                match archive
                    .read_entry(&mut bdt_file, &bhd_entry)
                    .and_then(|bhf4_bytes| parse_bhf4_knowledge_index(&bhf4_bytes))
                {
                    Ok(index) if !index.is_empty() => {
                        info!(
                            tier,
                            icons = index.len(),
                            "Indexed Elden Ring Data0 00_solo icons"
                        );
                        return Ok(Self {
                            bdt_file,
                            tpfbdt_base_offset: bdt_entry.file_offset,
                            index,
                            oodle,
                        });
                    }
                    Ok(_) => failures.push(format!("{tier}: .tpfbhd lists no icons")),
                    Err(e) => failures.push(format!("{tier}: {e}")),
                }
            }

            Err(format!(
                "no usable 00_solo archive in Data0 ({})",
                failures.join("; ")
            ))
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

    /// Requests `ids` and settles each one (decoded, or missing when `missing` is set).
    fn request_and_settle(cache: &mut IconCache<u64>, ids: &[u16], missing: bool) {
        for id in cache.queue_needed(ids) {
            cache.ingest_outcome(if missing {
                IconLoadOutcome::Missing(id)
            } else {
                IconLoadOutcome::Loaded(sample_icon(id))
            });
        }
    }

    fn upload_all(cache: &mut IconCache<u64>, next_handle: &mut u64) {
        cache.upload_pending(usize::MAX, |_| -> Result<u64, ()> {
            *next_handle += 1;
            Ok(*next_handle)
        });
    }

    // Bugs caught: 0, False positives: 1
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
        // Already-known icons are not re-fetched from disk, only re-queued for upload.
        assert!(cache.queue_needed(&[6010, 6020, 6099]).is_empty());
        assert_eq!(cache.stats().pending_upload, 2);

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
        assert!(cache.queue_needed(&[6123]).is_empty());
        assert_eq!(cache.stats().pending_upload, 0);
        assert_eq!(cache.stats().missing, 1);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_renderer_reset_reuploads_only_currently_requested_icons() {
        let mut cache = IconCache::<u64>::new();
        let mut handle = 0u64;
        request_and_settle(&mut cache, &[1, 2, 3], false);
        upload_all(&mut cache, &mut handle);
        // The wheels stop drawing icon 3.
        request_and_settle(&mut cache, &[1, 2], false);

        cache.on_renderer_reset();
        assert!(cache.queue_needed(&[1, 2]).is_empty());
        assert_eq!(cache.stats().pending_upload, 2);
        upload_all(&mut cache, &mut handle);
        assert!(cache.get(1).is_some() && cache.get(2).is_some());
        assert_eq!(cache.get(3), None);

        // Icon 3 is still decoded, so a later request uploads it without a disk fetch.
        assert!(cache.queue_needed(&[3]).is_empty());
        upload_all(&mut cache, &mut handle);
        assert!(cache.get(3).is_some());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_does_not_upload_icons_dropped_from_the_request_set() {
        let mut cache = IconCache::<u64>::new();
        let mut handle = 0u64;
        // Icon 1 is decoded and queued, icon 2 is still in flight, when the wheels switch away.
        let _ = cache.queue_needed(&[1, 2]);
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(1)));
        assert!(cache.queue_needed(&[]).is_empty());
        cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(2)));

        upload_all(&mut cache, &mut handle);
        assert_eq!(cache.stats().gpu_loaded, 0);
        assert_eq!(cache.stats().cpu_decoded, 2);

        // Requesting them again uploads them from the CPU copy, with no disk fetch.
        assert!(cache.queue_needed(&[1, 2]).is_empty());
        upload_all(&mut cache, &mut handle);
        assert!(cache.get(1).is_some() && cache.get(2).is_some());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_evicts_least_recently_requested_entries_at_cap() {
        let mut cache = IconCache::<u64>::new();
        // Fill the cache with missing icons, one request per id, so id order is request order.
        for id in 0..MAX_CACHED_ICONS as u16 {
            request_and_settle(&mut cache, &[id], true);
        }
        // Touch ids 0 and 1 again so 2 and 3 become the least recently requested.
        request_and_settle(&mut cache, &[0, 1], true);

        assert_eq!(cache.queue_needed(&[1000, 1001]), vec![1000, 1001]);
        assert_eq!(cache.stats().missing, MAX_CACHED_ICONS - 2);
        assert!(!cache.take_cap_block_report());

        // Evicted ids are fetched again when requested; that evicts the next oldest (4, 5).
        for id in [1000, 1001] {
            cache.ingest_outcome(IconLoadOutcome::Missing(id));
        }
        assert_eq!(cache.queue_needed(&[2, 3]), vec![2, 3]);
        for id in [2, 3] {
            cache.ingest_outcome(IconLoadOutcome::Missing(id));
        }
        // 0 and 1 survived; 4 and 5 were the victims.
        assert!(cache.queue_needed(&[0, 1]).is_empty());
        assert_eq!(cache.queue_needed(&[4, 5]), vec![4, 5]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_never_evicts_current_in_flight_or_gpu_entries() {
        let mut cache = IconCache::<u64>::new();
        let mut handle = 0u64;
        // Requesting more than the cap at once keeps the whole current set and reports once.
        let all: Vec<u16> = (0..MAX_CACHED_ICONS as u16 + 5).collect();
        assert_eq!(cache.queue_needed(&all).len(), MAX_CACHED_ICONS);
        assert!(cache.take_cap_block_report());
        assert!(!cache.take_cap_block_report());

        // Everything is still in flight, so a later request cannot evict anything.
        assert!(cache.queue_needed(&[5000]).is_empty());

        // Once settled and uploaded, GPU-backed entries stay until a renderer reset.
        for id in 0..MAX_CACHED_ICONS as u16 {
            cache.ingest_outcome(IconLoadOutcome::Loaded(sample_icon(id)));
        }
        assert!(cache.queue_needed(&all[..MAX_CACHED_ICONS]).is_empty());
        upload_all(&mut cache, &mut handle);
        assert!(cache.queue_needed(&[5000]).is_empty());
        assert_eq!(cache.stats().gpu_loaded, MAX_CACHED_ICONS);

        cache.on_renderer_reset();
        assert_eq!(cache.queue_needed(&[5000]), vec![5000]);
        assert_eq!(cache.stats().cpu_decoded, MAX_CACHED_ICONS - 1);
    }
}
