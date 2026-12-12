//! DX12 HDR swapchain detection and sRGB → HDR10 PQ (BT.2020) / scRGB color encoding.
//!
//! `hudhook`'s DX12 renderer draws ImGui vertex colors and RGBA8 textures straight onto the game's
//! swapchain render target with `out_col = input.col * texture0.Sample(sampler0, input.uv)`. When
//! Elden Ring runs with HDR enabled (`DXGI_FORMAT_R10G10B10A2_UNORM` +
//! `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`), raw SDR sRGB values are interpreted directly as
//! ST.2084 PQ code values (making white blindingly bright at 10,000 nits and distorting colors).
//!
//! This module:
//! - Detects the active swapchain's HDR mode (`HdrOutputMode`) by hooking
//!   `IDXGISwapChain3::GetCurrentBackBufferIndex` (one-shot format probe per reset) and
//!   `IDXGISwapChain3::SetColorSpace1`.
//! - Encodes sRGB UI colors and uploaded icon textures into BT.2020 ST.2084 PQ (or linear scRGB)
//!   scaled to a configurable paper-white brightness (`hdr_paper_white_nits`, default `200` nits).
//! - Encodes PQ icon textures directly at the active paper-white luminance so highlights and dark
//!   linework sit on the exact ST.2084 curve, previewing live brightness slider drags through
//!   vertex tinting and debouncing re-encoding until the slider settles.

use std::time::{Duration, Instant};

/// Default SDR paper-white luminance (in nits) used when encoding the UI for HDR output.
pub const DEFAULT_HDR_PAPER_WHITE_NITS: f32 = 200.0;
/// Minimum configurable HDR UI paper-white luminance (in nits).
pub const MIN_HDR_PAPER_WHITE_NITS: f32 = 80.0;
/// Maximum configurable HDR UI paper-white luminance (in nits).
pub const MAX_HDR_PAPER_WHITE_NITS: f32 = 600.0;
/// Quiet interval after an HDR brightness slider edit before PQ icon textures re-encode at the
/// new paper-white luminance (avoids per-frame GPU texture uploads while dragging).
pub const PQ_REUPLOAD_DEBOUNCE: Duration = Duration::from_millis(400);
/// Maximum time [`format_probed`] delays icon uploads while waiting for the first visible
/// swapchain probe before failing open to the current (default SDR) mode.
pub const PROBE_FAIL_OPEN_TIMEOUT: Duration = Duration::from_secs(2);

// DXGI_FORMAT values (numeric so swapchain classification is unit-testable off Windows).
pub const DXGI_FORMAT_R16G16B16A16_FLOAT_RAW: u32 = 10;
pub const DXGI_FORMAT_R10G10B10A2_UNORM_RAW: u32 = 24;

// DXGI_COLOR_SPACE_TYPE values.
pub const DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709_RAW: u32 = 0;
pub const DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709_RAW: u32 = 1;
pub const DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020_RAW: u32 = 12;

/// Peak luminance defined by SMPTE ST.2084 (PQ), in nits.
const PQ_MAX_NITS: f32 = 10_000.0;
/// Reference linear luminance for scRGB (`1.0 == 80 nits`).
const SCRGB_WHITE_NITS: f32 = 80.0;
/// Reference mid-bright fraction of paper white used to compute the multiplicative PQ tint
/// factor for icon dimming and live paper-white scaling.
const PQ_TINT_REF_LUMINANCE: f32 = 0.7;

/// Detected color space of the game's DX12 swapchain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HdrOutputMode {
    #[default]
    Sdr,
    /// HDR10 (`DXGI_FORMAT_R10G10B10A2_UNORM` / `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
    Hdr10Pq,
    /// Linear scRGB (`DXGI_FORMAT_R16G16B16A16_FLOAT` / `DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709`).
    ScRgb,
}

impl HdrOutputMode {
    pub const fn label(self) -> &'static str {
        match self {
            HdrOutputMode::Sdr => "SDR",
            HdrOutputMode::Hdr10Pq => "HDR10 (PQ)",
            HdrOutputMode::ScRgb => "HDR (scRGB)",
        }
    }
}

/// Active display color-encoding configuration for the overlay and settings UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorOutput {
    pub mode: HdrOutputMode,
    pub paper_white_nits: f32,
}

impl Default for ColorOutput {
    fn default() -> Self {
        Self::sdr()
    }
}

fn sanitize_paper_white_nits(nits: f32) -> f32 {
    if nits.is_nan() {
        DEFAULT_HDR_PAPER_WHITE_NITS
    } else {
        nits.clamp(MIN_HDR_PAPER_WHITE_NITS, MAX_HDR_PAPER_WHITE_NITS)
    }
}

impl ColorOutput {
    pub const fn sdr() -> Self {
        Self {
            mode: HdrOutputMode::Sdr,
            paper_white_nits: DEFAULT_HDR_PAPER_WHITE_NITS,
        }
    }

    pub fn new(mode: HdrOutputMode, paper_white_nits: f32) -> Self {
        Self {
            mode,
            paper_white_nits: sanitize_paper_white_nits(paper_white_nits),
        }
    }

