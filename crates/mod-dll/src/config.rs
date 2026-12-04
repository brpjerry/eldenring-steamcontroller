use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use er_sc_core::{
    BackPaddle, CastHand, DEFAULT_CENTER_DEADZONE, DEFAULT_CHARGE_PRESSURE_THRESHOLD,
    DEFAULT_FULL_CHARGE_HOLD_MS, DEFAULT_HAPTIC_STRENGTH, DEFAULT_HARDSWAP_MAX_WEAPONS,
    DEFAULT_PRESSURE_CLICK_THRESHOLD, DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
    DEFAULT_PRIMARY_PAD_MAX_SPELLS, DEFAULT_TRACKPAD_CORNER_RATIO, HardswapHand,
    MAX_HARDSWAP_WEAPONS, MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, PadAssignment,
    PadCategory, PadSide, StateConfig, TriggerMode, preferred_pad_for_category,
};
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModConfig {
    /// Functional role assigned to the Right Steam Controller trackpad (default: Spells).
    pub right_pad_assignment: PadAssignment,
    /// Functional role assigned to the Left Steam Controller trackpad (default: SpellOverflow).
    pub left_pad_assignment: PadAssignment,
    /// Which hand casts spells triggered from the touchpads. Default: Auto.
    pub cast_hand: CastHand,
    /// Maximum number of spells placed on the primary Spells trackpad when a `SpellOverflow`
    /// pad is assigned (`1..=12`); uncapped when no `SpellOverflow` pad is assigned. Default: 4.
    pub primary_pad_max_spells: usize,
    /// Maximum number of consumables placed on the primary Consumables trackpad when a
    /// `ConsumableOverflow` pad is assigned (`1..=10`); uncapped otherwise. Default: 4.
    pub primary_pad_max_consumables: usize,
    /// Target hand swapped by Hardswaps trackpads (`RightActive`, `LeftActive`, or `MatchPad`).
    pub hardswap_hand: HardswapHand,
    /// Total top recent-acquisition weapons pulled into the Hardswaps pool (`1..=10`). Default: 4.
    pub hardswap_max_weapons: usize,
    /// Maximum number of weapons placed on the primary Hardswaps trackpad when a
    /// `HardswapOverflow` pad is assigned (`1..=10`); uncapped up to `hardswap_max_weapons`
    /// otherwise. Default: 4.
    pub primary_pad_max_hardswaps: usize,
    /// How touchpad contact selects and/or activates slots (default: Click to cast/use, hold
    /// click to charge spells; `HoverOnly` switches the active slot for normal buttons).
    pub trigger_mode: TriggerMode,
    /// When true, lock Elden Ring's default active spell to Slot 1 for regular shoulder-button
    /// casts (reverting to Slot 1 on lift in `HoverOnly`) and hide Slot 1 from the wheel.
    pub lock_slot1_default_spell: bool,
    /// When true, lock Elden Ring's default active Quick Item to Slot 1 for `UseItem`
    /// (`X`/Square) and hide Slot 1 from the consumable trackpad wheel. Default: true.
    pub lock_slot1_default_consumable: bool,
    /// When true, replace pure catalyst (Staff/Seal) Heavy Attack (`R2`) with casting & charging
    /// Slot 2 and hide Slot 2 from the wheel. Normal melee weapons and weapon catalysts are untouched.
    pub catalyst_heavy_casts_slot2: bool,
    /// When true, rotate spell sectors clockwise by `(360 / N) / 2` degrees (e.g. 4 spells
    /// align to NE/SE/SW/NW corner quadrants). Default: false.
    pub rotate_spell_zones_half_step: bool,
    /// When true, rotate consumable sectors clockwise by `(360 / N) / 2` degrees. Default: false.
    pub rotate_consumable_zones_half_step: bool,
    /// When true, rotate hardswap weapon sectors clockwise by `(360 / N) / 2` degrees. Default: false.
    pub rotate_hardswap_zones_half_step: bool,
    /// Normalized center deadzone radius (`0.0..=0.75`, settings slider `0.0..=0.65`).
    pub center_deadzone: f32,
    /// Angular hysteresis in degrees to prevent boundary flicker near diagonals.
    pub hysteresis_deg: f32,
    /// Optional Click-mode pressure threshold (0.0 = disabled, hardware click bit only).
    /// Ignored in non-Click trigger modes, except by Hardswaps pads in `HoverOnly` (Click fallback).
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
    /// When true, decouple Dodge (`B`/Circle = instant dodge on press, hold-to-sprint disabled)
    /// from Sprint (driven by `sprint_back_paddle`, default `R5`, without accidental roll on release).
    pub split_sprint_dodge: bool,
    /// Rear Steam Controller paddle assigned to Sprint when `split_sprint_dodge` is enabled.
    pub sprint_back_paddle: BackPaddle,
    /// When true (and `split_sprint_dodge` is enabled), tapping the sprint back paddle toggles
    /// continuous sprinting ON/OFF with automatic cancel on stop, dodge, crouch, mount/ladder
    /// transitions, or menu/disconnect.
    pub toggle_sprint: bool,
    /// Virtual-key code to toggle the in-game settings panel (default: 0x21 = Page Up).
    pub settings_toggle_vk: i32,
    /// Overlay appearance and placement settings.
    pub overlay: OverlayConfig,
    /// Optional custom spell names keyed by `MAGIC_PARAM_ST` ID (for overhaul mods).
    #[serde(with = "i32_key_map")]
    pub custom_spell_names: Arc<BTreeMap<i32, String>>,
    /// Optional custom Quick Item names keyed by `EQUIP_PARAM_GOODS_ST` ID (for overhaul mods).
    #[serde(with = "i32_key_map")]
    pub custom_item_names: Arc<BTreeMap<i32, String>>,
    /// Optional custom weapon names keyed by `EQUIP_PARAM_WEAPON_ST` ID (for overhaul mods).
    #[serde(with = "i32_key_map")]
    pub custom_weapon_names: Arc<BTreeMap<i32, String>>,
}

