//! Stateful touchpad-to-spell-cast machine shared across tests and the mod DLL.

use crate::layout::{PadLayout, PadSide, PadSplitOrder, TriggerMode, resolve_zone, spell_index_for_zone};
use crate::packet::{PadSample, TouchpadPacket};

#[derive(Debug, Clone, Copy)]
pub struct StateConfig {
    pub left_layout: PadLayout,
    pub right_layout: PadLayout,
    pub split_order: PadSplitOrder,
    pub trigger_mode: TriggerMode,
    pub center_deadzone: f32,
    pub hysteresis_deg: f32,
    /// Optional pressure threshold (0.0 = disabled, use hardware click bit only).
    /// When > 0.0, pressing harder than this also counts as a click.
    pub pressure_click_threshold: f32,
    /// Minimum number of game ticks to hold the injected cast input after triggering.
    pub min_cast_pulse_frames: u8,
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            left_layout: PadLayout::Radial4,
            right_layout: PadLayout::Radial8,
            split_order: PadSplitOrder::RightFirst,
            trigger_mode: TriggerMode::Click,
            center_deadzone: 0.24,
            hysteresis_deg: 6.0,
            pressure_click_threshold: 0.0,
            min_cast_pulse_frames: 4,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PadRuntimeState {
    pub sample: PadSample,
    pub hovered_zone: Option<usize>,
    pub hovered_spell_index: Option<usize>,
    pub effective_clicked: bool,
    prev_touched: bool,
    prev_clicked: bool,
    /// Prevents repeated TouchImmediate casts without releasing or moving to another zone.
    last_immediate_zone: Option<usize>,
}

/// Active cast command emitted by [`CastStateMachine::step`] on each game frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CastIntent {
    /// Which pad triggered this cast (used by `CastHand::PerPad`).
    pub source_pad: PadSide,
    /// Compacted spell index (`0..num_attuned_spells`).
    pub spell_index: usize,
    /// True on the very first frame of a new cast request.
    pub is_new_press: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastAction {
    /// No cast input should be injected this frame.
    None,
    /// Inject cast button for `intent` on this frame.
    Inject(CastIntent),
}

#[derive(Debug, Default)]
pub struct CastStateMachine {
    pub left: PadRuntimeState,
    pub right: PadRuntimeState,
    active_cast: Option<ActiveCast>,
    /// Enforces a 1-frame unpressed gap before starting a brand-new cast while another was held,
    /// guaranteeing a clean rising edge in `CSChrActionRequestModule::new_action_presses`.
    pending_cast: Option<(PadSide, usize, bool)>,
}

#[derive(Debug, Clone, Copy)]
struct ActiveCast {
    source_pad: PadSide,
    spell_index: usize,
    remaining_min_frames: u8,
    hold_while_clicked: bool,
    emitted_first_frame: bool,
}

impl CastStateMachine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets transient cast state (e.g., when menus open or controller disconnects).
    pub fn cancel_active_cast(&mut self) {
        self.active_cast = None;
        self.pending_cast = None;
    }

