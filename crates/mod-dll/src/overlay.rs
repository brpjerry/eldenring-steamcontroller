//! DirectX 12 ImGui trackpad wheel overlay styled to match Elden Ring's native HUD,
//! plus a Page Up in-game settings window.

use std::cell::LazyCell;
use std::f32::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use er_sc_core::{
    BackPaddle, CastHand, HapticEvent, HardswapHand, MAX_FULL_CHARGE_HOLD_MS, MAX_HARDSWAP_WEAPONS,
    MAX_PRESSURE, MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, MIN_FULL_CHARGE_HOLD_MS,
    PadAssignment, PadCategory, PadFallback, PadIconLayout, PadOverlayActivity, PadSide, PadWheel,
    PerPad, StateConfig, TriggerMode, ZoneGeometry, acting_icon_boost, clamp_to_rounded_square,
    clamp_wheel_center_to_viewport, compute_banner_placement, compute_icon_layout, dynamic_zones,
    ease_out_fade_alpha, preferred_pad_for_category, rounded_square_boundary_point,
    rounded_square_sector_samples, select_shared_overlay_pad,
};
use hudhook::imgui::{
    Condition, Context, DrawListMut, FontConfig, FontGlyphRanges, FontId, FontSource, ImColor32,
    Io, StyleColor, TreeNodeFlags, Ui,
};
use hudhook::windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use hudhook::{BeforeWndProc, ImguiRenderLoop, MessageFilter, RenderContext};
use tracing::{debug, info, warn};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, WM_INPUT, WM_MOUSEMOVE,
};

use crate::config::{
    ANCHOR_MAX, ANCHOR_MIN, ModConfig, WHEEL_RADIUS_PX_MAX, WHEEL_RADIUS_PX_MIN,
    should_flush_auto_save,
};
use crate::hdr::{
    ColorOutput, HdrOutputMode, MAX_HDR_PAPER_WHITE_NITS, MIN_HDR_PAPER_WHITE_NITS,
    current_hdr_mode, format_probed, request_format_probe,
};
use crate::icons::IconTextureManager;
use crate::spells::SpellSchool;
use crate::state::{HudSnapshot, ManualTest, SharedState, lock};
use crate::wheel_view::{
    SlotView, WheelSlot, WheelView, abbreviate_name, banner_text, empty_wheel_label, preview_pad,
    slot_caption,
};

const NO_MOUSEMOVE_SENTINEL: u64 = u64::MAX;

// Elden Ring HUD color palette (restrained obsidian charcoal, parchment ivory, antique gold).
const COL_OBSIDIAN: [f32; 3] = [0.055, 0.050, 0.044];
const COL_GOLD_BRIGHT: [f32; 3] = [0.90, 0.77, 0.45];
const COL_GOLD_MUTED: [f32; 3] = [0.68, 0.58, 0.37];
const COL_GOLD_DIM: [f32; 3] = [0.48, 0.40, 0.26];
const COL_IVORY: [f32; 3] = [0.94, 0.90, 0.80];
const COL_SORCERY_RIM: [f32; 3] = [0.45, 0.74, 0.94];
const COL_INCANT_RIM: [f32; 3] = [0.90, 0.75, 0.40];
const COL_CONSUMABLE_RIM: [f32; 3] = [0.58, 0.74, 0.52];
const COL_CONSUMABLE_BRONZE: [f32; 3] = [0.84, 0.74, 0.56];
const COL_WEAPON_RIM: [f32; 3] = [0.68, 0.75, 0.84];
const COL_WEAPON_SILVER: [f32; 3] = [0.88, 0.84, 0.72];
const COL_LOW_FP: [f32; 3] = [0.88, 0.38, 0.34];
const COL_FP_BLUE: [f32; 3] = [0.68, 0.84, 0.96];

// Settings panel text colors. The near-duplicate pairs are distinct on purpose: merging them
// would change the panel's pixels.
const PANEL_OK: [f32; 4] = [0.35, 0.90, 0.45, 1.0];
const PANEL_WAITING: [f32; 4] = [0.95, 0.80, 0.30, 1.0];
/// Intentionally distinct from (redder than) `PANEL_ERROR`.
const PANEL_DISCONNECTED: [f32; 4] = [0.95, 0.35, 0.30, 1.0];
/// Intentionally distinct from (softer than) `PANEL_DISCONNECTED`.
const PANEL_ERROR: [f32; 4] = [0.95, 0.45, 0.40, 1.0];
/// Intentionally distinct from (slightly deeper than) `PANEL_TIP`.
const PANEL_NOTE: [f32; 4] = [0.95, 0.78, 0.35, 0.95];
/// Intentionally distinct from (slightly lighter than) `PANEL_NOTE`.
const PANEL_TIP: [f32; 4] = [0.95, 0.80, 0.35, 0.95];
/// Intentionally distinct from `PANEL_HINT_FAINT`: same color, more opaque.
const PANEL_HINT: [f32; 4] = [0.72, 0.67, 0.56, 0.92];
/// Intentionally distinct from `PANEL_HINT`: same color, fainter.
const PANEL_HINT_FAINT: [f32; 4] = [0.72, 0.67, 0.56, 0.78];
/// Intentionally distinct from `PANEL_SAVING`: same color, opaque.
const PANEL_READOUT: [f32; 4] = [0.82, 0.76, 0.62, 1.0];
/// Intentionally distinct from `PANEL_READOUT`: same color, fainter.
const PANEL_SAVING: [f32; 4] = [0.82, 0.76, 0.62, 0.85];
const PANEL_SAVED: [f32; 4] = [0.55, 0.86, 0.58, 0.90];

pub struct WheelOverlay {
    shared: Arc<SharedState>,
    icons: IconTextureManager,
    /// Atlas index of the larger banner serif font (stored as `usize` because `imgui::FontId`
    /// wraps `*const Font` and is `!Send + !Sync`, while `hudhook` requires `Send + Sync`).
    banner_font_index: Option<usize>,
    font_init_height: f32,
    prev_toggle_down: bool,
    prev_settings_open: bool,
    prev_touched: PerPad<bool>,
    touch_seq_counter: u64,
    touch_seq: PerPad<u64>,
    preview_category: Option<PadCategory>,
    /// Optional hand override while previewing Hardswaps anchor sliders (`Some(true)` = RH,
    /// `Some(false)` = LH) so dragging either weapon anchor previews that exact hand's slot.
    preview_hardswap_right: Option<bool>,
    /// Tracks whether `WM_MOUSEMOVE` has delivered moving client coordinates while settings are
    /// open so we can suppress duplicate relative `WM_INPUT` mouse deltas from `hudhook`.
    first_mousemove_packed: AtomicU64,
    os_cursor_unlocked: AtomicBool,
    pending_save_since: Option<Instant>,
    last_edit_at: Option<Instant>,
    save_status: Option<(String, bool)>,
    color_output: ColorOutput,
}

impl WheelOverlay {
    pub fn new(shared: Arc<SharedState>, dll_dir: PathBuf) -> Self {
        Self {
            shared,
            icons: IconTextureManager::new(dll_dir),
            banner_font_index: None,
            font_init_height: 1080.0,
            prev_toggle_down: false,
            prev_settings_open: false,
            prev_touched: PerPad::default(),
            touch_seq_counter: 0,
            touch_seq: PerPad::default(),
            preview_category: None,
            preview_hardswap_right: None,
            first_mousemove_packed: AtomicU64::new(NO_MOUSEMOVE_SENTINEL),
            os_cursor_unlocked: AtomicBool::new(false),
            pending_save_since: None,
            last_edit_at: None,
            save_status: None,
            color_output: ColorOutput::sdr(),
        }
    }

    fn poll_settings_hotkey(&mut self, vk: i32) {
        let down = unsafe { GetAsyncKeyState(vk) } < 0;
        if down && !self.prev_toggle_down {
            let mut foreground_pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut foreground_pid));
            }
            if foreground_pid == std::process::id() {
                let was_open = self.shared.settings_open.fetch_xor(true, Ordering::AcqRel);
                info!(
                    settings_open = !was_open,
                    "Toggled Steam Controller settings UI"
                );
            }
        }
        self.prev_toggle_down = down;
    }

    fn flush_auto_save(&mut self, cfg: &ModConfig) {
        self.pending_save_since = None;
        self.last_edit_at = None;
        match cfg.save(&self.shared.config_path) {
            Ok(()) => {
                self.save_status = Some(("Auto-saved".to_string(), false));
            }
            Err(e) => {
                warn!("Failed auto-saving config: {e}");
                self.save_status = Some((format!("Auto-save error: {e}"), true));
            }
        }
    }
}

impl ImguiRenderLoop for WheelOverlay {
    fn initialize(&mut self, ctx: &mut Context, _render_context: &mut dyn RenderContext) {
        ctx.set_ini_filename(None);
        request_format_probe();
        let hdr_nits = lock(&self.shared.config).overlay.hdr_paper_white_nits;
        self.color_output = ColorOutput::new(current_hdr_mode(), hdr_nits);
        let disp_h = ctx.io().display_size[1];
        let effective_h = if disp_h > 100.0 { disp_h } else { 1080.0 };
        let ui_scale = overlay_ui_scale(effective_h);
        self.font_init_height = effective_h;
        self.banner_font_index = load_elden_ring_fonts(ctx, ui_scale);
        style_elden_ring_theme(ctx, ui_scale, self.color_output);
        // `hudhook` destroys and recreates its DX12 TextureHeap whenever `initialize` runs
        // (initial setup, swapchain resize, HDR toggle, or device reset).
        self.icons.on_renderer_reset();
    }