    /// Encodes an sRGB `[r, g, b]` color for the active swapchain color space.
    pub fn encode_rgb(self, srgb: [f32; 3]) -> [f32; 3] {
        match self.mode {
            HdrOutputMode::Sdr => srgb,
            HdrOutputMode::Hdr10Pq => encode_srgb_to_pq2020(srgb, self.paper_white_nits),
            HdrOutputMode::ScRgb => encode_srgb_to_scrgb(srgb, self.paper_white_nits),
        }
    }

    /// Encodes an sRGB `[r, g, b, a]` color, preserving alpha unchanged.
    pub fn encode_rgba(self, srgb: [f32; 4]) -> [f32; 4] {
        let [r, g, b] = self.encode_rgb([srgb[0], srgb[1], srgb[2]]);
        [r, g, b, srgb[3]]
    }

    /// Converts an sRGB icon tint `[r, g, b, a]` into the vertex multiplier to pass to
    /// `add_image(...).col(...)` for an icon texture uploaded via [`encode_icon_rgba8`] at
    /// `uploaded_pq_nits` (ignored outside [`HdrOutputMode::Hdr10Pq`]).
    pub fn icon_tint(self, srgb_tint: [f32; 4], uploaded_pq_nits: f32) -> [f32; 4] {
        match self.mode {
            HdrOutputMode::Sdr => srgb_tint,
            HdrOutputMode::Hdr10Pq => {
                // Uploaded PQ icons are encoded at `uploaded_pq_nits` (matching
                // `self.paper_white_nits` once settled, so a neutral `[1, 1, 1]` tint evaluates
                // to exact `1.0` with zero PQ tone distortion). While the user drags the brightness
                // slider before re-upload settles, scale in PQ space relative to `uploaded_pq_nits`.
                let src_nits = sanitize_paper_white_nits(uploaded_pq_nits);
                let ref_src = PQ_TINT_REF_LUMINANCE * (src_nits / PQ_MAX_NITS);
                let ref_dst = PQ_TINT_REF_LUMINANCE * (self.paper_white_nits / PQ_MAX_NITS);
                let denom = linear_to_pq(ref_src).max(1e-6);
                let scale = |ch: f32| {
                    let lin = srgb_to_linear(ch);
                    if lin <= 0.0 {
                        0.0
                    } else {
                        (linear_to_pq(lin * ref_dst) / denom).clamp(0.0, 1.0)
                    }
                };
                [
                    scale(srgb_tint[0]),
                    scale(srgb_tint[1]),
                    scale(srgb_tint[2]),
                    srgb_tint[3],
                ]
            }
            HdrOutputMode::ScRgb => {
                let gain = (self.paper_white_nits / SCRGB_WHITE_NITS).min(1.0);
                [
                    (srgb_to_linear(srgb_tint[0]) * gain).clamp(0.0, 1.0),
                    (srgb_to_linear(srgb_tint[1]) * gain).clamp(0.0, 1.0),
                    (srgb_to_linear(srgb_tint[2]) * gain).clamp(0.0, 1.0),
                    srgb_tint[3],
                ]
            }
        }
    }
}

/// Tracks the paper-white luminance currently baked into uploaded HDR10 PQ icon textures and
/// debounces re-encoding after brightness slider edits so dragging never uploads per frame.
#[derive(Debug, Clone, Copy)]
pub struct PqIconBrightness {
    uploaded_nits: f32,
    has_uploaded: bool,
    last_desired_nits: f32,
    changed_at: Option<Instant>,
}

impl Default for PqIconBrightness {
    fn default() -> Self {
        Self::new()
    }
}

impl PqIconBrightness {
    pub const fn new() -> Self {
        Self {
            uploaded_nits: DEFAULT_HDR_PAPER_WHITE_NITS,
            has_uploaded: false,
            last_desired_nits: DEFAULT_HDR_PAPER_WHITE_NITS,
            changed_at: None,
        }
    }

    /// Paper-white luminance (nits) that currently uploaded PQ icon textures are encoded at.
    pub const fn uploaded_nits(&self) -> f32 {
        self.uploaded_nits
    }

    /// Marks that at least one GPU icon texture has been uploaded at [`Self::uploaded_nits`].
    pub fn mark_uploaded(&mut self) {
        self.has_uploaded = true;
    }

    /// Clears upload tracking after a swapchain/device reset or HDR mode change.
    pub fn on_reset(&mut self) {
        self.has_uploaded = false;
        self.changed_at = None;
    }

