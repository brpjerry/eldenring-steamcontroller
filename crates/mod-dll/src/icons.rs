//! Asynchronous wheel icon loading (spells, Quick Items, Hardswaps weapons) and DX12 ImGui
//! texture cache.
//!
//! Architecture:
//! - [`IconCache<T>`] is a pure, platform-independent state machine tested on Linux and Windows.
//!   It deduplicates icon requests, caps live entries at [`MAX_CACHED_ICONS`] with
//!   least-recently-requested eviction, bounds per-frame GPU texture uploads, negatively caches
//!   missing icons, and re-uploads cached RGBA buffers when `hudhook` recreates the DX12
//!   `TextureHeap` (swapchain resize / HDR toggle / device reset).
//! - [`decode_dds_rgba`] / [`decode_png_rgba`] turn a `DDS` (BC1-BC7/RGBA) texture or a `PNG`
//!   override into a [`DecodedIcon`], downscaled to icon display resolution.
//! - On Windows, [`IconTextureManager`] spawns a single background worker thread that lazily
//!   resolves Elden Ring's `00_solo` icon archive (checking loose overrides first, then loose
//!   `menu/low/00_solo.tpfbhd`, then `Data0.bhd` / `Data0.bdt`) so `GameFlowStep` and DX12
//!   `Present` never block on disk I/O or DDS decompression.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;

use crate::hdr::{linear_to_srgb, srgb_to_linear};

/// Target maximum pixel dimension for uploaded overlay icons (`256x256` RGBA8 = 256 KiB;
/// up to ~40 MiB decoded CPU cache at `MAX_CACHED_ICONS = 160`, ~3–8 MiB in typical play).
pub const ICON_MAX_DIM: u32 = 256;

/// Maximum GPU texture uploads performed per DX12 `before_render` frame to prevent frame hitches.
pub const MAX_GPU_UPLOADS_PER_FRAME: usize = 2;

/// Cap on live icon cache entries (in flight, decoded, or known missing). When a new icon is
/// needed at the cap, a settled entry outside the current request set is evicted, least
/// recently requested first. Entries holding a GPU texture are not evicted until the next
/// renderer reset, because `hudhook` can neither free textures nor safely replace them, so this
/// also bounds the textures created per `TextureHeap`.
pub const MAX_CACHED_ICONS: usize = 160;

const MAX_TEXTURE_DIM: u32 = 4096;