    fn before_wnd_proc(
        &self,
        _hwnd: HWND,
        umsg: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> BeforeWndProc {
        if !self.shared.settings_open.load(Ordering::Acquire) {
            return BeforeWndProc::Continue;
        }
        match umsg {
            WM_MOUSEMOVE => {
                let raw = lparam.0 as u32;
                let packed = raw as u64;
                let prev = self.first_mousemove_packed.compare_exchange(
                    NO_MOUSEMOVE_SENTINEL,
                    packed,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                if let Err(first) = prev
                    && first != packed
                {
                    self.os_cursor_unlocked.store(true, Ordering::Release);
                }
                BeforeWndProc::Continue
            }
            WM_INPUT if self.os_cursor_unlocked.load(Ordering::Acquire) => BeforeWndProc::Break,
            _ => BeforeWndProc::Continue,
        }
    }

    fn message_filter(&self, _io: &Io) -> MessageFilter {
        if self.shared.settings_open.load(Ordering::Acquire) {
            MessageFilter::InputAll
        } else {
            MessageFilter::empty()
        }
    }

    fn before_render<'a>(
        &'a mut self,
        ctx: &mut Context,
        render_context: &'a mut dyn RenderContext,
    ) {
        // Only these three settings are read here, so they are copied out instead of the config.
        let (toggle_vk, overlay_enabled, hdr_paper_white_nits) = {
            let c = lock(&self.shared.config);
            (
                c.settings_toggle_vk,
                c.overlay.enabled,
                c.overlay.hdr_paper_white_nits,
            )
        };
        let color_output = ColorOutput::new(current_hdr_mode(), hdr_paper_white_nits);
        if color_output != self.color_output {
            self.color_output = color_output;
            apply_elden_ring_theme_colors(ctx, color_output);
        }
        self.poll_settings_hotkey(toggle_vk);

        let settings_open = self.shared.settings_open.load(Ordering::Acquire);
        {
            let io = ctx.io_mut();
            let [disp_w, disp_h] = io.display_size;
            // In HDR, draw an HDR-encoded arrow cursor on the foreground draw list instead of
            // ImGui's built-in software cursor (which hard-codes raw white -> 10,000 nits in PQ).
            io.mouse_draw_cursor = settings_open && self.color_output.mode == HdrOutputMode::Sdr;
            if settings_open {
                if !self.prev_settings_open {
                    self.first_mousemove_packed
                        .store(NO_MOUSEMOVE_SENTINEL, Ordering::Release);
                    self.os_cursor_unlocked.store(false, Ordering::Release);
                    if disp_w > 1.0
                        && disp_h > 1.0
                        && (io.mouse_pos[0] < 0.0
                            || io.mouse_pos[1] < 0.0
                            || io.mouse_pos[0] > disp_w
                            || io.mouse_pos[1] > disp_h)
                    {
                        io.add_mouse_pos_event([disp_w * 0.5, disp_h * 0.5]);
                    }
                } else if disp_w > 1.0 && disp_h > 1.0 {
                    let clamped = [
                        io.mouse_pos[0].clamp(0.0, disp_w - 1.0),
                        io.mouse_pos[1].clamp(0.0, disp_h - 1.0),
                    ];
                    if clamped != io.mouse_pos {
                        io.add_mouse_pos_event(clamped);
                    }
                }
            }
            self.prev_settings_open = settings_open;
        }

        let cur_h = ctx.io().display_size[1];
        if cur_h > 100.0 && self.font_init_height > 100.0 {
            ctx.io_mut().font_global_scale = (cur_h / self.font_init_height).clamp(0.5, 2.0);
        }
        // Request only icons a wheel can draw: the published wheels are the ones
        // `render_pad_wheels` draws (settings previews draw those same wheels).
        // Defer GPU icon uploads until the swapchain format probe has run once so textures are
        // uploaded directly in the active SDR/HDR color space.
        if !overlay_enabled || !format_probed() {
            return;
        }
        let mut icon_ids = Vec::new();
        let snap = self.shared.hud();
        for side in PadSide::BOTH {
            let Some(wheel) = &snap.wheels[side] else {
                continue;
            };
            for &idx in &wheel.slots {
                icon_ids.extend(match wheel.category {
                    PadCategory::Spells => snap.attuned_spells.get(idx).and_then(|s| s.icon_id),
                    PadCategory::Consumables => {
                        snap.equipped_consumables.get(idx).and_then(|c| c.icon_id)
                    }
                    PadCategory::Hardswaps => {
                        snap.hardswap_weapons.get(idx).and_then(|w| w.icon_id)
                    }
                });
            }
        }
        self.icons
            .sync(&icon_ids, self.color_output, render_context);
    }

    fn render(&mut self, ui: &mut Ui) {
        let mut cfg = lock(&self.shared.config).clone();
        let snap = self.shared.hud();

        // Left before Right: when both pads are first touched on the same frame, Right gets the
        // later sequence number.
        for side in [PadSide::Left, PadSide::Right] {
            let touched = snap.pads[side].state.sample.touched;
            if touched && !self.prev_touched[side] {
                self.touch_seq_counter = self.touch_seq_counter.wrapping_add(1);
                self.touch_seq[side] = self.touch_seq_counter;
            }
            self.prev_touched[side] = touched;
        }

        let mut settings_open = self.shared.settings_open.load(Ordering::Acquire);

        if cfg.overlay.enabled && (snap.in_game || settings_open) {
            // Draw the wheels with the pad settings they were planned with, so a settings edit
            // never labels last tick's wheel with this frame's roles.
            let live_state = std::mem::replace(&mut cfg.state, snap.wheel_config);
            self.render_pad_wheels(ui, &cfg, &snap, settings_open);
            cfg.state = live_state;
        }

        let mut force_save_now = false;
        if settings_open {
            let panel = self.render_settings_window(ui, &mut cfg, &snap);
            settings_open = panel.open;
            force_save_now = panel.force_save;

            if panel.dirty {
                cfg.sanitize();
                let now = Instant::now();
                self.pending_save_since.get_or_insert(now);
                self.last_edit_at = Some(now);
                let haptics_toggled = {
                    let mut guard = lock(&self.shared.config);
                    let toggled = guard.haptics_enabled != cfg.haptics_enabled;
                    *guard = cfg.clone();
                    toggled
                };
                if haptics_toggled {
                    self.shared.reconcile_haptics();
                }
            }
            if !settings_open {
                self.shared.settings_open.store(false, Ordering::Release);
            } else if self.color_output.mode != HdrOutputMode::Sdr {
                render_hdr_mouse_cursor(ui, self.color_output);
            }
        }

        if should_flush_auto_save(
            force_save_now,
            settings_open,
            ui.is_any_item_active(),
            self.pending_save_since.map(|t| t.elapsed()),
            self.last_edit_at.map(|t| t.elapsed()),
        ) {
            self.flush_auto_save(&cfg);
        }
    }
}

impl WheelOverlay {
    /// Draws the wheels: with Always Show each pad's wheel at its own anchor, otherwise at
    /// most one wheel (`tap_to_show_pad`), anchored at its own category's stock bottom-left
    /// HUD slot (Top Spell slot vs Bottom Quick Item slot) so adjacent wheels never collide.
    fn render_pad_wheels(&self, ui: &Ui, cfg: &ModConfig, snap: &HudSnapshot, force_preview: bool) {
        let disp = ui.io().display_size;
        if disp[0] <= 1.0 || disp[1] <= 1.0 {
            return;
        }
        let draw_list = ui.get_background_draw_list();
        let ctx = |alpha: f32| WheelCtx {
            draw: &draw_list,
            ui,
            icons: &self.icons,
            banner_font: self
                .banner_font_index
                .and_then(|idx| ui.fonts().fonts().get(idx).copied()),
            cfg,
            snap,
            disp,
            scale: overlay_ui_scale(disp[1]),
            alpha,
            pulse: 0.5 + 0.5 * (ui.time() as f32 * 14.0).sin(),
            color: self.color_output,
        };
        let on_screen = |[x, y]: [f32; 2]| [disp[0] * x, disp[1] * y];

        // The wheels come from the snapshot: the game task planned them for the pad states
        // published with them, and `cfg.state` here is the config it planned them with.
        if cfg.overlay.always_show {
            let alpha = cfg.overlay.opacity;
            // Built for the first wheel drawn and shared with the second.
            let ctx = LazyCell::new(|| ctx(alpha));
            for side in PadSide::BOTH {
                if alpha > MIN_WHEEL_ALPHA
                    && let Some(wheel) = &snap.wheels[side]
                    && (force_preview
                        || (!wheel.slots.is_empty() && !snap.pads[side].fallback_active))
                {
                    let anchor = cfg.overlay.pad_anchors()[side];
                    draw_wheel(&ctx, side, wheel, on_screen(anchor), false);
                }
            }
        } else if let Some((side, alpha)) = self.tap_to_show_pad(cfg, snap, force_preview)
            && alpha > MIN_WHEEL_ALPHA
            && let Some(wheel) = &snap.wheels[side]
        {
            let hardswap_right_hand = cfg.state.hardswap_hand.resolve_is_right_hand(side);
            let anchor = cfg
                .overlay
                .category_anchor(wheel.category, hardswap_right_hand);
            draw_wheel(&ctx(alpha), side, wheel, on_screen(anchor), true);
        }
    }

    /// Tap-to-show mode: the one pad whose wheel is shown this frame, and its alpha. An acting
    /// or touched pad comes first. Otherwise normal play shows a pad that is fading out, and
    /// the open settings panel (`force_preview`) shows the previewed pad at the configured
    /// opacity instead.
    fn tap_to_show_pad(
        &self,
        cfg: &ModConfig,
        snap: &HudSnapshot,
        force_preview: bool,
    ) -> Option<(PadSide, f32)> {
        let base_opacity = cfg.overlay.opacity;
        let fade_out_ms = cfg.overlay.fade_out_ms.max(1) as f32;
        // One clock read for both pads, so pads released on the same game tick fade with equal
        // alpha and the tie goes to the primary pad.
        let now = Instant::now();
        let activity = PerPad::from_fn(|side| {
            let pad = &snap.pads[side];
            let wheel = snap.wheels[side].as_ref();
            let touched = pad.state.sample.touched;
            PadOverlayActivity {
                has_items: wheel.is_some_and(|w| !w.slots.is_empty()) && !pad.fallback_active,
                touched,
                acting: wheel.is_some_and(|w| snap.acting_slot(side, w.category).is_some()),
                fade_alpha: if force_preview {
                    0.0
                } else {
                    compute_pad_alpha(touched, pad.last_touch, now, fade_out_ms, base_opacity)
                },
                last_touch_seq: self.touch_seq[side],
            }
        });

        select_shared_overlay_pad(cfg.state.assignments(), activity, base_opacity).or_else(|| {
            if !force_preview {
                return None;
            }
            preview_pad(
                self.preview_category,
                self.preview_hardswap_right,
                &cfg.state,
            )
            .map(|pad| (pad, base_opacity))
        })
    }

    fn render_settings_window(
        &mut self,
        ui: &Ui,
        cfg: &mut ModConfig,
        snap: &HudSnapshot,
    ) -> SettingsOutcome {
        let [disp_w, disp_h] = ui.io().display_size;
        let scale = overlay_ui_scale(disp_h);
        let win_w = 500.0 * scale;
        let win_h = 720.0 * scale;
        let pos_x = (disp_w - win_w - 40.0 * scale).max(20.0 * scale);
        let mut open = true;
        let mut force_save = false;
        let mut p = Panel {
            ui,
            dirty: false,
            color: self.color_output,
        };
        ui.window("Steam Controller Wheel")
            .opened(&mut open)
            .size([win_w, win_h], Condition::FirstUseEver)
            .position([pos_x, 40.0 * scale], Condition::FirstUseEver)
            .build(|| {
                settings_status_header(&p, snap);
                self.pad_setup_section(&mut p, cfg);
                for section in &CATEGORY_SECTIONS {
                    if cfg.state.has_category(section.category) {
                        self.category_section(&mut p, cfg, snap, section);
                    }
                }
                self.force_charge_section(&mut p, cfg, snap);
                self.haptics_section(&mut p, cfg, snap);
                movement_section(&mut p, cfg);
                self.overlay_section(&mut p, cfg);
                force_save = self.reset_and_save_section(&mut p, cfg);
                self.diagnostics_section(&p, snap);
            });
        let dirty = p.dirty;
        SettingsOutcome {
            open,
            dirty,
            force_save,
        }
    }

    /// Pad roles, the notes about them, and the trigger settings both pads share.
    fn pad_setup_section(&mut self, p: &mut Panel<'_>, cfg: &mut ModConfig) {
        p.ui.text("Pad Setup");
        for side in PadSide::BOTH {
            let assignment = cfg.state.assignment_mut(side);
            let label = format!("{} Pad", side.label());
            if p.combo(
                &label,
                assignment,
                &PadAssignment::ALL,
                PadAssignment::label,
            ) && let Some(category) = assignment.category()
            {
                self.preview_category = Some(category);
            }
            if !cfg.state.assignments()[side].is_disabled() {
                let fb_label = format!("{} Fallback", side.label());
                p.combo(
                    &fb_label,
                    cfg.state.fallback_mut(side),
                    &PadFallback::ALL,
                    PadFallback::label,
                );
            }
        }

        let roles = cfg.state.assignments();
        if roles.left.is_disabled() && roles.right.is_disabled() {
            p.note(
                PANEL_NOTE,
                "Both pads are Disabled; trackpad wheels are inactive.",
            );
        } else {
            for section in &CATEGORY_SECTIONS {
                // A category's preferred pad is its primary one whenever it has one.
                let preferred = preferred_pad_for_category(roles, section.category);
                if preferred.is_some_and(|side| roles[side].is_overflow()) {
                    p.note(PANEL_NOTE, section.orphan_overflow_note);
                }
            }
        }

        p.combo(
            "Trigger Mode",
            &mut cfg.state.trigger_mode,
            &TriggerMode::ALL,
            TriggerMode::label,
        );
        p.slider(
            "Center Deadzone",
            0.0,
            0.65,
            "%.2f",
            &mut cfg.state.center_deadzone,
        );
        p.slider(
            "Angle Hysteresis (deg)",
            0.0,
            15.0,
            "%.1f",
            &mut cfg.state.hysteresis_deg,
        );
    }

    /// The Spells, Consumables or Hardswaps section: the widgets only that category has, then
    /// the ones all three have. Editing any of them (except Cast Hand) previews that wheel.
    fn category_section(
        &mut self,
        p: &mut Panel<'_>,
        cfg: &mut ModConfig,
        snap: &HudSnapshot,
        section: &CategorySection,
    ) {
        p.heading(section.title);
        let mut edited = match section.category {
            PadCategory::Spells => spell_widgets(p, cfg),
            PadCategory::Consumables => p.check(
                "Lock Slot 1 to Default Consumable",
                &mut cfg.state.lock_slot1_default_consumable,
            ),
            PadCategory::Hardswaps => self.hardswap_widgets(p, cfg, snap),
        };
        let state = &mut cfg.state;
        if state.has_overflow_for(section.category) {
            edited |= p.count(
                section.primary_max_label,
                section.primary_max_limit,
                (section.primary_max)(state),
            );
            if section.category == PadCategory::Hardswaps
                && state.hardswap_max_weapons <= state.primary_pad_max_hardswaps
            {
                p.note(
                    PANEL_NOTE,
                    "Note: Hardswap Overflow stays empty until Max Hardswap Weapons exceeds Primary Pad Max Hardswaps.",
                );
            }
        }
        edited |= p.check(section.rotate_label, (section.rotate)(state));
        if edited {
            self.preview_category = Some(section.category);
        }
    }

    /// The Hardswaps section's own widgets; returns whether one was edited.
    fn hardswap_widgets(
        &mut self,
        p: &mut Panel<'_>,
        cfg: &mut ModConfig,
        snap: &HudSnapshot,
    ) -> bool {
        if !snap.diag.hardswap_ready {
            p.note(
                PANEL_ERROR,
                format!("Hardswaps unavailable: {}", snap.diag.hardswap_status),
            );
        }
        if cfg.state.trigger_mode == TriggerMode::HoverOnly {
            p.note(
                PANEL_TIP,
                "Hover Only mode: Hardswaps still execute on Click (soft-press or trackpad click).",
            );
        }
        let hand_edited = p.combo(
            "Target Hand",
            &mut cfg.state.hardswap_hand,
            &HardswapHand::ALL,
            HardswapHand::label,
        );
        if hand_edited {
            self.preview_hardswap_right = None;
        }
        let max_edited = p.count(
            "Max Hardswap Weapons",
            MAX_HARDSWAP_WEAPONS,
            &mut cfg.state.hardswap_max_weapons,
        );
        hand_edited || max_edited
    }