    /// Advances brightness tracking for this frame. Returns `true` once a settled brightness edit
    /// in [`HdrOutputMode::Hdr10Pq`] should invalidate and re-upload active GPU icons at the new
    /// `uploaded_nits()`.
    pub fn sync(&mut self, mode: HdrOutputMode, desired_nits: f32, now: Instant) -> bool {
        let desired = sanitize_paper_white_nits(desired_nits);
        if mode != HdrOutputMode::Hdr10Pq {
            self.uploaded_nits = desired;
            self.last_desired_nits = desired;
            self.has_uploaded = false;
            self.changed_at = None;
            return false;
        }
        if !self.has_uploaded {
            self.uploaded_nits = desired;
            self.last_desired_nits = desired;
            self.changed_at = None;
            return false;
        }
        if (desired - self.uploaded_nits).abs() < 0.5 {
            self.last_desired_nits = desired;
            self.changed_at = None;
            return false;
        }
        if (desired - self.last_desired_nits).abs() >= 0.5 || self.changed_at.is_none() {
            self.last_desired_nits = desired;
            self.changed_at = Some(now);
            return false;
        }
        if let Some(since) = self.changed_at
            && now.duration_since(since) >= PQ_REUPLOAD_DEBOUNCE
        {
            self.uploaded_nits = desired;
            self.changed_at = None;
            self.has_uploaded = false;
            return true;
        }
        false
    }
}

/// Classifies the swapchain's [`HdrOutputMode`] from its raw `DXGI_FORMAT` and (if observed via
/// `IDXGISwapChain3::SetColorSpace1`) raw `DXGI_COLOR_SPACE_TYPE`.
///
/// Format is checked first: an 8-bit (or unknown) back buffer cannot carry HDR10 PQ or linear
/// scRGB, so any stale HDR color space left over after disabling HDR is ignored.
pub fn classify_swap_chain(dxgi_format: u32, color_space: Option<u32>) -> HdrOutputMode {
    let format_mode = match dxgi_format {
        DXGI_FORMAT_R10G10B10A2_UNORM_RAW => HdrOutputMode::Hdr10Pq,
        DXGI_FORMAT_R16G16B16A16_FLOAT_RAW => HdrOutputMode::ScRgb,
        _ => return HdrOutputMode::Sdr,
    };
    match color_space {
        Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020_RAW) => HdrOutputMode::Hdr10Pq,
        Some(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709_RAW) => HdrOutputMode::ScRgb,
        Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709_RAW) => HdrOutputMode::Sdr,
        _ => format_mode,
    }
}

/// Returns whether icon uploads may proceed: immediately when hooks are not installed or a probe
/// has already succeeded, or after [`PROBE_FAIL_OPEN_TIMEOUT`] so an unprobed swapchain never
/// suppresses icons indefinitely.
pub fn probe_gate_open(hooks_installed: bool, probed: bool, elapsed: Option<Duration>) -> bool {
    !hooks_installed || probed || elapsed.is_some_and(|d| d >= PROBE_FAIL_OPEN_TIMEOUT)
}

/// IEC 61966-2-1 sRGB EOTF: converts one sRGB channel in `[0, 1]` to linear light `[0, 1]`.
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// IEC 61966-2-1 sRGB OETF: converts one linear light channel in `[0, 1]` back to sRGB `[0, 1]`.
pub fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// ITU-R BT.2087 linear BT.709 (sRGB primaries) to linear BT.2020 gamut conversion matrix.
pub fn bt709_to_bt2020(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    [
        (0.627_403_9 * r + 0.329_283 * g + 0.043_313_1 * b).max(0.0),
        (0.069_097_3 * r + 0.919_540_4 * g + 0.011_362_3 * b).max(0.0),
        (0.016_391_4 * r + 0.088_013_3 * g + 0.895_595_3 * b).max(0.0),
    ]
}

/// SMPTE ST.2084 PQ inverse EOTF (OETF): converts normalized linear luminance `y = nits / 10000`
/// in `[0, 1]` to a PQ code value in `[0, 1]`.
pub fn linear_to_pq(y: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = (2523.0 / 4096.0) * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = (2413.0 / 4096.0) * 32.0;
    const C3: f32 = (2392.0 / 4096.0) * 32.0;

    let y = y.clamp(0.0, 1.0);
    if y == 0.0 {
        return 0.0;
    }
    let ym1 = y.powf(M1);
    ((C1 + C2 * ym1) / (1.0 + C3 * ym1)).powf(M2)
}

fn encode_srgb_to_pq2020(srgb: [f32; 3], paper_white_nits: f32) -> [f32; 3] {
    let lin709 = [
        srgb_to_linear(srgb[0]),
        srgb_to_linear(srgb[1]),
        srgb_to_linear(srgb[2]),
    ];
    let lin2020 = bt709_to_bt2020(lin709);
    let scale = (paper_white_nits / PQ_MAX_NITS).clamp(0.0, 1.0);
    [
        linear_to_pq(lin2020[0] * scale),
        linear_to_pq(lin2020[1] * scale),
        linear_to_pq(lin2020[2] * scale),
    ]
}

fn encode_srgb_to_scrgb(srgb: [f32; 3], paper_white_nits: f32) -> [f32; 3] {
    // ImGui vertex colors and RGBA8 textures are UNORM `[0, 1]`, so scRGB encoding converts
    // sRGB to linear BT.709 clamped at 1.0 (`80 nits`).
    let gain = (paper_white_nits / SCRGB_WHITE_NITS).min(1.0);
    [
        (srgb_to_linear(srgb[0]) * gain).clamp(0.0, 1.0),
        (srgb_to_linear(srgb[1]) * gain).clamp(0.0, 1.0),
        (srgb_to_linear(srgb[2]) * gain).clamp(0.0, 1.0),
    ]
}

