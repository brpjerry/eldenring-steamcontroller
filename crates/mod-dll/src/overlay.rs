//! DirectX 12 ImGui radial / grid spell wheel overlay and F9 settings window.

use std::f32::consts::PI;
use std::sync::Arc;
use std::time::Duration;

use er_sc_core::{
    CastHand, PadLayout, PadSample, PadSide, PadSplitOrder, PadZoneSpec, TriggerMode,
    ZoneGeometry, layout_zones, resolve_cast_button, spell_index_for_zone,
};
use hudhook::ImguiRenderLoop;
use hudhook::imgui::{Condition, Context, DrawListMut, ImColor32, TreeNodeFlags, Ui};
use tracing::{info, warn};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::config::ModConfig;
use crate::spells::{AttunedSpellInfo, SpellSchool};
use crate::state::{HudSnapshot, SharedState};

pub struct SpellWheelOverlay {
    shared: Arc<SharedState>,
    prev_toggle_down: bool,
    save_status: Option<String>,
}

impl SpellWheelOverlay {
    pub fn new(shared: Arc<SharedState>) -> Self {
        Self {
            shared,
            prev_toggle_down: false,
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
            if foreground_pid == std::process::id()
                && let Ok(mut open) = self.shared.settings_open.lock()
            {
                *open = !*open;
                info!(settings_open = *open, "Toggled Steam Controller spell settings UI");
            }
        }
        self.prev_toggle_down = down;
    }
}

impl ImguiRenderLoop for SpellWheelOverlay {
    fn initialize(&mut self, ctx: &mut Context, _render_context: &mut dyn hudhook::RenderContext) {
        ctx.set_ini_filename(None);
        style_elden_ring_theme(ctx);
    }

    fn render(&mut self, ui: &mut Ui) {
        let mut cfg = match self.shared.config.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };

        self.poll_settings_hotkey(cfg.settings_toggle_vk);