    fn force_charge_section(&self, p: &mut Panel<'_>, cfg: &mut ModConfig, snap: &HudSnapshot) {
        let ui = p.ui;
        let state = &mut cfg.state;
        let roles = state.assignments();
        let has_hardswaps = state.has_category(PadCategory::Hardswaps);
        let show_soft_press = state.trigger_mode == TriggerMode::Click
            || (has_hardswaps && state.trigger_mode == TriggerMode::HoverOnly);
        let show_charge_tuning =
            state.has_category(PadCategory::Spells) && state.trigger_mode.casts_from_touchpad();
        let any_pad_enabled = !roles.left.is_disabled() || !roles.right.is_disabled();
        if !any_pad_enabled || !(show_soft_press || show_charge_tuning) {
            return;
        }
        p.heading("Force & Charge Tuning");
        if show_soft_press {
            p.slider(
                "Soft-Press Threshold",
                0.0,
                1.50,
                "%.2f (0=click bit)",
                &mut state.pressure_click_threshold,
            );
        }
        if show_charge_tuning {
            p.check(
                "Press Harder to Charge Cast (Spells)",
                &mut state.hard_press_charge_enabled,
            );
            if state.hard_press_charge_enabled {
                let min_stage2 = state.min_charge_pressure_threshold();
                let mut stage2_display = state.effective_charge_pressure_threshold();
                if p.slider(
                    "Hard-Press Charge Threshold",
                    min_stage2,
                    MAX_PRESSURE,
                    "%.2f",
                    &mut stage2_display,
                ) {
                    state.charge_pressure_threshold = stage2_display;
                }
                let mut hold_ms = state.full_charge_hold_ms as i32;
                let (lo, hi) = (
                    MIN_FULL_CHARGE_HOLD_MS as i32,
                    MAX_FULL_CHARGE_HOLD_MS as i32,
                );
                let hold = ui.slider_config("Fallback Charge Hold (ms)", lo, hi);
                if p.edited(hold.display_format("%d ms").build(&mut hold_ms)) {
                    state.full_charge_hold_ms = u32::try_from(hold_ms).unwrap_or(0);
                }
                if ui.is_item_hovered() {
                    ui.tooltip_text(
                        "Stage 2 detects full-charge completion dynamically from live cast\n\
                         animation and FP state. This timer is only used as a fallback if\n\
                         cast start cannot be observed.",
                    );
                }
            }
        }
        p.text_colored(
            PANEL_READOUT,
            format!(
                "Pressure  R: {:.2} (peak {:.2})  |  L: {:.2} (peak {:.2})",
                snap.pads.right.state.sample.pressure,
                snap.pads.right.peak_pressure,
                snap.pads.left.state.sample.pressure,
                snap.pads.left.peak_pressure,
            ),
        );
        ui.same_line();
        if ui.small_button("Reset Peak") {
            self.shared
                .reset_peak_pressure
                .store(true, Ordering::Release);
        }
    }

    fn haptics_section(&self, p: &mut Panel<'_>, cfg: &mut ModConfig, snap: &HudSnapshot) {
        let ui = p.ui;
        p.heading("Haptics (Triton)");
        p.check("Enable Aligned Haptics", &mut cfg.haptics_enabled);
        // The status text ends the row of whichever widgets precede it.
        ui.same_line();
        if cfg.haptics_enabled {
            p.check("Zone-Crossing Ticks", &mut cfg.haptic_hover_ticks);
            p.slider(
                "Haptic Strength",
                0.0,
                1.0,
                "%.2f",
                &mut cfg.haptic_strength,
            );
            for side in [PadSide::Left, PadSide::Right] {
                if ui.small_button(format!("Test {}", side.label())) {
                    let strength = cfg.haptic_strength;
                    self.shared
                        .send_haptic(side, HapticEvent::CastClick, strength, None);
                }
                ui.same_line();
            }
        }
        let status_color = if snap.diag.hid.haptics_ok {
            PANEL_OK
        } else {
            PANEL_WAITING
        };
        p.text_colored(status_color, snap.diag.hid.haptics_status);
    }

    fn overlay_section(&mut self, p: &mut Panel<'_>, cfg: &mut ModConfig) {
        let ui = p.ui;
        let roles = cfg.state.assignments();
        let overlay = &mut cfg.overlay;
        p.heading("Overlay");
        p.check("Enable Overlay", &mut overlay.enabled);
        ui.same_line();
        p.check("Always Show", &mut overlay.always_show);
        p.check("Show Cost / Qty / +Lvl", &mut overlay.show_fp_cost);
        ui.same_line();
        p.check("Show Slot Badges", &mut overlay.show_slot_badges);
        p.slider(
            "Overlay Size (1080p px)",
            WHEEL_RADIUS_PX_MIN,
            WHEEL_RADIUS_PX_MAX,
            "%.0f",
            &mut overlay.wheel_radius_px,
        );
        p.slider(
            "Pad Corner Rounding",
            0.0,
            0.50,
            "%.2f",
            &mut overlay.pad_corner_ratio,
        );
        p.slider("Opacity", 0.25, 1.0, "%.2f", &mut overlay.opacity);
        p.slider(
            "Center Opacity",
            0.0,
            1.0,
            "%.2f",
            &mut overlay.center_opacity,
        );
        p.slider(
            "HDR UI Brightness",
            MIN_HDR_PAPER_WHITE_NITS,
            MAX_HDR_PAPER_WHITE_NITS,
            "%.0f nits",
            &mut overlay.hdr_paper_white_nits,
        );
        match self.color_output.mode {
            HdrOutputMode::Sdr => {}
            HdrOutputMode::Hdr10Pq => {
                let uploaded_nits = self.icons.uploaded_pq_nits();
                let note = if overlay.hdr_paper_white_nits > uploaded_nits + 0.5 {
                    format!(
                        "Detected {} output; encoding UI to {:.0} nits (icons brighten above {:.0} nits after restart or display reset).",
                        self.color_output.mode.label(),
                        overlay.hdr_paper_white_nits,
                        uploaded_nits
                    )
                } else {
                    format!(
                        "Detected {} output; encoding UI to {:.0} nits paper white.",
                        self.color_output.mode.label(),
                        overlay.hdr_paper_white_nits
                    )
                };
                p.note(PANEL_HINT, note);
            }
            HdrOutputMode::ScRgb => {
                p.note(
                    PANEL_HINT,
                    "Detected HDR (scRGB) output; encoding linear UI at 80 nits (UNORM limit; brightness slider applies to HDR10 PQ).",
                );
            }
        }
        if overlay.always_show {
            for side in PadSide::BOTH {
                if !roles[side].is_disabled() {
                    let [x, y] = overlay.pad_anchor_mut(side);
                    p.anchor(side.label(), x, y);
                }
            }
        } else {
            self.category_anchors(p, cfg);
        }
    }

    /// Tap-to-show anchors: one per category on a pad, and one per targeted hand for Hardswaps.
    /// Dragging one previews its wheel, and the buttons pick the previewed wheel directly.
    fn category_anchors(&mut self, p: &mut Panel<'_>, cfg: &mut ModConfig) {
        let ui = p.ui;
        let (state, overlay) = (&cfg.state, &mut cfg.overlay);
        let on_a_pad = CATEGORY_SECTIONS
            .iter()
            .filter(|s| state.has_category(s.category));
        if on_a_pad.clone().count() >= 2 {
            ui.text("Preview Wheel:");
            for section in on_a_pad {
                ui.same_line();
                if ui.small_button(section.preview_button) {
                    self.preview_category = Some(section.category);
                    if section.category == PadCategory::Hardswaps {
                        self.preview_hardswap_right = None;
                    }
                }
            }
        }

        if state.has_category(PadCategory::Spells)
            && p.anchor(
                "Spell",
                &mut overlay.spell_anchor_x,
                &mut overlay.spell_anchor_y,
            )
        {
            self.preview_category = Some(PadCategory::Spells);
        }
        if state.has_category(PadCategory::Consumables)
            && p.anchor(
                "Consumable",
                &mut overlay.consumable_anchor_x,
                &mut overlay.consumable_anchor_y,
            )
        {
            self.preview_category = Some(PadCategory::Consumables);
        }
        for right in [true, false] {
            let targeted = PadSide::BOTH.into_iter().any(|s| {
                state.assignments()[s].category() == Some(PadCategory::Hardswaps)
                    && state.hardswap_hand.resolve_is_right_hand(s) == right
            });
            if !targeted {
                continue;
            }
            let (name, x, y) = if right {
                (
                    "Right Weapon",
                    &mut overlay.right_weapon_anchor_x,
                    &mut overlay.right_weapon_anchor_y,
                )
            } else {
                (
                    "Left Weapon",
                    &mut overlay.left_weapon_anchor_x,
                    &mut overlay.left_weapon_anchor_y,
                )
            };
            if p.anchor(name, x, y) {
                self.preview_category = Some(PadCategory::Hardswaps);
                self.preview_hardswap_right = Some(right);
            }
        }
    }

    /// Returns true when Reset Defaults was clicked, which is saved at once.
    fn reset_and_save_section(&self, p: &mut Panel<'_>, cfg: &mut ModConfig) -> bool {
        let ui = p.ui;
        ui.separator();
        let reset = p.edited(ui.button("Reset Defaults"));
        if reset {
            *cfg = ModConfig {
                custom_spell_names: cfg.custom_spell_names.clone(),
                custom_item_names: cfg.custom_item_names.clone(),
                custom_weapon_names: cfg.custom_weapon_names.clone(),
                ..ModConfig::default()
            };
        }
        ui.same_line();
        if self.pending_save_since.is_some() {
            p.text_colored(PANEL_SAVING, "Saving...");
        } else if let Some((msg, is_err)) = &self.save_status {
            p.note(if *is_err { PANEL_ERROR } else { PANEL_SAVED }, msg);
        } else {
            p.text_colored(PANEL_HINT_FAINT, "Changes auto-save to TOML");
        }
        reset
    }

    fn diagnostics_section(&self, p: &Panel<'_>, snap: &HudSnapshot) {
        let ui = p.ui;
        ui.separator();
        if !ui.collapsing_header("Live Diagnostics & Test Actions", TreeNodeFlags::empty()) {
            return;
        }
        ui.text(format!(
            "In-Game: {} | Polling: {} | HID Reports: {} | Output: {}",
            snap.in_game,
            snap.diag.allow_polling,
            snap.diag.hid.reports_rx,
            self.color_output.mode.label(),
        ));
        ui.text(format!(
            "HID Backend: {} | Open: {} | Last Report ID: {:?}",
            snap.diag.hid.backend,
            snap.diag.hid.open_devices,
            snap.diag.hid.last_report_id.map(|id| format!("0x{id:02x}")),
        ));
        ui.text(format!("Haptics: {}", snap.diag.hid.haptics_status));
        if let Some(ref err) = snap.diag.hid.last_error {
            p.text_colored(PANEL_ERROR, format!("Last HID Err: {err}"));
        }
        ui.text(format!(
            "FP: {}/{} | Memory Slots: {} | Active Raw Slot: {}",
            snap.current_fp, snap.max_fp, snap.unlocked_magic_slots, snap.active_raw_slot
        ));
        for side in PadSide::BOTH {
            let pad = &snap.pads[side];
            ui.text(format!(
                "{} Pad: t={} c={} s2={} lk={} fb={} ({:+.2},{:+.2}) p={:.2} pk={:.2} z={:?}",
                side.letter(),
                pad.state.sample.touched as u8,
                pad.state.sample.clicked as u8,
                pad.state.effective_charge_pressed as u8,
                pad.charge_locked as u8,
                pad.fallback_active as u8,
                pad.state.sample.x,
                pad.state.sample.y,
                pad.state.sample.pressure,
                pad.peak_pressure,
                pad.state.hovered_zone,
            ));
        }
        ui.text(format!(
            "Stance: {} | R Wep {} (S:{}/I:{}/W:{}) | L Wep {} (S:{}/I:{}/W:{})",
            snap.diag.stance.label(),
            snap.diag.right_weapon_id,
            snap.diag.right_catalyst.can_sorcery as u8,
            snap.diag.right_catalyst.can_incantation as u8,
            snap.diag.right_catalyst.is_weapon_catalyst as u8,
            snap.diag.left_weapon_id,
            snap.diag.left_catalyst.can_sorcery as u8,
            snap.diag.left_catalyst.can_incantation as u8,
            snap.diag.left_catalyst.is_weapon_catalyst as u8,
        ));
        let fmt_vidx = |v: Option<i32>| v.map_or_else(|| "-".to_string(), |idx| idx.to_string());
        ui.text(format!(
            "Input Idx: R1={} R2={} L1={} L2={} Use={} Dodge={}",
            fmt_vidx(snap.diag.vidx.attack),
            fmt_vidx(snap.diag.vidx.strong_attack),
            fmt_vidx(snap.diag.vidx.guard),
            fmt_vidx(snap.diag.vidx.skill),
            fmt_vidx(snap.diag.vidx.use_item),
            fmt_vidx(snap.diag.vidx.backstep),
        ));
        ui.text(format!(
            "Back Paddles: L4={} L5={} R4={} R5={} (raw 0x{:08x}) | Sprint: {}",
            snap.diag.back_paddles.l4 as u8,
            snap.diag.back_paddles.l5 as u8,
            snap.diag.back_paddles.r4 as u8,
            snap.diag.back_paddles.r5 as u8,
            snap.diag.raw_buttons,
            snap.diag.sprint_state.label(),
        ));
        ui.text(format!("Last Action: {}", snap.diag.last_action_summary));
        ui.text(format!(
            "Hardswap: {} | FMG: Goods={} Weapons={}",
            snap.diag.hardswap_status, snap.diag.goods_names_loaded, snap.diag.weapon_names_loaded,
        ));
        let icon_stats = self.icons.stats();
        ui.text(format!(
            "Icons: {} GPU / {} decoded / {} queued / {} missing",
            icon_stats.gpu_loaded,
            icon_stats.cpu_decoded,
            icon_stats.pending_upload,
            icon_stats.missing,
        ));
        self.diagnostics_lists(ui, snap);
    }

