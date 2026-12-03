use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const AUTO_SAVE_DEBOUNCE: Duration = Duration::from_millis(350);
pub const AUTO_SAVE_MAX_DELAY: Duration = Duration::from_millis(1000);

/// Decides whether pending in-memory settings edits should be flushed to disk on the current frame.
pub fn should_flush_auto_save(
    force_save_now: bool,
    settings_open: bool,
    any_item_active: bool,
    since_first_edit: Option<Duration>,
    since_last_edit: Option<Duration>,
) -> bool {
    if force_save_now {
        return true;
    }
    let Some(first_elapsed) = since_first_edit else {
        return false;
    };
    if !settings_open || first_elapsed >= AUTO_SAVE_MAX_DELAY {
        return true;
    }
    !any_item_active && since_last_edit.is_some_and(|d| d >= AUTO_SAVE_DEBOUNCE)
}

use er_sc_core::{
    CastHand, DEFAULT_CENTER_DEADZONE, DEFAULT_CHARGE_PRESSURE_THRESHOLD,
    DEFAULT_FULL_CHARGE_HOLD_MS, DEFAULT_HAPTIC_STRENGTH, DEFAULT_PRESSURE_CLICK_THRESHOLD,
    DEFAULT_PRIMARY_PAD_MAX_SPELLS, DEFAULT_TRACKPAD_CORNER_RATIO, MAX_PRIMARY_PAD_SPELLS,
    PadSplitOrder, StateConfig, TriggerMode,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModConfig {
    /// Which hand casts spells triggered from the touchpads. Default: Auto.
    pub cast_hand: CastHand,
    /// Maximum number of spells placed on the primary trackpad (`1..=12`); extras overflow
    /// onto the secondary trackpad. Default: 4.
    pub primary_pad_max_spells: usize,
    /// Whether spells beyond `primary_pad_max_spells` activate the secondary trackpad.
    /// Set `false` to keep the secondary trackpad inert (e.g. for Steam Input D-pad bindings).
    pub secondary_pad_enabled: bool,
    /// Which pad receives the first spell slots (default: RightFirst).
    pub split_order: PadSplitOrder,
    /// How touchpad contact selects and/or casts spells (default: Click to cast, hold click to
    /// charge; `HoverOnly` only switches the active spell slot).
    pub trigger_mode: TriggerMode,
    /// When true, lock Elden Ring's default active spell to Slot 1 for regular shoulder-button
    /// casts (reverting to Slot 1 on lift in `HoverOnly`) and hide Slot 1 from the wheel.
    pub lock_slot1_default_spell: bool,
    /// When true, replace pure catalyst (Staff/Seal) Heavy Attack (`R2`) with casting & charging
    /// Slot 2 and hide Slot 2 from the wheel. Normal melee weapons and weapon catalysts are untouched.
    pub catalyst_heavy_casts_slot2: bool,
    /// When true, rotate all spell sectors clockwise by `(360 / N) / 2` degrees (e.g. 4 spells
    /// align to NE/SE/SW/NW corner quadrants). Default: false.
    pub rotate_zones_half_step: bool,
    /// Normalized center deadzone radius (`0.0..=0.75`, settings slider `0.0..=0.65`).
    pub center_deadzone: f32,
    /// Angular hysteresis in degrees to prevent boundary flicker near diagonals.
    pub hysteresis_deg: f32,
    /// Optional Click-mode pressure threshold (0.0 = disabled, hardware click bit only).
    /// Ignored in non-Click trigger modes.
    pub pressure_click_threshold: f32,
    /// When true, pressing harder past `charge_pressure_threshold` automatically latches a
    /// full-charge cast on chargeable spells.
    pub hard_press_charge_enabled: bool,
    /// Stage 2 normalized pressure threshold (`0.05..=2.0`, strictly above Stage 1).
    pub charge_pressure_threshold: f32,
    /// Duration (milliseconds) to hold the cast input when Stage 2 full-charge lock engages.
    pub full_charge_hold_ms: u32,
    /// Minimum number of game ticks to hold the injected cast button on a tap.
    pub min_cast_pulse_frames: u8,
    /// When true, emit direct Triton HID haptic pulses aligned 1:1 with cast and charge events.
    pub haptics_enabled: bool,
    /// When true (and `haptics_enabled`), emit subtle ticks when crossing zone/deadzone edges.
    pub haptic_hover_ticks: bool,
    /// Normalized haptic intensity scaling (`0.0..=1.0`, `0.0` mutes haptics).
    pub haptic_strength: f32,
    /// Virtual-key code to toggle the in-game settings panel (default: 0x21 = Page Up).
    pub settings_toggle_vk: i32,
    /// Overlay appearance and placement settings.
    pub overlay: OverlayConfig,
    /// Optional custom spell names keyed by `MAGIC_PARAM_ST` ID (for overhaul mods).
    #[serde(with = "i32_key_map")]
    pub custom_spell_names: Arc<BTreeMap<i32, String>>,
}

impl Default for ModConfig {
    fn default() -> Self {
        Self {
            cast_hand: CastHand::Auto,
            primary_pad_max_spells: DEFAULT_PRIMARY_PAD_MAX_SPELLS,
            secondary_pad_enabled: true,
            split_order: PadSplitOrder::RightFirst,
            trigger_mode: TriggerMode::Click,
            lock_slot1_default_spell: true,
            catalyst_heavy_casts_slot2: true,
            rotate_zones_half_step: false,
            center_deadzone: DEFAULT_CENTER_DEADZONE,
            hysteresis_deg: 6.0,
            pressure_click_threshold: DEFAULT_PRESSURE_CLICK_THRESHOLD,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: DEFAULT_CHARGE_PRESSURE_THRESHOLD,
            full_charge_hold_ms: DEFAULT_FULL_CHARGE_HOLD_MS,
            min_cast_pulse_frames: 4,
            haptics_enabled: true,
            haptic_hover_ticks: true,
            haptic_strength: DEFAULT_HAPTIC_STRENGTH,
            settings_toggle_vk: 0x21, // VK_PRIOR (Page Up)
            overlay: OverlayConfig::default(),
            custom_spell_names: Arc::default(),
        }
    }
}

impl ModConfig {
    pub fn to_state_config(&self) -> StateConfig {
        StateConfig {
            primary_pad_max_spells: self
                .primary_pad_max_spells
                .clamp(1, MAX_PRIMARY_PAD_SPELLS),
            secondary_pad_enabled: self.secondary_pad_enabled,
            split_order: self.split_order,
            trigger_mode: self.trigger_mode,
            lock_slot1_default_spell: self.lock_slot1_default_spell,
            catalyst_heavy_casts_slot2: self.catalyst_heavy_casts_slot2,
            rotate_zones_half_step: self.rotate_zones_half_step,
            center_deadzone: self.center_deadzone,
            hysteresis_deg: self.hysteresis_deg,
            pressure_click_threshold: self.pressure_click_threshold,
            hard_press_charge_enabled: self.hard_press_charge_enabled,
            charge_pressure_threshold: self.charge_pressure_threshold,
            full_charge_hold_ms: self.full_charge_hold_ms,
            min_cast_pulse_frames: self.min_cast_pulse_frames,
        }
    }

    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(contents) => toml::from_str(&contents).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cfg = Self::default();
                cfg.save(path)?;
                Ok(cfg)
            }
            Err(e) => Err(e.to_string()),
        }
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
    /// Base half-size of each trackpad overlay in 1080p pixels (auto-scaled by viewport height).
    pub wheel_radius_px: f32,
    /// Rounded-square trackpad corner radius as a fraction of full side length (`0.0..=0.5`).
    pub pad_corner_ratio: f32,
    /// Overall alpha multiplier (0.2..1.0).
    pub opacity: f32,
    /// Center deadzone fill and `R`/`L` emblem alpha multiplier (`0.0..=1.0`, default `0.0`
    /// so Elden Ring's native active spell slot shows cleanly through the deadzone center).
    pub center_opacity: f32,
    /// Shared normalized screen anchor `(x, y)` in `0.0..1.0` used when `always_show == false`.
    /// Defaults to the center of Elden Ring's stock 16:9 bottom-left top spell slot.
    pub shared_anchor_x: f32,
    pub shared_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for the Right pad when `always_show == true`.
    pub right_anchor_x: f32,
    pub right_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for the Left pad when `always_show == true`.
    pub left_anchor_x: f32,
    pub left_anchor_y: f32,
    /// Show FP cost pill on each spell slice.
    pub show_fp_cost: bool,
    /// Show slot numbers and direction labels (`#1`, etc.).
    pub show_slot_badges: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            always_show: false,
            fade_out_ms: 260,
            wheel_radius_px: 110.0,
            pad_corner_ratio: DEFAULT_TRACKPAD_CORNER_RATIO,
            opacity: 0.92,
            center_opacity: 0.0,
            shared_anchor_x: 0.097,
            shared_anchor_y: 0.791,
            right_anchor_x: 0.78,
            right_anchor_y: 0.62,
            left_anchor_x: 0.22,
            left_anchor_y: 0.62,
            show_fp_cost: true,
            show_slot_badges: true,
        }
    }
}