impl Default for ModConfig {
    fn default() -> Self {
        Self {
            right_pad_assignment: PadAssignment::Spells,
            left_pad_assignment: PadAssignment::SpellOverflow,
            cast_hand: CastHand::Auto,
            primary_pad_max_spells: DEFAULT_PRIMARY_PAD_MAX_SPELLS,
            primary_pad_max_consumables: DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
            hardswap_hand: HardswapHand::RightActive,
            hardswap_max_weapons: DEFAULT_HARDSWAP_MAX_WEAPONS,
            primary_pad_max_hardswaps: DEFAULT_HARDSWAP_MAX_WEAPONS,
            trigger_mode: TriggerMode::Click,
            lock_slot1_default_spell: true,
            lock_slot1_default_consumable: true,
            catalyst_heavy_casts_slot2: true,
            rotate_spell_zones_half_step: false,
            rotate_consumable_zones_half_step: false,
            rotate_hardswap_zones_half_step: false,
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
            split_sprint_dodge: false,
            sprint_back_paddle: BackPaddle::R5,
            toggle_sprint: false,
            settings_toggle_vk: 0x21, // VK_PRIOR (Page Up)
            overlay: OverlayConfig::default(),
            custom_spell_names: Arc::default(),
            custom_item_names: Arc::default(),
            custom_weapon_names: Arc::default(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyOverlayProbe {
    spell_anchor_x: Option<toml::Value>,
    spell_anchor_y: Option<toml::Value>,
    shared_anchor_x: Option<f32>,
    shared_anchor_y: Option<f32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyKeyProbe {
    right_pad_assignment: Option<toml::Value>,
    left_pad_assignment: Option<toml::Value>,
    split_order: Option<String>,
    secondary_pad_enabled: Option<bool>,
    rotate_spell_zones_half_step: Option<toml::Value>,
    rotate_zones_half_step: Option<bool>,
    overlay: Option<LegacyOverlayProbe>,
}

impl ModConfig {
    pub fn pad_assignment(&self, side: PadSide) -> PadAssignment {
        match side {
            PadSide::Left => self.left_pad_assignment,
            PadSide::Right => self.right_pad_assignment,
        }
    }

    pub fn has_category(&self, category: PadCategory) -> bool {
        self.left_pad_assignment.category() == Some(category)
            || self.right_pad_assignment.category() == Some(category)
    }

    pub fn has_overflow_for(&self, category: PadCategory) -> bool {
        let ovf = PadAssignment::overflow_for(category);
        self.left_pad_assignment == ovf || self.right_pad_assignment == ovf
    }

    pub fn primary_spell_pad(&self) -> Option<PadSide> {
        preferred_pad_for_category(
            self.left_pad_assignment,
            self.right_pad_assignment,
            PadCategory::Spells,
        )
    }

    pub fn to_state_config(&self) -> StateConfig {
        StateConfig {
            left_pad_assignment: self.left_pad_assignment,
            right_pad_assignment: self.right_pad_assignment,
            primary_pad_max_spells: self
                .primary_pad_max_spells
                .clamp(1, MAX_PRIMARY_PAD_SPELLS),
            primary_pad_max_consumables: self
                .primary_pad_max_consumables
                .clamp(1, MAX_PRIMARY_PAD_CONSUMABLES),
            hardswap_hand: self.hardswap_hand,
            hardswap_max_weapons: self.hardswap_max_weapons.clamp(1, MAX_HARDSWAP_WEAPONS),
            primary_pad_max_hardswaps: self
                .primary_pad_max_hardswaps
                .clamp(1, MAX_HARDSWAP_WEAPONS),
            trigger_mode: self.trigger_mode,
            lock_slot1_default_spell: self.lock_slot1_default_spell,
            lock_slot1_default_consumable: self.lock_slot1_default_consumable,
            catalyst_heavy_casts_slot2: self.catalyst_heavy_casts_slot2,
            rotate_spell_zones_half_step: self.rotate_spell_zones_half_step,
            rotate_consumable_zones_half_step: self.rotate_consumable_zones_half_step,
            rotate_hardswap_zones_half_step: self.rotate_hardswap_zones_half_step,
            center_deadzone: self.center_deadzone,
            hysteresis_deg: self.hysteresis_deg,
            pressure_click_threshold: self.pressure_click_threshold,
            hard_press_charge_enabled: self.hard_press_charge_enabled,
            charge_pressure_threshold: self.charge_pressure_threshold,
            full_charge_hold_ms: self.full_charge_hold_ms,
            min_cast_pulse_frames: self.min_cast_pulse_frames,
        }
    }

    /// Parses a TOML config string, automatically migrating legacy `split_order`,
    /// `secondary_pad_enabled`, `rotate_zones_half_step`, and `overlay.shared_anchor_x/y`
    /// keys when the newer keys are not present.
    pub fn from_toml_str(contents: &str) -> Result<Self, String> {
        let mut cfg: Self = toml::from_str(contents).map_err(|e| e.to_string())?;
        if let Ok(probe) = toml::from_str::<LegacyKeyProbe>(contents) {
            if probe.right_pad_assignment.is_none()
                && probe.left_pad_assignment.is_none()
                && (probe.split_order.is_some() || probe.secondary_pad_enabled.is_some())
            {
                let left_first = probe.split_order.as_deref() == Some("LeftFirst");
                let overflow_enabled = probe.secondary_pad_enabled.unwrap_or(true);
                let (right, left) = match (left_first, overflow_enabled) {
                    (false, true) => (PadAssignment::Spells, PadAssignment::SpellOverflow),
                    (false, false) => (PadAssignment::Spells, PadAssignment::Disabled),
                    (true, true) => (PadAssignment::SpellOverflow, PadAssignment::Spells),
                    (true, false) => (PadAssignment::Disabled, PadAssignment::Spells),
                };
                cfg.right_pad_assignment = right;
                cfg.left_pad_assignment = left;
            }
            if probe.rotate_spell_zones_half_step.is_none()
                && let Some(legacy_rot) = probe.rotate_zones_half_step
            {
                cfg.rotate_spell_zones_half_step = legacy_rot;
            }
            if let Some(ov) = probe.overlay {
                if ov.spell_anchor_x.is_none()
                    && let Some(legacy_x) = ov.shared_anchor_x
                {
                    cfg.overlay.spell_anchor_x = legacy_x;
                }
                if ov.spell_anchor_y.is_none()
                    && let Some(legacy_y) = ov.shared_anchor_y
                {
                    cfg.overlay.spell_anchor_y = legacy_y;
                }
            }
        }
        Ok(cfg)
    }

    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(contents) => Self::from_toml_str(&contents),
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
        // Write a sibling `<path>.tmp` and rename it over the target, so a kill or full disk
        // mid-write never leaves a truncated config (`fs::rename` replaces on Windows too).
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let result = fs::write(&tmp, encoded)
            .map_err(|e| format!("write failed: {e}"))
            .and_then(|()| fs::rename(&tmp, path).map_err(|e| format!("rename failed: {e}")));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Overall alpha multiplier (`0.0..=1.0`, settings slider `0.25..=1.0`).
    pub opacity: f32,
    /// Center deadzone fill and `R`/`L` emblem alpha multiplier (`0.0..=1.0`, default `0.0`
    /// so Elden Ring's native active spell slot shows cleanly through the deadzone center).
    pub center_opacity: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for Spell wheels when `always_show == false`.
    /// Defaults to the center of Elden Ring's stock 16:9 bottom-left top spell slot.
    pub spell_anchor_x: f32,
    pub spell_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for Consumable wheels when `always_show == false`.
    /// Defaults to the center of Elden Ring's stock 16:9 bottom-left bottom Quick Item slot.
    pub consumable_anchor_x: f32,
    pub consumable_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for Right-Hand Hardswaps wheels when `always_show == false`.
    /// Defaults to the center of Elden Ring's stock 16:9 bottom-left Right-Hand Armament slot.
    pub right_weapon_anchor_x: f32,
    pub right_weapon_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for Left-Hand Hardswaps wheels when `always_show == false`.
    /// Defaults to the center of Elden Ring's stock 16:9 bottom-left Left-Hand Armament slot.
    pub left_weapon_anchor_x: f32,
    pub left_weapon_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for the Right pad when `always_show == true`.
    pub right_anchor_x: f32,
    pub right_anchor_y: f32,
    /// Normalized screen anchor `(x, y)` in `0.0..1.0` for the Left pad when `always_show == true`.
    pub left_anchor_x: f32,
    pub left_anchor_y: f32,
    /// Show each slot's FP cost, consumable quantity (`x3`), or weapon upgrade level (`+N`) in
    /// its caption.
    pub show_fp_cost: bool,
    /// Show each slot's number (`#1`, `#2`, ...) in its caption.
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
            spell_anchor_x: 0.097,
            spell_anchor_y: 0.791,
            consumable_anchor_x: 0.097,
            consumable_anchor_y: 0.893,
            right_weapon_anchor_x: 0.146,
            right_weapon_anchor_y: 0.841,
            left_weapon_anchor_x: 0.047,
            left_weapon_anchor_y: 0.841,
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
                .map_err(|e| de::Error::custom(format!("invalid ID '{key}': {e}")))?;
            if parsed.insert(id, name).is_some() {
                return Err(de::Error::custom(format!("duplicate ID {id}")));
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
    fn default_config_matches_auto_catalyst_and_per_pad_assignments() {
        let mut cfg = ModConfig::default();
        assert_eq!(cfg.to_state_config(), StateConfig::default());
        assert_eq!(cfg.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(cfg.left_pad_assignment, PadAssignment::SpellOverflow);
        assert_eq!(cfg.cast_hand, CastHand::Auto);
        assert_eq!(cfg.primary_pad_max_spells, DEFAULT_PRIMARY_PAD_MAX_SPELLS);
        assert_eq!(cfg.primary_pad_max_spells, 4);
        assert_eq!(
            cfg.primary_pad_max_consumables,
            DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES
        );
        assert_eq!(cfg.primary_pad_max_consumables, 4);
        assert_eq!(cfg.trigger_mode, TriggerMode::Click);
        assert!(cfg.lock_slot1_default_spell);
        assert!(cfg.lock_slot1_default_consumable);
        assert!(cfg.catalyst_heavy_casts_slot2);
        assert!(!cfg.rotate_spell_zones_half_step);
        assert!(!cfg.rotate_consumable_zones_half_step);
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
        assert!((cfg.overlay.spell_anchor_x - 0.097).abs() < 1e-6);
        assert!((cfg.overlay.spell_anchor_y - 0.791).abs() < 1e-6);
        assert!((cfg.overlay.consumable_anchor_x - 0.097).abs() < 1e-6);
        assert!((cfg.overlay.consumable_anchor_y - 0.893).abs() < 1e-6);

        cfg.right_pad_assignment = PadAssignment::Spells;
        cfg.left_pad_assignment = PadAssignment::Consumables;
        cfg.primary_pad_max_spells = 6;
        cfg.primary_pad_max_consumables = 5;
        cfg.overlay.center_opacity = 0.45;
        cfg.overlay.spell_anchor_x = 0.111;
        cfg.overlay.spell_anchor_y = 0.777;
        cfg.overlay.consumable_anchor_x = 0.105;
        cfg.overlay.consumable_anchor_y = 0.912;
        cfg.trigger_mode = TriggerMode::HoverOnly;
        cfg.lock_slot1_default_spell = false;
        cfg.lock_slot1_default_consumable = false;
        cfg.catalyst_heavy_casts_slot2 = false;
        cfg.rotate_spell_zones_half_step = true;
        cfg.rotate_consumable_zones_half_step = true;
        cfg.hard_press_charge_enabled = false;
        cfg.charge_pressure_threshold = 1.15;
        cfg.full_charge_hold_ms = 2100;
        cfg.haptics_enabled = false;
        cfg.haptic_hover_ticks = false;
        cfg.haptic_strength = 0.45;
        Arc::make_mut(&mut cfg.custom_spell_names).insert(4000, "Custom Pebble".to_string());
        Arc::make_mut(&mut cfg.custom_item_names).insert(1014, "Crimson Estus".to_string());
        Arc::make_mut(&mut cfg.custom_weapon_names).insert(3_000_000, "Baemore".to_string());
        let serialized = toml::to_string_pretty(&cfg).expect("config should serialize");
        let parsed = ModConfig::from_toml_str(&serialized).expect("serialized config should parse");
        assert_eq!(parsed.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(parsed.left_pad_assignment, PadAssignment::Consumables);
        assert_eq!(parsed.cast_hand, CastHand::Auto);
        assert_eq!(parsed.primary_pad_max_spells, 6);
        assert_eq!(parsed.primary_pad_max_consumables, 5);
        assert_eq!(parsed.trigger_mode, TriggerMode::HoverOnly);
        assert!(!parsed.trigger_mode.casts_from_touchpad());
        assert!(!parsed.lock_slot1_default_spell);
        assert!(!parsed.lock_slot1_default_consumable);
        assert!(!parsed.to_state_config().lock_slot1_default_spell);
        assert!(!parsed.to_state_config().lock_slot1_default_consumable);
        assert!(!parsed.catalyst_heavy_casts_slot2);
        assert!(!parsed.to_state_config().catalyst_heavy_casts_slot2);
        assert!(parsed.rotate_spell_zones_half_step);
        assert!(parsed.rotate_consumable_zones_half_step);
        assert!(parsed.to_state_config().rotate_spell_zones_half_step);
        assert!(parsed.to_state_config().rotate_consumable_zones_half_step);
        assert!(!parsed.hard_press_charge_enabled);
        assert!((parsed.charge_pressure_threshold - 1.15).abs() < 1e-6);
        assert_eq!(parsed.full_charge_hold_ms, 2100);
        assert!(!parsed.haptics_enabled);
        assert!(!parsed.haptic_hover_ticks);
        assert!((parsed.haptic_strength - 0.45).abs() < 1e-6);
        assert!((parsed.overlay.center_opacity - 0.45).abs() < 1e-6);
        assert!((parsed.overlay.spell_anchor_x - 0.111).abs() < 1e-6);
        assert!((parsed.overlay.spell_anchor_y - 0.777).abs() < 1e-6);
        assert!((parsed.overlay.consumable_anchor_x - 0.105).abs() < 1e-6);
        assert!((parsed.overlay.consumable_anchor_y - 0.912).abs() < 1e-6);
        let parsed_state = parsed.to_state_config();
        assert_eq!(parsed_state.trigger_mode, TriggerMode::HoverOnly);
        assert!(!parsed_state.hard_press_charge_enabled);
        assert!((parsed_state.charge_pressure_threshold - 1.15).abs() < 1e-6);
        assert_eq!(parsed_state.full_charge_hold_ms, 2100);
        assert_eq!(
            parsed.custom_spell_names.get(&4000).map(String::as_str),
            Some("Custom Pebble")
        );
        assert_eq!(
            parsed.custom_item_names.get(&1014).map(String::as_str),
            Some("Crimson Estus")
        );
        assert_eq!(
            parsed.custom_weapon_names.get(&3_000_000).map(String::as_str),
            Some("Baemore")
        );

        // Legacy config files containing removed keys still load cleanly.
        let legacy_toml = "cast_hand = \"Auto\"\ncenter_deadzone = 0.24\nswitch_spell_on_hover = true\nright_pad_layout = \"Radial8\"\nleft_pad_layout = \"Radial4\"\n";
        let legacy = ModConfig::from_toml_str(legacy_toml)
            .expect("legacy config keys should be ignored cleanly");
        assert_eq!(legacy.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(legacy.left_pad_assignment, PadAssignment::SpellOverflow);
        assert_eq!(legacy.primary_pad_max_spells, DEFAULT_PRIMARY_PAD_MAX_SPELLS);
        assert!((legacy.center_deadzone - 0.24).abs() < 1e-6);
        assert_eq!(legacy.trigger_mode, TriggerMode::Click);
        assert!((legacy.overlay.center_opacity - 0.0).abs() < 1e-6);

        // Out-of-range primary_pad_max_spells & consumables clamp safely in StateConfig.
        let mut clamped = ModConfig {
            primary_pad_max_spells: 0,
            primary_pad_max_consumables: 0,
            ..Default::default()
        };
        assert_eq!(clamped.to_state_config().primary_pad_max_spells, 1);
        assert_eq!(clamped.to_state_config().primary_pad_max_consumables, 1);
        clamped.primary_pad_max_spells = 99;
        clamped.primary_pad_max_consumables = 99;
        assert_eq!(
            clamped.to_state_config().primary_pad_max_spells,
            MAX_PRIMARY_PAD_SPELLS
        );
        assert_eq!(
            clamped.to_state_config().primary_pad_max_consumables,
            MAX_PRIMARY_PAD_CONSUMABLES
        );

        let dup_toml = "[custom_spell_names]\n4000 = \"A\"\n04000 = \"B\"\n";
        let dup_err = ModConfig::from_toml_str(dup_toml)
            .expect_err("duplicate numeric spell IDs must be rejected");
        assert!(dup_err.contains("duplicate ID 4000"), "{dup_err}");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn custom_name_table_errors_do_not_mislabel_items_and_weapons_as_spells() {
        for table in ["custom_item_names", "custom_weapon_names"] {
            let dup_err =
                ModConfig::from_toml_str(&format!("[{table}]\n1014 = \"A\"\n01014 = \"B\"\n"))
                    .expect_err("duplicate numeric IDs must be rejected");
            assert!(dup_err.contains("duplicate ID 1014"), "{dup_err}");
            assert!(!dup_err.contains("spell"), "{dup_err}");

            let bad_err = ModConfig::from_toml_str(&format!("[{table}]\nabc = \"A\"\n"))
                .expect_err("non-numeric IDs must be rejected");
            assert!(bad_err.contains("invalid ID 'abc'"), "{bad_err}");
            assert!(!bad_err.contains("spell"), "{bad_err}");
        }
    }

    fn fresh_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "er_sc_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir(&dir).expect("should create fresh test dir");
        dir
    }

    /// `er-steamcontroller.toml` exactly as `ModConfig::save` wrote it at commit `8ed02ff`, the
    /// last release before the shared settings moved into the flattened `StateConfig`: once for
    /// `ModConfig::default()` and once with every setting changed and one custom name per table.
    const RELEASED_DEFAULT_TOML: &str = include_str!("../testdata/config-default-8ed02ff.toml");
    const RELEASED_CUSTOM_TOML: &str = include_str!("../testdata/config-custom-8ed02ff.toml");

    /// The config as the keys and values `save` writes, independent of key order.
    fn saved_table(cfg: &ModConfig) -> toml::Table {
        toml::Table::try_from(cfg).expect("config should serialize to a TOML table")
    }

    fn parse_table(contents: &str) -> toml::Table {
        contents.parse().expect("fixture should be valid TOML")
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn released_default_config_loads_as_defaults() {
        let loaded = ModConfig::from_toml_str(RELEASED_DEFAULT_TOML)
            .expect("released default config should load");
        assert_eq!(loaded, ModConfig::default());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn released_configs_save_back_to_the_same_keys_and_values() {
        for released in [RELEASED_DEFAULT_TOML, RELEASED_CUSTOM_TOML] {
            let loaded =
                ModConfig::from_toml_str(released).expect("released config should load");
            // Same flat key names, same tables, same values: only the key order may differ.
            assert_eq!(saved_table(&loaded), parse_table(released));
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn each_missing_key_takes_its_default_without_disturbing_other_keys() {
        let defaults = parse_table(RELEASED_DEFAULT_TOML);
        let custom = parse_table(RELEASED_CUSTOM_TOML);
        let load = |table: &toml::Table| {
            let text = toml::to_string(table).expect("table should serialize");
            let cfg = ModConfig::from_toml_str(&text)
                .unwrap_or_else(|e| panic!("config should load: {e}\n{text}"));
            saved_table(&cfg)
        };

        for key in defaults.keys() {
            let mut file = custom.clone();
            file.remove(key);
            let mut expected = custom.clone();
            expected.insert(key.clone(), defaults[key].clone());
            assert_eq!(load(&file), expected, "top-level key `{key}` missing");
        }
        let default_overlay = defaults["overlay"].as_table().expect("overlay table");
        for key in default_overlay.keys() {
            let mut file = custom.clone();
            let mut expected = custom.clone();
            let overlay = |t: &mut toml::Table| t["overlay"].as_table_mut().cloned();
            let mut file_overlay = overlay(&mut file).expect("overlay table");
            file_overlay.remove(key);
            file.insert("overlay".to_string(), toml::Value::Table(file_overlay));
            let mut expected_overlay = overlay(&mut expected).expect("overlay table");
            expected_overlay.insert(key.clone(), default_overlay[key].clone());
            expected.insert("overlay".to_string(), toml::Value::Table(expected_overlay));
            assert_eq!(load(&file), expected, "overlay key `{key}` missing");
        }
        assert_eq!(load(&toml::Table::new()), defaults, "empty file");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn unknown_and_removed_keys_are_ignored() {
        let custom = parse_table(RELEASED_CUSTOM_TOML);
        let mut file = custom.clone();
        // Keys removed in earlier releases, plus unknown scalars, arrays, dates, and tables.
        file.insert("switch_spell_on_hover".to_string(), true.into());
        file.insert("right_pad_layout".to_string(), "Radial8".into());
        file.insert("left_pad_layout".to_string(), "Radial4".into());
        file.insert("unknown_number".to_string(), 7.into());
        file.insert("unknown_array".to_string(), vec![1, 2, 3].into());
        file.insert(
            "unknown_date".to_string(),
            toml::Value::Datetime("1979-05-27T07:32:00Z".parse().expect("valid datetime")),
        );
        file.insert("unknown_table".to_string(), toml::Value::Table(custom.clone()));
        file["overlay"]
            .as_table_mut()
            .expect("overlay table")
            .insert("unknown_overlay_key".to_string(), 0.5.into());

        let text = toml::to_string(&file).expect("table should serialize");
        let loaded = ModConfig::from_toml_str(&text)
            .unwrap_or_else(|e| panic!("unknown keys should be ignored: {e}\n{text}"));
        assert_eq!(saved_table(&loaded), custom);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn save_then_load_round_trips_every_field() {
        let dir = fresh_temp_dir("round_trip");
        let path = dir.join("er-steamcontroller.toml");
        // The default config has empty custom name tables; the custom one has every setting
        // changed and an entry in each table.
        for released in [RELEASED_DEFAULT_TOML, RELEASED_CUSTOM_TOML] {
            let cfg = ModConfig::from_toml_str(released).expect("released config should load");
            let pretty = toml::to_string_pretty(&cfg).expect("config should serialize");
            for table in ["[overlay]", "[custom_spell_names]", "[custom_item_names]", "[custom_weapon_names]"] {
                assert!(pretty.contains(table), "missing {table} in:\n{pretty}");
            }
            assert_eq!(ModConfig::from_toml_str(&pretty).expect("saved text should load"), cfg);

            cfg.save(&path).expect("save should succeed");
            assert_eq!(ModConfig::load_or_create(&path).expect("saved file should load"), cfg);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn save_replaces_existing_file_and_leaves_no_temp_file() {
        let dir = fresh_temp_dir("save_replace");
        let path = dir.join("er-steamcontroller.toml");
        fs::write(&path, "cast_hand = \"Left\"\n").expect("should seed existing config");

        let mut cfg = ModConfig {
            primary_pad_max_spells: 7,
            ..Default::default()
        };
        Arc::make_mut(&mut cfg.custom_item_names).insert(1014, "Crimson Estus".to_string());
        cfg.save(&path).expect("save over an existing file should succeed");

        let reloaded = ModConfig::load_or_create(&path).expect("saved config should load");
        assert_eq!(reloaded.cast_hand, CastHand::Auto);
        assert_eq!(reloaded.primary_pad_max_spells, 7);
        assert_eq!(
            reloaded.custom_item_names.get(&1014).map(String::as_str),
            Some("Crimson Estus")
        );
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("test dir should be readable")
            .map(|e| e.expect("dir entry").file_name())
            .collect();
        assert_eq!(entries, [std::ffi::OsString::from("er-steamcontroller.toml")]);
        let _ = fs::remove_dir_all(&dir);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn failed_save_leaves_existing_file_untouched() {
        let dir = fresh_temp_dir("save_fail");
        let path = dir.join("er-steamcontroller.toml");
        let original = "[custom_spell_names]\n4000 = \"Keep Me\"\n";
        fs::write(&path, original).expect("should seed existing config");
        // A directory squatting on the temp file path makes the temp write fail on every OS.
        fs::create_dir(dir.join("er-steamcontroller.toml.tmp")).expect("should block temp path");

        let err = ModConfig::default()
            .save(&path)
            .expect_err("save must fail when the temp file cannot be written");
        assert!(err.starts_with("write failed"), "{err}");
        assert_eq!(
            fs::read_to_string(&path).expect("original config should still exist"),
            original
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn failed_rename_removes_temp_file() {
        let dir = fresh_temp_dir("save_rename_fail");
        // A directory at the target path lets the temp write succeed but makes the rename fail
        // on every OS.
        let path = dir.join("er-steamcontroller.toml");
        fs::create_dir(&path).expect("should block target path");

        let err = ModConfig::default()
            .save(&path)
            .expect_err("save must fail when the rename cannot replace the target");
        assert!(err.starts_with("rename failed"), "{err}");
        assert!(
            !dir.join("er-steamcontroller.toml.tmp").exists(),
            "temp file must be removed after a failed rename"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn legacy_split_order_secondary_enabled_and_rotate_keys_migrate_cleanly() {
        // RightFirst + secondary disabled -> Right = Spells, Left = Disabled; rotate migrates.
        let m1 = ModConfig::from_toml_str(
            "split_order = \"RightFirst\"\nsecondary_pad_enabled = false\nrotate_zones_half_step = true\n",
        )
        .expect("legacy right-first disabled should parse");
        assert_eq!(m1.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(m1.left_pad_assignment, PadAssignment::Disabled);
        assert!(m1.rotate_spell_zones_half_step);
        assert!(!m1.rotate_consumable_zones_half_step);

        // LeftFirst + secondary enabled -> Left = Spells, Right = SpellOverflow.
        let m2 = ModConfig::from_toml_str(
            "split_order = \"LeftFirst\"\nsecondary_pad_enabled = true\n",
        )
        .expect("legacy left-first enabled should parse");
        assert_eq!(m2.left_pad_assignment, PadAssignment::Spells);
        assert_eq!(m2.right_pad_assignment, PadAssignment::SpellOverflow);

        // LeftFirst + secondary disabled -> Left = Spells, Right = Disabled.
        let m3 = ModConfig::from_toml_str(
            "split_order = \"LeftFirst\"\nsecondary_pad_enabled = false\n",
        )
        .expect("legacy left-first disabled should parse");
        assert_eq!(m3.left_pad_assignment, PadAssignment::Spells);
        assert_eq!(m3.right_pad_assignment, PadAssignment::Disabled);

        // Explicit new per-pad keys take precedence over lingering legacy keys.
        let m4 = ModConfig::from_toml_str(
            "right_pad_assignment = \"Consumables\"\nleft_pad_assignment = \"Spells\"\nsplit_order = \"RightFirst\"\nsecondary_pad_enabled = false\nrotate_spell_zones_half_step = false\nrotate_zones_half_step = true\n",
        )
        .expect("explicit new keys should override legacy keys");
        assert_eq!(m4.right_pad_assignment, PadAssignment::Consumables);
        assert_eq!(m4.left_pad_assignment, PadAssignment::Spells);
        assert!(!m4.rotate_spell_zones_half_step);

        // Partial legacy configs: secondary_pad_enabled alone, rotate alone, and single new key + legacy.
        let m5 = ModConfig::from_toml_str("secondary_pad_enabled = false\n")
            .expect("secondary_pad_enabled alone should migrate");
        assert_eq!(m5.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(m5.left_pad_assignment, PadAssignment::Disabled);

        let m6 = ModConfig::from_toml_str("rotate_zones_half_step = true\n")
            .expect("rotate_zones_half_step alone should migrate");
        assert_eq!(m6.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(m6.left_pad_assignment, PadAssignment::SpellOverflow);
        assert!(m6.rotate_spell_zones_half_step);

        let m7 = ModConfig::from_toml_str(
            "left_pad_assignment = \"Consumables\"\nsplit_order = \"LeftFirst\"\nsecondary_pad_enabled = false\n",
        )
        .expect("single new key skips legacy pad migration");
        assert_eq!(m7.left_pad_assignment, PadAssignment::Consumables);
        assert_eq!(m7.right_pad_assignment, PadAssignment::Spells);

        // Legacy overlay.shared_anchor_x/y migrate into spell_anchor_x/y when absent,
        // while explicit spell_anchor_x/y take precedence.
        let m8 = ModConfig::from_toml_str(
            "[overlay]\nshared_anchor_x = 0.145\nshared_anchor_y = 0.805\n",
        )
        .expect("legacy shared_anchor should migrate");
        assert!((m8.overlay.spell_anchor_x - 0.145).abs() < 1e-6);
        assert!((m8.overlay.spell_anchor_y - 0.805).abs() < 1e-6);
        assert!((m8.overlay.consumable_anchor_x - 0.097).abs() < 1e-6);
        assert!((m8.overlay.consumable_anchor_y - 0.893).abs() < 1e-6);

        let m9 = ModConfig::from_toml_str(
            "[overlay]\nshared_anchor_x = 0.145\nspell_anchor_x = 0.222\nshared_anchor_y = 0.805\n",
        )
        .expect("explicit spell_anchor_x should override legacy shared_anchor_x");
        assert!((m9.overlay.spell_anchor_x - 0.222).abs() < 1e-6);
        assert!((m9.overlay.spell_anchor_y - 0.805).abs() < 1e-6);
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

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_config_defaults_and_toml_round_trip() {
        let def = ModConfig::default();
        assert_eq!(def.hardswap_hand, HardswapHand::RightActive);
        assert_eq!(def.hardswap_max_weapons, DEFAULT_HARDSWAP_MAX_WEAPONS);
        assert_eq!(def.primary_pad_max_hardswaps, DEFAULT_HARDSWAP_MAX_WEAPONS);
        assert!(!def.rotate_hardswap_zones_half_step);
        assert!((def.overlay.right_weapon_anchor_x - 0.146).abs() < 1e-6);
        assert!((def.overlay.right_weapon_anchor_y - 0.841).abs() < 1e-6);
        assert!((def.overlay.left_weapon_anchor_x - 0.047).abs() < 1e-6);
        assert!((def.overlay.left_weapon_anchor_y - 0.841).abs() < 1e-6);

        let custom = ModConfig::from_toml_str(
            "right_pad_assignment = \"Hardswaps\"\n\
             left_pad_assignment = \"HardswapOverflow\"\n\
             hardswap_hand = \"MatchPad\"\n\
             hardswap_max_weapons = 8\n\
             primary_pad_max_hardswaps = 5\n\
             rotate_hardswap_zones_half_step = true\n\
             [overlay]\n\
             right_weapon_anchor_x = 0.155\n\
             right_weapon_anchor_y = 0.850\n\
             left_weapon_anchor_x = 0.060\n\
             left_weapon_anchor_y = 0.848\n",
        )
        .expect("Hardswaps TOML config should parse cleanly");
        assert_eq!(custom.right_pad_assignment, PadAssignment::Hardswaps);
        assert_eq!(custom.left_pad_assignment, PadAssignment::HardswapOverflow);
        assert_eq!(custom.hardswap_hand, HardswapHand::MatchPad);
        assert_eq!(custom.hardswap_max_weapons, 8);
        assert_eq!(custom.primary_pad_max_hardswaps, 5);
        assert!(custom.rotate_hardswap_zones_half_step);
        assert!((custom.overlay.right_weapon_anchor_x - 0.155).abs() < 1e-6);
        assert!((custom.overlay.left_weapon_anchor_x - 0.060).abs() < 1e-6);

        let state_cfg = custom.to_state_config();
        assert_eq!(state_cfg.hardswap_hand, HardswapHand::MatchPad);
        assert_eq!(state_cfg.hardswap_max_weapons, 8);
        assert_eq!(state_cfg.primary_pad_max_hardswaps, 5);
        assert!(state_cfg.rotate_hardswap_zones_half_step);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn split_sprint_dodge_config_defaults_and_toml_round_trip() {
        let def = ModConfig::default();
        assert!(!def.split_sprint_dodge);
        assert_eq!(def.sprint_back_paddle, BackPaddle::R5);
        assert!(!def.toggle_sprint);

        let parsed = ModConfig::from_toml_str(
            "split_sprint_dodge = true\nsprint_back_paddle = \"L4\"\ntoggle_sprint = true\n",
        )
        .expect("split_sprint_dodge TOML should parse cleanly");
        assert!(parsed.split_sprint_dodge);
        assert_eq!(parsed.sprint_back_paddle, BackPaddle::L4);
        assert!(parsed.toggle_sprint);

        let serialized = toml::to_string_pretty(&parsed).expect("serialize ModConfig");
        assert!(serialized.contains("split_sprint_dodge = true"));
        assert!(serialized.contains("sprint_back_paddle = \"L4\""));
        assert!(serialized.contains("toggle_sprint = true"));
        let reparsed = ModConfig::from_toml_str(&serialized).expect("reparse serialized TOML");
        assert!(reparsed.split_sprint_dodge);
        assert_eq!(reparsed.sprint_back_paddle, BackPaddle::L4);
        assert!(reparsed.toggle_sprint);
    }
}