    /// Every attuned spell, quick item and pooled hardswap weapon, each with buttons that queue it
    /// as a manual test action. The slot tags come from the config the published wheels were
    /// planned with, so they describe the wheels on screen even in the frame of a settings edit.
    fn diagnostics_lists(&self, ui: &Ui, snap: &HudSnapshot) {
        ui.separator();
        let planned = &snap.wheel_config;
        let has_spells = planned.has_category(PadCategory::Spells);
        let has_consumables = planned.has_category(PadCategory::Consumables);
        let reserve_slot2 = has_spells && snap.slot2_reserved;
        for spell in &snap.attuned_spells {
            let school_tag = match spell.school {
                SpellSchool::Sorcery => "Sor",
                SpellSchool::Incantation => "Inc",
                SpellSchool::Other => "Mag",
            };
            let lock_tag =
                if has_spells && planned.lock_slot1_default_spell && spell.compact_index == 0 {
                    " [LOCKED]"
                } else if reserve_slot2 && spell.compact_index == 1 {
                    " [R2]"
                } else {
                    ""
                };
            ui.text(format!(
                "#{:02}{} [raw {}, icon {:?}] {} ({}, {} FP)",
                spell.compact_index + 1,
                lock_tag,
                spell.raw_slot_index,
                spell.icon_id,
                spell.name,
                school_tag,
                spell.fp_cost
            ));
            let index = spell.compact_index;
            let queue = &self.shared.manual_test;
            test_button(ui, format!("Cast##{index}"), queue, ManualTest::Cast(index));
        }

        if !snap.equipped_consumables.is_empty() {
            ui.separator();
            ui.text(format!(
                "Equipped Quick Items (active raw slot {}):",
                snap.active_quick_raw_slot
            ));
            for item in &snap.equipped_consumables {
                let active_tag = if item.raw_slot_index as i32 == snap.active_quick_raw_slot {
                    " [ACTIVE]"
                } else {
                    ""
                };
                let lock_tag = if has_consumables
                    && planned.lock_slot1_default_consumable
                    && item.compact_index == 0
                {
                    " [LOCKED]"
                } else {
                    ""
                };
                let qty_tag = if item.is_consumable {
                    format!("x{}", item.quantity)
                } else {
                    "reusable".to_string()
                };
                let fp_tag = if item.fp_cost > 0 {
                    format!(", {} FP", item.fp_cost)
                } else {
                    String::new()
                };
                ui.text(format!(
                    "#{:02}{}{} [raw {}, id {}, icon {:?}] {} ({}{})",
                    item.compact_index + 1,
                    lock_tag,
                    active_tag,
                    item.raw_slot_index,
                    item.param_id,
                    item.icon_id,
                    item.name,
                    qty_tag,
                    fp_tag,
                ));
                let index = item.compact_index;
                let queue = &self.shared.manual_test;
                test_button(
                    ui,
                    format!("Use##item_{index}"),
                    queue,
                    ManualTest::UseItem(index),
                );
            }
        }

        if !snap.hardswap_weapons.is_empty() {
            ui.separator();
            ui.text(format!(
                "Order of Acquisition Weapons (first {}):",
                snap.hardswap_weapons.len()
            ));
            for wep in &snap.hardswap_weapons {
                let eq_tag = if wep.equipped_right_active {
                    " [RH]"
                } else if wep.equipped_left_active {
                    " [LH]"
                } else if wep.equipped_slot.is_some() {
                    " [EQ]"
                } else {
                    ""
                };
                ui.text(format!(
                    "#{:02}{} [s{}, i{}] {}",
                    wep.compact_index + 1,
                    eq_tag,
                    wep.sort_id,
                    wep.inventory_slot,
                    wep.name,
                ));
                if snap.diag.hardswap_ready {
                    let (index, gaitem_handle) = (wep.compact_index, wep.gaitem_handle);
                    let queue = &self.shared.manual_test;
                    let to = |is_right_hand| ManualTest::Hardswap {
                        gaitem_handle,
                        is_right_hand,
                    };
                    test_button(ui, format!("Equip RH##wep_r_{index}"), queue, to(true));
                    test_button(ui, format!("Equip LH##wep_l_{index}"), queue, to(false));
                }
            }
        }
    }
}

/// What one frame of the settings window did.
struct SettingsOutcome {
    /// False once the window's close button was clicked.
    open: bool,
    /// A widget edited the config.
    dirty: bool,
    /// Save now instead of after the auto-save debounce (Reset Defaults).
    force_save: bool,
}

/// Settings widgets that record on `dirty` whether one of them edited the config. Each returns
/// true when it was edited, for callers with a side effect of their own.
struct Panel<'a> {
    ui: &'a Ui,
    dirty: bool,
    color: ColorOutput,
}

impl Panel<'_> {
    fn edited(&mut self, changed: bool) -> bool {
        self.dirty |= changed;
        changed
    }

    /// Starts a section: a separator and its title.
    fn heading(&self, title: &str) {
        self.ui.separator();
        self.ui.text(title);
    }

    /// Single-line text in one of the panel colors, encoded for the active SDR/HDR output.
    fn text_colored(&self, color: [f32; 4], text: impl AsRef<str>) {
        self.ui.text_colored(self.color.encode_rgba(color), text);
    }

    /// Wrapped text in one of the panel colors, encoded for the active SDR/HDR output.
    fn note(&self, color: [f32; 4], text: impl AsRef<str>) {
        let _color = self
            .ui
            .push_style_color(StyleColor::Text, self.color.encode_rgba(color));
        self.ui.text_wrapped(text);
    }

    fn check(&mut self, label: &str, value: &mut bool) -> bool {
        self.edited(self.ui.checkbox(label, value))
    }

    fn slider(&mut self, label: &str, lo: f32, hi: f32, format: &str, value: &mut f32) -> bool {
        let slider = self.ui.slider_config(label, lo, hi);
        self.edited(slider.display_format(format).build(value))
    }

    /// Slider for a `1..=max` count. A typed-in value (Ctrl+Click) may be out of range until
    /// `StateConfig::sanitize` runs on the edited config; a negative one becomes zero so that it
    /// clamps to the minimum.
    fn count(&mut self, label: &str, max: usize, value: &mut usize) -> bool {
        let mut shown = *value as i32;
        let slider = self.ui.slider_config(label, 1, max as i32);
        let changed = slider.display_format("%d").build(&mut shown);
        if changed {
            *value = usize::try_from(shown).unwrap_or(0);
        }
        self.edited(changed)
    }

    /// Combo box over every value of a config enum. Clicking an entry counts as an edit even
    /// when it is the current value.
    fn combo<T: Copy + PartialEq>(
        &mut self,
        label: &str,
        value: &mut T,
        all: &[T],
        name: fn(T) -> &'static str,
    ) -> bool {
        let mut picked = false;
        if let Some(_combo) = self.ui.begin_combo(label, name(*value)) {
            for &item in all {
                let selected = *value == item;
                if self
                    .ui
                    .selectable_config(name(item))
                    .selected(selected)
                    .build()
                {
                    *value = item;
                    picked = true;
                }
            }
        }
        self.edited(picked)
    }

    /// The `{name} Anchor X` and `{name} Anchor Y` sliders of a normalized screen position.
    fn anchor(&mut self, name: &str, x: &mut f32, y: &mut f32) -> bool {
        let (min, max) = (ANCHOR_MIN, ANCHOR_MAX);
        let x_edited = self.slider(&format!("{name} Anchor X"), min, max, "%.3f", x);
        let y_edited = self.slider(&format!("{name} Anchor Y"), min, max, "%.3f", y);
        x_edited || y_edited
    }
}

/// What the Spells, Consumables and Hardswaps sections of the panel have in common.
struct CategorySection {
    category: PadCategory,
    title: &'static str,
    /// Shown when the category has an overflow pad but no primary pad.
    orphan_overflow_note: &'static str,
    primary_max_label: &'static str,
    primary_max_limit: usize,
    primary_max: fn(&mut StateConfig) -> &mut usize,
    rotate_label: &'static str,
    rotate: fn(&mut StateConfig) -> &mut bool,
    preview_button: &'static str,
}

/// In panel order.
const CATEGORY_SECTIONS: [CategorySection; 3] = [
    CategorySection {
        category: PadCategory::Spells,
        title: "Spells",
        orphan_overflow_note: "Note: Spell Overflow has no primary Spells pad; showing slots after Primary Pad Max Spells.",
        primary_max_label: "Primary Pad Max Spells",
        primary_max_limit: MAX_PRIMARY_PAD_SPELLS,
        primary_max: |state| &mut state.primary_pad_max_spells,
        rotate_label: "Rotate Spell Zones Half-Step (4 -> Corners)",
        rotate: |state| &mut state.rotate_spell_zones_half_step,
        preview_button: "Spells##preview_spells",
    },
    CategorySection {
        category: PadCategory::Consumables,
        title: "Consumables",
        orphan_overflow_note: "Note: Consumable Overflow has no primary Consumables pad; showing slots after Primary Pad Max Consumables.",
        primary_max_label: "Primary Pad Max Consumables",
        primary_max_limit: MAX_PRIMARY_PAD_CONSUMABLES,
        primary_max: |state| &mut state.primary_pad_max_consumables,
        rotate_label: "Rotate Consumable Zones Half-Step (4 -> Corners)",
        rotate: |state| &mut state.rotate_consumable_zones_half_step,
        preview_button: "Consumables##preview_consumables",
    },
    CategorySection {
        category: PadCategory::Hardswaps,
        title: "Hardswaps (Order of Acquisition)",
        orphan_overflow_note: "Note: Hardswap Overflow has no primary Hardswaps pad; showing weapons after Primary Pad Max Hardswaps.",
        primary_max_label: "Primary Pad Max Hardswaps",
        primary_max_limit: MAX_HARDSWAP_WEAPONS,
        primary_max: |state| &mut state.primary_pad_max_hardswaps,
        rotate_label: "Rotate Hardswap Zones Half-Step (4 -> Corners)",
        rotate: |state| &mut state.rotate_hardswap_zones_half_step,
        preview_button: "Hardswaps##preview_hardswaps",
    },
];

fn settings_status_header(p: &Panel<'_>, snap: &HudSnapshot) {
    let status_col = if snap.controller_connected {
        PANEL_OK
    } else if snap.hid_attached {
        PANEL_WAITING
    } else {
        PANEL_DISCONNECTED
    };
    let status_text = if snap.controller_connected {
        format!(
            "HID: {} ({} iface) | Steam Controller: Active",
            snap.diag.hid.backend, snap.diag.hid.open_devices
        )
    } else if snap.hid_attached {
        format!(
            "HID: {} ({} iface) | Waiting for controller state...",
            snap.diag.hid.backend, snap.diag.hid.open_devices
        )
    } else {
        format!("HID: {} (no Steam Controller open)", snap.diag.hid.backend)
    };
    p.text_colored(status_col, status_text);
    p.ui.separator();
}

/// The Spells section's own widgets; returns whether one that changes the wheel was edited.
fn spell_widgets(p: &mut Panel<'_>, cfg: &mut ModConfig) -> bool {
    if cfg.state.trigger_mode.casts_from_touchpad() {
        p.combo(
            "Cast Hand",
            &mut cfg.cast_hand,
            &CastHand::ALL,
            CastHand::label,
        );
    } else {
        let hint = if cfg.state.lock_slot1_default_spell {
            "Hover selects spell; lifting reverts to Slot 1. Cast with R1/L1/R2/L2."
        } else {
            "Hover switches active spell; cast with R1/L1/R2/L2."
        };
        p.note(PANEL_HINT, hint);
    }
    let lock_edited = p.check(
        "Lock Slot 1 to Default Spell",
        &mut cfg.state.lock_slot1_default_spell,
    );
    let heavy_edited = p.check(
        "Catalyst Heavy Attack (R2) Casts Slot 2",
        &mut cfg.state.catalyst_heavy_casts_slot2,
    );
    lock_edited || heavy_edited
}

fn movement_section(p: &mut Panel<'_>, cfg: &mut ModConfig) {
    p.heading("Movement (Split Sprint / Dodge)");
    p.check(
        "Split Sprint / Dodge (Instant Dodge on B/Circle)",
        &mut cfg.split_sprint_dodge,
    );
    if cfg.split_sprint_dodge {
        p.combo(
            "Sprint Back Paddle",
            &mut cfg.sprint_back_paddle,
            &BackPaddle::ALL,
            BackPaddle::label,
        );
        p.check("Toggle Sprint (Tap Paddle On/Off)", &mut cfg.toggle_sprint);
        p.note(
            PANEL_TIP,
            "Steam Input tip: leave the chosen back paddle Unbound in your Elden Ring controller layout so it does not send duplicate inputs.",
        );
    }
}

/// A small button on the current line that queues `action` as the manual test action.
fn test_button(ui: &Ui, label: String, queue: &Mutex<Option<ManualTest>>, action: ManualTest) {
    ui.same_line();
    if ui.small_button(label) {
        *lock(queue) = Some(action);
    }
}