    /// Advances the state machine by one game tick given the latest touchpad packet
    /// and the current count of attuned spells.
    pub fn step(
        &mut self,
        packet: &TouchpadPacket,
        cfg: &StateConfig,
        attuned_spell_count: usize,
    ) -> CastAction {
        if !packet.connected {
            self.left = PadRuntimeState::default();
            self.right = PadRuntimeState::default();
            self.cancel_active_cast();
            return CastAction::None;
        }

        let right_trigger = Self::update_pad(
            &mut self.right,
            PadSide::Right,
            packet.right,
            cfg.right_layout,
            cfg,
            attuned_spell_count,
        );
        let left_trigger = Self::update_pad(
            &mut self.left,
            PadSide::Left,
            packet.left,
            cfg.left_layout,
            cfg,
            attuned_spell_count,
        );

        // Right pad wins tie-breaks if both somehow trigger on the exact same frame.
        let new_trigger = right_trigger.or(left_trigger);

        if let Some((pad, spell_index, hold_while_clicked)) = new_trigger {
            if self.active_cast.is_some() {
                // Release for 1 frame so the game sees a clean rising edge on the next frame.
                self.active_cast = None;
                self.pending_cast = Some((pad, spell_index, hold_while_clicked));
                return CastAction::None;
            }
            self.active_cast = Some(ActiveCast {
                source_pad: pad,
                spell_index,
                remaining_min_frames: cfg.min_cast_pulse_frames.max(1),
                hold_while_clicked,
                emitted_first_frame: false,
            });
        } else if self.active_cast.is_none()
            && let Some((pad, spell_index, hold_while_clicked)) = self.pending_cast.take()
        {
            self.active_cast = Some(ActiveCast {
                source_pad: pad,
                spell_index,
                remaining_min_frames: cfg.min_cast_pulse_frames.max(1),
                hold_while_clicked,
                emitted_first_frame: false,
            });
        }

        let Some(mut active) = self.active_cast else {
            return CastAction::None;
        };

        let pad_still_clicked = match active.source_pad {
            PadSide::Left => self.left.effective_clicked,
            PadSide::Right => self.right.effective_clicked,
        };

        // If the minimum pulse has already been emitted and the click was released,
        // stop immediately on the release frame rather than injecting one extra stale frame.
        if active.emitted_first_frame
            && active.remaining_min_frames == 0
            && !(active.hold_while_clicked && pad_still_clicked)
        {
            self.active_cast = None;
            return CastAction::None;
        }

        let is_new_press = !active.emitted_first_frame;
        active.emitted_first_frame = true;

        let intent = CastIntent {
            source_pad: active.source_pad,
            spell_index: active.spell_index,
            is_new_press,
        };

        active.remaining_min_frames = active.remaining_min_frames.saturating_sub(1);

        if active.remaining_min_frames > 0 || (active.hold_while_clicked && pad_still_clicked) {
            self.active_cast = Some(active);
        } else {
            self.active_cast = None;
        }

        CastAction::Inject(intent)
    }