/// Encodes an sRGB RGBA8 icon buffer for GPU upload under `mode`.
///
/// - [`HdrOutputMode::Sdr`]: copies bytes unchanged.
/// - [`HdrOutputMode::Hdr10Pq`]: encodes pixels into BT.2020 ST.2084 PQ directly at
///   `paper_white_nits` so dark details and highlights preserve exact ST.2084 contrast without
///   multiplicative PQ tone lift.
/// - [`HdrOutputMode::ScRgb`]: converts sRGB channels to linear BT.709 (preserving alpha).
pub fn encode_icon_rgba8(
    srgb_rgba: &[u8],
    mode: HdrOutputMode,
    paper_white_nits: f32,
    out: &mut Vec<u8>,
) {
    out.clear();
    if mode == HdrOutputMode::Sdr {
        out.extend_from_slice(srgb_rgba);
        return;
    }

    let mut lut = [0.0f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = srgb_to_linear(i as f32 / 255.0);
    }

    out.reserve(srgb_rgba.len());
    let pq_scale = sanitize_paper_white_nits(paper_white_nits) / PQ_MAX_NITS;
    for px in srgb_rgba.as_chunks::<4>().0 {
        let lin709 = [
            lut[px[0] as usize],
            lut[px[1] as usize],
            lut[px[2] as usize],
        ];
        let encoded = match mode {
            HdrOutputMode::Sdr => unreachable!(),
            HdrOutputMode::Hdr10Pq => {
                let lin2020 = bt709_to_bt2020(lin709);
                [
                    linear_to_pq(lin2020[0] * pq_scale),
                    linear_to_pq(lin2020[1] * pq_scale),
                    linear_to_pq(lin2020[2] * pq_scale),
                ]
            }
            HdrOutputMode::ScRgb => lin709,
        };
        out.push((encoded[0].clamp(0.0, 1.0) * 255.0).round() as u8);
        out.push((encoded[1].clamp(0.0, 1.0) * 255.0).round() as u8);
        out.push((encoded[2].clamp(0.0, 1.0) * 255.0).round() as u8);
        out.push(px[3]);
    }
}

#[cfg(windows)]
mod runtime {
    use std::ffi::c_void;
    use std::mem;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Instant;