fn compute_pad_alpha(
    currently_touched: bool,
    last_touch: Option<Instant>,
    now: Instant,
    fade_out_ms: f32,
    base_opacity: f32,
) -> f32 {
    if currently_touched {
        return base_opacity;
    }
    let Some(t) = last_touch else {
        return 0.0;
    };
    ease_out_fade_alpha(
        now.duration_since(t).as_secs_f32() * 1000.0,
        fade_out_ms,
        base_opacity,
    )
}

/// A wheel fainter than this is not drawn at all.
const MIN_WHEEL_ALPHA: f32 = 0.01;
/// The deadzone medallion's fill and emblem are skipped below this opacity.
const MIN_CENTER_ALPHA: f32 = 0.005;
/// Smallest center deadzone radius, in pixels, that is cut out of the backing and the wedge
/// fills as a hole.
const MIN_CENTER_HOLE_PX: f32 = 0.5;
/// Circle resolution of the deadzone medallion.
const MEDALLION_SEGMENTS: u32 = 40;

/// The backing's layers, back to front, as `(reach beyond the pad edge in pixels at scale 1,
/// color, opacity)`: a feathered outer shadow, a tighter inner shadow and the pad itself.
const BACKING_LAYERS: [(f32, [f32; 3], f32); 3] = [
    (10.0, [0.015, 0.014, 0.012], 0.24),
    (5.0, [0.025, 0.023, 0.020], 0.50),
    (0.0, COL_OBSIDIAN, 0.85),
];
/// How much a backing layer's corner radius grows per pixel it reaches beyond the pad.
const HALO_CORNER_GROWTH: f32 = 0.85;

/// What the wheel drawing functions share for one frame.
struct WheelCtx<'a> {
    draw: &'a DrawListMut<'a>,
    ui: &'a Ui,
    icons: &'a IconTextureManager,
    banner_font: Option<FontId>,
    cfg: &'a ModConfig,
    snap: &'a HudSnapshot,
    /// Viewport size in pixels.
    disp: [f32; 2],
    /// `overlay_ui_scale` of the viewport.
    scale: f32,
    /// Opacity of the wheels drawn with this context (`0.0..=1.0`).
    alpha: f32,
    /// `0.0..=1.0` oscillation behind the acting and charging highlights.
    pulse: f32,
    /// Active SDR/HDR color encoding for this frame.
    color: ColorOutput,
}

impl WheelCtx<'_> {
    fn rgba(&self, r: f32, g: f32, b: f32, a: f32) -> ImColor32 {
        let [er, eg, eb] = self.color.encode_rgb([r, g, b]);
        ImColor32::from_rgba_f32s(er, eg, eb, a.clamp(0.0, 1.0))
    }

    fn rgb_a(&self, rgb: [f32; 3], a: f32) -> ImColor32 {
        self.rgba(rgb[0], rgb[1], rgb[2], a)
    }

    fn color_at(&self, c: [f32; 4], alpha: f32) -> ImColor32 {
        self.rgba(c[0], c[1], c[2], c[3] * alpha)
    }

    fn icon_tint(&self, tint: [f32; 4]) -> ImColor32 {
        let [r, g, b, a] = self.color.icon_tint(tint, self.icons.uploaded_pq_nits());
        ImColor32::from_rgba_f32s(r, g, b, a.clamp(0.0, 1.0))
    }

    fn pulsing_gold(&self, [green, green_swing, blue, blue_swing, opacity]: [f32; 5]) -> ImColor32 {
        self.rgba(
            1.0,
            green + green_swing * self.pulse,
            blue + blue_swing * self.pulse,
            opacity * self.alpha,
        )
    }

    /// Draws `text` centered on `pos` over a drop shadow of opacity `alpha`.
    fn centered_text(&self, pos: [f32; 2], text: &str, color: ImColor32, alpha: f32) {
        self.sized_text(pos, self.ui.calc_text_size(text), text, color, alpha);
    }

    /// [`Self::centered_text`] for a `text` already measured as `size` with the font in effect.
    fn sized_text(
        &self,
        pos: [f32; 2],
        [tw, th]: [f32; 2],
        text: &str,
        color: ImColor32,
        alpha: f32,
    ) {
        let top_left = [pos[0] - tw * 0.5, pos[1] - th * 0.5];
        self.draw.add_text(
            [top_left[0] + 1.2, top_left[1] + 1.2],
            self.rgba(0.0, 0.0, 0.0, 0.80 * alpha),
            text,
        );
        self.draw.add_text(top_left, color, text);
    }
}

/// A wheel's static geometry: what follows from the slot count, the rotation flag, the corner
/// ratio, the deadzone, the half-size and the UI scale, and from nothing else. Sample points
/// are in unit space (`-1.0..=1.0` across the pad) and icon offsets in pixels from the wheel
/// center; [`Wheel`] places them on screen.
struct WheelGeometry {
    /// Half the pad's side in pixels.
    half: f32,
    corner_ratio: f32,
    /// Center deadzone radius in pixels; `0.0` for a single-slot wheel or a zero deadzone.
    inner_r: f32,
    zones: Vec<ZoneShape>,
    icons: PadIconLayout,
    /// The pad outline sampled as a closed ring, for the backing around the center hole;
    /// empty when the backing has no hole.
    ring: Vec<(f32, [f32; 2])>,
}

/// One zone's outline.
struct ZoneShape {
    geometry: ZoneGeometry,
    /// `(angle_deg, unit point)` samples along the zone's outer boundary; empty for `FullPad`.
    samples: Vec<(f32, [f32; 2])>,
}

impl WheelGeometry {
    fn new(wheel: &PadWheel, cfg: &ModConfig, half: f32, scale: f32) -> Self {
        let zone_specs = dynamic_zones(wheel.slots.len(), wheel.rotate_half_step);
        let corner_ratio = cfg.overlay.pad_corner_ratio;

        let has_wedges = zone_specs.len() >= 2;
        let deadzone = cfg.state.center_deadzone;
        let inner_norm = if has_wedges && deadzone > 0.0 {
            deadzone
        } else {
            0.0
        };
        let inner_r = half * inner_norm;

        let icons = compute_icon_layout(&zone_specs, half, inner_r, corner_ratio, scale);
        let zones = zone_specs
            .iter()
            .map(|spec| ZoneShape {
                geometry: spec.geometry,
                samples: match spec.geometry {
                    ZoneGeometry::FullPad => Vec::new(),
                    ZoneGeometry::Wedge {
                        center_deg,
                        span_deg,
                    } => {
                        let start_deg = center_deg - span_deg * 0.5;
                        let end_deg = center_deg + span_deg * 0.5;
                        rounded_square_sector_samples(start_deg, end_deg, corner_ratio)
                    }
                },
            })
            .collect();

        let mut geom = Self {
            half,
            corner_ratio,
            inner_r,
            zones,
            icons,
            ring: Vec::new(),
        };
        if geom.has_center_hole() {
            geom.ring = rounded_square_sector_samples(0.0, 360.0, corner_ratio);
            if geom.ring.len() > 2 {
                // Drop duplicate 360 deg endpoint (closed ring connects last -> first).
                geom.ring.pop();
            }
        }
        geom
    }

    /// True when the wheel has a center deadzone at all (two or more slots and a deadzone above
    /// zero): the medallion marks it and the charge arc hugs it.
    fn has_deadzone(&self) -> bool {
        self.inner_r > 0.0
    }

    /// True when the deadzone is wide enough to cut out of the backing and the wedge fills.
    /// This is not [`Self::has_deadzone`]: a deadzone of at most [`MIN_CENTER_HOLE_PX`]
    /// (`center_deadzone = 0.01` on a wheel under 50 px) keeps its medallion ring over an
    /// uncut backing.
    fn has_center_hole(&self) -> bool {
        self.inner_r > MIN_CENTER_HOLE_PX
    }

    /// Corner radius of the pad outline in pixels.
    fn corner_px(&self) -> f32 {
        self.half * 2.0 * self.corner_ratio
    }
}

/// One wheel being drawn: its slots' state and its geometry placed on screen.
struct Wheel<'a> {
    view: WheelView<'a>,
    geom: WheelGeometry,
    /// Screen position of the wheel center.
    center: [f32; 2],
}

impl Wheel<'_> {
    /// Screen position of a point given in the pad's unit space.
    fn to_screen(&self, unit: [f32; 2]) -> [f32; 2] {
        offset_point(self.center, unit, self.geom.half)
    }

    /// Corners `(min, max)` of the pad square shrunk by `inset` pixels on every side; a
    /// negative `inset` grows it.
    fn pad_rect(&self, inset: f32) -> ([f32; 2], [f32; 2]) {
        let (center, half) = (self.center, self.geom.half);
        (
            [center[0] - half + inset, center[1] - half + inset],
            [center[0] + half - inset, center[1] + half - inset],
        )
    }

    /// Screen position of the icon of zone `zone`.
    fn icon_anchor(&self, zone: usize) -> [f32; 2] {
        let offset = self
            .geom
            .icons
            .offsets
            .get(zone)
            .copied()
            .unwrap_or([0.0, 0.0]);
        [self.center[0] + offset[0], self.center[1] + offset[1]]
    }
}

/// Draws `side`'s wheel centered on `anchor`, moved only as far as the viewport requires.
/// The layers are painted back to front.
fn draw_wheel(
    c: &WheelCtx<'_>,
    side: PadSide,
    wheel: &PadWheel,
    anchor: [f32; 2],
    show_top_pad_badge: bool,
) {
    let half = c.cfg.overlay.wheel_radius_px * c.scale;
    let geom = WheelGeometry::new(wheel, c.cfg, half, c.scale);
    let [disp_w, disp_h] = c.disp;
    let center = clamp_wheel_center_to_viewport(anchor, half, &geom.icons, disp_w, disp_h, c.scale);
    let w = Wheel {
        // `geom.zones` is built from `wheel.slots`, so every slot of the view has its zone.
        view: WheelView::new(c.cfg, c.snap, side, wheel),
        geom,
        center,
    };

    draw_backing(c, &w);
    if w.geom.zones.is_empty() {
        let empty_label = empty_wheel_label(side, &c.cfg.state);
        c.centered_text(
            center,
            &empty_label,
            c.rgb_a(COL_GOLD_MUTED, 0.72 * c.alpha),
            c.alpha,
        );
    }
    draw_zone_fills(c, &w);
    draw_dividers(c, &w);
    draw_frame(c, &w);
    draw_medallion(c, &w);
    for z in &w.view.slots {
        draw_slot_content(c, &w, z);
    }
    draw_charge_arc(c, &w);
    draw_banner(c, &w, show_top_pad_badge);
    draw_thumb_cursor(c, &w);
}

/// Layer 1: feathered dark outer shadow and deep obsidian trackpad backing. Around a center
/// hole every layer is drawn strictly outside `inner_r`, so `center_opacity` at zero lets
/// Elden Ring's stock spell slot shine through the deadzone unobstructed.
fn draw_backing(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    let (draw, scale, alpha) = (c.draw, c.scale, c.alpha);
    let (center, half) = (w.center, w.geom.half);
    let corner_px = w.geom.corner_px();
    if !w.geom.has_center_hole() {
        for (reach, rgb, opacity) in BACKING_LAYERS {
            let reach = reach * scale;
            let (min, max) = w.pad_rect(-reach);
            draw.add_rect(min, max, c.rgb_a(rgb, opacity * alpha))
                .filled(true)
                .rounding(corner_px + reach * HALO_CORNER_GROWTH)
                .build();
        }
        return;
    }

    let ring = &w.geom.ring;
    let inner_ring: Vec<[f32; 2]> = ring
        .iter()
        .map(|&(a, _)| polar_point(center, w.geom.inner_r, a))
        .collect();
    for (reach, rgb, opacity) in BACKING_LAYERS {
        let outer_ring: Vec<[f32; 2]> = if reach == 0.0 {
            // The pad's own outline is already sampled.
            ring.iter().map(|&(_, p)| w.to_screen(p)).collect()
        } else {
            let reach = reach * scale;
            let halo_half = half + reach;
            let halo_ratio =
                ((corner_px + reach * HALO_CORNER_GROWTH) / (2.0 * halo_half)).clamp(0.0, 0.5);
            ring.iter()
                .map(|&(a, _)| {
                    offset_point(
                        center,
                        rounded_square_boundary_point(a, halo_ratio),
                        halo_half,
                    )
                })
                .collect()
        };
        draw_annular_strip(
            draw,
            &inner_ring,
            &outer_ring,
            true,
            c.rgb_a(rgb, opacity * alpha),
        );
    }
}

