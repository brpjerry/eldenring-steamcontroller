//! DirectX 12 ImGui trackpad spell overlay styled to match Elden Ring's native HUD,
//! plus a Page Up in-game settings window.

use std::f32::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use er_sc_core::{
    BackPaddle, CastHand, HapticEvent, HardswapHand, MAX_FULL_CHARGE_HOLD_MS, MAX_HARDSWAP_WEAPONS,
    MAX_PRESSURE, MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, MIN_FULL_CHARGE_HOLD_MS,
    PadAssignment, PadCategory, PadOverlayActivity, PadSide, PadWheel, PadZoneSpec, PerPad,
    StateConfig, TriggerMode, ZoneGeometry, clamp_to_rounded_square, clamp_wheel_center_to_viewport,
    compute_banner_placement, compute_icon_layout, dynamic_zones, ease_out_fade_alpha,
    preferred_pad_for_category, resolve_cast_button, rounded_square_boundary_point,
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

use crate::config::{ModConfig, should_flush_auto_save};
use crate::icons::IconTextureManager;
use crate::items::EquippedConsumableInfo;
use crate::spells::{AttunedSpellInfo, SpellSchool};
use crate::state::{HudSnapshot, ManualTest, SharedState};
use crate::weapons::HardswapWeaponInfo;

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

// Settings panel text colors.
const PANEL_OK: [f32; 4] = [0.35, 0.90, 0.45, 1.0];
const PANEL_WAITING: [f32; 4] = [0.95, 0.80, 0.30, 1.0];
const PANEL_DISCONNECTED: [f32; 4] = [0.95, 0.35, 0.30, 1.0];
const PANEL_ERROR: [f32; 4] = [0.95, 0.45, 0.40, 1.0];
const PANEL_NOTE: [f32; 4] = [0.95, 0.78, 0.35, 0.95];
const PANEL_TIP: [f32; 4] = [0.95, 0.80, 0.35, 0.95];
const PANEL_HINT: [f32; 4] = [0.72, 0.67, 0.56, 0.92];
const PANEL_HINT_FAINT: [f32; 4] = [0.72, 0.67, 0.56, 0.78];
const PANEL_READOUT: [f32; 4] = [0.82, 0.76, 0.62, 1.0];
const PANEL_SAVING: [f32; 4] = [0.82, 0.76, 0.62, 0.85];
const PANEL_SAVED: [f32; 4] = [0.55, 0.86, 0.58, 0.90];

pub struct SpellWheelOverlay {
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
}

impl SpellWheelOverlay {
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
                    "Toggled Steam Controller spell settings UI"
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

impl ImguiRenderLoop for SpellWheelOverlay {
    fn initialize(&mut self, ctx: &mut Context, _render_context: &mut dyn RenderContext) {
        ctx.set_ini_filename(None);
        let disp_h = ctx.io().display_size[1];
        let effective_h = if disp_h > 100.0 { disp_h } else { 1080.0 };
        let ui_scale = overlay_ui_scale(effective_h);
        self.font_init_height = effective_h;
        self.banner_font_index = load_elden_ring_fonts(ctx, ui_scale);
        style_elden_ring_theme(ctx, ui_scale);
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
        let cfg = self.shared.config.lock().ok().map(|c| c.clone());
        let toggle_vk = cfg.as_ref().map_or(0x21, |c| c.settings_toggle_vk);
        self.poll_settings_hotkey(toggle_vk);

        let settings_open = self.shared.settings_open.load(Ordering::Acquire);
        {
            let io = ctx.io_mut();
            let [disp_w, disp_h] = io.display_size;
            io.mouse_draw_cursor = settings_open;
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
        let Some(cfg) = cfg else {
            return;
        };
        if !cfg.overlay.enabled {
            return;
        }
        let mut icon_ids = Vec::new();
        if let Ok(snap) = self.shared.hud.lock() {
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
                            snap.recent_weapons.get(idx).and_then(|w| w.icon_id)
                        }
                    });
                }
            }
        }
        self.icons.sync(&icon_ids, render_context);
    }

    fn render(&mut self, ui: &mut Ui) {
        let mut cfg = match self.shared.config.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };

        let snap = match self.shared.hud.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };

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
                cfg.state.sanitize();
                let now = Instant::now();
                self.pending_save_since.get_or_insert(now);
                self.last_edit_at = Some(now);
                let mut haptics_toggled = false;
                if let Ok(mut guard) = self.shared.config.lock() {
                    haptics_toggled = guard.haptics_enabled != cfg.haptics_enabled;
                    *guard = cfg.clone();
                }
                if haptics_toggled {
                    self.shared.reconcile_haptics();
                }
            }
            if !settings_open {
                self.shared.settings_open.store(false, Ordering::Release);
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

impl SpellWheelOverlay {
    fn render_pad_wheels(
        &self,
        ui: &Ui,
        cfg: &ModConfig,
        snap: &HudSnapshot,
        force_preview: bool,
    ) {
        let [disp_w, disp_h] = ui.io().display_size;
        if disp_w <= 1.0 || disp_h <= 1.0 {
            return;
        }
        let scale = overlay_ui_scale(disp_h);
        let radius = cfg.overlay.wheel_radius_px * scale;
        let fade_dur = Duration::from_millis(cfg.overlay.fade_out_ms.max(1) as u64);

        let draw_list = ui.get_background_draw_list();
        let banner_font = self
            .banner_font_index
            .and_then(|idx| ui.fonts().fonts().get(idx).copied());

        // The wheels come from the snapshot: the game task planned them for the pad states
        // published with them, and `cfg.state` here is the config it planned them with.
        let assignments = cfg.state.assignments();
        if cfg.overlay.always_show {
            for side in PadSide::BOTH {
                let Some(wheel) = &snap.wheels[side] else {
                    continue;
                };
                if wheel.slots.is_empty() && !force_preview {
                    continue;
                }
                let [anchor_x, anchor_y] = cfg.overlay.pad_anchors()[side];
                let alpha = cfg.overlay.opacity.clamp(0.0, 1.0);
                if alpha > 0.01 {
                    let center = [disp_w * anchor_x, disp_h * anchor_y];
                    draw_pad_overlay(
                        &draw_list,
                        ui,
                        &self.icons,
                        banner_font,
                        side,
                        wheel,
                        cfg,
                        snap,
                        center,
                        radius,
                        scale,
                        alpha,
                        false,
                    );
                }
            }
            return;
        }

        // Tap-to-show mode: render at most one pad at a time, anchored at its own category's
        // stock bottom-left HUD slot (Top Spell slot vs Bottom Quick Item slot) so adjacent
        // wheels never collide.
        let base_opacity = cfg.overlay.opacity.clamp(0.0, 1.0);
        // One clock read for both pads, so pads released on the same game tick fade with equal
        // alpha and the tie goes to the primary pad.
        let now = Instant::now();
        let activity = PerPad::from_fn(|side| {
            let pad = &snap.pads[side];
            let wheel = snap.wheels[side].as_ref();
            let touched = pad.state.sample.touched;
            PadOverlayActivity {
                has_items: wheel.is_some_and(|w| !w.slots.is_empty()),
                touched,
                acting: wheel.is_some_and(|w| snap.acting_slot(side, w.category).is_some()),
                fade_alpha: if force_preview {
                    0.0
                } else {
                    compute_pad_alpha(touched, pad.last_touch, now, fade_dur, base_opacity)
                },
                last_touch_seq: self.touch_seq[side],
            }
        });

        let preview_pad = self
            .preview_category
            .and_then(|cat| {
                if cat == PadCategory::Hardswaps
                    && cfg.state.hardswap_hand == HardswapHand::MatchPad
                    && let Some(want_right) = self.preview_hardswap_right
                {
                    let target_side = if want_right {
                        PadSide::Right
                    } else {
                        PadSide::Left
                    };
                    if assignments[target_side].category() == Some(PadCategory::Hardswaps) {
                        return Some(target_side);
                    }
                }
                preferred_pad_for_category(assignments, cat)
            })
            .or_else(|| cfg.state.primary_spell_pad())
            .or_else(|| {
                PadSide::BOTH
                    .into_iter()
                    .find(|&side| !assignments[side].is_disabled())
            });

        let chosen =
            select_shared_overlay_pad(assignments, activity, base_opacity).or_else(|| {
                force_preview
                    .then_some(preview_pad)
                    .flatten()
                    .map(|pad| (pad, base_opacity))
            });

        if let Some((side, alpha)) = chosen
            && alpha > 0.01
            && let Some(wheel) = &snap.wheels[side]
        {
            let (anchor_x, anchor_y) = match wheel.category {
                PadCategory::Spells => (cfg.overlay.spell_anchor_x, cfg.overlay.spell_anchor_y),
                PadCategory::Consumables => (
                    cfg.overlay.consumable_anchor_x,
                    cfg.overlay.consumable_anchor_y,
                ),
                PadCategory::Hardswaps => {
                    if cfg.state.hardswap_hand.resolve_is_right_hand(side) {
                        (
                            cfg.overlay.right_weapon_anchor_x,
                            cfg.overlay.right_weapon_anchor_y,
                        )
                    } else {
                        (
                            cfg.overlay.left_weapon_anchor_x,
                            cfg.overlay.left_weapon_anchor_y,
                        )
                    }
                }
            };
            let center = [disp_w * anchor_x, disp_h * anchor_y];
            draw_pad_overlay(
                &draw_list,
                ui,
                &self.icons,
                banner_font,
                side,
                wheel,
                cfg,
                snap,
                center,
                radius,
                scale,
                alpha,
                true,
            );
        }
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
        let mut p = Panel { ui, dirty: false };
        ui.window("Steam Controller Wheel")
            .opened(&mut open)
            .size([win_w, win_h], Condition::FirstUseEver)
            .position([pos_x, 40.0 * scale], Condition::FirstUseEver)
            .build(|| {
                settings_status_header(ui, snap);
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
                self.diagnostics_section(ui, snap);
            });
        let dirty = p.dirty;
        SettingsOutcome { open, dirty, force_save }
    }

    /// Pad roles, the notes about them, and the trigger settings both pads share.
    fn pad_setup_section(&mut self, p: &mut Panel<'_>, cfg: &mut ModConfig) {
        p.ui.text("Pad Setup");
        for side in PadSide::BOTH {
            let assignment = cfg.state.assignment_mut(side);
            let label = format!("{} Pad", side.label());
            if p.combo(&label, assignment, &PadAssignment::ALL, PadAssignment::label)
                && let Some(category) = assignment.category()
            {
                self.preview_category = Some(category);
            }
        }

        let roles = cfg.state.assignments();
        if roles.left.is_disabled() && roles.right.is_disabled() {
            p.note(PANEL_NOTE, "Both pads are Disabled; trackpad wheels are inactive.");
        } else {
            for section in &CATEGORY_SECTIONS {
                // A category's preferred pad is its primary one whenever it has one.
                let preferred = preferred_pad_for_category(roles, section.category);
                if preferred.is_some_and(|side| roles[side].is_overflow()) {
                    p.note(PANEL_NOTE, section.orphan_overflow_note);
                }
            }
        }

        p.combo("Trigger Mode", &mut cfg.state.trigger_mode, &TriggerMode::ALL, TriggerMode::label);
        p.slider("Center Deadzone", 0.0, 0.65, "%.2f", &mut cfg.state.center_deadzone);
        p.slider("Angle Hysteresis (deg)", 0.0, 15.0, "%.1f", &mut cfg.state.hysteresis_deg);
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
            p.note(PANEL_ERROR, format!("Hardswaps unavailable: {}", snap.diag.hardswap_status));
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
            p.check("Press Harder to Charge Cast (Spells)", &mut state.hard_press_charge_enabled);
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
                let (lo, hi) = (MIN_FULL_CHARGE_HOLD_MS as i32, MAX_FULL_CHARGE_HOLD_MS as i32);
                let hold = ui.slider_config("Full-Charge Hold (ms)", lo, hi);
                if p.edited(hold.display_format("%d ms").build(&mut hold_ms)) {
                    state.full_charge_hold_ms = u32::try_from(hold_ms).unwrap_or(0);
                }
            }
        }
        ui.text_colored(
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
            self.shared.reset_peak_pressure.store(true, Ordering::Release);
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
            p.slider("Haptic Strength", 0.0, 1.0, "%.2f", &mut cfg.haptic_strength);
            for side in [PadSide::Left, PadSide::Right] {
                if ui.small_button(format!("Test {}", side.label())) {
                    let strength = cfg.haptic_strength;
                    self.shared.send_haptic(side, HapticEvent::CastClick, strength, None);
                }
                ui.same_line();
            }
        }
        let status_color = if snap.diag.hid.haptics_ok {
            PANEL_OK
        } else {
            PANEL_WAITING
        };
        ui.text_colored(status_color, snap.diag.hid.haptics_status);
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
        p.slider("Overlay Size (1080p px)", 70.0, 260.0, "%.0f", &mut overlay.wheel_radius_px);
        p.slider("Pad Corner Rounding", 0.0, 0.50, "%.2f", &mut overlay.pad_corner_ratio);
        p.slider("Opacity", 0.25, 1.0, "%.2f", &mut overlay.opacity);
        p.slider("Center Opacity", 0.0, 1.0, "%.2f", &mut overlay.center_opacity);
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
        let on_a_pad = CATEGORY_SECTIONS.iter().filter(|s| state.has_category(s.category));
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
            && p.anchor("Spell", &mut overlay.spell_anchor_x, &mut overlay.spell_anchor_y)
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
            ui.text_colored(PANEL_SAVING, "Saving...");
        } else if let Some((msg, is_err)) = &self.save_status {
            p.note(if *is_err { PANEL_ERROR } else { PANEL_SAVED }, msg);
        } else {
            ui.text_colored(PANEL_HINT_FAINT, "Changes auto-save to TOML");
        }
        reset
    }

    fn diagnostics_section(&self, ui: &Ui, snap: &HudSnapshot) {
        ui.separator();
        if !ui.collapsing_header("Live Diagnostics & Attuned Spells", TreeNodeFlags::empty()) {
            return;
        }
        ui.text(format!(
            "In-Game: {} | Polling: {} | HID Reports: {}",
            snap.diag.in_game, snap.diag.allow_polling, snap.diag.hid.reports_rx
        ));
        ui.text(format!(
            "HID Backend: {} | Open: {} | Last Report ID: {:?}",
            snap.diag.hid.backend,
            snap.diag.hid.open_devices,
            snap.diag.hid.last_report_id.map(|id| format!("0x{id:02x}")),
        ));
        ui.text(format!("Haptics: {}", snap.diag.hid.haptics_status));
        if let Some(ref err) = snap.diag.hid.last_error {
            ui.text_colored(PANEL_ERROR, format!("Last HID Err: {err}"));
        }
        ui.text(format!(
            "FP: {}/{} | Memory Slots: {} | Active Raw Slot: {}",
            snap.current_fp, snap.max_fp, snap.unlocked_magic_slots, snap.active_raw_slot
        ));
        for side in PadSide::BOTH {
            let pad = &snap.pads[side];
            ui.text(format!(
                "{} Pad: t={} c={} s2={} lk={} ({:+.2},{:+.2}) p={:.2} pk={:.2} z={:?}",
                side.letter(),
                pad.state.sample.touched as u8,
                pad.state.sample.clicked as u8,
                pad.state.effective_charge_pressed as u8,
                pad.charge_locked as u8,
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
        let fmt_vidx = |v: Option<i32>| {
            v.map_or_else(|| "-".to_string(), |idx| idx.to_string())
        };
        ui.text(format!(
            "Input Idx: R1={} R2={} L1={} L2={} Use={} Dodge={}",
            fmt_vidx(snap.diag.attack_vidx),
            fmt_vidx(snap.diag.strong_attack_vidx),
            fmt_vidx(snap.diag.guard_vidx),
            fmt_vidx(snap.diag.skill_vidx),
            fmt_vidx(snap.diag.use_item_vidx),
            fmt_vidx(snap.diag.backstep_vidx),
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
        ui.text(format!("Last Action: {}", snap.diag.last_cast_summary));
        ui.text(format!(
            "Hardswap: {} | FMG: Goods={} Weapons={}",
            snap.diag.hardswap_status,
            snap.diag.goods_names_loaded,
            snap.diag.weapon_names_loaded,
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

    /// Every attuned spell, quick item and recent weapon, each with buttons that queue it as a
    /// manual test action. The slot tags come from the config the published wheels were planned
    /// with, so they describe the wheels on screen even in the frame of a settings edit.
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
                test_button(ui, format!("Use##item_{index}"), queue, ManualTest::UseItem(index));
            }
        }

        if !snap.recent_weapons.is_empty() {
            ui.separator();
            ui.text(format!(
                "Recent Acquisition Weapons (top {}):",
                snap.recent_weapons.len()
            ));
            for wep in &snap.recent_weapons {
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
                    let swap = |is_right_hand| ManualTest::Hardswap { gaitem_handle, is_right_hand };
                    test_button(ui, format!("Equip RH##wep_r_{index}"), queue, swap(true));
                    test_button(ui, format!("Equip LH##wep_l_{index}"), queue, swap(false));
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

    /// Wrapped text in one of the panel colors.
    fn note(&self, color: [f32; 4], text: impl AsRef<str>) {
        let _color = self.ui.push_style_color(StyleColor::Text, color);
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
                if self.ui.selectable_config(name(item)).selected(selected).build() {
                    *value = item;
                    picked = true;
                }
            }
        }
        self.edited(picked)
    }

    /// The `{name} Anchor X` and `{name} Anchor Y` sliders of a normalized screen position.
    fn anchor(&mut self, name: &str, x: &mut f32, y: &mut f32) -> bool {
        let x_edited = self.slider(&format!("{name} Anchor X"), 0.020, 0.980, "%.3f", x);
        let y_edited = self.slider(&format!("{name} Anchor Y"), 0.020, 0.980, "%.3f", y);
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
        title: "Hardswaps (Recent Weapons)",
        orphan_overflow_note: "Note: Hardswap Overflow has no primary Hardswaps pad; showing weapons after Primary Pad Max Hardswaps.",
        primary_max_label: "Primary Pad Max Hardswaps",
        primary_max_limit: MAX_HARDSWAP_WEAPONS,
        primary_max: |state| &mut state.primary_pad_max_hardswaps,
        rotate_label: "Rotate Hardswap Zones Half-Step (4 -> Corners)",
        rotate: |state| &mut state.rotate_hardswap_zones_half_step,
        preview_button: "Hardswaps##preview_hardswaps",
    },
];

fn settings_status_header(ui: &Ui, snap: &HudSnapshot) {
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
    ui.text_colored(status_col, status_text);
    ui.separator();
}

/// The Spells section's own widgets; returns whether one that changes the wheel was edited.
fn spell_widgets(p: &mut Panel<'_>, cfg: &mut ModConfig) -> bool {
    if cfg.state.trigger_mode.casts_from_touchpad() {
        p.combo("Cast Hand", &mut cfg.cast_hand, &CastHand::ALL, CastHand::label);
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
    p.check("Split Sprint / Dodge (Instant Dodge on B/Circle)", &mut cfg.split_sprint_dodge);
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
    if ui.small_button(label)
        && let Ok(mut queued) = queue.lock()
    {
        *queued = Some(action);
    }
}

#[derive(Clone, Copy)]
enum WheelSlot<'a> {
    Spell(&'a AttunedSpellInfo),
    Consumable(&'a EquippedConsumableInfo),
    Weapon {
        info: &'a HardswapWeaponInfo,
        target_is_right: bool,
        available: bool,
    },
}

impl<'a> WheelSlot<'a> {
    fn icon_id(self) -> Option<u16> {
        match self {
            Self::Spell(s) => s.icon_id,
            Self::Consumable(c) => c.icon_id,
            Self::Weapon { info, .. } => info.icon_id,
        }
    }

    fn can_use(self) -> bool {
        match self {
            Self::Spell(s) => s.has_enough_fp,
            Self::Consumable(c) => c.can_use,
            Self::Weapon { available, .. } => available,
        }
    }

    fn name(self) -> &'a str {
        match self {
            Self::Spell(s) => &s.name,
            Self::Consumable(c) => &c.name,
            Self::Weapon { info, .. } => &info.name,
        }
    }
}

fn compute_pad_alpha(
    currently_touched: bool,
    last_touch: Option<Instant>,
    now: Instant,
    fade_dur: Duration,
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
        fade_dur.as_secs_f32() * 1000.0,
        base_opacity,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_pad_overlay(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    icons: &IconTextureManager,
    banner_font: Option<FontId>,
    side: PadSide,
    wheel: &PadWheel,
    cfg: &ModConfig,
    snap: &HudSnapshot,
    center: [f32; 2],
    radius: f32,
    scale: f32,
    alpha: f32,
    show_top_pad_badge: bool,
) {
    let zones = dynamic_zones(wheel.slots.len(), wheel.rotate_half_step);

    draw_trackpad_overlay(
        draw,
        ui,
        icons,
        banner_font,
        side,
        wheel.category,
        &wheel.slots,
        &zones,
        cfg,
        snap,
        center,
        radius,
        scale,
        alpha,
        show_top_pad_badge,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_trackpad_overlay(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    icons: &IconTextureManager,
    banner_font: Option<FontId>,
    side: PadSide,
    category: PadCategory,
    slot_indices: &[usize],
    zones: &[PadZoneSpec],
    cfg: &ModConfig,
    snap: &HudSnapshot,
    center: [f32; 2],
    half: f32,
    scale: f32,
    alpha: f32,
    show_top_pad_badge: bool,
) {
    let pad = &snap.pads[side].state;
    let (sample, hovered_zone) = (pad.sample, pad.hovered_zone);
    let corner_ratio = cfg.overlay.pad_corner_ratio.clamp(0.0, 0.5);
    let corner_px = half * 2.0 * corner_ratio;
    let pulse = 0.5 + 0.5 * (ui.time() as f32 * 14.0).sin();

    let has_wedges = zones.len() >= 2;
    let deadzone = cfg.state.center_deadzone;
    let inner_norm = if has_wedges && deadzone > 0.0 {
        deadzone
    } else {
        0.0
    };
    let inner_r = half * inner_norm;

    let icon_layout = compute_icon_layout(zones, half, inner_r, corner_ratio, scale);
    let [disp_w, disp_h] = ui.io().display_size;
    let center = clamp_wheel_center_to_viewport(center, half, &icon_layout, disp_w, disp_h, scale);
    let pad_min = [center[0] - half, center[1] - half];
    let pad_max = [center[0] + half, center[1] + half];

    // Layer 1: Feathered dark outer shadow + deep obsidian trackpad backing.
    // When a center deadzone hole is active (`inner_r > 0.5`), draw the backing and outer halos
    // strictly outside `inner_r` so configurable `center_opacity` lets Elden Ring's stock spell
    // slot shine completely unobstructed through the center deadzone.
    let outer_halo = 10.0 * scale;
    let inner_halo = 5.0 * scale;
    if inner_r > 0.5 {
        let mut ring_samples = rounded_square_sector_samples(0.0, 360.0, corner_ratio);
        if ring_samples.len() > 2 {
            // Drop duplicate 360 deg endpoint (closed ring connects last -> first).
            ring_samples.pop();
        }
        let inner_halo_half = half + inner_halo;
        let outer_halo_half = half + outer_halo;
        let inner_halo_ratio =
            ((corner_px + inner_halo * 0.85) / (2.0 * inner_halo_half)).clamp(0.0, 0.5);
        let outer_halo_ratio =
            ((corner_px + outer_halo * 0.85) / (2.0 * outer_halo_half)).clamp(0.0, 0.5);

        let inner_ring: Vec<[f32; 2]> = ring_samples
            .iter()
            .map(|&(a, _)| polar_point(center, inner_r, a))
            .collect();
        let pad_ring: Vec<[f32; 2]> = ring_samples
            .iter()
            .map(|&(_, p)| [center[0] + p[0] * half, center[1] + p[1] * half])
            .collect();
        let inner_halo_ring: Vec<[f32; 2]> = ring_samples
            .iter()
            .map(|&(a, _)| {
                let p = rounded_square_boundary_point(a, inner_halo_ratio);
                [
                    center[0] + p[0] * inner_halo_half,
                    center[1] + p[1] * inner_halo_half,
                ]
            })
            .collect();
        let outer_halo_ring: Vec<[f32; 2]> = ring_samples
            .iter()
            .map(|&(a, _)| {
                let p = rounded_square_boundary_point(a, outer_halo_ratio);
                [
                    center[0] + p[0] * outer_halo_half,
                    center[1] + p[1] * outer_halo_half,
                ]
            })
            .collect();

        draw_annular_strip(
            draw,
            &inner_ring,
            &outer_halo_ring,
            true,
            rgba(0.015, 0.014, 0.012, 0.24 * alpha),
        );
        draw_annular_strip(
            draw,
            &inner_ring,
            &inner_halo_ring,
            true,
            rgba(0.025, 0.023, 0.020, 0.50 * alpha),
        );
        draw_annular_strip(
            draw,
            &inner_ring,
            &pad_ring,
            true,
            rgb_a(COL_OBSIDIAN, 0.85 * alpha),
        );
    } else {
        draw.add_rect(
            [pad_min[0] - outer_halo, pad_min[1] - outer_halo],
            [pad_max[0] + outer_halo, pad_max[1] + outer_halo],
            rgba(0.015, 0.014, 0.012, 0.24 * alpha),
        )
        .filled(true)
        .rounding(corner_px + outer_halo * 0.85)
        .build();
        draw.add_rect(
            [pad_min[0] - inner_halo, pad_min[1] - inner_halo],
            [pad_max[0] + inner_halo, pad_max[1] + inner_halo],
            rgba(0.025, 0.023, 0.020, 0.50 * alpha),
        )
        .filled(true)
        .rounding(corner_px + inner_halo * 0.85)
        .build();
        draw.add_rect(pad_min, pad_max, rgb_a(COL_OBSIDIAN, 0.85 * alpha))
            .filled(true)
            .rounding(corner_px)
            .build();
    }

    if zones.is_empty() {
        let assignment = cfg.state.assignments()[side];
        let state = if assignment.is_overflow() {
            "overflow"
        } else {
            "empty"
        };
        let empty_label = format!("{} {} ({state})", side.letter(), assignment.short_tag());
        draw_centered_text(
            draw,
            ui,
            center,
            &empty_label,
            rgb_a(COL_GOLD_MUTED, 0.72 * alpha),
            alpha,
        );
    }

    // Precompute zone metadata and clipped boundary samples so painter's order stays clean.
    struct PreparedZone<'a> {
        spec: PadZoneSpec,
        slot: WheelSlot<'a>,
        is_hovered: bool,
        is_acting: bool,
        is_selected_in_game: bool,
        samples: Vec<(f32, [f32; 2])>,
        anchor: [f32; 2],
    }

    let hardswap_target_is_right = cfg.state.hardswap_hand.resolve_is_right_hand(side);
    let hardswap_available = snap.diag.hardswap_ready && snap.hardswap_lockout.is_none();
    let acting_slot = snap.acting_slot(side, category);

    // `zones` is built from `slot_indices`, the published wheel, whose indices were planned
    // from the lengths of the snapshot lists, so every zone has a slot; `filter_map` keeps a
    // stale index (the weapon list is read again after a Hardswap) from panicking the render.
    let prepared: Vec<PreparedZone<'_>> = zones
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(i, spec)| {
            let slot_idx = *slot_indices.get(i)?;
            let slot = match category {
                PadCategory::Spells => WheelSlot::Spell(snap.attuned_spells.get(slot_idx)?),
                PadCategory::Consumables => {
                    WheelSlot::Consumable(snap.equipped_consumables.get(slot_idx)?)
                }
                PadCategory::Hardswaps => WheelSlot::Weapon {
                    info: snap.recent_weapons.get(slot_idx)?,
                    target_is_right: hardswap_target_is_right,
                    available: hardswap_available,
                },
            };
            let is_hovered = hovered_zone == Some(i);
            let is_acting = acting_slot == Some(slot_idx);
            let is_selected_in_game = match slot {
                WheelSlot::Spell(s) => s.raw_slot_index as i32 == snap.active_raw_slot,
                WheelSlot::Consumable(c) => c.raw_slot_index as i32 == snap.active_quick_raw_slot,
                WheelSlot::Weapon {
                    info,
                    target_is_right,
                    ..
                } => {
                    if target_is_right {
                        info.equipped_right_active
                    } else {
                        info.equipped_left_active
                    }
                }
            };

            let samples = match spec.geometry {
                ZoneGeometry::FullPad => Vec::new(),
                ZoneGeometry::Wedge {
                    center_deg,
                    span_deg,
                } => {
                    let start_deg = center_deg - span_deg * 0.5;
                    let end_deg = center_deg + span_deg * 0.5;
                    rounded_square_sector_samples(start_deg, end_deg, corner_ratio)
                }
            };
            let offset = icon_layout.offsets.get(i).copied().unwrap_or([0.0, 0.0]);
            let anchor = [center[0] + offset[0], center[1] + offset[1]];

            Some(PreparedZone {
                spec,
                slot,
                is_hovered,
                is_acting,
                is_selected_in_game,
                samples,
                anchor,
            })
        })
        .collect();

    // Layer 2: Seamless wedge fills + restrained school/category/hover/active rims.
    for z in &prepared {
        let fill_col = slice_fill_color(z.slot, z.is_hovered, z.is_acting, pulse, alpha);
        match z.spec.geometry {
            ZoneGeometry::FullPad => {
                draw.add_rect(pad_min, pad_max, fill_col)
                    .filled(true)
                    .rounding(corner_px)
                    .build();
                if let Some(rim_col) = slot_rim_color(z.slot, alpha * 0.45) {
                    let inset = 2.0 * scale;
                    draw.add_rect(
                        [pad_min[0] + inset, pad_min[1] + inset],
                        [pad_max[0] - inset, pad_max[1] - inset],
                        rim_col,
                    )
                    .thickness(1.6 * scale)
                    .rounding((corner_px - inset).max(0.0))
                    .build();
                }
                if z.is_hovered || z.is_selected_in_game || z.is_acting {
                    let (rim_col, thick) = active_rim_style(
                        z.is_hovered,
                        z.is_acting,
                        z.is_selected_in_game,
                        pulse,
                        scale,
                        alpha,
                    );
                    let inset = 2.2 * scale;
                    draw.add_rect(
                        [pad_min[0] + inset, pad_min[1] + inset],
                        [pad_max[0] - inset, pad_max[1] - inset],
                        rim_col,
                    )
                    .thickness(thick)
                    .rounding((corner_px - inset).max(0.0))
                    .build();
                }
            }
            ZoneGeometry::Wedge { span_deg, .. } => {
                draw_clipped_wedge(draw, center, half, inner_r, span_deg, &z.samples, fill_col);

                // Subtle category/school rim glow around the outer perimeter of each zone.
                if let Some(rim_col) = slot_rim_color(z.slot, alpha * 0.42) {
                    draw_clipped_rim(
                        draw,
                        center,
                        half,
                        &z.samples,
                        2.5 * scale,
                        rim_col,
                        1.8 * scale,
                    );
                }

                if z.is_hovered || z.is_selected_in_game || z.is_acting {
                    let (rim_col, thick) = active_rim_style(
                        z.is_hovered,
                        z.is_acting,
                        z.is_selected_in_game,
                        pulse,
                        scale,
                        alpha,
                    );
                    draw_clipped_rim(
                        draw,
                        center,
                        half,
                        &z.samples,
                        2.2 * scale,
                        rim_col,
                        thick,
                    );
                }
            }
        }
    }

    // Layer 3: Subtle antique-gold radial divider hairlines drawn uniformly over all wedges.
    if has_wedges {
        let div_col = rgb_a(COL_GOLD_MUTED, 0.34 * alpha);
        let div_thick = (1.0 * scale).max(1.0);
        for z in &prepared {
            if let Some(&(a0, p0_norm)) = z.samples.first() {
                let p0 = polar_point(center, inner_r, a0);
                let p1 = [center[0] + p0_norm[0] * half, center[1] + p0_norm[1] * half];
                draw.add_line(p0, p1, div_col).thickness(div_thick).build();
            }
        }
    }

    // Layer 4: Recessed inner edge vignette + double antique-gold outer frame & cardinal accents.
    draw.add_rect(pad_min, pad_max, rgb_a(COL_OBSIDIAN, 0.48 * alpha))
        .thickness(5.0 * scale)
        .rounding(corner_px)
        .build();
    draw.add_rect(pad_min, pad_max, rgb_a(COL_GOLD_MUTED, 0.80 * alpha))
        .thickness((1.5 * scale).max(1.2))
        .rounding(corner_px)
        .build();
    let inner_inset = 4.0 * scale;
    draw.add_rect(
        [pad_min[0] + inner_inset, pad_min[1] + inner_inset],
        [pad_max[0] - inner_inset, pad_max[1] - inner_inset],
        rgb_a(COL_GOLD_DIM, 0.48 * alpha),
    )
    .thickness((0.9 * scale).max(0.8))
    .rounding((corner_px - inner_inset * 0.85).max(0.0))
    .build();

    // Subtle cardinal filigree diamonds echoing Elden Ring's equipment frame / compass accents.
    let diamond_r = 3.2 * scale;
    let diamond_col = rgb_a(COL_GOLD_BRIGHT, 0.72 * alpha);
    for pt in [
        [center[0], pad_min[1]],
        [pad_max[0], center[1]],
        [center[0], pad_max[1]],
        [pad_min[0], center[1]],
    ] {
        draw_diamond(draw, pt, diamond_r, diamond_col);
    }

    let pad_acting = acting_slot.is_some();
    let pad_charge_locked =
        category == PadCategory::Spells && pad_acting && snap.active_cast_charge_locked;

    // Layer 5: Center deadzone medallion (fill and R/L emblem fade with `center_opacity` so
    // Elden Ring's stock spell slot shows through cleanly at `0.0`, while keeping the gold
    // deadzone border ring clearly visible).
    if inner_r > 0.0 {
        let center_alpha = alpha * cfg.overlay.center_opacity.clamp(0.0, 1.0);
        if center_alpha > 0.005 {
            let centered_hover = sample.touched && hovered_zone.is_none();
            let dead_fill = if centered_hover {
                rgba(0.13, 0.115, 0.09, 0.94 * center_alpha)
            } else {
                rgb_a(COL_OBSIDIAN, 0.94 * center_alpha)
            };
            draw.add_circle(center, inner_r, dead_fill)
                .filled(true)
                .num_segments(40)
                .build();
        }
        draw.add_circle(center, inner_r, rgb_a(COL_GOLD_MUTED, 0.72 * alpha))
            .thickness((1.3 * scale).max(1.0))
            .num_segments(40)
            .build();
        if inner_r > 6.0 * scale {
            draw.add_circle(
                center,
                inner_r - 3.5 * scale,
                rgb_a(COL_GOLD_DIM, 0.42 * alpha),
            )
            .thickness((0.9 * scale).max(0.8))
            .num_segments(40)
            .build();
        }

        if center_alpha > 0.005 {
            if hovered_zone.is_some() {
                draw_diamond(
                    draw,
                    center,
                    4.0 * scale,
                    rgb_a(COL_GOLD_BRIGHT, 0.80 * center_alpha),
                );
            } else {
                draw_centered_text(
                    draw,
                    ui,
                    center,
                    side.letter(),
                    rgb_a(COL_GOLD_BRIGHT, 0.85 * center_alpha),
                    center_alpha,
                );
            }
        }
    }

    // Layer 6: Native slot icons, active-slot diamond pip, and crisp compact captions.
    let mut content_min_y = pad_min[1];
    let mut content_max_y = pad_max[1];
    let half_base_icon = icon_layout.base_side * 0.5;
    for z in &prepared {
        content_min_y = content_min_y.min(z.anchor[1] - half_base_icon);
        content_max_y = content_max_y.max(z.anchor[1] + half_base_icon);
        draw_slot_content(
            draw,
            ui,
            icons,
            z.anchor,
            icon_layout.base_side,
            icon_layout.max_boosted_side,
            scale,
            z.slot,
            cfg,
            z.is_hovered,
            z.is_acting,
            z.is_selected_in_game,
            pulse,
            alpha,
        );
    }

    // Stage 2 charge progress arc, drawn after the icons so a centered single-slot icon cannot
    // hide it. It hugs the deadzone medallion, or rings a small fixed radius at the wheel center
    // when there is no medallion (single-slot pad or `center_deadzone = 0`).
    if pad_charge_locked {
        let arc_r = if inner_r > 0.0 {
            inner_r + 1.5 * scale
        } else {
            12.0 * scale
        };
        draw_arc(
            draw,
            center,
            arc_r,
            snap.active_cast_charge_progress.clamp(0.05, 1.0),
            rgba(1.0, 0.89 + 0.07 * pulse, 0.46 + 0.10 * pulse, 0.96 * alpha),
            (2.8 * scale).max(2.0),
            36,
        );
    }

    // Layer 7 & 8: Role-aware top ribbon + Elden Ring vignette banner with smart bottom-edge flip.
    let role_badge = format!("{} {}", side.letter(), cfg.state.assignments()[side].short_tag());

    // The banner names the hovered slot, else the wheel slot selected in game. Every slot of a
    // wheel is of the wheel's category.
    let hovered_slot = prepared.iter().find(|z| z.is_hovered).map(|z| z.slot);
    let banner_slot = hovered_slot.or_else(|| {
        prepared.iter().find(|z| z.is_selected_in_game).map(|z| z.slot)
    });
    let title_is_hovered = hovered_slot.is_some();

    let (title_line, sub_line, title_unusable) = match category {
        PadCategory::Spells => {
            let banner_spell = match banner_slot {
                Some(WheelSlot::Spell(s)) => Some(s),
                _ => snap
                    .attuned_spells
                    .first()
                    .filter(|s| {
                        cfg.state.lock_slot1_default_spell
                            && s.raw_slot_index as i32 == snap.active_raw_slot
                    })
                    .or_else(|| {
                        snap.attuned_spells.get(1).filter(|s| {
                            cfg.state.catalyst_heavy_casts_slot2
                                && s.raw_slot_index as i32 == snap.active_raw_slot
                        })
                    }),
            };
            let hand_hint: String = if snap.slot2_reserved
                && banner_spell.is_some_and(|s| s.compact_index == 1)
            {
                "R2".to_string()
            } else if !cfg.state.trigger_mode.casts_from_touchpad() {
                "HOVER SELECT".to_string()
            } else {
                match cfg.cast_hand {
                    CastHand::Auto => match banner_spell {
                        Some(spell) => match resolve_cast_button(
                            cfg.cast_hand,
                            side,
                            spell.school,
                            snap.diag.stance,
                            snap.diag.right_catalyst,
                            snap.diag.left_catalyst,
                        ) {
                            Some(btn) => format!("AUTO {}", btn.label()),
                            None => "NO CATALYST".to_string(),
                        },
                        None => "AUTO".to_string(),
                    },
                    _ => {
                        let school = banner_spell.map(|s| s.school).unwrap_or(SpellSchool::Other);
                        resolve_cast_button(
                            cfg.cast_hand,
                            side,
                            school,
                            snap.diag.stance,
                            snap.diag.right_catalyst,
                            snap.diag.left_catalyst,
                        )
                        .map(|b| b.label().to_string())
                        .unwrap_or_else(|| "--".to_string())
                    }
                }
            };
            let sub = if pad_charge_locked {
                format!(
                    "{role_badge}  |  {hand_hint}  |  CHARGING  |  FP {}/{}",
                    snap.current_fp, snap.max_fp
                )
            } else {
                format!(
                    "{role_badge}  |  {hand_hint}  |  FP {}/{}",
                    snap.current_fp, snap.max_fp
                )
            };
            let title = banner_spell.map(|sp| {
                if sp.fp_cost > 0 {
                    format!("{}   ({} FP)", sp.name, sp.fp_cost)
                } else {
                    sp.name.clone()
                }
            });
            let unusable = banner_spell.is_some_and(|sp| !sp.has_enough_fp);
            (title, sub, unusable)
        }
        PadCategory::Consumables => {
            let banner_item = match banner_slot {
                Some(WheelSlot::Consumable(c)) => Some(c),
                _ => snap.equipped_consumables.first().filter(|c| {
                    cfg.state.lock_slot1_default_consumable
                        && c.raw_slot_index as i32 == snap.active_quick_raw_slot
                }),
            };
            let action_hint = if banner_item.is_some_and(|it| it.is_consumable && it.quantity == 0)
            {
                "EMPTY"
            } else if banner_item.is_some_and(|it| !it.has_enough_fp) {
                "LOW FP"
            } else if !cfg.state.trigger_mode.casts_from_touchpad() {
                "HOVER SELECT"
            } else {
                "USE ITEM (X)"
            };
            let sub = format!("{role_badge}  |  {action_hint}");
            let title = banner_item.map(|it| {
                if it.is_consumable {
                    if it.quantity == 0 {
                        format!("{}   (EMPTY)", it.name)
                    } else if it.fp_cost > 0 {
                        format!("{}   (x{}, {} FP)", it.name, it.quantity, it.fp_cost)
                    } else {
                        format!("{}   (x{})", it.name, it.quantity)
                    }
                } else if it.fp_cost > 0 {
                    format!("{}   ({} FP)", it.name, it.fp_cost)
                } else {
                    it.name.clone()
                }
            });
            let unusable = banner_item.is_some_and(|it| !it.can_use);
            (title, sub, unusable)
        }
        PadCategory::Hardswaps => {
            let banner_wep = match banner_slot {
                Some(WheelSlot::Weapon { info, .. }) => Some(info),
                _ => None,
            };
            let already_in_target = banner_wep.is_some_and(|w| {
                if hardswap_target_is_right {
                    w.equipped_right_active
                } else {
                    w.equipped_left_active
                }
            });
            let hand_str = if hardswap_target_is_right { "RH" } else { "LH" };
            let action_hint = if !snap.diag.hardswap_ready {
                "UNAVAILABLE".to_string()
            } else if snap.hardswap_lockout.is_some() {
                "LOCKED".to_string()
            } else if already_in_target {
                format!("EQUIPPED {hand_str}")
            } else if cfg.state.trigger_mode == TriggerMode::HoverOnly {
                format!("SWAP {hand_str} (CLICK)")
            } else {
                format!("SWAP {hand_str}")
            };
            let sub = format!("{role_badge}  |  {action_hint}");
            let title = banner_wep.map(|w| w.name.clone());
            let unusable = !hardswap_available;
            (title, sub, unusable)
        }
    };

    let [sub_w, sub_h] = ui.calc_text_size(&sub_line);
    let ([title_w, title_h], banner_title_line_h) = {
        let _font_tok = banner_font.map(|f| ui.push_font(f));
        match title_line.as_deref() {
            Some(title) => {
                let sz = ui.calc_text_size(title);
                (sz, sz[1])
            }
            None => ([0.0, 0.0], ui.calc_text_size("Mg")[1]),
        }
    };

    let banner_w = (title_w.max(sub_w) + 64.0 * scale).max(half * 1.9);
    let titled_banner_h = banner_title_line_h + sub_h + 16.0 * scale;
    let banner_h = if title_line.is_some() {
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
        disp_w,
        disp_h,
        scale,
    );

    // Draw the compact role-aware top ribbon above the wheel when the vignette banner stays below;
    // when the vignette banner auto-flips above the wheel near the bottom screen edge, it already
    // carries the role tag in its subtitle so the top stays clean and unobstructed.
    if show_top_pad_badge && !banner_pos.placed_above {
        let [tw, th] = ui.calc_text_size(&role_badge);
        let ribbon_w = (tw + 44.0 * scale).max(110.0 * scale);
        let ribbon_h = th + 8.0 * scale;
        let ribbon_y =
            (content_min_y - ribbon_h * 0.5 - 8.0 * scale).max(ribbon_h * 0.5 + 4.0 * scale);
        let ribbon_center = [center[0], ribbon_y];
        draw_elden_ring_ribbon(draw, ribbon_center, ribbon_w, ribbon_h, scale, alpha);
        draw_centered_text(
            draw,
            ui,
            ribbon_center,
            &role_badge,
            rgb_a(COL_IVORY, 0.94 * alpha),
            alpha,
        );
    }

    let banner_center = [banner_pos.center_x, banner_pos.center_y];
    draw_elden_ring_ribbon(draw, banner_center, banner_w, banner_h, scale, alpha);

    if let Some(ref title) = title_line {
        let title_col = if title_unusable {
            rgb_a(COL_LOW_FP, 0.96 * alpha)
        } else if title_is_hovered {
            rgb_a(COL_IVORY, 0.98 * alpha)
        } else {
            rgb_a(COL_IVORY, 0.78 * alpha)
        };
        let title_y = banner_center[1] - sub_h * 0.5 - 2.0 * scale;
        {
            let _font_tok = banner_font.map(|f| ui.push_font(f));
            draw_centered_text(draw, ui, [banner_center[0], title_y], title, title_col, alpha);
        }
        let sub_y = banner_center[1] + title_h * 0.5 + 1.0 * scale;
        draw_centered_text(
            draw,
            ui,
            [banner_center[0], sub_y],
            &sub_line,
            rgb_a(COL_GOLD_MUTED, 0.86 * alpha),
            alpha,
        );
    } else {
        draw_centered_text(
            draw,
            ui,
            banner_center,
            &sub_line,
            rgb_a(COL_GOLD_MUTED, 0.86 * alpha),
            alpha,
        );
    }

    // Layer 9: Tactile thumb cursor dot + golden active pulse & Stage 2 force-gauge ring (Spells only).
    if sample.touched {
        let [tx, ty] = clamp_to_rounded_square(sample.x, sample.y, corner_ratio);
        let dot = [center[0] + tx * half, center[1] + ty * half];
        let active_press = pad.effective_clicked || pad_acting;
        let stage2_flare = category == PadCategory::Spells
            && (pad_charge_locked || pad.effective_charge_pressed);

        if category == PadCategory::Spells
            && cfg.state.trigger_mode.casts_from_touchpad()
            && cfg.state.hard_press_charge_enabled
        {
            let hover_chargeable = matches!(
                hovered_slot,
                Some(WheelSlot::Spell(sp)) if sp.chargeable && sp.has_enough_fp
            );
            if stage2_flare || hover_chargeable {
                let stage2_thresh = cfg.state.effective_charge_pressure_threshold();
                let frac = if stage2_flare {
                    1.0
                } else {
                    (sample.pressure / stage2_thresh).clamp(0.0, 1.0)
                };
                let gauge_r = (if stage2_flare { 15.5 + 2.0 * pulse } else { 14.0 }) * scale;
                draw.add_circle(dot, gauge_r, rgb_a(COL_GOLD_DIM, 0.34 * alpha))
                    .thickness((1.2 * scale).max(1.0))
                    .num_segments(24)
                    .build();
                if frac > 0.02 {
                    let arc_col = if stage2_flare {
                        rgba(1.0, 0.90 + 0.06 * pulse, 0.45 + 0.12 * pulse, 0.98 * alpha)
                    } else {
                        rgb_a(COL_GOLD_BRIGHT, (0.55 + 0.35 * frac) * alpha)
                    };
                    draw_arc(
                        draw,
                        dot,
                        gauge_r,
                        frac,
                        arc_col,
                        (if stage2_flare { 2.8 } else { 2.0 } * scale).max(1.5),
                        24,
                    );
                }
            }
        }

        if active_press {
            let glow_r = (11.5 + 3.5 * pulse) * scale;
            draw.add_circle(
                dot,
                glow_r,
                rgb_a(COL_GOLD_BRIGHT, (0.28 + 0.24 * pulse) * alpha),
            )
            .filled(true)
            .num_segments(20)
            .build();
            draw.add_circle(
                dot,
                glow_r,
                rgb_a(COL_GOLD_BRIGHT, (0.72 + 0.24 * pulse) * alpha),
            )
            .thickness((1.5 * scale).max(1.2))
            .num_segments(20)
            .build();
        }

        let core_r = (if active_press { 6.5 } else { 4.8 }) * scale;
        let dot_col = if stage2_flare {
            rgba(1.0, 0.94, 0.62, 0.98 * alpha)
        } else if active_press {
            rgb_a(COL_GOLD_BRIGHT, 0.98 * alpha)
        } else {
            rgb_a(COL_IVORY, 0.92 * alpha)
        };
        draw.add_circle(dot, core_r + 1.6 * scale, rgb_a(COL_OBSIDIAN, 0.88 * alpha))
            .filled(true)
            .num_segments(18)
            .build();
        draw.add_circle(dot, core_r, dot_col)
            .filled(true)
            .num_segments(18)
            .build();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_slot_content(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    icons: &IconTextureManager,
    anchor: [f32; 2],
    base_side: f32,
    max_boosted_side: f32,
    scale: f32,
    slot: WheelSlot<'_>,
    cfg: &ModConfig,
    is_hovered: bool,
    is_acting: bool,
    is_selected_in_game: bool,
    pulse: f32,
    alpha: f32,
) {
    if let Some(tex_id) = icons.texture_for(slot.icon_id()) {
        let usable = slot.can_use();
        let hover_boost = if is_acting {
            er_sc_core::layout::acting_icon_boost(pulse)
        } else if is_hovered {
            1.04
        } else {
            1.0
        };
        let icon_side = (base_side * hover_boost).min(max_boosted_side).max(1.0);
        let half_icon = icon_side * 0.5;
        let icon_center = anchor;
        let img_min = [icon_center[0] - half_icon, icon_center[1] - half_icon];
        let img_max = [icon_center[0] + half_icon, icon_center[1] + half_icon];

        // Soft recessed halo behind icon (warm gold glow when hovered/acting).
        let halo_col = if is_acting && usable {
            rgb_a(COL_GOLD_BRIGHT, (0.24 + 0.14 * pulse) * alpha)
        } else if is_hovered && usable {
            rgb_a(COL_GOLD_BRIGHT, 0.16 * alpha)
        } else {
            rgb_a(COL_OBSIDIAN, 0.34 * alpha)
        };
        draw.add_circle(icon_center, half_icon * 1.05, halo_col)
            .filled(true)
            .num_segments(24)
            .build();

        let tint = if !usable {
            // Clearly dimmed/desaturated look when empty or lacking FP.
            rgba(0.36, 0.34, 0.35, 0.46 * alpha)
        } else if is_acting {
            rgba(1.0, 0.96, 0.84, alpha)
        } else if is_hovered {
            rgba(1.0, 0.99, 0.95, alpha)
        } else {
            rgba(0.86, 0.84, 0.80, 0.90 * alpha)
        };

        draw.add_image(tex_id, img_min, img_max).col(tint).build();

        // Subtle golden diamond pip indicating Elden Ring's currently active D-pad slot.
        if is_selected_in_game {
            let pip_pos = [img_max[0] - 4.0 * scale, img_min[1] + 4.0 * scale];
            draw_diamond(draw, pip_pos, 5.2 * scale, rgb_a(COL_OBSIDIAN, 0.90 * alpha));
            draw_diamond(draw, pip_pos, 3.6 * scale, rgb_a(COL_GOLD_BRIGHT, 0.95 * alpha));
        }

        // Align the compact slot/cost/quantity pill flush with the icon's bottom edge so
        // North icons never hang into the transparent center deadzone or collide with banners.
        draw_slot_sub_caption(
            draw,
            ui,
            [icon_center[0], img_max[1]],
            true,
            slot,
            cfg,
            scale,
            alpha,
        );
        return;
    }

    draw_slot_label(draw, ui, anchor, slot, cfg, scale, is_hovered, alpha);
}

#[allow(clippy::too_many_arguments)]
fn draw_slot_label(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    anchor: [f32; 2],
    slot: WheelSlot<'_>,
    cfg: &ModConfig,
    scale: f32,
    is_hovered: bool,
    alpha: f32,
) {
    let short_name = abbreviate_name(slot.name(), 14);
    let name_col = if !slot.can_use() {
        rgb_a(COL_LOW_FP, 0.92 * alpha)
    } else if is_hovered {
        rgb_a(COL_IVORY, 1.0 * alpha)
    } else {
        rgb_a(COL_IVORY, 0.88 * alpha)
    };

    draw_centered_text(
        draw,
        ui,
        [anchor[0], anchor[1] - 7.0 * scale],
        &short_name,
        name_col,
        alpha,
    );

    draw_slot_sub_caption(
        draw,
        ui,
        [anchor[0], anchor[1] + 10.0 * scale],
        false,
        slot,
        cfg,
        scale,
        alpha,
    );
}

/// Draws the compact pill under a slot: `#N` badge (Show Slot Badges), FP cost / quantity /
/// `+N` (Show Cost / Qty / +Lvl), and, independent of both toggles, the `RH`/`LH` tag on a
/// weapon equipped in the opposite hand. Draws nothing when the pill would be empty.
#[allow(clippy::too_many_arguments)]
fn draw_slot_sub_caption(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    pos: [f32; 2],
    align_bottom: bool,
    slot: WheelSlot<'_>,
    cfg: &ModConfig,
    scale: f32,
    alpha: f32,
) {
    let mut sub = String::new();
    match slot {
        WheelSlot::Spell(spell) => {
            if cfg.overlay.show_slot_badges {
                sub.push_str(&format!("#{}", spell.compact_index + 1));
            }
            if cfg.overlay.show_fp_cost && spell.fp_cost > 0 {
                if !sub.is_empty() {
                    sub.push_str("  ");
                }
                sub.push_str(&format!("{} FP", spell.fp_cost));
            }
        }
        WheelSlot::Consumable(item) => {
            if cfg.overlay.show_slot_badges {
                sub.push_str(&format!("#{}", item.compact_index + 1));
            }
            if cfg.overlay.show_fp_cost {
                if item.is_consumable {
                    if !sub.is_empty() {
                        sub.push_str("  ");
                    }
                    if item.quantity == 0 {
                        sub.push('0');
                    } else {
                        sub.push_str(&format!("x{}", item.quantity));
                    }
                } else if item.fp_cost > 0 {
                    if !sub.is_empty() {
                        sub.push_str("  ");
                    }
                    sub.push_str(&format!("{} FP", item.fp_cost));
                }
            }
        }
        WheelSlot::Weapon {
            info,
            target_is_right,
            ..
        } => {
            if cfg.overlay.show_slot_badges {
                sub.push_str(&format!("#{}", info.compact_index + 1));
            }
            if cfg.overlay.show_fp_cost && info.upgrade_level > 0 {
                if !sub.is_empty() {
                    sub.push(' ');
                }
                sub.push_str(&format!("+{}", info.upgrade_level));
            }
            let opposite_tag = if target_is_right && info.equipped_left_active {
                Some("LH")
            } else if !target_is_right && info.equipped_right_active {
                Some("RH")
            } else {
                None
            };
            if let Some(tag) = opposite_tag {
                if !sub.is_empty() {
                    sub.push(' ');
                }
                sub.push_str(tag);
            }
        }
    }
    if sub.is_empty() {
        return;
    }

    let [tw, th] = ui.calc_text_size(&sub);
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
        rgb_a(COL_OBSIDIAN, 0.62 * alpha),
    )
    .filled(true)
    .rounding(2.5 * scale)
    .build();

    let sub_col = match slot {
        WheelSlot::Spell(spell) => {
            if !spell.has_enough_fp {
                rgb_a(COL_LOW_FP, 0.94 * alpha)
            } else {
                match spell.school {
                    SpellSchool::Sorcery => rgba(0.68, 0.84, 0.96, 0.90 * alpha),
                    SpellSchool::Incantation => rgb_a(COL_GOLD_BRIGHT, 0.90 * alpha),
                    SpellSchool::Other => rgb_a(COL_IVORY, 0.82 * alpha),
                }
            }
        }
        WheelSlot::Consumable(item) => {
            if !item.can_use {
                rgb_a(COL_LOW_FP, 0.94 * alpha)
            } else if !item.is_consumable && item.fp_cost > 0 {
                rgba(0.68, 0.84, 0.96, 0.90 * alpha)
            } else {
                rgb_a(COL_CONSUMABLE_BRONZE, 0.92 * alpha)
            }
        }
        WheelSlot::Weapon { available, .. } => {
            if !available {
                rgb_a(COL_LOW_FP, 0.94 * alpha)
            } else {
                rgb_a(COL_WEAPON_SILVER, 0.92 * alpha)
            }
        }
    };
    draw_centered_text(draw, ui, center, &sub, sub_col, alpha);
}

fn slice_fill_color(
    slot: WheelSlot<'_>,
    is_hovered: bool,
    is_acting: bool,
    pulse: f32,
    alpha: f32,
) -> ImColor32 {
    if is_acting {
        return rgba(
            0.46 + 0.14 * pulse,
            0.37 + 0.11 * pulse,
            0.16 + 0.05 * pulse,
            (0.76 + 0.14 * pulse) * alpha,
        );
    }
    if !slot.can_use() {
        return if is_hovered {
            rgba(0.24, 0.09, 0.09, 0.72 * alpha)
        } else {
            rgba(0.14, 0.065, 0.065, 0.58 * alpha)
        };
    }

    if is_hovered {
        return match slot {
            WheelSlot::Spell(_) => rgba(0.30, 0.24, 0.12, 0.74 * alpha),
            WheelSlot::Consumable(_) => rgba(0.24, 0.25, 0.16, 0.74 * alpha),
            WheelSlot::Weapon { .. } => rgba(0.24, 0.27, 0.31, 0.76 * alpha),
        };
    }

    match slot {
        WheelSlot::Spell(spell) => match spell.school {
            SpellSchool::Sorcery => rgba(0.075, 0.098, 0.128, 0.54 * alpha),
            SpellSchool::Incantation => rgba(0.115, 0.098, 0.068, 0.54 * alpha),
            SpellSchool::Other => rgba(0.088, 0.082, 0.074, 0.50 * alpha),
        },
        WheelSlot::Consumable(_) => rgba(0.082, 0.104, 0.084, 0.54 * alpha),
        WheelSlot::Weapon { .. } => rgba(0.088, 0.098, 0.114, 0.54 * alpha),
    }
}

fn slot_rim_color(slot: WheelSlot<'_>, alpha: f32) -> Option<ImColor32> {
    if !slot.can_use() {
        return Some(rgb_a(COL_LOW_FP, 0.65 * alpha));
    }
    match slot {
        WheelSlot::Spell(spell) => match spell.school {
            SpellSchool::Sorcery => Some(rgb_a(COL_SORCERY_RIM, alpha)),
            SpellSchool::Incantation => Some(rgb_a(COL_INCANT_RIM, alpha)),
            SpellSchool::Other => None,
        },
        WheelSlot::Consumable(_) => Some(rgb_a(COL_CONSUMABLE_RIM, alpha)),
        WheelSlot::Weapon { .. } => Some(rgb_a(COL_WEAPON_RIM, alpha)),
    }
}

fn active_rim_style(
    is_hovered: bool,
    is_casting: bool,
    is_selected_in_game: bool,
    pulse: f32,
    scale: f32,
    alpha: f32,
) -> (ImColor32, f32) {
    if is_casting {
        (
            rgba(1.0, 0.89 + 0.06 * pulse, 0.52 + 0.10 * pulse, 0.98 * alpha),
            (3.0 + 0.8 * pulse) * scale,
        )
    } else if is_hovered {
        (rgb_a(COL_GOLD_BRIGHT, 0.92 * alpha), 2.5 * scale)
    } else if is_selected_in_game {
        (rgb_a(COL_GOLD_MUTED, 0.76 * alpha), 1.8 * scale)
    } else {
        (rgb_a(COL_GOLD_DIM, 0.50 * alpha), 1.2 * scale)
    }
}

/// Draws a seamless rounded-square sector (`span_deg <= 180`), keeping the circular center
/// deadzone (`r < inner_r`) completely untouched when `inner_r > 0.5`.
fn draw_clipped_wedge(
    draw: &DrawListMut<'_>,
    center: [f32; 2],
    half: f32,
    inner_r: f32,
    span_deg: f32,
    samples: &[(f32, [f32; 2])],
    color: ImColor32,
) {
    if samples.len() < 2 {
        return;
    }
    if inner_r > 0.5 {
        let inner_pts: Vec<[f32; 2]> = samples
            .iter()
            .map(|&(a, _)| polar_point(center, inner_r, a))
            .collect();
        let outer_pts: Vec<[f32; 2]> = samples
            .iter()
            .map(|&(_, p_norm)| [center[0] + p_norm[0] * half, center[1] + p_norm[1] * half])
            .collect();
        draw_annular_strip(draw, &inner_pts, &outer_pts, false, color);
        return;
    }
    let mut pts = Vec::with_capacity(samples.len() + 1);
    if span_deg < 179.9 {
        pts.push(center);
    }
    for &(_, p_norm) in samples {
        pts.push([center[0] + p_norm[0] * half, center[1] + p_norm[1] * half]);
    }
    draw.add_polyline(pts, color).filled(true).build();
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
    let n = inner_pts.len().min(outer_pts.len());
    let col_u32 = color.to_bits();
    if n < 2 || (col_u32 >> 24) == 0 {
        return;
    }
    let quad_count = if closed { n } else { n - 1 };
    let vtx_count = n * 2;
    let idx_count = quad_count * 6;
    unsafe {
        let dl = hudhook::imgui::sys::igGetBackgroundDrawList();
        if dl.is_null() {
            return;
        }
        if ((*dl)._VtxCurrentIdx as usize) + vtx_count > hudhook::imgui::sys::ImDrawIdx::MAX as usize
        {
            return;
        }
        let mut uv = hudhook::imgui::sys::ImVec2 { x: 0.0, y: 0.0 };
        hudhook::imgui::sys::igGetFontTexUvWhitePixel(&mut uv);
        hudhook::imgui::sys::ImDrawList_PrimReserve(dl, idx_count as i32, vtx_count as i32);
        let base_idx = (*dl)._VtxCurrentIdx;
        for i in 0..n {
            hudhook::imgui::sys::ImDrawList_PrimWriteVtx(
                dl,
                hudhook::imgui::sys::ImVec2 {
                    x: inner_pts[i][0],
                    y: inner_pts[i][1],
                },
                uv,
                col_u32,
            );
            hudhook::imgui::sys::ImDrawList_PrimWriteVtx(
                dl,
                hudhook::imgui::sys::ImVec2 {
                    x: outer_pts[i][0],
                    y: outer_pts[i][1],
                },
                uv,
                col_u32,
            );
        }
        for i in 0..quad_count {
            let next = (i + 1) % n;
            let i0 = (base_idx + (i * 2) as u32) as hudhook::imgui::sys::ImDrawIdx;
            let o0 = (base_idx + (i * 2 + 1) as u32) as hudhook::imgui::sys::ImDrawIdx;
            let i1 = (base_idx + (next * 2) as u32) as hudhook::imgui::sys::ImDrawIdx;
            let o1 = (base_idx + (next * 2 + 1) as u32) as hudhook::imgui::sys::ImDrawIdx;
            hudhook::imgui::sys::ImDrawList_PrimWriteIdx(dl, i0);
            hudhook::imgui::sys::ImDrawList_PrimWriteIdx(dl, o0);
            hudhook::imgui::sys::ImDrawList_PrimWriteIdx(dl, o1);
            hudhook::imgui::sys::ImDrawList_PrimWriteIdx(dl, i0);
            hudhook::imgui::sys::ImDrawList_PrimWriteIdx(dl, o1);
            hudhook::imgui::sys::ImDrawList_PrimWriteIdx(dl, i1);
        }
    }
}

fn draw_clipped_rim(
    draw: &DrawListMut<'_>,
    center: [f32; 2],
    half: f32,
    samples: &[(f32, [f32; 2])],
    inset_px: f32,
    color: ImColor32,
    thickness: f32,
) {
    let pts: Vec<[f32; 2]> = samples
        .iter()
        .map(|&(_, p_norm)| {
            let vx = p_norm[0] * half;
            let vy = p_norm[1] * half;
            let len = (vx * vx + vy * vy).sqrt().max(1.0);
            let s = ((len - inset_px) / len).max(0.0);
            [center[0] + vx * s, center[1] + vy * s]
        })
        .collect();
    if pts.len() >= 2 {
        draw.add_polyline(pts, color).thickness(thickness).build();
    }
}

/// Draws an Elden Ring–style horizontal vignette ribbon (transparent edges fading smoothly into
/// obsidian charcoal, framed top and bottom by fading antique-gold hairlines).
fn draw_elden_ring_ribbon(
    draw: &DrawListMut<'_>,
    center: [f32; 2],
    width: f32,
    height: f32,
    scale: f32,
    alpha: f32,
) {
    let half_w = width * 0.5;
    let half_h = height * 0.5;
    let fade_w = (width * 0.24).clamp(18.0 * scale, 96.0 * scale);
    let x0 = center[0] - half_w;
    let x1 = x0 + fade_w;
    let x2 = center[0] + half_w - fade_w;
    let x3 = center[0] + half_w;
    let y0 = center[1] - half_h;
    let y1 = center[1] + half_h;

    let bg_solid = rgb_a(COL_OBSIDIAN, 0.84 * alpha);
    let bg_clear = rgb_a(COL_OBSIDIAN, 0.0);
    draw.add_rect_filled_multicolor([x0, y0], [x1, y1], bg_clear, bg_solid, bg_solid, bg_clear);
    if x2 > x1 {
        draw.add_rect([x1, y0], [x2, y1], bg_solid).filled(true).build();
    }
    draw.add_rect_filled_multicolor([x2, y0], [x3, y1], bg_solid, bg_clear, bg_clear, bg_solid);

    let line_h = (1.1 * scale).max(1.0);
    let line_solid = rgb_a(COL_GOLD_MUTED, 0.64 * alpha);
    let line_clear = rgb_a(COL_GOLD_MUTED, 0.0);
    for ly in [y0, y1 - line_h] {
        draw.add_rect_filled_multicolor(
            [x0, ly],
            [x1, ly + line_h],
            line_clear,
            line_solid,
            line_solid,
            line_clear,
        );
        if x2 > x1 {
            draw.add_rect([x1, ly], [x2, ly + line_h], line_solid)
                .filled(true)
                .build();
        }
        draw.add_rect_filled_multicolor(
            [x2, ly],
            [x3, ly + line_h],
            line_solid,
            line_clear,
            line_clear,
            line_solid,
        );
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
    [center[0] + radius * rad.sin(), center[1] - radius * rad.cos()]
}

fn draw_centered_text(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    pos: [f32; 2],
    text: &str,
    color: ImColor32,
    alpha: f32,
) {
    let [tw, th] = ui.calc_text_size(text);
    let top_left = [pos[0] - tw * 0.5, pos[1] - th * 0.5];
    draw.add_text(
        [top_left[0] + 1.2, top_left[1] + 1.2],
        rgba(0.0, 0.0, 0.0, 0.80 * alpha),
        text,
    );
    draw.add_text(top_left, color, text);
}

fn abbreviate_name(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_string();
    }
    let mut s: String = name.chars().take(max_chars.saturating_sub(1)).collect();
    s.push('.');
    s
}

fn rgb_a(rgb: [f32; 3], a: f32) -> ImColor32 {
    rgba(rgb[0], rgb[1], rgb[2], a)
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> ImColor32 {
    ImColor32::from_rgba_f32s(r, g, b, a.clamp(0.0, 1.0))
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
            base_px,
            banner_px,
            banner_idx,
            "Loaded system serif font for HUD overlay"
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
    debug!(fallback_px, "No system serif TTF found; using scaled ImGui default font");
    None
}

fn style_elden_ring_theme(ctx: &mut Context, ui_scale: f32) {
    let style = ctx.style_mut();
    style.window_rounding = 3.0;
    style.frame_rounding = 2.0;
    style.grab_rounding = 2.0;
    style.window_border_size = 1.2;
    style.frame_border_size = 0.8;

    let c = &mut style.colors;
    c[StyleColor::Text as usize] = [COL_IVORY[0], COL_IVORY[1], COL_IVORY[2], 0.96];
    c[StyleColor::TextDisabled as usize] = [0.56, 0.52, 0.44, 0.85];
    c[StyleColor::WindowBg as usize] = [0.06, 0.055, 0.048, 0.94];
    c[StyleColor::ChildBg as usize] = [0.05, 0.046, 0.040, 0.88];
    c[StyleColor::PopupBg as usize] = [0.07, 0.064, 0.055, 0.96];
    c[StyleColor::Border as usize] = [COL_GOLD_MUTED[0], COL_GOLD_MUTED[1], COL_GOLD_MUTED[2], 0.58];
    c[StyleColor::FrameBg as usize] = [0.12, 0.11, 0.095, 0.88];
    c[StyleColor::FrameBgHovered as usize] = [0.20, 0.175, 0.13, 0.92];
    c[StyleColor::FrameBgActive as usize] = [0.28, 0.23, 0.14, 0.96];
    c[StyleColor::TitleBg as usize] = [0.08, 0.072, 0.06, 0.96];
    c[StyleColor::TitleBgActive as usize] = [0.14, 0.12, 0.085, 0.98];
    c[StyleColor::CheckMark as usize] = [COL_GOLD_BRIGHT[0], COL_GOLD_BRIGHT[1], COL_GOLD_BRIGHT[2], 1.0];
    c[StyleColor::SliderGrab as usize] = [COL_GOLD_MUTED[0], COL_GOLD_MUTED[1], COL_GOLD_MUTED[2], 0.92];
    c[StyleColor::SliderGrabActive as usize] = [COL_GOLD_BRIGHT[0], COL_GOLD_BRIGHT[1], COL_GOLD_BRIGHT[2], 1.0];
    c[StyleColor::Button as usize] = [0.16, 0.14, 0.105, 0.90];
    c[StyleColor::ButtonHovered as usize] = [0.28, 0.23, 0.14, 0.96];
    c[StyleColor::ButtonActive as usize] = [0.36, 0.29, 0.16, 1.0];
    c[StyleColor::Header as usize] = [0.18, 0.155, 0.11, 0.86];
    c[StyleColor::HeaderHovered as usize] = [0.28, 0.23, 0.14, 0.94];
    c[StyleColor::HeaderActive as usize] = [0.35, 0.28, 0.16, 0.98];
    c[StyleColor::Separator as usize] = [COL_GOLD_DIM[0], COL_GOLD_DIM[1], COL_GOLD_DIM[2], 0.55];

    style.scale_all_sizes(ui_scale);
}