    use hudhook::mh::{MH_ApplyQueued, MH_Initialize, MH_STATUS, MhHook};
    use hudhook::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use hudhook::windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use hudhook::windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
        D3D12CreateDevice, ID3D12CommandQueue, ID3D12Device,
    };
    use hudhook::windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC,
        DXGI_MODE_SCALING_UNSPECIFIED, DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED, DXGI_RATIONAL,
        DXGI_SAMPLE_DESC,
    };
    use hudhook::windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_SWAP_CHAIN_DESC,
        DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH, DXGI_SWAP_EFFECT_FLIP_DISCARD,
        DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain, IDXGISwapChain3,
    };
    use hudhook::windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use hudhook::windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, UnregisterClassW,
        WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    };
    use hudhook::windows::core::{BOOL, HRESULT, Interface, PCWSTR, w};
    use tracing::{debug, info, warn};
    use windows::Win32::Foundation::HWND as WinHwnd;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindowVisible};

    use super::{
        DXGI_FORMAT_R10G10B10A2_UNORM_RAW, DXGI_FORMAT_R16G16B16A16_FLOAT_RAW, HdrOutputMode,
        classify_swap_chain, probe_gate_open,
    };

    const NO_COLOR_SPACE: u32 = u32::MAX;

    static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
    static HOOKS_INSTALLED_AT: OnceLock<Instant> = OnceLock::new();
    static FORMAT_PROBED: AtomicBool = AtomicBool::new(false);
    static NEED_FORMAT_PROBE: AtomicBool = AtomicBool::new(true);
    static OBSERVED_FORMAT: AtomicU32 = AtomicU32::new(0);
    static OBSERVED_COLOR_SPACE: AtomicU32 = AtomicU32::new(NO_COLOR_SPACE);

    type GetCurrentBackBufferIndexFn = unsafe extern "system" fn(this: *mut c_void) -> u32;
    type SetColorSpace1Fn =
        unsafe extern "system" fn(this: *mut c_void, color_space: DXGI_COLOR_SPACE_TYPE) -> HRESULT;

    struct HdrTrampolines {
        get_back_buffer_index: GetCurrentBackBufferIndexFn,
        set_color_space1: SetColorSpace1Fn,
    }

    static TRAMPOLINES: OnceLock<HdrTrampolines> = OnceLock::new();

    /// Returns true once the DXGI swapchain observer hooks were installed.
    pub fn hooks_installed() -> bool {
        HOOKS_INSTALLED.load(Ordering::Acquire)
    }

    /// Returns true once at least one visible game swapchain format or color space has been
    /// observed, hooks were not installed, or [`super::PROBE_FAIL_OPEN_TIMEOUT`] has elapsed since
    /// hook installation.
    pub fn format_probed() -> bool {
        probe_gate_open(
            hooks_installed(),
            FORMAT_PROBED.load(Ordering::Acquire),
            HOOKS_INSTALLED_AT.get().map(Instant::elapsed),
        )
    }

    /// Schedules a swapchain format re-probe on the next `GetCurrentBackBufferIndex` call (for
    /// example after `ImguiRenderLoop::initialize` runs on resize or HDR toggle).
    pub fn request_format_probe() {
        NEED_FORMAT_PROBE.store(true, Ordering::Release);
    }

    /// Returns the currently detected DX12 swapchain [`HdrOutputMode`].
    pub fn current_hdr_mode() -> HdrOutputMode {
        let fmt = OBSERVED_FORMAT.load(Ordering::Acquire);
        let cs = OBSERVED_COLOR_SPACE.load(Ordering::Acquire);
        let color_space = (cs != NO_COLOR_SPACE).then_some(cs);
        classify_swap_chain(fmt, color_space)
    }

    fn is_visible_process_window(hwnd: HWND) -> bool {
        if hwnd.0.is_null() {
            return false;
        }
        let win_hwnd = WinHwnd(hwnd.0);
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(win_hwnd, Some(&mut pid));
            pid == std::process::id() && IsWindowVisible(win_hwnd).as_bool()
        }
    }

    unsafe extern "system" fn hooked_get_current_back_buffer_index(this: *mut c_void) -> u32 {
        if NEED_FORMAT_PROBE.load(Ordering::Acquire)
            && let Some(sc) = unsafe { IDXGISwapChain3::from_raw_borrowed(&this) }
            && let Ok(desc) = unsafe { sc.GetDesc() }
            && is_visible_process_window(desc.OutputWindow)
        {
            let fmt = desc.BufferDesc.Format.0 as u32;
            let prev = OBSERVED_FORMAT.swap(fmt, Ordering::AcqRel);
            if !matches!(
                fmt,
                DXGI_FORMAT_R10G10B10A2_UNORM_RAW | DXGI_FORMAT_R16G16B16A16_FLOAT_RAW
            ) {
                OBSERVED_COLOR_SPACE.store(NO_COLOR_SPACE, Ordering::Release);
            }
            FORMAT_PROBED.store(true, Ordering::Release);
            NEED_FORMAT_PROBE.store(false, Ordering::Release);
            if prev != fmt {
                info!(
                    dxgi_format = fmt,
                    mode = current_hdr_mode().label(),
                    "Observed DX12 swapchain format"
                );
            }
        }
        let orig = TRAMPOLINES
            .get()
            .expect("HDR trampolines must be initialized")
            .get_back_buffer_index;
        unsafe { orig(this) }
    }

    unsafe extern "system" fn hooked_set_color_space1(
        this: *mut c_void,
        color_space: DXGI_COLOR_SPACE_TYPE,
    ) -> HRESULT {
        let orig = TRAMPOLINES
            .get()
            .expect("HDR trampolines must be initialized")
            .set_color_space1;
        let hr = unsafe { orig(this, color_space) };
        if hr.is_ok()
            && let Some(sc) = unsafe { IDXGISwapChain3::from_raw_borrowed(&this) }
            && let Ok(desc) = unsafe { sc.GetDesc() }
            && is_visible_process_window(desc.OutputWindow)
        {
            let cs = color_space.0 as u32;
            let fmt = desc.BufferDesc.Format.0 as u32;
            OBSERVED_FORMAT.store(fmt, Ordering::Release);
            let prev = OBSERVED_COLOR_SPACE.swap(cs, Ordering::AcqRel);
            FORMAT_PROBED.store(true, Ordering::Release);
            NEED_FORMAT_PROBE.store(false, Ordering::Release);
            if prev != cs {
                info!(
                    dxgi_color_space = cs,
                    dxgi_format = fmt,
                    mode = current_hdr_mode().label(),
                    "Observed DX12 swapchain color space change"
                );
            }
        }
        hr
    }

    /// Installs lightweight MinHook observers on `IDXGISwapChain3::GetCurrentBackBufferIndex` and
    /// `IDXGISwapChain3::SetColorSpace1` to detect HDR10/scRGB swapchains at runtime. Call before
    /// `Hudhook::apply()` so the probe is active from the first rendered frame.
    pub fn install_hdr_hooks() {
        if let Err(err) = install_hdr_hooks_inner() {
            warn!("HDR swapchain detection hooks unavailable (falling back to SDR): {err}");
        }
    }

    unsafe extern "system" fn dummy_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    struct DummyWindow {
        hwnd: HWND,
        class_name: PCWSTR,
        hinstance: hudhook::windows::Win32::Foundation::HINSTANCE,
    }

    impl DummyWindow {
        fn new() -> Result<Self, String> {
            let class_name = w!("ErScHdrProbeWindow");
            let hmodule = unsafe { GetModuleHandleW(None) }
                .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
            let hinstance: hudhook::windows::Win32::Foundation::HINSTANCE = hmodule.into();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(dummy_wnd_proc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            unsafe { RegisterClassW(&wc) };
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
                    class_name,
                    WINDOW_STYLE(0),
                    0,
                    0,
                    16,
                    16,
                    None,
                    None,
                    Some(hinstance),
                    None,
                )
            }
            .map_err(|e| format!("CreateWindowExW failed: {e}"))?;
            Ok(Self {
                hwnd,
                class_name,
                hinstance,
            })
        }
    }

    impl Drop for DummyWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(self.class_name, Some(self.hinstance));
            }
        }
    }

    fn install_hdr_hooks_inner() -> Result<(), String> {
        let dummy = DummyWindow::new()?;
        let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .map_err(|e| format!("CreateDXGIFactory2 failed: {e}"))?;
        let adapter = unsafe { factory.EnumAdapters(0) }
            .map_err(|e| format!("EnumAdapters(0) failed: {e}"))?;
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }
            .map_err(|e| format!("D3D12CreateDevice failed: {e}"))?;
        let device = device.ok_or_else(|| "D3D12CreateDevice returned null".to_string())?;
        let queue: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: 0,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            })
        }
        .map_err(|e| format!("CreateCommandQueue failed: {e}"))?;

        let mut swap_chain: Option<IDXGISwapChain> = None;
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
                Width: 16,
                Height: 16,
                RefreshRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: dummy.hwnd,
            Windowed: BOOL(1),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH.0 as _,
        };
        unsafe { factory.CreateSwapChain(&queue, &desc, &mut swap_chain) }
            .ok()
            .map_err(|e| format!("CreateSwapChain failed: {e}"))?;
        let swap_chain3: IDXGISwapChain3 = swap_chain
            .ok_or_else(|| "CreateSwapChain returned null".to_string())?
            .cast()
            .map_err(|e| format!("cast to IDXGISwapChain3 failed: {e}"))?;

        let get_idx_addr = swap_chain3.vtable().GetCurrentBackBufferIndex as *mut c_void;
        let set_cs_addr = swap_chain3.vtable().SetColorSpace1 as *mut c_void;
        // Drop the dummy swapchain before enabling hooks so it never triggers our callbacks.
        drop(swap_chain3);
        drop(queue);
        drop(device);
        drop(adapter);
        drop(factory);
        drop(dummy);

        let init_status = unsafe { MH_Initialize() };
        if !matches!(
            init_status,
            MH_STATUS::MH_OK | MH_STATUS::MH_ERROR_ALREADY_INITIALIZED
        ) {
            return Err(format!("MH_Initialize failed: {init_status:?}"));
        }

        let idx_hook = unsafe {
            MhHook::new(
                get_idx_addr,
                hooked_get_current_back_buffer_index as *const () as *mut c_void,
            )
        }
        .map_err(|e| format!("MhHook(GetCurrentBackBufferIndex) failed: {e:?}"))?;
        let cs_hook = unsafe {
            MhHook::new(
                set_cs_addr,
                hooked_set_color_space1 as *const () as *mut c_void,
            )
        }
        .map_err(|e| format!("MhHook(SetColorSpace1) failed: {e:?}"))?;

        let trampolines = HdrTrampolines {
            get_back_buffer_index: unsafe {
                mem::transmute::<*mut c_void, GetCurrentBackBufferIndexFn>(idx_hook.trampoline())
            },
            set_color_space1: unsafe {
                mem::transmute::<*mut c_void, SetColorSpace1Fn>(cs_hook.trampoline())
            },
        };
        let _ = TRAMPOLINES.set(trampolines);

        unsafe { idx_hook.queue_enable() }
            .map_err(|e| format!("queue_enable(GetCurrentBackBufferIndex) failed: {e:?}"))?;
        unsafe { cs_hook.queue_enable() }
            .map_err(|e| format!("queue_enable(SetColorSpace1) failed: {e:?}"))?;
        let apply_status = unsafe { MH_ApplyQueued() };
        if apply_status != MH_STATUS::MH_OK {
            return Err(format!("MH_ApplyQueued failed: {apply_status:?}"));
        }
        let _ = HOOKS_INSTALLED_AT.set(Instant::now());
        HOOKS_INSTALLED.store(true, Ordering::Release);
        debug!("Installed DXGI HDR swapchain observer hooks");
        Ok(())
    }
}