/// Layer 2: seamless wedge fills and restrained school / category / hover / active rims.
fn draw_zone_fills(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    /// The category rim glow as `(opacity, inset, thickness)`, in pixels at scale 1. A wedge's
    /// sits further in and is heavier than a full pad's.
    const FULL_PAD_RIM: (f32, f32, f32) = (0.45, 2.0, 1.6);
    const WEDGE_RIM: (f32, f32, f32) = (0.42, 2.5, 1.8);

    let (draw, scale, alpha, pulse) = (c.draw, c.scale, c.alpha, c.pulse);
    let corner_px = w.geom.corner_px();
    for z in &w.view.slots {
        let Some(zone) = w.geom.zones.get(z.zone) else {
            continue;
        };
        let theme = z.slot.theme();
        let fill_col = if z.is_acting {
            c.rgba(
                0.46 + 0.14 * pulse,
                0.37 + 0.11 * pulse,
                0.16 + 0.05 * pulse,
                (0.76 + 0.14 * pulse) * alpha,
            )
        } else if z.is_hovered {
            c.color_at(theme.fill_hover, alpha)
        } else {
            c.color_at(theme.fill, alpha)
        };
        // Fill the zone; its shape also decides how its category rim is drawn.
        let (rim_alpha, rim_inset, rim_thick) = match zone.geometry {
            ZoneGeometry::FullPad => {
                let (min, max) = w.pad_rect(0.0);
                draw.add_rect(min, max, fill_col)
                    .filled(true)
                    .rounding(corner_px)
                    .build();
                FULL_PAD_RIM
            }
            ZoneGeometry::Wedge { span_deg, .. } => {
                draw_clipped_wedge(c, w, &zone.samples, span_deg, fill_col);
                WEDGE_RIM
            }
        };
        // A line `inset` pixels inside the zone's outer edge.
        let rim = |inset: f32, color: ImColor32, thickness: f32| match zone.geometry {
            ZoneGeometry::FullPad => {
                let (min, max) = w.pad_rect(inset);
                draw.add_rect(min, max, color)
                    .thickness(thickness)
                    .rounding((corner_px - inset).max(0.0))
                    .build();
            }
            ZoneGeometry::Wedge { .. } => {
                draw_clipped_rim(c, w, &zone.samples, inset, color, thickness);
            }
        };

        // Subtle category/school rim glow around the outer perimeter of each zone.
        if let Some(rim_col) = theme.rim {
            rim(
                rim_inset * scale,
                c.color_at(rim_col, alpha * rim_alpha),
                rim_thick * scale,
            );
        }
        if let Some((rim_col, thick)) = active_rim_style(c, z) {
            rim(2.2 * scale, rim_col, thick);
        }
    }
}

/// Layer 3: subtle antique-gold radial divider hairlines drawn uniformly over all wedges.
fn draw_dividers(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    if w.geom.zones.len() < 2 {
        return;
    }
    let (draw, scale, alpha) = (c.draw, c.scale, c.alpha);
    let div_col = c.rgb_a(COL_GOLD_MUTED, 0.34 * alpha);
    let div_thick = (1.0 * scale).max(1.0);
    for z in &w.view.slots {
        let first_sample = w
            .geom
            .zones
            .get(z.zone)
            .and_then(|zone| zone.samples.first());
        if let Some(&(a0, p0_norm)) = first_sample {
            let p0 = polar_point(w.center, w.geom.inner_r, a0);
            draw.add_line(p0, w.to_screen(p0_norm), div_col)
                .thickness(div_thick)
                .build();
        }
    }
}

/// Layer 4: recessed inner edge vignette, double antique-gold outer frame and cardinal accents.
fn draw_frame(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    let (draw, scale, alpha) = (c.draw, c.scale, c.alpha);
    let center = w.center;
    let corner_px = w.geom.corner_px();
    let (pad_min, pad_max) = w.pad_rect(0.0);
    draw.add_rect(pad_min, pad_max, c.rgb_a(COL_OBSIDIAN, 0.48 * alpha))
        .thickness(5.0 * scale)
        .rounding(corner_px)
        .build();
    draw.add_rect(pad_min, pad_max, c.rgb_a(COL_GOLD_MUTED, 0.80 * alpha))
        .thickness((1.5 * scale).max(1.2))
        .rounding(corner_px)
        .build();
    let inner_inset = 4.0 * scale;
    let (inner_min, inner_max) = w.pad_rect(inner_inset);
    draw.add_rect(inner_min, inner_max, c.rgb_a(COL_GOLD_DIM, 0.48 * alpha))
        .thickness((0.9 * scale).max(0.8))
        .rounding((corner_px - inner_inset * 0.85).max(0.0))
        .build();

    // Subtle cardinal filigree diamonds echoing Elden Ring's equipment frame / compass accents.
    let diamond_r = 3.2 * scale;
    let diamond_col = c.rgb_a(COL_GOLD_BRIGHT, 0.72 * alpha);
    for pt in [
        [center[0], pad_min[1]],
        [pad_max[0], center[1]],
        [center[0], pad_max[1]],
        [pad_min[0], center[1]],
    ] {
        draw_diamond(draw, pt, diamond_r, diamond_col);
    }
}

/// Layer 5: center deadzone medallion. Its fill and `R`/`L` emblem fade with `center_opacity`
/// so Elden Ring's stock spell slot shows through cleanly at `0.0`; the gold deadzone border
/// ring stays clearly visible.
fn draw_medallion(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    if !w.geom.has_deadzone() {
        return;
    }
    let (draw, scale, alpha) = (c.draw, c.scale, c.alpha);
    let (center, inner_r, side) = (w.center, w.geom.inner_r, w.view.side);
    let pad = &c.snap.pads[side].state;
    let center_alpha = alpha * c.cfg.overlay.center_opacity;
    if center_alpha > MIN_CENTER_ALPHA {
        let centered_hover = pad.sample.touched && pad.hovered_zone.is_none();
        let dead_fill = if centered_hover {
            c.rgba(0.13, 0.115, 0.09, 0.94 * center_alpha)
        } else {
            c.rgb_a(COL_OBSIDIAN, 0.94 * center_alpha)
        };
        draw.add_circle(center, inner_r, dead_fill)
            .filled(true)
            .num_segments(MEDALLION_SEGMENTS)
            .build();
    }
    draw.add_circle(center, inner_r, c.rgb_a(COL_GOLD_MUTED, 0.72 * alpha))
        .thickness((1.3 * scale).max(1.0))
        .num_segments(MEDALLION_SEGMENTS)
        .build();
    if inner_r > 6.0 * scale {
        draw.add_circle(
            center,
            inner_r - 3.5 * scale,
            c.rgb_a(COL_GOLD_DIM, 0.42 * alpha),
        )
        .thickness((0.9 * scale).max(0.8))
        .num_segments(MEDALLION_SEGMENTS)
        .build();
    }

    if center_alpha > MIN_CENTER_ALPHA {
        if pad.hovered_zone.is_some() {
            let pip_col = c.rgb_a(COL_GOLD_BRIGHT, 0.80 * center_alpha);
            draw_diamond(draw, center, 4.0 * scale, pip_col);
        } else {
            let emblem_col = c.rgb_a(COL_GOLD_BRIGHT, 0.85 * center_alpha);
            c.centered_text(center, side.letter(), emblem_col, center_alpha);
        }
    }
}

/// Stage 2 charge progress arc, drawn after the icons so a centered single-slot icon cannot
/// hide it. It hugs the deadzone medallion, or rings a small fixed radius at the wheel center
/// when there is no medallion (single-slot pad or `center_deadzone = 0`). At that radius a
/// wider obsidian stroke under it keeps the gold readable over a single-slot pad's centered icon.
fn draw_charge_arc(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    if !w.view.charge_locked {
        return;
    }
    let scale = c.scale;
    let progress = c.snap.active_cast_charge_progress.clamp(0.05, 1.0);
    let thickness = (2.8 * scale).max(2.0);
    let arc_r = if w.geom.has_deadzone() {
        w.geom.inner_r + 1.5 * scale
    } else {
        let arc_r = 12.0 * scale;
        let backing = c.rgb_a(COL_OBSIDIAN, CHARGE_ARC_BACKING_ALPHA * c.alpha);
        draw_arc(
            c.draw,
            w.center,
            arc_r,
            progress,
            backing,
            thickness + 3.0 * scale,
            36,
        );
        arc_r
    };
    let gold = c.pulsing_gold(CHARGE_ARC_GOLD);
    draw_arc(c.draw, w.center, arc_r, progress, gold, thickness, 36);
}

/// Layers 7 and 8: role-aware top ribbon and Elden Ring vignette banner with smart
/// bottom-edge flip.
fn draw_banner(c: &WheelCtx<'_>, w: &Wheel<'_>, show_top_pad_badge: bool) {
    let (ui, scale, alpha) = (c.ui, c.scale, c.alpha);
    let (center, half) = (w.center, w.geom.half);
    // The pad and its icons, which the banner and the ribbon stay clear of.
    let ([_, content_min_y], [_, content_max_y]) = w.geom.icons.content_bounds(center, half);
    let text = banner_text(c.cfg, c.snap, &w.view);

    let sub_size @ [sub_w, sub_h] = ui.calc_text_size(&text.subtitle);
    let (title_size @ [title_w, title_h], banner_title_line_h) = {
        let _font_tok = c.banner_font.map(|f| ui.push_font(f));
        match text.title.as_deref() {
            Some(title) => {
                let sz = ui.calc_text_size(title);
                (sz, sz[1])
            }
            None => ([0.0, 0.0], ui.calc_text_size("Mg")[1]),
        }
    };

    let banner_w = (title_w.max(sub_w) + 64.0 * scale).max(half * 1.9);
    let titled_banner_h = banner_title_line_h + sub_h + 16.0 * scale;
    let banner_h = if text.title.is_some() {
        titled_banner_h
    } else {
        sub_h + 12.0 * scale
    };
    let banner_pos = compute_banner_placement(
        center[0],
        content_min_y,
        content_max_y,
        banner_w,
        banner_h,
        titled_banner_h,
        c.disp[0],
        c.disp[1],
        scale,
    );

    // Draw the compact role-aware top ribbon above the wheel when the vignette banner stays below;
    // when the vignette banner auto-flips above the wheel near the bottom screen edge, it already
    // carries the role tag in its subtitle so the top stays clean and unobstructed.
    if show_top_pad_badge && !banner_pos.placed_above {
        let badge_size @ [tw, th] = ui.calc_text_size(&text.role_badge);
        let ribbon_w = (tw + 44.0 * scale).max(110.0 * scale);
        let ribbon_h = th + 8.0 * scale;
        let ribbon_y =
            (content_min_y - ribbon_h * 0.5 - 8.0 * scale).max(ribbon_h * 0.5 + 4.0 * scale);
        let ribbon_center = [center[0], ribbon_y];
        draw_elden_ring_ribbon(c, ribbon_center, ribbon_w, ribbon_h);
        let badge_col = c.rgb_a(COL_IVORY, 0.94 * alpha);
        c.sized_text(
            ribbon_center,
            badge_size,
            &text.role_badge,
            badge_col,
            alpha,
        );
    }

    let banner_center = [banner_pos.center_x, banner_pos.center_y];
    draw_elden_ring_ribbon(c, banner_center, banner_w, banner_h);

    let mut sub_pos = banner_center;
    if let Some(title) = &text.title {
        let title_col = if text.title_unusable {
            c.rgb_a(COL_LOW_FP, 0.96 * alpha)
        } else if text.title_is_hovered {
            c.rgb_a(COL_IVORY, 0.98 * alpha)
        } else {
            c.rgb_a(COL_IVORY, 0.78 * alpha)
        };
        let title_y = banner_center[1] - sub_h * 0.5 - 2.0 * scale;
        {
            let _font_tok = c.banner_font.map(|f| ui.push_font(f));
            c.sized_text(
                [banner_center[0], title_y],
                title_size,
                title,
                title_col,
                alpha,
            );
        }
        sub_pos[1] = banner_center[1] + title_h * 0.5 + 1.0 * scale;
    }
    let sub_col = c.rgb_a(COL_GOLD_MUTED, 0.86 * alpha);
    c.sized_text(sub_pos, sub_size, &text.subtitle, sub_col, alpha);
}

/// Layer 9: tactile thumb cursor dot, golden active pulse and Stage 2 force-gauge ring
/// (Spells only).
fn draw_thumb_cursor(c: &WheelCtx<'_>, w: &Wheel<'_>) {
    let pad = &c.snap.pads[w.view.side].state;
    let sample = pad.sample;
    if !sample.touched {
        return;
    }
    let (draw, scale, alpha, pulse) = (c.draw, c.scale, c.alpha, c.pulse);
    let cfg = &c.cfg.state;
    let is_spells = w.view.category == PadCategory::Spells;
    let dot = w.to_screen(clamp_to_rounded_square(
        sample.x,
        sample.y,
        w.geom.corner_ratio,
    ));
    let active_press = pad.effective_clicked || w.view.pad_acting;
    let stage2_flare = is_spells && (w.view.charge_locked || pad.effective_charge_pressed);

    if is_spells && cfg.trigger_mode.casts_from_touchpad() && cfg.hard_press_charge_enabled {
        let hover_chargeable = matches!(
            w.view.hovered_slot(),
            Some(WheelSlot::Spell(sp)) if sp.chargeable && sp.has_enough_fp
        );
        if stage2_flare || hover_chargeable {
            let stage2_thresh = cfg.effective_charge_pressure_threshold();
            let frac = if stage2_flare {
                1.0
            } else {
                (sample.pressure / stage2_thresh).clamp(0.0, 1.0)
            };
            let gauge_r = (if stage2_flare {
                15.5 + 2.0 * pulse
            } else {
                14.0
            }) * scale;
            draw.add_circle(dot, gauge_r, c.rgb_a(COL_GOLD_DIM, 0.34 * alpha))
                .thickness((1.2 * scale).max(1.0))
                .num_segments(24)
                .build();
            if frac > 0.02 {
                let arc_col = if stage2_flare {
                    c.pulsing_gold(GAUGE_FLARE_GOLD)
                } else {
                    c.rgb_a(COL_GOLD_BRIGHT, (0.55 + 0.35 * frac) * alpha)
                };
                let arc_thick = (if stage2_flare { 2.8 } else { 2.0 } * scale).max(1.5);
                draw_arc(draw, dot, gauge_r, frac, arc_col, arc_thick, 24);
            }
        }
    }

    if active_press {
        let glow_r = (11.5 + 3.5 * pulse) * scale;
        draw.add_circle(
            dot,
            glow_r,
            c.rgb_a(COL_GOLD_BRIGHT, (0.28 + 0.24 * pulse) * alpha),
        )
        .filled(true)
        .num_segments(20)
        .build();
        draw.add_circle(
            dot,
            glow_r,
            c.rgb_a(COL_GOLD_BRIGHT, (0.72 + 0.24 * pulse) * alpha),
        )
        .thickness((1.5 * scale).max(1.2))
        .num_segments(20)
        .build();
    }

    let core_r = (if active_press { 6.5 } else { 4.8 }) * scale;
    let dot_col = if stage2_flare {
        c.rgba(1.0, 0.94, 0.62, 0.98 * alpha)
    } else if active_press {
        c.rgb_a(COL_GOLD_BRIGHT, 0.98 * alpha)
    } else {
        c.rgb_a(COL_IVORY, 0.92 * alpha)
    };
    draw.add_circle(
        dot,
        core_r + 1.6 * scale,
        c.rgb_a(COL_OBSIDIAN, 0.88 * alpha),
    )
    .filled(true)
    .num_segments(18)
    .build();
    draw.add_circle(dot, core_r, dot_col)
        .filled(true)
        .num_segments(18)
        .build();
}