        let snap = match self.shared.hud.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };

        let mut settings_open = self
            .shared
            .settings_open
            .lock()
            .map(|g| *g)
            .unwrap_or(false);

        if cfg.overlay.enabled && (snap.in_game || settings_open) {
            self.render_pad_wheels(ui, &cfg, &snap, settings_open);
        }

        if settings_open {
            let mut config_dirty = false;
            self.render_settings_window(
                ui,
                &mut cfg,
                &snap,
                &mut settings_open,
                &mut config_dirty,
            );

            if config_dirty
                && let Ok(mut guard) = self.shared.config.lock()
            {
                *guard = cfg;
            }
            if let Ok(mut guard) = self.shared.settings_open.lock() {
                *guard = settings_open;
            }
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
        let scale = (disp_h / 1080.0).clamp(0.65, 2.5);
        let radius = cfg.overlay.wheel_radius_px * scale;
        let fade_dur = Duration::from_millis(cfg.overlay.fade_out_ms.max(1) as u64);

        let draw_list = ui.get_background_draw_list();

        if cfg.right_pad_layout != PadLayout::Disabled {
            let alpha = compute_pad_alpha(
                snap.right_sample.touched,
                snap.last_right_touch,
                fade_dur,
                cfg.overlay.always_show || force_preview,
                cfg.overlay.opacity,
            );
            if alpha > 0.01 {
                let center = [
                    disp_w * cfg.overlay.right_anchor_x,
                    disp_h * cfg.overlay.right_anchor_y,
                ];
                draw_pad_overlay(
                    &draw_list,
                    ui,
                    PadSide::Right,
                    cfg.right_pad_layout,
                    cfg,
                    snap,
                    center,
                    radius,
                    alpha,
                );
            }
        }

        if cfg.left_pad_layout != PadLayout::Disabled {
            let alpha = compute_pad_alpha(
                snap.left_sample.touched,
                snap.last_left_touch,
                fade_dur,
                cfg.overlay.always_show || force_preview,
                cfg.overlay.opacity,
            );
            if alpha > 0.01 {
                let center = [
                    disp_w * cfg.overlay.left_anchor_x,
                    disp_h * cfg.overlay.left_anchor_y,
                ];
                draw_pad_overlay(
                    &draw_list,
                    ui,
                    PadSide::Left,
                    cfg.left_pad_layout,
                    cfg,
                    snap,
                    center,
                    radius,
                    alpha,
                );
            }
        }
    }

    fn render_settings_window(
        &mut self,
        ui: &Ui,
        cfg: &mut ModConfig,
        snap: &HudSnapshot,
        settings_open: &mut bool,
        dirty: &mut bool,
    ) {
        ui.window("Steam Controller Spells")
            .opened(settings_open)
            .size([440.0, 580.0], Condition::FirstUseEver)
            .position([40.0, 40.0], Condition::FirstUseEver)
            .build(|| {
                let status_col = if snap.controller_connected {
                    [0.35, 0.90, 0.45, 1.0]
                } else if snap.hid_attached {
                    [0.95, 0.80, 0.30, 1.0]
                } else {
                    [0.95, 0.35, 0.30, 1.0]
                };
                let status_text = if snap.controller_connected {
                    format!(
                        "HID: {} ({} iface) | Steam Controller: Active",
                        snap.diag.hid_backend, snap.diag.hid_open_devices
                    )
                } else if snap.hid_attached {
                    format!(
                        "HID: {} ({} iface) | Waiting for controller state...",
                        snap.diag.hid_backend, snap.diag.hid_open_devices
                    )
                } else {
                    format!("HID: {} (no Steam Controller open)", snap.diag.hid_backend)
                };
                ui.text_colored(status_col, status_text);
                ui.separator();

                if let Some(_combo) = ui.begin_combo("Cast Hand", cfg.cast_hand.label()) {
                    for hand in CastHand::ALL {
                        let selected = cfg.cast_hand == hand;
                        if ui.selectable_config(hand.label()).selected(selected).build() {
                            cfg.cast_hand = hand;
                            *dirty = true;
                        }
                    }
                }

                if let Some(_combo) = ui.begin_combo("Trigger Mode", cfg.trigger_mode.label()) {
                    for mode in TriggerMode::ALL {
                        let selected = cfg.trigger_mode == mode;
                        if ui.selectable_config(mode.label()).selected(selected).build() {
                            cfg.trigger_mode = mode;
                            *dirty = true;
                        }
                    }
                }

                if let Some(_combo) = ui.begin_combo("Right Pad", cfg.right_pad_layout.label()) {
                    for layout in PadLayout::ALL {
                        let selected = cfg.right_pad_layout == layout;
                        if ui
                            .selectable_config(layout.label())
                            .selected(selected)
                            .build()
                        {
                            cfg.right_pad_layout = layout;
                            *dirty = true;
                        }
                    }
                }

                if let Some(_combo) = ui.begin_combo("Left Pad", cfg.left_pad_layout.label()) {
                    for layout in PadLayout::ALL {
                        let selected = cfg.left_pad_layout == layout;
                        if ui
                            .selectable_config(layout.label())
                            .selected(selected)
                            .build()
                        {
                            cfg.left_pad_layout = layout;
                            *dirty = true;
                        }
                    }
                }

                if let Some(_combo) = ui.begin_combo("Slot Split", cfg.split_order.label()) {
                    for order in PadSplitOrder::ALL {
                        let selected = cfg.split_order == order;
                        if ui
                            .selectable_config(order.label())
                            .selected(selected)
                            .build()
                        {
                            cfg.split_order = order;
                            *dirty = true;
                        }
                    }
                }

                ui.separator();
                ui.text("Touchpad Tuning");
                if ui
                    .slider_config("Center Deadzone", 0.08, 0.55)
                    .display_format("%.2f")
                    .build(&mut cfg.center_deadzone)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Angle Hysteresis (deg)", 0.0, 15.0)
                    .display_format("%.1f")
                    .build(&mut cfg.hysteresis_deg)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Soft-Press Threshold", 0.0, 1.0)
                    .display_format("%.2f (0=click bit)")
                    .build(&mut cfg.pressure_click_threshold)
                {
                    *dirty = true;
                }

                ui.separator();
                ui.text("Overlay");
                if ui.checkbox("Enable Overlay", &mut cfg.overlay.enabled) {
                    *dirty = true;
                }
                ui.same_line();
                if ui.checkbox("Always Show", &mut cfg.overlay.always_show) {
                    *dirty = true;
                }
                if ui.checkbox("Show FP Cost", &mut cfg.overlay.show_fp_cost) {
                    *dirty = true;
                }
                ui.same_line();
                if ui.checkbox("Show Slot Badges", &mut cfg.overlay.show_slot_badges) {
                    *dirty = true;
                }
                if ui
                    .slider_config("Wheel Radius (1080p px)", 95.0, 260.0)
                    .display_format("%.0f")
                    .build(&mut cfg.overlay.wheel_radius_px)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Opacity", 0.25, 1.0)
                    .display_format("%.2f")
                    .build(&mut cfg.overlay.opacity)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Right Anchor X", 0.10, 0.90)
                    .display_format("%.2f")
                    .build(&mut cfg.overlay.right_anchor_x)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Right Anchor Y", 0.15, 0.85)
                    .display_format("%.2f")
                    .build(&mut cfg.overlay.right_anchor_y)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Left Anchor X", 0.10, 0.90)
                    .display_format("%.2f")
                    .build(&mut cfg.overlay.left_anchor_x)
                {
                    *dirty = true;
                }
                if ui
                    .slider_config("Left Anchor Y", 0.15, 0.85)
                    .display_format("%.2f")
                    .build(&mut cfg.overlay.left_anchor_y)
                {
                    *dirty = true;
                }

                ui.separator();
                if ui.button("Save Config (TOML)") {
                    match cfg.save(&self.shared.config_path) {
                        Ok(()) => {
                            self.save_status = Some(format!(
                                "Saved to {}",
                                self.shared.config_path.display()
                            ));
                        }
                        Err(e) => {
                            warn!("Failed saving config: {e}");
                            self.save_status = Some(format!("Save error: {e}"));
                        }
                    }
                }
                ui.same_line();
                if ui.button("Reset Defaults") {
                    *cfg = ModConfig::default();
                    *dirty = true;
                }
                if let Some(ref msg) = self.save_status {
                    ui.text_wrapped(msg);
                }

                ui.separator();
                if ui.collapsing_header("Live Diagnostics & Attuned Spells", TreeNodeFlags::empty()) {
                    ui.text(format!(
                        "In-Game: {} | Polling: {} | HID Reports: {}",
                        snap.diag.in_game, snap.diag.allow_polling, snap.diag.hid_reports_rx
                    ));
                    ui.text(format!(
                        "HID Backend: {} | Open: {} | Last Report ID: {:?}",
                        snap.diag.hid_backend,
                        snap.diag.hid_open_devices,
                        snap.diag.hid_last_report_id.map(|id| format!("0x{id:02x}")),
                    ));
                    if let Some(ref err) = snap.diag.hid_last_error {
                        ui.text_colored([0.95, 0.45, 0.40, 1.0], format!("Last HID Err: {err}"));
                    }
                    ui.text(format!(
                        "FP: {}/{} | Memory Slots: {} | Active Raw Slot: {}",
                        snap.current_fp, snap.max_fp, snap.unlocked_magic_slots, snap.active_raw_slot
                    ));
                    ui.text(format!(
                        "R Pad: t={} c={} ({:+.2},{:+.2}) p={:.2} z={:?}",
                        snap.right_sample.touched as u8,
                        snap.right_sample.clicked as u8,
                        snap.right_sample.x,
                        snap.right_sample.y,
                        snap.right_sample.pressure,
                        snap.right_hovered_zone,
                    ));
                    ui.text(format!(
                        "L Pad: t={} c={} ({:+.2},{:+.2}) p={:.2} z={:?}",
                        snap.left_sample.touched as u8,
                        snap.left_sample.clicked as u8,
                        snap.left_sample.x,
                        snap.left_sample.y,
                        snap.left_sample.pressure,
                        snap.left_hovered_zone,
                    ));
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
                    ui.text(format!(
                        "Virtual Input Idx: R1={:?} R2={:?} L1={:?} L2={:?}",
                        snap.diag.attack_vidx,
                        snap.diag.strong_attack_vidx,
                        snap.diag.guard_vidx,
                        snap.diag.skill_vidx,
                    ));
                    ui.text(format!("Last Cast: {}", snap.diag.last_cast_summary));

                    ui.separator();
                    for spell in &snap.attuned_spells {
                        let school_tag = match spell.school {
                            SpellSchool::Sorcery => "Sor",
                            SpellSchool::Incantation => "Inc",
                            SpellSchool::Other => "Mag",
                        };
                        let label = format!(
                            "#{:02} [raw {}] {} ({}, {} FP)",
                            spell.compact_index + 1,
                            spell.raw_slot_index,
                            spell.name,
                            school_tag,
                            spell.fp_cost
                        );
                        ui.text(label);
                        ui.same_line();
                        if ui.small_button(format!("Cast##{}", spell.compact_index))
                            && let Ok(mut m) = self.shared.manual_test_cast.lock()
                        {
                            *m = Some(spell.compact_index);
                        }
                    }
                }
            });
    }
}

