use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use er_sc_protocol::{CastHand, DEFAULT_UDP_PORT, PadLayout, PadSplitOrder, StateConfig, TriggerMode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModConfig {
    /// Localhost UDP port listening for packets from `er-sc-bridge`.
    pub udp_port: u16,
    /// Which hand casts spells triggered from the touchpads. Default: Right (R1).
    pub cast_hand: CastHand,
    /// Layout for the Right touchpad (default: 8-way radial using diagonals + center deadzone).
    pub right_pad_layout: PadLayout,
    /// Layout for the Left touchpad (default: 4-way radial for overflow slots 9..12).
    pub left_pad_layout: PadLayout,
    /// Which pad receives the first spell slots (default: RightFirst).
    pub split_order: PadSplitOrder,
    /// How touchpad contact triggers casting (default: Click to cast, hold click to charge).
    pub trigger_mode: TriggerMode,
    /// Normalized center deadzone radius (0.05..0.75).
    pub center_deadzone: f32,
    /// Angular hysteresis in degrees to prevent boundary flicker near diagonals.
    pub hysteresis_deg: f32,
    /// Optional pressure threshold (0.0 = disabled, hardware click bit only).
    pub pressure_click_threshold: f32,
    /// Minimum number of game ticks to hold the injected cast button on a tap.
    pub min_cast_pulse_frames: u8,
    /// Virtual-key code to toggle the in-game settings panel (default: 0x78 = F9).
    pub settings_toggle_vk: i32,
    /// Overlay appearance and placement settings.
    pub overlay: OverlayConfig,
    /// Optional custom spell names keyed by `MAGIC_PARAM_ST` ID (for overhaul mods).
    pub custom_spell_names: BTreeMap<i32, String>,
}

impl Default for ModConfig {
    fn default() -> Self {
        Self {
            udp_port: DEFAULT_UDP_PORT,
            cast_hand: CastHand::Right,
            right_pad_layout: PadLayout::Radial8,
            left_pad_layout: PadLayout::Radial4,
            split_order: PadSplitOrder::RightFirst,
            trigger_mode: TriggerMode::Click,
            center_deadzone: 0.24,
            hysteresis_deg: 6.0,
            pressure_click_threshold: 0.0,
            min_cast_pulse_frames: 4,
            settings_toggle_vk: 0x78, // VK_F9
            overlay: OverlayConfig::default(),
            custom_spell_names: BTreeMap::new(),
        }
    }
}

impl ModConfig {
    pub fn to_state_config(&self) -> StateConfig {
        StateConfig {
            left_layout: self.left_pad_layout,
            right_layout: self.right_pad_layout,
            split_order: self.split_order,
            trigger_mode: self.trigger_mode,
            center_deadzone: self.center_deadzone,
            hysteresis_deg: self.hysteresis_deg,
            pressure_click_threshold: self.pressure_click_threshold,
            min_cast_pulse_frames: self.min_cast_pulse_frames,
        }
    }

    pub fn load_or_create(path: &Path) -> Self {
        if let Ok(contents) = fs::read_to_string(path)
            && let Ok(parsed) = toml::from_str::<ModConfig>(&contents)
        {
            return parsed;
        }

        let cfg = Self::default();
        let _ = cfg.save(path);
        cfg
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
        }
        let encoded = toml::to_string_pretty(self).map_err(|e| format!("serialize failed: {e}"))?;
        fs::write(path, encoded).map_err(|e| format!("write failed: {e}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    /// Master switch for rendering the in-game spell wheel overlay.
    pub enabled: bool,
    /// When true, show the spell wheels even when not touching a touchpad.
    pub always_show: bool,
    /// Fade-out duration (milliseconds) after lifting your thumb off a touchpad.
    pub fade_out_ms: u32,
    /// Base radius of each radial wheel in 1080p pixels (auto-scaled by viewport height).
    pub wheel_radius_px: f32,
    /// Overall alpha multiplier (0.2..1.0).
    pub opacity: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for the Right pad wheel.
    pub right_anchor_x: f32,
    pub right_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for the Left pad wheel.
    pub left_anchor_x: f32,
    pub left_anchor_y: f32,
    /// Show FP cost pill on each spell slice.
    pub show_fp_cost: bool,
    /// Show slot numbers and direction labels (`1 N`, `2 NE`, etc.).
    pub show_slot_badges: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            always_show: false,
            fade_out_ms: 260,
            wheel_radius_px: 155.0,
            opacity: 0.92,
            right_anchor_x: 0.78,
            right_anchor_y: 0.62,
            left_anchor_x: 0.22,
            left_anchor_y: 0.62,
            show_fp_cost: true,
            show_slot_badges: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn default_config_matches_right_hand_and_diagonal_right_pad_design() {
        let cfg = ModConfig::default();
        assert_eq!(cfg.cast_hand, CastHand::Right);
        assert_eq!(cfg.right_pad_layout, PadLayout::Radial8);
        assert_eq!(cfg.left_pad_layout, PadLayout::Radial4);
        assert_eq!(cfg.split_order, PadSplitOrder::RightFirst);
        assert_eq!(cfg.trigger_mode, TriggerMode::Click);

        let serialized = toml::to_string_pretty(&cfg).expect("default config should serialize");
        let parsed: ModConfig = toml::from_str(&serialized).expect("serialized config should parse");
        assert_eq!(parsed.cast_hand, CastHand::Right);
        assert_eq!(parsed.right_pad_layout, PadLayout::Radial8);
        assert_eq!(parsed.udp_port, DEFAULT_UDP_PORT);
    }
}