mod i32_key_map {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<i32, String>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let string_map: BTreeMap<String, &str> =
            map.iter().map(|(k, v)| (k.to_string(), v.as_str())).collect();
        string_map.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<BTreeMap<i32, String>>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(deserializer)?;
        let mut parsed = BTreeMap::new();
        for (key, name) in raw {
            let id = key
                .parse::<i32>()
                .map_err(|e| de::Error::custom(format!("invalid spell ID '{key}': {e}")))?;
            if parsed.insert(id, name).is_some() {
                return Err(de::Error::custom(format!("duplicate spell ID {id}")));
            }
        }
        Ok(Arc::new(parsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn default_config_matches_auto_catalyst_and_dynamic_primary_cap() {
        let mut cfg = ModConfig::default();
        assert_eq!(cfg.to_state_config(), StateConfig::default());
        assert_eq!(cfg.cast_hand, CastHand::Auto);
        assert_eq!(cfg.primary_pad_max_spells, DEFAULT_PRIMARY_PAD_MAX_SPELLS);
        assert_eq!(cfg.primary_pad_max_spells, 4);
        assert_eq!(cfg.split_order, PadSplitOrder::RightFirst);
        assert_eq!(cfg.trigger_mode, TriggerMode::Click);
        assert!(cfg.lock_slot1_default_spell);
        assert!(cfg.catalyst_heavy_casts_slot2);
        assert!(!cfg.rotate_zones_half_step);
        assert!((cfg.center_deadzone - DEFAULT_CENTER_DEADZONE).abs() < 1e-6);
        assert!((cfg.center_deadzone - 0.40).abs() < 1e-6);
        assert!((cfg.pressure_click_threshold - DEFAULT_PRESSURE_CLICK_THRESHOLD).abs() < 1e-6);
        assert!((cfg.pressure_click_threshold - 0.20).abs() < 1e-6);
        assert!(cfg.hard_press_charge_enabled);
        assert!(
            (cfg.charge_pressure_threshold - DEFAULT_CHARGE_PRESSURE_THRESHOLD).abs() < 1e-6
        );
        assert!((cfg.charge_pressure_threshold - 0.40).abs() < 1e-6);
        assert_eq!(cfg.full_charge_hold_ms, DEFAULT_FULL_CHARGE_HOLD_MS);
        assert!(cfg.haptics_enabled);
        assert!(cfg.haptic_hover_ticks);
        assert!((cfg.haptic_strength - DEFAULT_HAPTIC_STRENGTH).abs() < 1e-6);
        assert_eq!(cfg.settings_toggle_vk, 0x21);
        assert!((cfg.overlay.wheel_radius_px - 110.0).abs() < 1e-6);
        assert!((cfg.overlay.center_opacity - 0.0).abs() < 1e-6);
        assert!((cfg.overlay.shared_anchor_x - 0.097).abs() < 1e-6);
        assert!((cfg.overlay.shared_anchor_y - 0.791).abs() < 1e-6);

        cfg.primary_pad_max_spells = 6;
        cfg.overlay.center_opacity = 0.45;
        cfg.trigger_mode = TriggerMode::HoverOnly;
        cfg.lock_slot1_default_spell = false;
        cfg.catalyst_heavy_casts_slot2 = false;
        cfg.rotate_zones_half_step = true;
        cfg.hard_press_charge_enabled = false;
        cfg.charge_pressure_threshold = 1.15;
        cfg.full_charge_hold_ms = 2100;
        cfg.haptics_enabled = false;
        cfg.haptic_hover_ticks = false;
        cfg.haptic_strength = 0.45;
        Arc::make_mut(&mut cfg.custom_spell_names).insert(4000, "Custom Pebble".to_string());
        let serialized = toml::to_string_pretty(&cfg).expect("config should serialize");
        let parsed: ModConfig = toml::from_str(&serialized).expect("serialized config should parse");
        assert_eq!(parsed.cast_hand, CastHand::Auto);
        assert_eq!(parsed.primary_pad_max_spells, 6);
        assert_eq!(parsed.trigger_mode, TriggerMode::HoverOnly);
        assert!(!parsed.trigger_mode.casts_from_touchpad());
        assert!(!parsed.lock_slot1_default_spell);
        assert!(!parsed.to_state_config().lock_slot1_default_spell);
        assert!(!parsed.catalyst_heavy_casts_slot2);
        assert!(!parsed.to_state_config().catalyst_heavy_casts_slot2);
        assert!(parsed.rotate_zones_half_step);
        assert!(parsed.to_state_config().rotate_zones_half_step);
        assert!(!parsed.hard_press_charge_enabled);
        assert!((parsed.charge_pressure_threshold - 1.15).abs() < 1e-6);
        assert_eq!(parsed.full_charge_hold_ms, 2100);
        assert!(!parsed.haptics_enabled);
        assert!(!parsed.haptic_hover_ticks);
        assert!((parsed.haptic_strength - 0.45).abs() < 1e-6);
        assert!((parsed.overlay.center_opacity - 0.45).abs() < 1e-6);
        let parsed_state = parsed.to_state_config();
        assert_eq!(parsed_state.trigger_mode, TriggerMode::HoverOnly);
        assert!(!parsed_state.hard_press_charge_enabled);
        assert!((parsed_state.charge_pressure_threshold - 1.15).abs() < 1e-6);
        assert_eq!(parsed_state.full_charge_hold_ms, 2100);
        assert_eq!(
            parsed.custom_spell_names.get(&4000).map(String::as_str),
            Some("Custom Pebble")
        );

        // Legacy config files containing removed keys (layout enums, switch_spell_on_hover) still load cleanly.
        let legacy_toml = "cast_hand = \"Auto\"\ncenter_deadzone = 0.24\nswitch_spell_on_hover = true\nright_pad_layout = \"Radial8\"\nleft_pad_layout = \"Radial4\"\n";
        let legacy: ModConfig =
            toml::from_str(legacy_toml).expect("legacy config keys should be ignored cleanly");
        assert_eq!(legacy.primary_pad_max_spells, DEFAULT_PRIMARY_PAD_MAX_SPELLS);
        assert!((legacy.center_deadzone - 0.24).abs() < 1e-6);
        assert_eq!(legacy.trigger_mode, TriggerMode::Click);
        assert!((legacy.overlay.center_opacity - 0.0).abs() < 1e-6);

        // Out-of-range primary_pad_max_spells clamps safely in StateConfig.
        let mut clamped = ModConfig {
            primary_pad_max_spells: 0,
            ..Default::default()
        };
        assert_eq!(clamped.to_state_config().primary_pad_max_spells, 1);
        clamped.primary_pad_max_spells = 99;
        assert_eq!(
            clamped.to_state_config().primary_pad_max_spells,
            MAX_PRIMARY_PAD_SPELLS
        );

        let dup_toml = "[custom_spell_names]\n4000 = \"A\"\n04000 = \"B\"\n";
        assert!(
            toml::from_str::<ModConfig>(dup_toml).is_err(),
            "duplicate numeric spell IDs must be rejected"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn load_or_create_preserves_malformed_file_without_overwriting() {
        use std::io::Write;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = std::env::temp_dir().join(format!(
            "er_sc_test_malformed_{}_{}.toml",
            std::process::id(),
            nanos
        ));
        let bad_toml = "cast_hand = \"NotAValidHand\"\n[custom_spell_names]\n4000 = \"Keep Me\"\n";
        fs::File::create_new(&tmp)
            .expect("should create fresh test file")
            .write_all(bad_toml.as_bytes())
            .expect("should write test file");

        let res = ModConfig::load_or_create(&tmp);
        assert!(res.is_err(), "malformed TOML should return Err");
        let on_disk = fs::read_to_string(&tmp).expect("file should still exist");
        assert_eq!(on_disk, bad_toml, "malformed config file must not be overwritten");
        let _ = fs::remove_file(&tmp);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn auto_save_flush_respects_debounce_active_drag_max_delay_and_close() {
        // Nothing pending -> never flush unless explicitly forced.
        assert!(!should_flush_auto_save(false, true, false, None, None));
        assert!(should_flush_auto_save(true, true, true, None, None));

        let short = Duration::from_millis(100);
        let past_debounce = AUTO_SAVE_DEBOUNCE;
        let past_max = AUTO_SAVE_MAX_DELAY;

        // Within debounce window while menu is open -> wait.
        assert!(!should_flush_auto_save(
            false,
            true,
            false,
            Some(short),
            Some(short)
        ));
        // Past debounce while still actively dragging a slider -> wait until release or max delay.
        assert!(!should_flush_auto_save(
            false,
            true,
            true,
            Some(past_debounce),
            Some(past_debounce)
        ));
        // Released widget past debounce -> flush.
        assert!(should_flush_auto_save(
            false,
            true,
            false,
            Some(past_debounce),
            Some(past_debounce)
        ));
        // Continuous drag exceeding max delay -> flush periodically.
        assert!(should_flush_auto_save(
            false,
            true,
            true,
            Some(past_max),
            Some(short)
        ));
        // Closing menu with pending edit -> flush immediately even before debounce expires.
        assert!(should_flush_auto_save(
            false,
            false,
            false,
            Some(short),
            Some(short)
        ));
    }
}