    fn update_pad(
        state: &mut PadRuntimeState,
        side: PadSide,
        sample: PadSample,
        layout: PadLayout,
        cfg: &StateConfig,
        attuned_spell_count: usize,
    ) -> Option<(PadSide, usize, bool)> {
        let prev_zone = state.hovered_zone;
        let prev_spell = state.hovered_spell_index;
        let prev_touched = state.prev_touched;
        let prev_clicked = state.prev_clicked;

        let effective_clicked = sample.touched
            && (sample.clicked
                || (cfg.pressure_click_threshold > 0.0
                    && sample.pressure >= cfg.pressure_click_threshold));

        let hovered_zone = resolve_zone(
            layout,
            sample,
            cfg.center_deadzone,
            cfg.hysteresis_deg,
            prev_zone,
        );

        let hovered_spell_index = hovered_zone
            .and_then(|z| {
                spell_index_for_zone(side, z, cfg.left_layout, cfg.right_layout, cfg.split_order)
            })
            .filter(|&idx| idx < attuned_spell_count);

        state.sample = sample;
        state.hovered_zone = hovered_zone;
        state.hovered_spell_index = hovered_spell_index;
        state.effective_clicked = effective_clicked;
        state.prev_touched = sample.touched;
        state.prev_clicked = effective_clicked;

        if !sample.touched {
            state.last_immediate_zone = None;
        }

        match cfg.trigger_mode {
            TriggerMode::Click => {
                if effective_clicked && !prev_clicked {
                    hovered_spell_index.map(|idx| (side, idx, true))
                } else {
                    None
                }
            }
            TriggerMode::TouchRelease => {
                if prev_touched && !sample.touched {
                    prev_spell.map(|idx| (side, idx, false))
                } else {
                    None
                }
            }
            TriggerMode::TouchImmediate => {
                if let (Some(zone), Some(spell_idx)) = (hovered_zone, hovered_spell_index)
                    && state.last_immediate_zone != Some(zone)
                {
                    state.last_immediate_zone = Some(zone);
                    Some((side, spell_idx, false))
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet_right(touched: bool, clicked: bool, x: f32, y: f32) -> TouchpadPacket {
        TouchpadPacket {
            connected: true,
            right: PadSample {
                touched,
                clicked,
                x,
                y,
                pressure: if clicked { 1.0 } else { 0.4 },
            },
            ..Default::default()
        }
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn click_mode_previews_on_touch_casts_on_click_and_holds_for_charge() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Touch North: previews slot 0, does not cast.
        let p_hover = packet_right(true, false, 0.0, -0.8);
        assert_eq!(sm.step(&p_hover, &cfg, 10), CastAction::None);
        assert_eq!(sm.right.hovered_spell_index, Some(0));

        // Click North: starts casting slot 0 and keeps holding while clicked (chargeable spells!).
        let p_click = packet_right(true, true, 0.0, -0.8);
        assert_eq!(
            sm.step(&p_click, &cfg, 10),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
            })
        );
        for _ in 0..5 {
            assert_eq!(
                sm.step(&p_click, &cfg, 10),
                CastAction::Inject(CastIntent {
                    source_pad: PadSide::Right,
                    spell_index: 0,
                    is_new_press: false,
                })
            );
        }

        // Release click: stops injecting on the next frame since min_cast_pulse_frames elapsed.
        assert_eq!(sm.step(&p_hover, &cfg, 10), CastAction::None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn quick_tap_still_emits_minimum_pulse_frames() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            min_cast_pulse_frames: 3,
            ..Default::default()
        };

        let p_click = packet_right(true, true, 0.8, 0.0); // East = slot 2
        let p_release = packet_right(false, false, 0.0, 0.0);

        // Frame 1: click
        assert_eq!(
            sm.step(&p_click, &cfg, 10),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 2,
                is_new_press: true,
            })
        );
        // Frame 2 & 3: released immediately, still holds cast for pulse guarantee
        assert!(matches!(sm.step(&p_release, &cfg, 10), CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press));
        assert!(matches!(sm.step(&p_release, &cfg, 10), CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press));
        // Frame 4: pulse finished
        assert_eq!(sm.step(&p_release, &cfg, 10), CastAction::None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_mode_casts_on_lift_and_cancels_in_center() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Slide to SE (zone 3) then release -> casts spell 3.
        assert_eq!(sm.step(&packet_right(true, false, 0.6, 0.6), &cfg, 10), CastAction::None);
        assert_eq!(
            sm.step(&packet_right(false, false, 0.0, 0.0), &cfg, 10),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 3,
                is_new_press: true,
            })
        );
        // Drain second pulse frame.
        assert!(matches!(sm.step(&packet_right(false, false, 0.0, 0.0), &cfg, 10), CastAction::Inject(_)));
        assert_eq!(sm.step(&packet_right(false, false, 0.0, 0.0), &cfg, 10), CastAction::None);

        // Slide to SE, return to center deadzone, then release -> canceled!
        assert_eq!(sm.step(&packet_right(true, false, 0.6, 0.6), &cfg, 10), CastAction::None);
        assert_eq!(sm.step(&packet_right(true, false, 0.0, 0.0), &cfg, 10), CastAction::None);
        assert_eq!(sm.step(&packet_right(false, false, 0.0, 0.0), &cfg, 10), CastAction::None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn rapid_spell_switch_inserts_one_frame_release_gap() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            min_cast_pulse_frames: 4,
            ..Default::default()
        };

        // Touch North -> casts slot 0
        assert_eq!(
            sm.step(&packet_right(true, false, 0.0, -0.8), &cfg, 10),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
            })
        );
        // Immediately slide to East -> 1 frame release gap, then casts slot 2 with is_new_press = true
        assert_eq!(sm.step(&packet_right(true, false, 0.8, 0.0), &cfg, 10), CastAction::None);
        assert_eq!(
            sm.step(&packet_right(true, false, 0.8, 0.0), &cfg, 10),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 2,
                is_new_press: true,
            })
        );
    }
}