#[cfg(windows)]
pub use runtime::{current_hdr_mode, format_probed, install_hdr_hooks, request_format_probe};

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(a: f32, b: f32, eps: f32) {
        assert!((a - b).abs() <= eps, "expected {a} ~= {b} (eps {eps})");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn classify_swap_chain_checks_format_first_and_refines_with_color_space() {
        // Explicit HDR color space on matching HDR format.
        assert_eq!(
            classify_swap_chain(
                DXGI_FORMAT_R10G10B10A2_UNORM_RAW,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020_RAW)
            ),
            HdrOutputMode::Hdr10Pq
        );
        assert_eq!(
            classify_swap_chain(
                DXGI_FORMAT_R16G16B16A16_FLOAT_RAW,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709_RAW)
            ),
            HdrOutputMode::ScRgb
        );
        // Stale HDR color space on an 8-bit SDR back buffer must resolve to SDR.
        assert_eq!(
            classify_swap_chain(28, Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020_RAW)),
            HdrOutputMode::Sdr
        );
        assert_eq!(
            classify_swap_chain(28, Some(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709_RAW)),
            HdrOutputMode::Sdr
        );
        // Explicit SDR color space overrides a 10-bit or FP16 format.
        assert_eq!(
            classify_swap_chain(
                DXGI_FORMAT_R10G10B10A2_UNORM_RAW,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709_RAW)
            ),
            HdrOutputMode::Sdr
        );
        assert_eq!(
            classify_swap_chain(
                DXGI_FORMAT_R16G16B16A16_FLOAT_RAW,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709_RAW)
            ),
            HdrOutputMode::Sdr
        );
        // Without an observed SetColorSpace1 call, infer from Elden Ring's HDR swapchain formats.
        assert_eq!(
            classify_swap_chain(DXGI_FORMAT_R10G10B10A2_UNORM_RAW, None),
            HdrOutputMode::Hdr10Pq
        );
        assert_eq!(
            classify_swap_chain(DXGI_FORMAT_R16G16B16A16_FLOAT_RAW, None),
            HdrOutputMode::ScRgb
        );
        assert_eq!(classify_swap_chain(28, None), HdrOutputMode::Sdr);
        assert_eq!(classify_swap_chain(0, None), HdrOutputMode::Sdr);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn probe_gate_fails_open_when_hooks_absent_probed_or_timed_out() {
        assert!(probe_gate_open(false, false, None));
        assert!(probe_gate_open(true, true, Some(Duration::ZERO)));
        assert!(!probe_gate_open(
            true,
            false,
            Some(Duration::from_millis(500))
        ));
        assert!(probe_gate_open(true, false, Some(PROBE_FAIL_OPEN_TIMEOUT)));
        assert!(probe_gate_open(
            true,
            false,
            Some(PROBE_FAIL_OPEN_TIMEOUT + Duration::from_secs(1))
        ));
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn st2084_pq_and_bt2020_match_reference_values() {
        // SMPTE ST.2084 reference points: 0, 100, 200, 1000, 10000 nits.
        assert_close(linear_to_pq(0.0), 0.0, 1e-6);
        assert_close(linear_to_pq(100.0 / 10_000.0), 0.5081, 0.001);
        assert_close(linear_to_pq(200.0 / 10_000.0), 0.5791, 0.001);
        assert_close(linear_to_pq(1000.0 / 10_000.0), 0.7518, 0.001);
        assert_close(linear_to_pq(1.0), 1.0, 1e-5);

        // BT.709 -> BT.2020 preserves D65 white and black.
        let white = bt709_to_bt2020([1.0, 1.0, 1.0]);
        for ch in white {
            assert_close(ch, 1.0, 1e-5);
        }
        assert_eq!(bt709_to_bt2020([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn sdr_output_is_identity_and_hdr10_scales_white_to_paper_white_nits() {
        let sample = [0.90, 0.77, 0.45, 0.85];
        assert_eq!(ColorOutput::sdr().encode_rgba(sample), sample);
        assert_eq!(
            ColorOutput::sdr().icon_tint(sample, DEFAULT_HDR_PAPER_WHITE_NITS),
            sample
        );

        let hdr200 = ColorOutput::new(HdrOutputMode::Hdr10Pq, 200.0);
        let white200 = hdr200.encode_rgba([1.0, 1.0, 1.0, 0.75]);
        assert_close(white200[0], 0.5791, 0.001);
        assert_close(white200[1], 0.5791, 0.001);
        assert_close(white200[2], 0.5791, 0.001);
        assert_close(white200[3], 0.75, 1e-6);

        let hdr400 = ColorOutput::new(HdrOutputMode::Hdr10Pq, 400.0);
        let white400 = hdr400.encode_rgb([1.0, 1.0, 1.0]);
        assert!(white400[0] > white200[0]);
        assert!(white400[0] < 0.70);

        // sRGB EOTF / OETF round-trips every 8-bit code value exactly.
        for v in 0..=255u8 {
            let rt = (linear_to_srgb(srgb_to_linear(v as f32 / 255.0)) * 255.0).round() as u8;
            assert_eq!(rt, v, "sRGB round-trip mismatch at {v}");
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hdr10_icon_encoding_and_tint_stay_in_bounds_and_preserve_alpha() {
        let srgb_pixels = [255, 255, 255, 200, 0, 0, 0, 0, 230, 196, 115, 255];
        let mut encoded = Vec::new();
        encode_icon_rgba8(&srgb_pixels, HdrOutputMode::Sdr, 200.0, &mut encoded);
        assert_eq!(encoded, srgb_pixels);

        // Encoding directly at 200 nits maps pure white near PQ(200/10000) ~= 0.5791 (~148/255).
        encode_icon_rgba8(&srgb_pixels, HdrOutputMode::Hdr10Pq, 200.0, &mut encoded);
        assert_eq!(encoded.len(), srgb_pixels.len());
        assert_eq!([encoded[3], encoded[7], encoded[11]], [200, 0, 255]);
        let expected_white = (linear_to_pq(200.0 / PQ_MAX_NITS) * 255.0).round();
        assert!((encoded[0] as f32 - expected_white).abs() <= 1.0);
        assert_eq!(&encoded[4..8], &[0, 0, 0, 0]);

        // Neutral tint at matching uploaded nits is exact 1.0 (zero PQ shadow lift); dimming
        // downward and unusable tints scale below 1.0 while preserving alpha.
        let hdr200 = ColorOutput::new(HdrOutputMode::Hdr10Pq, 200.0);
        let exact200 = hdr200.icon_tint([1.0, 1.0, 1.0, 0.9], 200.0);
        let preview_from_600 = hdr200.icon_tint([1.0, 1.0, 1.0, 0.9], MAX_HDR_PAPER_WHITE_NITS);
        let dim200 = hdr200.icon_tint([0.36, 0.34, 0.35, 0.46], 200.0);
        assert_close(exact200[0], 1.0, 1e-5);
        assert_close(exact200[1], 1.0, 1e-5);
        assert_close(exact200[2], 1.0, 1e-5);
        assert_close(exact200[3], 0.9, 1e-6);
        assert!(preview_from_600[0] > dim200[0] && preview_from_600[0] < exact200[0]);
        assert!(dim200[0] > 0.0 && dim200[0] < 0.8);
        assert_close(dim200[3], 0.46, 1e-6);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn pq_icon_brightness_debounces_slider_drags_without_spurious_reuploads() {
        let mut tracker = PqIconBrightness::new();
        let t0 = Instant::now();

        // Before first upload, tracks live setting with no re-upload trigger.
        assert!(!tracker.sync(HdrOutputMode::Hdr10Pq, 250.0, t0));
        assert_close(tracker.uploaded_nits(), 250.0, 1e-5);
        tracker.mark_uploaded();

        // Dragging the slider resets the debounce timer and never re-uploads mid-drag.
        let t1 = t0 + Duration::from_millis(100);
        assert!(!tracker.sync(HdrOutputMode::Hdr10Pq, 300.0, t1));
        assert_close(tracker.uploaded_nits(), 250.0, 1e-5);
        let t2 = t1 + Duration::from_millis(300);
        assert!(!tracker.sync(HdrOutputMode::Hdr10Pq, 400.0, t2));
        let t3 = t2 + Duration::from_millis(300);
        assert!(!tracker.sync(HdrOutputMode::Hdr10Pq, 400.0, t3));

        // Once settled for PQ_REUPLOAD_DEBOUNCE, commits the new nits and triggers one re-upload.
        let t4 = t2 + PQ_REUPLOAD_DEBOUNCE;
        assert!(tracker.sync(HdrOutputMode::Hdr10Pq, 400.0, t4));
        assert_close(tracker.uploaded_nits(), 400.0, 1e-5);

        // Reverting back to the uploaded nits before debounce expires cancels any re-upload.
        tracker.mark_uploaded();
        assert!(!tracker.sync(
            HdrOutputMode::Hdr10Pq,
            320.0,
            t4 + Duration::from_millis(50)
        ));
        assert!(!tracker.sync(
            HdrOutputMode::Hdr10Pq,
            400.0,
            t4 + Duration::from_millis(150)
        ));
        assert!(!tracker.sync(
            HdrOutputMode::Hdr10Pq,
            400.0,
            t4 + Duration::from_millis(700)
        ));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn scrgb_encoding_converts_srgb_to_linear_clamped_at_80_nits_and_preserves_alpha() {
        let scrgb200 = ColorOutput::new(HdrOutputMode::ScRgb, 200.0);
        let scrgb80 = ColorOutput::new(HdrOutputMode::ScRgb, MIN_HDR_PAPER_WHITE_NITS);

        // UNORM vertex colors clamp scRGB linear channels at 1.0 (80 nits) across all slider values.
        let mid = [0.5, 0.25, 1.0, 0.7];
        let enc200 = scrgb200.encode_rgba(mid);
        let enc80 = scrgb80.encode_rgba(mid);
        assert_eq!(enc200, enc80);
        assert_close(enc200[0], srgb_to_linear(0.5), 1e-6);
        assert_close(enc200[1], srgb_to_linear(0.25), 1e-6);
        assert_close(enc200[2], 1.0, 1e-6);
        assert_close(enc200[3], 0.7, 1e-6);

        let tint = scrgb200.icon_tint([0.5, 1.0, 0.0, 0.4], 200.0);
        assert_close(tint[0], srgb_to_linear(0.5), 1e-6);
        assert_close(tint[1], 1.0, 1e-6);
        assert_close(tint[2], 0.0, 1e-6);
        assert_close(tint[3], 0.4, 1e-6);

        let srgb_pixels = [128, 255, 0, 180];
        let mut encoded = Vec::new();
        encode_icon_rgba8(&srgb_pixels, HdrOutputMode::ScRgb, 200.0, &mut encoded);
        let expected_mid = (srgb_to_linear(128.0 / 255.0) * 255.0).round() as u8;
        assert_eq!(encoded, [expected_mid, 255, 0, 180]);
    }
}