/// Decoded tightly packed `RGBA8` (`width * height * 4`) icon image ready for DX12 texture upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Result sent from the background icon loader thread back to the render thread, by icon id.
#[derive(Debug, Clone)]
pub enum IconLoadOutcome {
    Loaded(u16, DecodedIcon),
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
            IconLoadOutcome::Loaded(id, icon) => {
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
        F: FnMut(u16, &DecodedIcon) -> Result<T, E>,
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
            match upload(id, icon) {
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

/// Decodes a DDS texture (`BC1`–`BC7`, `RGBA8`, `BGRA8`, etc.) to `RGBA8` and downscales to `max_dim`.
pub fn decode_dds_rgba(dds_bytes: &[u8], max_dim: u32) -> Result<DecodedIcon, String> {
    let mut decoder = dds::Decoder::new(Cursor::new(dds_bytes))
        .map_err(|e| format!("DDS header parse failed: {e}"))?;
    let size = decoder.main_size();
    if size.width == 0
        || size.height == 0
        || size.width > MAX_TEXTURE_DIM
        || size.height > MAX_TEXTURE_DIM
    {
        return Err(format!(
            "DDS dimensions {}x{} out of bounds",
            size.width, size.height
        ));
    }
    let byte_len = (size.width as usize)
        .checked_mul(size.height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "DDS pixel buffer overflow".to_string())?;
    let mut rgba = vec![0u8; byte_len];
    let view = dds::ImageViewMut::new(&mut rgba, size, dds::ColorFormat::RGBA_U8)
        .ok_or_else(|| "failed creating DDS image view".to_string())?;
    decoder
        .read_surface(view)
        .map_err(|e| format!("DDS surface decode failed: {e}"))?;
    Ok(downscale_rgba(rgba, size.width, size.height, max_dim))
}

/// Decodes a PNG override image into `RGBA8` and downscales to `max_dim`.
pub fn decode_png_rgba(png_bytes: &[u8], max_dim: u32) -> Result<DecodedIcon, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header decode failed: {e}"))?;
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > MAX_TEXTURE_DIM
        || info.height > MAX_TEXTURE_DIM
    {
        return Err(format!(
            "PNG dimensions {}x{} out of bounds",
            info.width, info.height
        ));
    }
    let mut raw = vec![0u8; reader.output_buffer_size()];
    let out_info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("PNG frame decode failed: {e}"))?;
    let pixels = &raw[..out_info.buffer_size()];

    let rgba = match out_info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((out_info.width * out_info.height * 4) as usize);
            for rgb in pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((out_info.width * out_info.height * 4) as usize);
            for ga in pixels.as_chunks::<2>().0 {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((out_info.width * out_info.height * 4) as usize);
            for &g in pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => return Err(format!("unsupported PNG color type {other:?}")),
    };

    Ok(downscale_rgba(
        rgba,
        out_info.width,
        out_info.height,
        max_dim,
    ))
}

/// Downscales an RGBA8 image so its longer side is `max_dim` (smaller images are returned as
/// is) using exact pixel-coverage area averaging in linear-light premultiplied space, preserving
/// highlight crispness and preventing dark edge fringes around transparent borders.
fn downscale_rgba(src: Vec<u8>, src_w: u32, src_h: u32, max_dim: u32) -> DecodedIcon {
    if max_dim == 0 || (src_w <= max_dim && src_h <= max_dim) {
        return DecodedIcon {
            width: src_w,
            height: src_h,
            rgba: src,
        };
    }

    let (dst_w, dst_h) = if src_w >= src_h {
        let h = ((src_h as u64 * max_dim as u64) / src_w as u64).max(1) as u32;
        (max_dim, h)
    } else {
        let w = ((src_w as u64 * max_dim as u64) / src_h as u64).max(1) as u32;
        (w, max_dim)
    };

    let mut srgb_lut = [0.0f32; 256];
    for (i, slot) in srgb_lut.iter_mut().enumerate() {
        *slot = srgb_to_linear(i as f32 / 255.0);
    }

    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;
    let mut dst = vec![0u8; (dst_w * dst_h * 4) as usize];

    for dy in 0..dst_h {
        let fy0 = dy as f32 * scale_y;
        let fy1 = ((dy + 1) as f32 * scale_y).min(src_h as f32);
        let y0 = (fy0.floor() as u32).min(src_h - 1);
        let y1 = (fy1.ceil() as u32).min(src_h).max(y0 + 1);
        for dx in 0..dst_w {
            let fx0 = dx as f32 * scale_x;
            let fx1 = ((dx + 1) as f32 * scale_x).min(src_w as f32);
            let x0 = (fx0.floor() as u32).min(src_w - 1);
            let x1 = (fx1.ceil() as u32).min(src_w).max(x0 + 1);

            let mut sum_r = 0.0f32;
            let mut sum_g = 0.0f32;
            let mut sum_b = 0.0f32;
            let mut sum_a = 0.0f32;
            let mut sum_w = 0.0f32;

            for sy in y0..y1 {
                let wy = (fy1.min((sy + 1) as f32) - fy0.max(sy as f32)).max(0.0);
                let row = (sy * src_w) as usize;
                for sx in x0..x1 {
                    let wx = (fx1.min((sx + 1) as f32) - fx0.max(sx as f32)).max(0.0);
                    let w = wx * wy;
                    let i = (row + sx as usize) * 4;
                    let a = src[i + 3] as f32 / 255.0;
                    let wa = w * a;
                    sum_r += srgb_lut[src[i] as usize] * wa;
                    sum_g += srgb_lut[src[i + 1] as usize] * wa;
                    sum_b += srgb_lut[src[i + 2] as usize] * wa;
                    sum_a += wa;
                    sum_w += w;
                }
            }

            let out_i = ((dy * dst_w + dx) * 4) as usize;
            if sum_a > 1e-7 && sum_w > 0.0 {
                let inv_a = 1.0 / sum_a;
                dst[out_i] = (linear_to_srgb(sum_r * inv_a) * 255.0).round() as u8;
                dst[out_i + 1] = (linear_to_srgb(sum_g * inv_a) * 255.0).round() as u8;
                dst[out_i + 2] = (linear_to_srgb(sum_b * inv_a) * 255.0).round() as u8;
                dst[out_i + 3] = ((sum_a / sum_w).clamp(0.0, 1.0) * 255.0).round() as u8;
            } else {
                dst[out_i..out_i + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    DecodedIcon {
        width: dst_w,
        height: dst_h,
        rgba: dst,
    }
}

#[cfg(windows)]
mod runtime {
    use std::collections::HashMap;
    use std::fs::{self, File};
    use std::io::{Read, Seek, SeekFrom};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender};

    use hudhook::RenderContext;
    use hudhook::imgui::TextureId;
    use tracing::{debug, info, warn};

    use crate::bhd::{MAX_ENTRY_BYTES, SoloEntry, extract_tpf_dds, parse_bhf4_knowledge_index};
    use crate::game_files::GameFiles;
    use crate::hdr::{ColorOutput, HdrOutputMode, PqIconBrightness, encode_icon_rgba8};
    use crate::state::lock;

    use super::{
        DecodedIcon, ICON_MAX_DIM, IconCache, IconCacheStats, IconLoadOutcome, MAX_CACHED_ICONS,
        MAX_GPU_UPLOADS_PER_FRAME, decode_dds_rgba, decode_png_rgba,
    };

    /// Windows DX12 icon texture manager owned by [`crate::overlay::WheelOverlay`].
    pub struct IconTextureManager {
        cache: IconCache<TextureId>,
        req_tx: Mutex<Sender<u16>>,
        res_rx: Mutex<Receiver<IconLoadOutcome>>,
        uploaded_mode: HdrOutputMode,
        pq_brightness: PqIconBrightness,
        encode_buf: Vec<u8>,
    }

    impl IconTextureManager {
        pub fn new(dll_dir: PathBuf) -> Self {
            let (req_tx, req_rx) = mpsc::channel::<u16>();
            let (res_tx, res_rx) = mpsc::channel::<IconLoadOutcome>();

            let spawn_res = std::thread::Builder::new()
                .name("er-sc-icons".to_string())
                .spawn(move || icon_worker_loop(dll_dir, req_rx, res_tx));
            if let Err(e) = spawn_res {
                warn!("Failed to spawn icon worker thread: {e}");
            }

            Self {
                cache: IconCache::new(),
                req_tx: Mutex::new(req_tx),
                res_rx: Mutex::new(res_rx),
                uploaded_mode: HdrOutputMode::Sdr,
                pq_brightness: PqIconBrightness::new(),
                encode_buf: Vec::new(),
            }
        }

        /// Must be called from `ImguiRenderLoop::initialize` because `hudhook` destroys and
        /// recreates its DX12 `TextureHeap` on swapchain/HDR/device reset.
        pub fn on_renderer_reset(&mut self) {
            self.cache.on_renderer_reset();
            self.pq_brightness.on_reset();
        }

        /// Paper-white luminance (nits) that currently uploaded HDR10 PQ textures are encoded at.
        pub fn uploaded_pq_nits(&self) -> f32 {
            self.pq_brightness.uploaded_nits()
        }

        /// Sets the icons the wheels can currently draw, drains decoded buffers from the
        /// background thread, and uploads up to [`MAX_GPU_UPLOADS_PER_FRAME`] textures via
        /// `load_texture`, encoding pixels for `color_output` when HDR output is active.
        pub fn sync(
            &mut self,
            icon_ids: &[u16],
            color_output: ColorOutput,
            render_context: &mut dyn RenderContext,
        ) {
            let hdr_mode = color_output.mode;
            if hdr_mode != self.uploaded_mode {
                self.uploaded_mode = hdr_mode;
                self.cache.on_renderer_reset();
                self.pq_brightness.on_reset();
            }
            self.pq_brightness
                .sync(hdr_mode, color_output.paper_white_nits);
            let new_ids = self.cache.queue_needed(icon_ids);
            if self.cache.take_cap_block_report() {
                warn!(
                    cap = MAX_CACHED_ICONS,
                    "Icon cache is full of icons in use or on the GPU; new icons show as text until the next renderer reset"
                );
            }
            if !new_ids.is_empty() {
                let tx = lock(&self.req_tx);
                for id in new_ids {
                    let _ = tx.send(id);
                }
            }
            {
                let rx = lock(&self.res_rx);
                while let Ok(outcome) = rx.try_recv() {
                    self.cache.ingest_outcome(outcome);
                }
            }
            let upload_nits = self.pq_brightness.uploaded_nits();
            let encode_buf = &mut self.encode_buf;
            let uploaded = self
                .cache
                .upload_pending(MAX_GPU_UPLOADS_PER_FRAME, |icon_id, icon| {
                    let pixels: &[u8] = if hdr_mode == HdrOutputMode::Sdr {
                        &icon.rgba
                    } else {
                        encode_icon_rgba8(&icon.rgba, hdr_mode, upload_nits, encode_buf);
                        encode_buf.as_slice()
                    };
                    render_context
                        .load_texture(pixels, icon.width, icon.height)
                        .map_err(|e| {
                            warn!(
                                icon_id,
                                width = icon.width,
                                height = icon.height,
                                "DX12 load_texture failed: {e:?}"
                            );
                        })
                });
            if uploaded > 0 && hdr_mode == HdrOutputMode::Hdr10Pq {
                self.pq_brightness.mark_uploaded();
            }
        }

        pub fn texture_for(&self, icon_id: Option<u16>) -> Option<TextureId> {
            icon_id.and_then(|id| self.cache.get(id).copied())
        }

        pub fn stats(&self) -> IconCacheStats {
            self.cache.stats()
        }
    }

    struct SoloArchiveSource {
        files: &'static GameFiles,
        bdt_file: File,
        tpfbdt_base_offset: u64,
        index: HashMap<u16, SoloEntry>,
    }

    impl SoloArchiveSource {
        fn open(files: &'static GameFiles) -> Result<Self, String> {
            // 1. Prefer loose or me3-redirected `menu/low/00_solo.tpfbhd` + `.tpfbdt` (or `hi`).
            for tier in ["low", "hi"] {
                let bhd_path = files.dir.join("menu").join(tier).join("00_solo.tpfbhd");
                let bdt_path = files.dir.join("menu").join(tier).join("00_solo.tpfbdt");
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
                        files,
                        bdt_file,
                        tpfbdt_base_offset: 0,
                        index,
                    });
                }
            }

            // 2. Fall back to Elden Ring's packed `Data0.bhd` + `Data0.bdt`.
            let (archive, mut bdt_file) = files.open_data0()?;

            // Try each tier in turn; a failure in `low` falls through to `hi`.
            let mut failures = Vec::new();
            for tier in ["low", "hi"] {
                let bhd_vpath = format!("/menu/{tier}/00_solo.tpfbhd");
                let bdt_vpath = format!("/menu/{tier}/00_solo.tpfbdt");
                let (Some(bhd_entry), Some(bdt_entry)) = (
                    archive.find_entry(&bhd_vpath),
                    archive.find_entry(&bdt_vpath),
                ) else {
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
                            files,
                            bdt_file,
                            tpfbdt_base_offset: bdt_entry.file_offset,
                            index,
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
            if entry.size == 0 || entry.size > MAX_ENTRY_BYTES {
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

            let tpf_bytes = self.files.decompress_dcx(&raw)?;
            decode_dds_rgba(extract_tpf_dds(&tpf_bytes)?, ICON_MAX_DIM).map(Some)
        }
    }

    fn icon_worker_loop(dll_dir: PathBuf, req_rx: Receiver<u16>, res_tx: Sender<IconLoadOutcome>) {
        let icons_dir = dll_dir.join("icons");
        let mut archive: Option<Option<SoloArchiveSource>> = None;

        while let Ok(icon_id) = req_rx.recv() {
            if let Some(icon) = try_load_loose_override(&icons_dir, icon_id) {
                debug!(
                    icon_id,
                    w = icon.width,
                    h = icon.height,
                    "Loaded loose icon override"
                );
                let _ = res_tx.send(IconLoadOutcome::Loaded(icon_id, icon));
                continue;
            }

            // Opened on the first request that needs it; a failure is logged once and kept.
            let source = archive.get_or_insert_with(|| {
                GameFiles::get()
                    .ok_or_else(|| "could not locate the Elden Ring game directory".to_string())
                    .and_then(SoloArchiveSource::open)
                    .map_err(|e| {
                        warn!("Native icon archive unavailable (using text fallback): {e}")
                    })
                    .ok()
            });

            let outcome = match source {
                Some(src) => match src.load_icon(icon_id) {
                    Ok(Some(icon)) => {
                        debug!(
                            icon_id,
                            w = icon.width,
                            h = icon.height,
                            "Decoded native icon"
                        );
                        IconLoadOutcome::Loaded(icon_id, icon)
                    }
                    Ok(None) => {
                        debug!(icon_id, "Icon id not found in 00_solo archive");
                        IconLoadOutcome::Missing(icon_id)
                    }
                    Err(e) => {
                        warn!(icon_id, "Failed decoding native icon: {e}");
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

    /// Tries `<id>.dds`, `<id>.png`, then the same two with the id zero-padded to five digits.
    fn try_load_loose_override(icons_dir: &Path, icon_id: u16) -> Option<DecodedIcon> {
        if !icons_dir.is_dir() {
            return None;
        }
        type Decode = fn(&[u8], u32) -> Result<DecodedIcon, String>;
        for stem in [format!("{icon_id}"), format!("{icon_id:05}")] {
            for (ext, decode) in [("dds", decode_dds_rgba as Decode), ("png", decode_png_rgba)] {
                let path = icons_dir.join(format!("{stem}.{ext}"));
                if let Ok(bytes) = fs::read(&path) {
                    match decode(&bytes, ICON_MAX_DIM) {
                        Ok(icon) => return Some(icon),
                        Err(e) => warn!(path = %path.display(), "Ignoring invalid loose icon: {e}"),
                    }
                }
            }
        }
        None
    }
}

#[cfg(windows)]
pub use runtime::IconTextureManager;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bhd::{decompress_dcx, extract_tpf_dds};
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn sample_icon(id: u16) -> IconLoadOutcome {
        let icon = DecodedIcon {
            width: 4,
            height: 4,
            rgba: vec![255; 4 * 4 * 4],
        };
        IconLoadOutcome::Loaded(id, icon)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_cache_deduplicates_requests_and_respects_upload_budget() {
        let mut cache = IconCache::<u64>::new();

        // Duplicate requests are deduplicated cleanly.
        let batch1 = cache.queue_needed(&[6000, 6001, 6000, 6002]);
        assert_eq!(batch1, vec![6000, 6001, 6002]);
        assert!(cache.queue_needed(&[6000, 6001, 6002]).is_empty());

        cache.ingest_outcome(sample_icon(6000));
        cache.ingest_outcome(sample_icon(6001));
        cache.ingest_outcome(sample_icon(6002));

        let mut next_handle = 10u64;
        let uploaded1 = cache.upload_pending(2, |_, _| -> Result<u64, ()> {
            let h = next_handle;
            next_handle += 1;
            Ok(h)
        });
        assert_eq!(uploaded1, 2);
        assert_eq!(cache.get(6000), Some(&10));
        assert_eq!(cache.get(6001), Some(&11));
        assert_eq!(cache.get(6002), None);
        assert_eq!(cache.stats().pending_upload, 1);

        let uploaded2 = cache.upload_pending(2, |_, _| -> Result<u64, ()> {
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
                sample_icon(id)
            });
        }
    }

    fn upload_all(cache: &mut IconCache<u64>, next_handle: &mut u64) {
        cache.upload_pending(usize::MAX, |_, _| -> Result<u64, ()> {
            *next_handle += 1;
            Ok(*next_handle)
        });
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn icon_cache_renderer_reset_invalidates_gpu_handles_and_requeues_decoded_icons() {
        let mut cache = IconCache::<u64>::new();
        let _ = cache.queue_needed(&[6010, 6020, 6099]);
        cache.ingest_outcome(sample_icon(6010));
        cache.ingest_outcome(sample_icon(6020));
        cache.ingest_outcome(IconLoadOutcome::Missing(6099));

        let mut next_handle = 1u64;
        cache.upload_pending(4, |_, _| -> Result<u64, ()> {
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
        let reuploaded = cache.upload_pending(4, |_, _| -> Result<u64, ()> {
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
        cache.ingest_outcome(sample_icon(6123));

        let uploaded = cache.upload_pending(2, |_, _| -> Result<u64, ()> { Err(()) });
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
        cache.ingest_outcome(sample_icon(1));
        assert!(cache.queue_needed(&[]).is_empty());
        cache.ingest_outcome(sample_icon(2));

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
            cache.ingest_outcome(sample_icon(id));
        }
        assert!(cache.queue_needed(&all[..MAX_CACHED_ICONS]).is_empty());
        upload_all(&mut cache, &mut handle);
        assert!(cache.queue_needed(&[5000]).is_empty());
        assert_eq!(cache.stats().gpu_loaded, MAX_CACHED_ICONS);

        cache.on_renderer_reset();
        assert_eq!(cache.queue_needed(&[5000]), vec![5000]);
        assert_eq!(cache.stats().cpu_decoded, MAX_CACHED_ICONS - 1);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dcx_dflt_tpf_and_dds_pipeline_round_trips_with_downscale() {
        // Synthesize a 4x4 RGBA8 DDS texture (2x2 quadrants of solid colors).
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                if x < 2 && y < 2 {
                    pixels.extend_from_slice(&[200, 100, 50, 255]);
                } else {
                    pixels.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        let mut dds_buf = Vec::new();
        let format = dds::Format::R8G8B8A8_UNORM;
        let header = dds::header::Header::new_image(4, 4, format);
        let mut encoder =
            dds::Encoder::new(&mut dds_buf, format, &header).expect("DDS encoder init");
        let view = dds::ImageView::new(&pixels, dds::Size::new(4, 4), dds::ColorFormat::RGBA_U8)
            .expect("valid view");
        encoder.write_surface(view).expect("write DDS");
        encoder.finish().expect("finish DDS");

        // Wrap DDS in a minimal PC TPF container.
        let data_offset = 48u32;
        let mut tpf = vec![0u8; data_offset as usize];
        tpf[0..4].copy_from_slice(b"TPF\0");
        tpf[4..8].copy_from_slice(&(dds_buf.len() as u32).to_le_bytes());
        tpf[8..12].copy_from_slice(&1u32.to_le_bytes());
        tpf[12] = 0; // PC
        tpf[16..20].copy_from_slice(&data_offset.to_le_bytes());
        tpf[20..24].copy_from_slice(&(dds_buf.len() as u32).to_le_bytes());
        tpf.extend_from_slice(&dds_buf);

        // Wrap TPF in DCX DFLT.
        let mut zenc = ZlibEncoder::new(Vec::new(), Compression::fast());
        zenc.write_all(&tpf).expect("zlib write");
        let compressed = zenc.finish().expect("zlib finish");

        let mut dcx = vec![0u8; 76];
        dcx[0..4].copy_from_slice(b"DCX\0");
        dcx[8..12].copy_from_slice(&24u32.to_be_bytes());
        dcx[12..16].copy_from_slice(&36u32.to_be_bytes());
        dcx[16..20].copy_from_slice(&68u32.to_be_bytes());
        dcx[24..28].copy_from_slice(b"DCS\0");
        dcx[28..32].copy_from_slice(&(tpf.len() as u32).to_be_bytes());
        dcx[32..36].copy_from_slice(&(compressed.len() as u32).to_be_bytes());
        dcx[36..40].copy_from_slice(b"DCP\0");
        dcx[40..44].copy_from_slice(b"DFLT");
        dcx[68..72].copy_from_slice(b"DCA\0");
        dcx[72..76].copy_from_slice(&8u32.to_be_bytes());
        dcx.extend_from_slice(&compressed);

        let uncompressed = decompress_dcx(&dcx, |_, _| panic!("unexpected KRAK payload"))
            .expect("DFLT decompress");
        let extracted_dds = extract_tpf_dds(&uncompressed).expect("TPF extract");
        let decoded = decode_dds_rgba(extracted_dds, 2).expect("DDS decode + downscale");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        // Top-left 2x2 was opaque (200,100,50,255); other quadrants were transparent (0,0,0,0).
        assert_eq!(&decoded.rgba[0..4], &[200, 100, 50, 255]);
        assert_eq!(&decoded.rgba[4..8], &[0, 0, 0, 0]);
        assert_eq!(&decoded.rgba[8..12], &[0, 0, 0, 0]);
        assert_eq!(&decoded.rgba[12..16], &[0, 0, 0, 0]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn decode_png_rgba_converts_rgb_and_grayscale_alpha_with_downscale() {
        let mut rgb_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut rgb_png, 2, 2);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&[10, 20, 30, 10, 20, 30, 10, 20, 30, 10, 20, 30])
                .expect("png data");
        }
        let dec = decode_png_rgba(&rgb_png, 1).expect("RGB PNG should decode");
        assert_eq!((dec.width, dec.height), (1, 1));
        assert_eq!(dec.rgba, vec![10, 20, 30, 255]);

        let mut ga_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut ga_png, 1, 1);
            enc.set_color(png::ColorType::GrayscaleAlpha);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&[180, 128]).expect("png data");
        }
        let dec_ga = decode_png_rgba(&ga_png, 128).expect("GA PNG should decode");
        assert_eq!((dec_ga.width, dec_ga.height), (1, 1));
        assert_eq!(dec_ga.rgba, vec![180, 180, 180, 128]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn downscale_rgba_averages_in_linear_light_without_darkening_highlights() {
        // 2x2 black-and-white checkerboard: linear average is 0.5 -> sRGB ~188 (not gamma 128).
        let checker = vec![
            255, 255, 255, 255, 0, 0, 0, 255, //
            0, 0, 0, 255, 255, 255, 255, 255,
        ];
        let out = downscale_rgba(checker, 2, 2, 1);
        assert_eq!((out.width, out.height), (1, 1));
        assert_eq!(out.rgba[3], 255);
        for &ch in &out.rgba[0..3] {
            assert!(
                (ch as i32 - 188).abs() <= 1,
                "expected linear-light midpoint ~188, got {ch}"
            );
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn downscale_rgba_handles_non_integer_ratios_and_premultiplied_semi_transparency() {
        // 5x5 -> 3x3 non-integer ratio of a uniform semi-transparent color must preserve both
        // color and alpha across every interior and edge pixel without coverage drift.
        let mut uniform = Vec::with_capacity(5 * 5 * 4);
        for _ in 0..25 {
            uniform.extend_from_slice(&[200, 120, 40, 128]);
        }
        let out_u = downscale_rgba(uniform, 5, 5, 3);
        assert_eq!((out_u.width, out_u.height), (3, 3));
        for px in out_u.rgba.as_chunks::<4>().0 {
            assert_eq!(px, &[200, 120, 40, 128]);
        }

        // Half opaque white + half transparent black -> alpha 0.5 (~128) and RGB still 255
        // (premultiplied averaging avoids dark fringing from the transparent pixels).
        let half = vec![
            255, 255, 255, 255, 0, 0, 0, 0, //
            255, 255, 255, 255, 0, 0, 0, 0,
        ];
        let out_h = downscale_rgba(half, 2, 2, 1);
        assert_eq!((out_h.width, out_h.height), (1, 1));
        assert_eq!(&out_h.rgba[0..3], &[255, 255, 255]);
        assert!((out_h.rgba[3] as i32 - 128).abs() <= 1);
    }
}