/// Draws a slot's icon (with its halo, selected pip and caption), or its name while the icon
/// is not available.
fn draw_slot_content(c: &WheelCtx<'_>, w: &Wheel<'_>, z: &SlotView<'_>) {
    let (draw, scale, alpha, pulse) = (c.draw, c.scale, c.alpha, c.pulse);
    let (slot, is_hovered, is_acting) = (z.slot, z.is_hovered, z.is_acting);
    let icon_center = w.icon_anchor(z.zone);
    let Some(tex_id) = c.icons.texture_for(slot.icon_id()) else {
        draw_slot_label(c, icon_center, slot, is_hovered);
        return;
    };
    let usable = slot.can_use();
    let hover_boost = if is_acting {
        acting_icon_boost(pulse)
    } else if is_hovered {
        1.04
    } else {
        1.0
    };
    let icons = &w.geom.icons;
    let icon_side = (icons.base_side * hover_boost)
        .min(icons.max_boosted_side)
        .max(1.0)
        .round();
    let half_icon = icon_side * 0.5;
    let img_min = [
        (icon_center[0] - half_icon).round(),
        (icon_center[1] - half_icon).round(),
    ];
    let img_max = [img_min[0] + icon_side, img_min[1] + icon_side];

    // Soft recessed halo behind icon (warm gold glow when hovered/acting).
    let halo_col = if is_acting && usable {
        c.rgb_a(COL_GOLD_BRIGHT, (0.24 + 0.14 * pulse) * alpha)
    } else if is_hovered && usable {
        c.rgb_a(COL_GOLD_BRIGHT, 0.16 * alpha)
    } else {
        c.rgb_a(COL_OBSIDIAN, 0.34 * alpha)
    };
    draw.add_circle(icon_center, half_icon * 1.05, halo_col)
        .filled(true)
        .num_segments(24)
        .build();

    let tint = c.icon_tint(if !usable {
        // Clearly dimmed/desaturated look when empty or lacking FP.
        [0.36, 0.34, 0.35, 0.46 * alpha]
    } else if is_acting {
        [1.0, 0.96, 0.84, alpha]
    } else if is_hovered {
        [1.0, 0.99, 0.95, alpha]
    } else {
        [0.86, 0.84, 0.80, 0.90 * alpha]
    });

    draw.add_image(tex_id, img_min, img_max).col(tint).build();

    // Subtle golden diamond pip indicating Elden Ring's currently active D-pad slot.
    if z.is_selected_in_game {
        let pip_pos = [img_max[0] - 4.0 * scale, img_min[1] + 4.0 * scale];
        draw_diamond(
            draw,
            pip_pos,
            5.2 * scale,
            c.rgb_a(COL_OBSIDIAN, 0.90 * alpha),
        );
        draw_diamond(
            draw,
            pip_pos,
            3.6 * scale,
            c.rgb_a(COL_GOLD_BRIGHT, 0.95 * alpha),
        );
    }

    // Align the compact slot/cost/quantity pill flush with the icon's bottom edge so
    // North icons never hang into the transparent center deadzone or collide with banners.
    draw_slot_sub_caption(c, [icon_center[0], img_max[1]], true, slot);
}

fn draw_slot_label(c: &WheelCtx<'_>, anchor: [f32; 2], slot: WheelSlot<'_>, is_hovered: bool) {
    let (scale, alpha) = (c.scale, c.alpha);
    let short_name = abbreviate_name(slot.name());
    let name_col = if !slot.can_use() {
        c.rgb_a(COL_LOW_FP, 0.92 * alpha)
    } else if is_hovered {
        c.rgb_a(COL_IVORY, 1.0 * alpha)
    } else {
        c.rgb_a(COL_IVORY, 0.88 * alpha)
    };

    c.centered_text(
        [anchor[0], anchor[1] - 7.0 * scale],
        &short_name,
        name_col,
        alpha,
    );

    draw_slot_sub_caption(c, [anchor[0], anchor[1] + 10.0 * scale], false, slot);
}

/// Draws the compact pill under a slot: `#N` badge (Show Slot Badges), FP cost / quantity /
/// `+N` (Show Cost / Qty / +Lvl), and, independent of both toggles, the `RH`/`LH` tag on a
/// weapon equipped in the opposite hand. Draws nothing when the pill would be empty.
fn draw_slot_sub_caption(c: &WheelCtx<'_>, pos: [f32; 2], align_bottom: bool, slot: WheelSlot<'_>) {
    let (draw, scale, alpha) = (c.draw, c.scale, c.alpha);
    let sub = slot_caption(slot, &c.cfg.overlay);
    if sub.is_empty() {
        return;
    }

    let sub_size @ [tw, th] = c.ui.calc_text_size(&sub);
    let pad_x = 5.0 * scale;
    let pad_y = 1.5 * scale;
    let center = if align_bottom {
        [pos[0], pos[1] - th * 0.5 - pad_y]
    } else {
        pos
    };
    draw.add_rect(
        [center[0] - tw * 0.5 - pad_x, center[1] - th * 0.5 - pad_y],
        [center[0] + tw * 0.5 + pad_x, center[1] + th * 0.5 + pad_y],
        c.rgb_a(COL_OBSIDIAN, 0.62 * alpha),
    )
    .filled(true)
    .rounding(2.5 * scale)
    .build();

    let sub_col = c.color_at(slot.theme().caption, alpha);
    c.sized_text(center, sub_size, &sub, sub_col, alpha);
}

/// A slot's colors by what it holds, as `[r, g, b, opacity]`.
#[derive(Clone, Copy)]
struct SlotTheme {
    /// Glow along the zone's outer edge; `None` draws none.
    rim: Option<[f32; 4]>,
    fill: [f32; 4],
    fill_hover: [f32; 4],
    caption: [f32; 4],
}

const SPELL_FILL_HOVER: [f32; 4] = [0.30, 0.24, 0.12, 0.74];
/// An FP cost: a sorcery's caption, and a reusable tool's.
const FP_CAPTION: [f32; 4] = with_alpha(COL_FP_BLUE, 0.90);

const THEME_SORCERY: SlotTheme = SlotTheme {
    rim: Some(with_alpha(COL_SORCERY_RIM, 1.0)),
    fill: [0.075, 0.098, 0.128, 0.54],
    fill_hover: SPELL_FILL_HOVER,
    caption: FP_CAPTION,
};
const THEME_INCANTATION: SlotTheme = SlotTheme {
    rim: Some(with_alpha(COL_INCANT_RIM, 1.0)),
    fill: [0.115, 0.098, 0.068, 0.54],
    fill_hover: SPELL_FILL_HOVER,
    caption: with_alpha(COL_GOLD_BRIGHT, 0.90),
};
const THEME_OTHER_SPELL: SlotTheme = SlotTheme {
    rim: None,
    fill: [0.088, 0.082, 0.074, 0.50],
    fill_hover: SPELL_FILL_HOVER,
    caption: with_alpha(COL_IVORY, 0.82),
};
const THEME_CONSUMABLE: SlotTheme = SlotTheme {
    rim: Some(with_alpha(COL_CONSUMABLE_RIM, 1.0)),
    fill: [0.082, 0.104, 0.084, 0.54],
    fill_hover: [0.24, 0.25, 0.16, 0.74],
    caption: with_alpha(COL_CONSUMABLE_BRONZE, 0.92),
};
const THEME_WEAPON: SlotTheme = SlotTheme {
    rim: Some(with_alpha(COL_WEAPON_RIM, 1.0)),
    fill: [0.088, 0.098, 0.114, 0.54],
    fill_hover: [0.24, 0.27, 0.31, 0.76],
    caption: with_alpha(COL_WEAPON_SILVER, 0.92),
};
/// A slot that cannot be used right now (too little FP, an empty stack, a blocked swap),
/// whatever it holds.
const THEME_UNUSABLE: SlotTheme = SlotTheme {
    rim: Some(with_alpha(COL_LOW_FP, 0.65)),
    fill: [0.14, 0.065, 0.065, 0.58],
    fill_hover: [0.24, 0.09, 0.09, 0.72],
    caption: with_alpha(COL_LOW_FP, 0.94),
};

impl WheelSlot<'_> {
    /// The colors of this slot's zone and caption.
    fn theme(self) -> SlotTheme {
        if !self.can_use() {
            return THEME_UNUSABLE;
        }
        match self {
            WheelSlot::Spell(spell) => match spell.school {
                SpellSchool::Sorcery => THEME_SORCERY,
                SpellSchool::Incantation => THEME_INCANTATION,
                SpellSchool::Other => THEME_OTHER_SPELL,
            },
            // A reusable tool's caption is its FP cost.
            WheelSlot::Consumable(item) if !item.is_consumable && item.fp_cost > 0 => SlotTheme {
                caption: FP_CAPTION,
                ..THEME_CONSUMABLE
            },
            WheelSlot::Consumable(_) => THEME_CONSUMABLE,
            WheelSlot::Weapon { .. } => THEME_WEAPON,
        }
    }
}

/// A bright gold whose green and blue swing with the pulse, as
/// `[green, green swing, blue, blue swing, opacity]`. The three are tuned separately and all
/// show in normal play, so each keeps its own coefficients.
const CHARGE_ARC_GOLD: [f32; 5] = [0.89, 0.07, 0.46, 0.10, 0.96];
/// Opacity of the obsidian stroke under a charge arc that is drawn over an icon.
const CHARGE_ARC_BACKING_ALPHA: f32 = 0.85;
const GAUGE_FLARE_GOLD: [f32; 5] = [0.90, 0.06, 0.45, 0.12, 0.98];
const ACTING_RIM_GOLD: [f32; 5] = [0.89, 0.06, 0.52, 0.10, 0.98];

/// The rim that marks a slot as acting, hovered or selected in game, as `(color, thickness)`;
/// `None` for a slot that is none of them.
fn active_rim_style(c: &WheelCtx<'_>, z: &SlotView<'_>) -> Option<(ImColor32, f32)> {
    if z.is_acting {
        Some((
            c.pulsing_gold(ACTING_RIM_GOLD),
            (3.0 + 0.8 * c.pulse) * c.scale,
        ))
    } else if z.is_hovered {
        Some((c.rgb_a(COL_GOLD_BRIGHT, 0.92 * c.alpha), 2.5 * c.scale))
    } else if z.is_selected_in_game {
        Some((c.rgb_a(COL_GOLD_MUTED, 0.76 * c.alpha), 1.8 * c.scale))
    } else {
        None
    }
}

/// Fills a rounded-square sector (`span_deg <= 180`) out to its sampled outline. Around a
/// center hole the fill is a strip that leaves the circular deadzone (`r < inner_r`)
/// completely untouched.
fn draw_clipped_wedge(
    c: &WheelCtx<'_>,
    w: &Wheel<'_>,
    samples: &[(f32, [f32; 2])],
    span_deg: f32,
    color: ImColor32,
) {
    if samples.len() < 2 {
        return;
    }
    let outer_pts = samples.iter().map(|&(_, p_norm)| w.to_screen(p_norm));
    if w.geom.has_center_hole() {
        let inner_pts: Vec<[f32; 2]> = samples
            .iter()
            .map(|&(a, _)| polar_point(w.center, w.geom.inner_r, a))
            .collect();
        let outer_pts: Vec<[f32; 2]> = outer_pts.collect();
        draw_annular_strip(c.draw, &inner_pts, &outer_pts, false, color);
        return;
    }
    let mut pts = Vec::with_capacity(samples.len() + 1);
    if span_deg < 179.9 {
        pts.push(w.center);
    }
    pts.extend(outer_pts);
    c.draw.add_polyline(pts, color).filled(true).build();
}