fn compute_pad_alpha(
    currently_touched: bool,
    last_touch: Option<std::time::Instant>,
    fade_dur: Duration,
    always_show: bool,
    base_opacity: f32,
) -> f32 {
    if always_show || currently_touched {
        return base_opacity;
    }
    let Some(t) = last_touch else {
        return 0.0;
    };
    let elapsed = t.elapsed();
    if elapsed >= fade_dur {
        0.0
    } else {
        let frac = 1.0 - (elapsed.as_secs_f32() / fade_dur.as_secs_f32());
        (frac * base_opacity).clamp(0.0, 1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pad_overlay(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    side: PadSide,
    layout: PadLayout,
    cfg: &ModConfig,
    snap: &HudSnapshot,
    center: [f32; 2],
    radius: f32,
    alpha: f32,
) {
    let sample = match side {
        PadSide::Left => snap.left_sample,
        PadSide::Right => snap.right_sample,
    };
    let hovered_zone = match side {
        PadSide::Left => snap.left_hovered_zone,
        PadSide::Right => snap.right_hovered_zone,
    };

    let zones = layout_zones(layout);

    if layout.is_grid() {
        draw_grid_overlay(
            draw,
            ui,
            side,
            layout,
            &zones,
            cfg,
            snap,
            sample,
            hovered_zone,
            center,
            radius,
            alpha,
        );
    } else {
        draw_radial_overlay(
            draw,
            ui,
            side,
            layout,
            &zones,
            cfg,
            snap,
            sample,
            hovered_zone,
            center,
            radius,
            alpha,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_radial_overlay(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    side: PadSide,
    layout: PadLayout,
    zones: &[PadZoneSpec],
    cfg: &ModConfig,
    snap: &HudSnapshot,
    sample: PadSample,
    hovered_zone: Option<usize>,
    center: [f32; 2],
    radius: f32,
    alpha: f32,
) {
    let inner_r = radius * cfg.center_deadzone.clamp(0.05, 0.75);

    draw.add_circle(center, radius + 6.0, rgba(0.06, 0.055, 0.05, 0.80 * alpha))
        .filled(true)
        .num_segments(64)
        .build();

    for spec in zones {
        let spell_idx = spell_index_for_zone(
            side,
            spec.zone_index,
            cfg.left_pad_layout,
            cfg.right_pad_layout,
            cfg.split_order,
        );
        let spell = spell_idx.and_then(|i| snap.attuned_spells.get(i));
        let is_hovered = hovered_zone == Some(spec.zone_index);
        let is_casting = snap
            .active_cast
            .is_some_and(|(p, si)| p == side && spell_idx == Some(si));
        let is_selected_in_game =
            spell.is_some_and(|s| s.raw_slot_index as i32 == snap.active_raw_slot);

        match spec.geometry {
            ZoneGeometry::Wedge {
                center_deg,
                span_deg,
            } => {
                let start_deg = center_deg - span_deg * 0.5;
                let end_deg = center_deg + span_deg * 0.5;

                let fill_col = slice_fill_color(spell, is_hovered, is_casting, alpha);
                draw_annular_wedge(
                    draw,
                    center,
                    inner_r + 2.0,
                    radius,
                    start_deg,
                    end_deg,
                    fill_col,
                );

                let p0 = polar_point(center, inner_r + 2.0, start_deg);
                let p1 = polar_point(center, radius, start_deg);
                draw.add_line(p0, p1, rgba(0.72, 0.60, 0.36, 0.42 * alpha))
                    .thickness(1.2)
                    .build();

                if is_hovered || is_selected_in_game || is_casting {
                    let rim_col = if is_casting {
                        rgba(1.0, 0.88, 0.45, 0.98 * alpha)
                    } else if is_hovered {
                        rgba(0.95, 0.80, 0.42, 0.92 * alpha)
                    } else {
                        rgba(0.80, 0.68, 0.38, 0.65 * alpha)
                    };
                    draw_arc_outline(
                        draw,
                        center,
                        radius - 1.5,
                        start_deg + 1.5,
                        end_deg - 1.5,
                        rim_col,
                        if is_hovered || is_casting { 3.0 } else { 1.8 },
                    );
                }

                let label_r = inner_r + (radius - inner_r) * 0.58;
                let anchor = polar_point(center, label_r, center_deg);
                draw_spell_label(
                    draw,
                    ui,
                    anchor,
                    spell,
                    spell_idx,
                    spec.short_dir,
                    cfg,
                    is_hovered,
                    alpha,
                );
            }
            ZoneGeometry::Center => {
                let fill_col = slice_fill_color(spell, is_hovered, is_casting, alpha);
                draw.add_circle(center, inner_r, fill_col)
                    .filled(true)
                    .num_segments(36)
                    .build();
                draw_spell_label(
                    draw,
                    ui,
                    center,
                    spell,
                    spell_idx,
                    "C",
                    cfg,
                    is_hovered,
                    alpha,
                );
            }
            ZoneGeometry::GridCell { .. } => {}
        }
    }

    if !layout.has_center_slot() {
        let dead_fill = if sample.touched && hovered_zone.is_none() {
            rgba(0.18, 0.16, 0.13, 0.92 * alpha)
        } else {
            rgba(0.08, 0.075, 0.07, 0.92 * alpha)
        };
        draw.add_circle(center, inner_r, dead_fill)
            .filled(true)
            .num_segments(36)
            .build();
        draw.add_circle(center, inner_r, rgba(0.75, 0.62, 0.36, 0.65 * alpha))
            .thickness(1.5)
            .num_segments(36)
            .build();

        let hovered_spell = hovered_zone
            .and_then(|z| {
                spell_index_for_zone(
                    side,
                    z,
                    cfg.left_pad_layout,
                    cfg.right_pad_layout,
                    cfg.split_order,
                )
            })
            .and_then(|idx| snap.attuned_spells.get(idx));

        let center_text = if let Some(sp) = hovered_spell {
            abbreviate_name(&sp.name, 13)
        } else {
            match side {
                PadSide::Right => "R PAD".to_string(),
                PadSide::Left => "L PAD".to_string(),
            }
        };
        draw_centered_text(
            draw,
            ui,
            center,
            &center_text,
            rgba(0.95, 0.88, 0.72, 0.92 * alpha),
        );
    }

    draw.add_circle(center, radius, rgba(0.78, 0.65, 0.38, 0.75 * alpha))
        .thickness(2.0)
        .num_segments(64)
        .build();

    if sample.touched {
        let effective_clicked = match side {
            PadSide::Left => snap.left_effective_clicked,
            PadSide::Right => snap.right_effective_clicked,
        };
        let cursor_scale = radius / sample.radius().max(1.0);
        let dot = [
            center[0] + sample.x * cursor_scale,
            center[1] + sample.y * cursor_scale,
        ];
        let dot_col = if effective_clicked {
            rgba(1.0, 0.90, 0.45, 1.0 * alpha)
        } else {
            rgba(0.95, 0.95, 0.95, 0.92 * alpha)
        };
        draw.add_circle(dot, if effective_clicked { 7.5 } else { 5.5 }, dot_col)
            .filled(true)
            .num_segments(16)
            .build();
        draw.add_circle(dot, 8.5, rgba(0.1, 0.08, 0.06, 0.85 * alpha))
            .thickness(1.5)
            .num_segments(16)
            .build();
    }

    let hovered_spell_info = match side {
        PadSide::Left => snap.left_hovered_spell,
        PadSide::Right => snap.right_hovered_spell,
    }
    .and_then(|i| snap.attuned_spells.get(i));

    let hand_hint: String = match cfg.cast_hand {
        CastHand::Auto => match hovered_spell_info {
            Some(spell) => match resolve_cast_button(
                cfg.cast_hand,
                side,
                spell.school,
                snap.diag.stance,
                snap.diag.right_catalyst,
                snap.diag.left_catalyst,
            ) {
                Some(btn) => format!("AUTO:{}", btn.label()),
                None => "AUTO:--".to_string(),
            },
            None => "AUTO".to_string(),
        },
        _ => {
            let school = hovered_spell_info
                .map(|s| s.school)
                .unwrap_or(SpellSchool::Other);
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
    };
    let footer = format!(
        "{} Pad [{}]  FP {}/{}",
        match side {
            PadSide::Right => "Right",
            PadSide::Left => "Left",
        },
        hand_hint,
        snap.current_fp,
        snap.max_fp
    );
    draw_centered_text(
        draw,
        ui,
        [center[0], center[1] + radius + 16.0],
        &footer,
        rgba(0.86, 0.78, 0.60, 0.88 * alpha),
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_grid_overlay(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    side: PadSide,
    _layout: PadLayout,
    zones: &[PadZoneSpec],
    cfg: &ModConfig,
    snap: &HudSnapshot,
    sample: PadSample,
    hovered_zone: Option<usize>,
    center: [f32; 2],
    radius: f32,
    alpha: f32,
) {
    let side_len = radius * 1.9;
    let cell = side_len / 3.0;
    let origin = [center[0] - side_len * 0.5, center[1] - side_len * 0.5];

    draw.add_rect(
        [origin[0] - 5.0, origin[1] - 5.0],
        [origin[0] + side_len + 5.0, origin[1] + side_len + 5.0],
        rgba(0.06, 0.055, 0.05, 0.82 * alpha),
    )
    .filled(true)
    .rounding(8.0)
    .build();

    for spec in zones {
        let ZoneGeometry::GridCell { col, row } = spec.geometry else {
            continue;
        };
        let spell_idx = spell_index_for_zone(
            side,
            spec.zone_index,
            cfg.left_pad_layout,
            cfg.right_pad_layout,
            cfg.split_order,
        );
        let spell = spell_idx.and_then(|i| snap.attuned_spells.get(i));
        let is_hovered = hovered_zone == Some(spec.zone_index);
        let is_casting = snap
            .active_cast
            .is_some_and(|(p, si)| p == side && spell_idx == Some(si));

        let p0 = [
            origin[0] + col as f32 * cell + 3.0,
            origin[1] + row as f32 * cell + 3.0,
        ];
        let p1 = [
            origin[0] + (col + 1) as f32 * cell - 3.0,
            origin[1] + (row + 1) as f32 * cell - 3.0,
        ];

        draw.add_rect(p0, p1, slice_fill_color(spell, is_hovered, is_casting, alpha))
            .filled(true)
            .rounding(5.0)
            .build();
        draw.add_rect(
            p0,
            p1,
            if is_hovered || is_casting {
                rgba(0.98, 0.84, 0.44, 0.95 * alpha)
            } else {
                rgba(0.72, 0.60, 0.36, 0.48 * alpha)
            },
        )
        .thickness(if is_hovered || is_casting { 2.4 } else { 1.1 })
        .rounding(5.0)
        .build();

        let cell_center = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
        draw_spell_label(
            draw,
            ui,
            cell_center,
            spell,
            spell_idx,
            spec.short_dir,
            cfg,
            is_hovered,
            alpha,
        );
    }

    if sample.touched {
        let dot = [
            center[0] + sample.x * (side_len * 0.5),
            center[1] + sample.y * (side_len * 0.5),
        ];
        draw.add_circle(dot, 5.5, rgba(1.0, 0.92, 0.55, 0.95 * alpha))
            .filled(true)
            .num_segments(16)
            .build();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_spell_label(
    draw: &DrawListMut<'_>,
    ui: &Ui,
    anchor: [f32; 2],
    spell: Option<&AttunedSpellInfo>,
    spell_idx: Option<usize>,
    short_dir: &str,
    cfg: &ModConfig,
    is_hovered: bool,
    alpha: f32,
) {
    let Some(spell) = spell else {
        let empty = match spell_idx {
            Some(i) => format!("{} ({})", short_dir, i + 1),
            None => short_dir.to_string(),
        };
        draw_centered_text(draw, ui, anchor, &empty, rgba(0.48, 0.45, 0.40, 0.55 * alpha));
        return;
    };

    let short_name = abbreviate_name(&spell.name, 14);
    let name_col = if !spell.has_enough_fp {
        rgba(0.95, 0.42, 0.38, 0.92 * alpha)
    } else if is_hovered {
        rgba(1.0, 0.97, 0.86, 1.0 * alpha)
    } else {
        rgba(0.92, 0.88, 0.78, 0.92 * alpha)
    };

    draw_centered_text(draw, ui, [anchor[0], anchor[1] - 7.0], &short_name, name_col);

    if cfg.overlay.show_fp_cost || cfg.overlay.show_slot_badges {
        let mut sub = String::new();
        if cfg.overlay.show_slot_badges {
            sub.push_str(&format!("#{}", spell.compact_index + 1));
        }
        if cfg.overlay.show_fp_cost && spell.fp_cost > 0 {
            if !sub.is_empty() {
                sub.push(' ');
            }
            sub.push_str(&format!("{}FP", spell.fp_cost));
        }
        let sub_col = match spell.school {
            SpellSchool::Sorcery => rgba(0.55, 0.82, 1.0, 0.88 * alpha),
            SpellSchool::Incantation => rgba(0.98, 0.84, 0.48, 0.88 * alpha),
            SpellSchool::Other => rgba(0.78, 0.75, 0.70, 0.80 * alpha),
        };
        draw_centered_text(draw, ui, [anchor[0], anchor[1] + 9.0], &sub, sub_col);
    }
}

fn slice_fill_color(
    spell: Option<&AttunedSpellInfo>,
    is_hovered: bool,
    is_casting: bool,
    alpha: f32,
) -> ImColor32 {
    if is_casting {
        return rgba(0.66, 0.52, 0.20, 0.85 * alpha);
    }
    let Some(spell) = spell else {
        return if is_hovered {
            rgba(0.18, 0.17, 0.15, 0.55 * alpha)
        } else {
            rgba(0.10, 0.095, 0.085, 0.45 * alpha)
        };
    };

    if !spell.has_enough_fp {
        return if is_hovered {
            rgba(0.38, 0.14, 0.13, 0.78 * alpha)
        } else {
            rgba(0.22, 0.09, 0.09, 0.55 * alpha)
        };
    }

    match (spell.school, is_hovered) {
        (SpellSchool::Sorcery, true) => rgba(0.16, 0.34, 0.50, 0.85 * alpha),
        (SpellSchool::Sorcery, false) => rgba(0.10, 0.18, 0.28, 0.58 * alpha),
        (SpellSchool::Incantation, true) => rgba(0.46, 0.36, 0.14, 0.85 * alpha),
        (SpellSchool::Incantation, false) => rgba(0.24, 0.19, 0.09, 0.58 * alpha),
        (SpellSchool::Other, true) => rgba(0.32, 0.30, 0.26, 0.80 * alpha),
        (SpellSchool::Other, false) => rgba(0.15, 0.14, 0.12, 0.55 * alpha),
    }
}

fn draw_annular_wedge(
    draw: &DrawListMut<'_>,
    center: [f32; 2],
    inner_r: f32,
    outer_r: f32,
    start_deg: f32,
    end_deg: f32,
    color: ImColor32,
) {
    const STEPS: usize = 8;
    for i in 0..STEPS {
        let t0 = i as f32 / STEPS as f32;
        let t1 = (i + 1) as f32 / STEPS as f32;
        let a0 = start_deg + (end_deg - start_deg) * t0;
        let a1 = start_deg + (end_deg - start_deg) * t1;

        let pts = [
            polar_point(center, inner_r, a0),
            polar_point(center, outer_r, a0),
            polar_point(center, outer_r, a1),
            polar_point(center, inner_r, a1),
        ];
        draw.add_polyline(pts.to_vec(), color)
            .filled(true)
            .build();
    }
}

fn draw_arc_outline(
    draw: &DrawListMut<'_>,
    center: [f32; 2],
    radius: f32,
    start_deg: f32,
    end_deg: f32,
    color: ImColor32,
    thickness: f32,
) {
    const STEPS: usize = 10;
    let pts: Vec<[f32; 2]> = (0..=STEPS)
        .map(|i| {
            let t = i as f32 / STEPS as f32;
            polar_point(center, radius, start_deg + (end_deg - start_deg) * t)
        })
        .collect();
    draw.add_polyline(pts, color)
        .thickness(thickness)
        .build();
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
) {
    let [tw, th] = ui.calc_text_size(text);
    let top_left = [pos[0] - tw * 0.5, pos[1] - th * 0.5];
    draw.add_text(
        [top_left[0] + 1.0, top_left[1] + 1.0],
        rgba(0.0, 0.0, 0.0, 0.78),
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

fn rgba(r: f32, g: f32, b: f32, a: f32) -> ImColor32 {
    ImColor32::from_rgba_f32s(r, g, b, a.clamp(0.0, 1.0))
}

fn style_elden_ring_theme(ctx: &mut Context) {
    let style = ctx.style_mut();
    style.window_rounding = 6.0;
    style.frame_rounding = 4.0;
    style.grab_rounding = 4.0;
    style.window_border_size = 1.2;
}