/// Draws a seamless shared-vertex quad strip connecting paired `inner_pts` and `outer_pts`
/// directly on ImGui's background draw list. Sharing vertices across adjacent quads avoids
/// internal anti-aliasing fringe seams even at translucent alpha and leaves the center hole
/// completely unobstructed. `_draw` only proves the caller holds the background draw list;
/// `imgui` does not expose its raw pointer.
fn draw_annular_strip(
    _draw: &DrawListMut<'_>,
    inner_pts: &[[f32; 2]],
    outer_pts: &[[f32; 2]],
    closed: bool,
    color: ImColor32,
) {
    use hudhook::imgui::sys;
    let n = inner_pts.len().min(outer_pts.len());
    let col_u32 = color.to_bits();
    if n < 2 || (col_u32 >> 24) == 0 {
        return;
    }
    let quad_count = if closed { n } else { n - 1 };
    let vtx_count = n * 2;
    let idx_count = quad_count * 6;
    unsafe {
        let dl = sys::igGetBackgroundDrawList();
        if dl.is_null() {
            return;
        }
        if ((*dl)._VtxCurrentIdx as usize) + vtx_count > sys::ImDrawIdx::MAX as usize {
            return;
        }
        let mut uv = sys::ImVec2 { x: 0.0, y: 0.0 };
        sys::igGetFontTexUvWhitePixel(&mut uv);
        sys::ImDrawList_PrimReserve(dl, idx_count as i32, vtx_count as i32);
        let base_idx = (*dl)._VtxCurrentIdx;
        for i in 0..n {
            for [x, y] in [inner_pts[i], outer_pts[i]] {
                sys::ImDrawList_PrimWriteVtx(dl, sys::ImVec2 { x, y }, uv, col_u32);
            }
        }
        for i in 0..quad_count {
            let next = (i + 1) % n;
            let i0 = (base_idx + (i * 2) as u32) as sys::ImDrawIdx;
            let o0 = (base_idx + (i * 2 + 1) as u32) as sys::ImDrawIdx;
            let i1 = (base_idx + (next * 2) as u32) as sys::ImDrawIdx;
            let o1 = (base_idx + (next * 2 + 1) as u32) as sys::ImDrawIdx;
            for idx in [i0, o0, o1, i0, o1, i1] {
                sys::ImDrawList_PrimWriteIdx(dl, idx);
            }
        }
    }
}

/// Strokes a sector's sampled outline `inset_px` pixels inside the pad edge.
fn draw_clipped_rim(
    c: &WheelCtx<'_>,
    w: &Wheel<'_>,
    samples: &[(f32, [f32; 2])],
    inset_px: f32,
    color: ImColor32,
    thickness: f32,
) {
    let half = w.geom.half;
    let pts: Vec<[f32; 2]> = samples
        .iter()
        .map(|&(_, p_norm)| {
            let vx = p_norm[0] * half;
            let vy = p_norm[1] * half;
            let len = (vx * vx + vy * vy).sqrt().max(1.0);
            let s = ((len - inset_px) / len).max(0.0);
            offset_point(w.center, [vx, vy], s)
        })
        .collect();
    if pts.len() >= 2 {
        c.draw.add_polyline(pts, color).thickness(thickness).build();
    }
}

/// Draws an Elden Ring–style horizontal vignette ribbon (transparent edges fading smoothly into
/// obsidian charcoal, framed top and bottom by fading antique-gold hairlines).
fn draw_elden_ring_ribbon(c: &WheelCtx<'_>, center: [f32; 2], width: f32, height: f32) {
    let (draw, scale, alpha) = (c.draw, c.scale, c.alpha);
    let half_w = width * 0.5;
    let half_h = height * 0.5;
    let fade_w = (width * 0.24).clamp(18.0 * scale, 96.0 * scale);
    let x0 = center[0] - half_w;
    let x1 = x0 + fade_w;
    let x2 = center[0] + half_w - fade_w;
    let x3 = center[0] + half_w;
    let y0 = center[1] - half_h;
    let y1 = center[1] + half_h;

    // A band from `top` to `bottom`: clear at both ends, solid between `x1` and `x2`.
    let band = |top: f32, bottom: f32, rgb: [f32; 3], opacity: f32| {
        let solid = c.rgb_a(rgb, opacity * alpha);
        let clear = c.rgb_a(rgb, 0.0);
        draw.add_rect_filled_multicolor([x0, top], [x1, bottom], clear, solid, solid, clear);
        if x2 > x1 {
            draw.add_rect([x1, top], [x2, bottom], solid)
                .filled(true)
                .build();
        }
        draw.add_rect_filled_multicolor([x2, top], [x3, bottom], solid, clear, clear, solid);
    };
    band(y0, y1, COL_OBSIDIAN, 0.84);
    let line_h = (1.1 * scale).max(1.0);
    for line_top in [y0, y1 - line_h] {
        band(line_top, line_top + line_h, COL_GOLD_MUTED, 0.64);
    }
}

fn draw_diamond(draw: &DrawListMut<'_>, center: [f32; 2], r: f32, color: ImColor32) {
    let pts = vec![
        [center[0], center[1] - r],
        [center[0] + r, center[1]],
        [center[0], center[1] + r],
        [center[0] - r, center[1]],
    ];
    draw.add_polyline(pts, color).filled(true).build();
}

/// Draws a clockwise circular progress arc starting at 12 o'clock (`fraction` in `0.0..=1.0`).
fn draw_arc(
    draw: &DrawListMut<'_>,
    center: [f32; 2],
    radius: f32,
    fraction: f32,
    color: ImColor32,
    thickness: f32,
    segments: usize,
) {
    let frac = fraction.clamp(0.0, 1.0);
    if frac <= 0.001 || radius <= 0.5 {
        return;
    }
    let steps = ((segments as f32 * frac).ceil() as usize).max(2);
    let sweep_deg = 360.0 * frac;
    let pts: Vec<[f32; 2]> = (0..=steps)
        .map(|i| polar_point(center, radius, sweep_deg * (i as f32 / steps as f32)))
        .collect();
    draw.add_polyline(pts, color).thickness(thickness).build();
}

fn polar_point(center: [f32; 2], radius: f32, angle_deg: f32) -> [f32; 2] {
    let rad = angle_deg * (PI / 180.0);
    [
        center[0] + radius * rad.sin(),
        center[1] - radius * rad.cos(),
    ]
}

/// `center + p * k`: a point given relative to `center` in units of `k` pixels.
fn offset_point(center: [f32; 2], p: [f32; 2], k: f32) -> [f32; 2] {
    [center[0] + p[0] * k, center[1] + p[1] * k]
}

/// `rgb` with opacity `a`, as `[r, g, b, a]`.
const fn with_alpha(rgb: [f32; 3], a: f32) -> [f32; 4] {
    [rgb[0], rgb[1], rgb[2], a]
}

fn overlay_ui_scale(disp_h: f32) -> f32 {
    (disp_h / 1080.0).clamp(0.65, 2.5)
}

/// Loads a crisp Windows system serif font (e.g., Georgia or Times New Roman) scaled for the
/// current display resolution, falling back automatically to ImGui's built-in font if unavailable.
/// Returns the atlas index of the larger banner font when a system serif font was registered.
fn load_elden_ring_fonts(ctx: &mut Context, ui_scale: f32) -> Option<usize> {
    let base_px = (15.5 * ui_scale).round().clamp(13.0, 36.0);
    let banner_px = (21.5 * ui_scale).round().clamp(17.0, 48.0);
    let fonts_dir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");

    for candidate in ["georgia.ttf", "times.ttf", "pala.ttf", "sylfaen.ttf"] {
        let path = fonts_dir.join(candidate);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.len() < 1024 {
            continue;
        }
        ctx.fonts().add_font(&[FontSource::TtfData {
            data: &bytes,
            size_pixels: base_px,
            config: Some(FontConfig {
                size_pixels: base_px,
                oversample_h: 2,
                oversample_v: 1,
                glyph_ranges: FontGlyphRanges::default(),
                ..FontConfig::default()
            }),
        }]);
        let banner_idx = ctx.fonts().fonts().len();
        ctx.fonts().add_font(&[FontSource::TtfData {
            data: &bytes,
            size_pixels: banner_px,
            config: Some(FontConfig {
                size_pixels: banner_px,
                oversample_h: 2,
                oversample_v: 1,
                glyph_ranges: FontGlyphRanges::default(),
                ..FontConfig::default()
            }),
        }]);
        debug!(
            font = candidate,
            base_px, banner_px, banner_idx, "Loaded system serif font for HUD overlay"
        );
        return Some(banner_idx);
    }

    let fallback_px = (13.0 * ui_scale).round().clamp(13.0, 32.0);
    ctx.fonts().add_font(&[FontSource::DefaultFontData {
        config: Some(FontConfig {
            size_pixels: fallback_px,
            ..FontConfig::default()
        }),
    }]);
    debug!(
        fallback_px,
        "No system serif TTF found; using scaled ImGui default font"
    );
    None
}

/// Draws an HDR-encoded arrow pointer on ImGui's foreground draw list in place of Dear ImGui's
/// built-in software cursor (whose hard-coded white fill renders at peak PQ luminance in HDR10).
fn render_hdr_mouse_cursor(ui: &Ui, color: ColorOutput) {
    let [mx, my] = ui.io().mouse_pos;
    if !mx.is_finite() || !my.is_finite() {
        return;
    }
    let scale = overlay_ui_scale(ui.io().display_size[1]);
    let pt = |dx: f32, dy: f32| [mx + dx * scale, my + dy * scale];
    let tip = pt(0.0, 0.0);
    let left_bottom = pt(0.0, 17.0);
    let notch = pt(4.5, 13.5);
    let right_wing = pt(12.5, 12.5);

    let fill = color.encode_rgba([1.0, 1.0, 1.0, 1.0]);
    let outline = color.encode_rgba([0.0, 0.0, 0.0, 0.95]);
    let fg = ui.get_foreground_draw_list();
    fg.add_triangle(tip, left_bottom, notch, fill)
        .filled(true)
        .build();
    fg.add_triangle(tip, notch, right_wing, fill)
        .filled(true)
        .build();
    fg.add_polyline(vec![tip, left_bottom, notch, right_wing, tip], outline)
        .thickness((1.5 * scale).max(1.0))
        .build();
}

fn apply_elden_ring_theme_colors(ctx: &mut Context, color: ColorOutput) {
    let style = ctx.style_mut();
    // Reset to ImGui's stock dark palette first so re-applying is idempotent across paper-white
    // and SDR/HDR transitions and every unoverridden StyleColor (resize grip, scrollbars,
    // selection, nav highlight) is also encoded once for HDR output.
    style.use_dark_colors();
    let c = &mut style.colors;
    c[StyleColor::Text as usize] = with_alpha(COL_IVORY, 0.96);
    c[StyleColor::TextDisabled as usize] = [0.56, 0.52, 0.44, 0.85];
    c[StyleColor::WindowBg as usize] = [0.06, 0.055, 0.048, 0.94];
    c[StyleColor::ChildBg as usize] = [0.05, 0.046, 0.040, 0.88];
    c[StyleColor::PopupBg as usize] = [0.07, 0.064, 0.055, 0.96];
    c[StyleColor::Border as usize] = with_alpha(COL_GOLD_MUTED, 0.58);
    c[StyleColor::FrameBg as usize] = [0.12, 0.11, 0.095, 0.88];
    c[StyleColor::FrameBgHovered as usize] = [0.20, 0.175, 0.13, 0.92];
    c[StyleColor::FrameBgActive as usize] = [0.28, 0.23, 0.14, 0.96];
    c[StyleColor::TitleBg as usize] = [0.08, 0.072, 0.06, 0.96];
    c[StyleColor::TitleBgActive as usize] = [0.14, 0.12, 0.085, 0.98];
    c[StyleColor::CheckMark as usize] = with_alpha(COL_GOLD_BRIGHT, 1.0);
    c[StyleColor::SliderGrab as usize] = with_alpha(COL_GOLD_MUTED, 0.92);
    c[StyleColor::SliderGrabActive as usize] = with_alpha(COL_GOLD_BRIGHT, 1.0);
    c[StyleColor::Button as usize] = [0.16, 0.14, 0.105, 0.90];
    c[StyleColor::ButtonHovered as usize] = [0.28, 0.23, 0.14, 0.96];
    c[StyleColor::ButtonActive as usize] = [0.36, 0.29, 0.16, 1.0];
    c[StyleColor::Header as usize] = [0.18, 0.155, 0.11, 0.86];
    c[StyleColor::HeaderHovered as usize] = [0.28, 0.23, 0.14, 0.94];
    c[StyleColor::HeaderActive as usize] = [0.35, 0.28, 0.16, 0.98];
    c[StyleColor::Separator as usize] = with_alpha(COL_GOLD_DIM, 0.55);
    if color.mode != HdrOutputMode::Sdr {
        for slot in c.iter_mut() {
            *slot = color.encode_rgba(*slot);
        }
    }
}

fn style_elden_ring_theme(ctx: &mut Context, ui_scale: f32, color: ColorOutput) {
    let style = ctx.style_mut();
    style.window_rounding = 3.0;
    style.frame_rounding = 2.0;
    style.grab_rounding = 2.0;
    style.window_border_size = 1.2;
    style.frame_border_size = 0.8;
    style.scale_all_sizes(ui_scale);
    apply_elden_ring_theme_colors(ctx, color);
}
