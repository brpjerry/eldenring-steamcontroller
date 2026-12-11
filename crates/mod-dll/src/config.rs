use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use er_sc_core::{
    BackPaddle, CastHand, DEFAULT_HAPTIC_STRENGTH, DEFAULT_TRACKPAD_CORNER_RATIO, PadCategory,
    PadSide, PerPad, StateConfig,
};

use crate::hdr::{
    DEFAULT_HDR_PAPER_WHITE_NITS, MAX_HDR_PAPER_WHITE_NITS, MIN_HDR_PAPER_WHITE_NITS,
};
use serde::{Deserialize, Serialize};

pub const AUTO_SAVE_DEBOUNCE: Duration = Duration::from_millis(350);
pub const AUTO_SAVE_MAX_DELAY: Duration = Duration::from_millis(1000);

/// Bounds of `OverlayConfig::wheel_radius_px`, in 1080p pixels: the range of the Overlay Size
/// slider, and what a loaded value is clamped into. The minimum is about the smallest size at
/// which a four-item wheel still gets its minimum icon size (see `compute_icon_layout`).
pub const WHEEL_RADIUS_PX_MIN: f32 = 90.0;
pub const WHEEL_RADIUS_PX_MAX: f32 = 260.0;
/// Bounds of every overlay anchor coordinate, as a fraction of the screen: the range of the
/// anchor sliders, and what a loaded value is clamped into.
pub const ANCHOR_MIN: f32 = 0.020;
pub const ANCHOR_MAX: f32 = 0.980;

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
    /// Pad roles and trigger/charge tuning shared with the core state machine. Flattened: its
    /// fields are top-level keys of the TOML file, next to the ones below.
    #[serde(flatten, deserialize_with = "deserialize_state")]
    pub state: StateConfig,
    /// Which hand casts spells triggered from the touchpads. Default: Auto.
    pub cast_hand: CastHand,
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
    /// transitions, the settings panel opening, or disconnect.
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
            state: StateConfig::default(),
            cast_hand: CastHand::Auto,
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

/// Decodes the flattened [`StateConfig`] from the keys `ModConfig` did not consume. serde's own
/// flatten reports a bad value without its key; going through a TOML table keeps TOML's
/// "in `key`" on the error.
fn deserialize_state<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<StateConfig, D::Error> {
    toml::Table::deserialize(deserializer)?
        .try_into()
        .map_err(serde::de::Error::custom)
}

/// Moves `table[old]` to `table[new]`, unless `new` is already set (the newer key wins) or the
/// legacy value has the wrong type (it stays behind and is ignored like any unknown key).
fn rename_if_absent(
    table: &mut toml::Table,
    old: &str,
    new: &str,
    is_expected_type: fn(&toml::Value) -> bool,
) {
    if !table.contains_key(new)
        && table.get(old).is_some_and(is_expected_type)
        && let Some(value) = table.remove(old)
    {
        table.insert(new.to_string(), value);
    }
}

/// Rewrites keys written by older releases into their current names: `rotate_zones_half_step`,
/// `overlay.shared_anchor_x/y`, and the `split_order` / `secondary_pad_enabled` pair that the
/// per-pad roles replaced.
fn migrate_legacy_keys(table: &mut toml::Table) {
    rename_if_absent(
        table,
        "rotate_zones_half_step",
        "rotate_spell_zones_half_step",
        toml::Value::is_bool,
    );
    if let Some(overlay) = table.get_mut("overlay").and_then(toml::Value::as_table_mut) {
        let is_number = |v: &toml::Value| v.is_float() || v.is_integer();
        rename_if_absent(overlay, "shared_anchor_x", "spell_anchor_x", is_number);
        rename_if_absent(overlay, "shared_anchor_y", "spell_anchor_y", is_number);
    }
    if table.contains_key("right_pad_assignment") || table.contains_key("left_pad_assignment") {
        return;
    }
    let split_order = table.get("split_order").and_then(toml::Value::as_str);
    let secondary_enabled = table
        .get("secondary_pad_enabled")
        .and_then(toml::Value::as_bool);
    if split_order.is_none() && secondary_enabled.is_none() {
        return;
    }
    let secondary = if secondary_enabled.unwrap_or(true) {
        "SpellOverflow"
    } else {
        "Disabled"
    };
    let (right, left) = if split_order == Some("LeftFirst") {
        (secondary, "Spells")
    } else {
        ("Spells", secondary)
    };
    table.insert("right_pad_assignment".to_string(), right.into());
    table.insert("left_pad_assignment".to_string(), left.into());
}

const CONFIG_HEADER_COMMENT: &str = "\
# Elden Ring Steam Controller Mod configuration
# Edit this file only while the game is closed; the in-game settings panel
# auto-saves changes here.
#
# Common Windows virtual-key codes for `settings_toggle_vk`:
#   Navigation keys (above the arrow keys):
#     Insert = 45 (0x2D)      Home = 36 (0x24)      Page Up   = 33 (0x21, default)
#     Delete = 46 (0x2E)      End  = 35 (0x23)      Page Down = 34 (0x22)
#   Function keys:
#     F1  = 112 (0x70)   F2  = 113 (0x71)   F3  = 114 (0x72)   F4  = 115 (0x73)
#     F5  = 116 (0x74)   F6  = 117 (0x75)   F7  = 118 (0x76)   F8  = 119 (0x77)
#     F9  = 120 (0x78)   F10 = 121 (0x79)   F11 = 122 (0x7A)   F12 = 123 (0x7B)
#   Lock / system keys:
#     Scroll Lock = 145 (0x91)   Pause = 19 (0x13)

";

impl ModConfig {
    /// Serializes this config to TOML with the hotkey virtual-key reference header.
    pub fn to_toml_string(&self) -> Result<String, String> {
        let body = toml::to_string_pretty(self).map_err(|e| format!("serialize failed: {e}"))?;
        Ok(format!("{CONFIG_HEADER_COMMENT}{body}"))
    }

    /// Parses a TOML config string, migrating legacy keys (see [`migrate_legacy_keys`]) when the
    /// newer keys are not present and clamping the bounded settings into range.
    pub fn from_toml_str(contents: &str) -> Result<Self, String> {
        let mut table: toml::Table = toml::from_str(contents).map_err(|e| e.to_string())?;
        migrate_legacy_keys(&mut table);
        let mut cfg: Self = table.try_into().map_err(|e| e.to_string())?;
        cfg.sanitize();
        Ok(cfg)
    }

    /// Clamps every bounded setting into its documented range ([`StateConfig::sanitize`] and
    /// [`OverlayConfig::sanitize`]). Run it on any config that came from outside (a loaded file,
    /// a settings-panel edit) before the config is used.
    pub fn sanitize(&mut self) {
        self.state.sanitize();
        self.overlay.sanitize();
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
        let encoded = self.to_toml_string()?;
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
    /// Master switch for rendering the in-game wheel overlay.
    pub enabled: bool,
    /// When true, show the wheels even when not touching a touchpad.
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
    /// Paper-white brightness (nits, `80..=600`, default `200`) used to encode the overlay and
    /// settings UI when Elden Ring outputs to an HDR swapchain. Ignored in SDR.
    pub hdr_paper_white_nits: f32,
}

impl OverlayConfig {
    /// Each pad's wheel anchor `[x, y]` when `always_show` is on.
    pub fn pad_anchors(&self) -> PerPad<[f32; 2]> {
        PerPad {
            left: [self.left_anchor_x, self.left_anchor_y],
            right: [self.right_anchor_x, self.right_anchor_y],
        }
    }

    /// The tap-to-show anchor `[x, y]` of a `category` wheel. A Hardswaps wheel sits on the
    /// armament slot of the hand it swaps into.
    pub fn category_anchor(&self, category: PadCategory, hardswap_right_hand: bool) -> [f32; 2] {
        match category {
            PadCategory::Spells => [self.spell_anchor_x, self.spell_anchor_y],
            PadCategory::Consumables => [self.consumable_anchor_x, self.consumable_anchor_y],
            PadCategory::Hardswaps if hardswap_right_hand => {
                [self.right_weapon_anchor_x, self.right_weapon_anchor_y]
            }
            PadCategory::Hardswaps => [self.left_weapon_anchor_x, self.left_weapon_anchor_y],
        }
    }

    /// Clamps every float into its range, and a NaN to the field's default, so the drawing code
    /// uses them as they are: `pad_corner_ratio`, `opacity` and `center_opacity` into their
    /// documented ranges, the size and the anchors into the bounds of their settings sliders.
    pub fn sanitize(&mut self) {
        let default = Self::default();
        let clamp = |value: &mut f32, min: f32, max: f32, nan: f32| {
            *value = if value.is_nan() {
                nan
            } else {
                value.clamp(min, max)
            };
        };
        clamp(
            &mut self.pad_corner_ratio,
            0.0,
            0.5,
            default.pad_corner_ratio,
        );
        clamp(&mut self.opacity, 0.0, 1.0, default.opacity);
        clamp(&mut self.center_opacity, 0.0, 1.0, default.center_opacity);
        clamp(
            &mut self.wheel_radius_px,
            WHEEL_RADIUS_PX_MIN,
            WHEEL_RADIUS_PX_MAX,
            default.wheel_radius_px,
        );
        clamp(
            &mut self.hdr_paper_white_nits,
            MIN_HDR_PAPER_WHITE_NITS,
            MAX_HDR_PAPER_WHITE_NITS,
            default.hdr_paper_white_nits,
        );
        for (anchor, nan) in [
            (&mut self.spell_anchor_x, default.spell_anchor_x),
            (&mut self.spell_anchor_y, default.spell_anchor_y),
            (&mut self.consumable_anchor_x, default.consumable_anchor_x),
            (&mut self.consumable_anchor_y, default.consumable_anchor_y),
            (
                &mut self.right_weapon_anchor_x,
                default.right_weapon_anchor_x,
            ),
            (
                &mut self.right_weapon_anchor_y,
                default.right_weapon_anchor_y,
            ),
            (&mut self.left_weapon_anchor_x, default.left_weapon_anchor_x),
            (&mut self.left_weapon_anchor_y, default.left_weapon_anchor_y),
            (&mut self.right_anchor_x, default.right_anchor_x),
            (&mut self.right_anchor_y, default.right_anchor_y),
            (&mut self.left_anchor_x, default.left_anchor_x),
            (&mut self.left_anchor_y, default.left_anchor_y),
        ] {
            clamp(anchor, ANCHOR_MIN, ANCHOR_MAX, nan);
        }
    }

    /// `side`'s `always_show` anchor `[x, y]`, for the settings panel to edit in place.
    pub fn pad_anchor_mut(&mut self, side: PadSide) -> [&mut f32; 2] {
        match side {
            PadSide::Left => [&mut self.left_anchor_x, &mut self.left_anchor_y],
            PadSide::Right => [&mut self.right_anchor_x, &mut self.right_anchor_y],
        }
    }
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
            hdr_paper_white_nits: DEFAULT_HDR_PAPER_WHITE_NITS,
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
        let string_map: BTreeMap<String, &str> = map
            .iter()
            .map(|(k, v)| (k.to_string(), v.as_str()))
            .collect();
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
    use er_sc_core::{
        DEFAULT_HARDSWAP_MAX_WEAPONS, DEFAULT_PRIMARY_PAD_MAX_HARDSWAPS, HardswapHand,
        MAX_FULL_CHARGE_HOLD_MS, MAX_HARDSWAP_WEAPONS, MAX_PRIMARY_PAD_CONSUMABLES,
        MAX_PRIMARY_PAD_SPELLS, MIN_FULL_CHARGE_HOLD_MS, PadAssignment, PadFallback, TriggerMode,
    };

    use super::*;

    #[track_caller]
    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn overlay_pad_anchors_index_the_flat_anchor_keys_by_side() {
        let mut overlay = OverlayConfig {
            left_anchor_x: 0.1,
            left_anchor_y: 0.2,
            right_anchor_x: 0.3,
            right_anchor_y: 0.4,
            ..OverlayConfig::default()
        };
        assert_eq!(
            overlay.pad_anchors(),
            PerPad {
                left: [0.1, 0.2],
                right: [0.3, 0.4]
            }
        );

        let [x, y] = overlay.pad_anchor_mut(PadSide::Left);
        (*x, *y) = (0.5, 0.6);
        let [x, y] = overlay.pad_anchor_mut(PadSide::Right);
        (*x, *y) = (0.7, 0.8);
        assert_eq!(
            overlay.pad_anchors(),
            PerPad {
                left: [0.5, 0.6],
                right: [0.7, 0.8]
            }
        );
        assert_eq!((overlay.left_anchor_x, overlay.right_anchor_y), (0.5, 0.8));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn overlay_category_anchor_picks_the_category_and_hardswap_hand_keys() {
        let overlay = OverlayConfig {
            spell_anchor_x: 0.11,
            spell_anchor_y: 0.12,
            consumable_anchor_x: 0.21,
            consumable_anchor_y: 0.22,
            right_weapon_anchor_x: 0.31,
            right_weapon_anchor_y: 0.32,
            left_weapon_anchor_x: 0.41,
            left_weapon_anchor_y: 0.42,
            ..OverlayConfig::default()
        };
        // The hand only matters to a Hardswaps wheel.
        for hand in [false, true] {
            assert_eq!(
                overlay.category_anchor(PadCategory::Spells, hand),
                [0.11, 0.12]
            );
            assert_eq!(
                overlay.category_anchor(PadCategory::Consumables, hand),
                [0.21, 0.22]
            );
        }
        assert_eq!(
            overlay.category_anchor(PadCategory::Hardswaps, true),
            [0.31, 0.32]
        );
        assert_eq!(
            overlay.category_anchor(PadCategory::Hardswaps, false),
            [0.41, 0.42]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn defaults_match_the_core_state_defaults_and_documented_values() {
        let cfg = ModConfig::default();
        assert_eq!(cfg.state, StateConfig::default());
        assert_eq!(cfg.state.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(cfg.state.left_pad_assignment, PadAssignment::SpellOverflow);
        assert_eq!(cfg.state.primary_pad_max_spells, 4);
        assert_eq!(cfg.state.primary_pad_max_consumables, 4);
        assert_eq!(cfg.state.trigger_mode, TriggerMode::Click);
        assert!(cfg.state.lock_slot1_default_spell);
        assert!(cfg.state.lock_slot1_default_consumable);
        assert!(cfg.state.catalyst_heavy_casts_slot2);
        assert!(!cfg.state.rotate_spell_zones_half_step);
        assert!(!cfg.state.rotate_consumable_zones_half_step);
        assert_close(cfg.state.center_deadzone, 0.40);
        assert_close(cfg.state.pressure_click_threshold, 0.20);
        assert!(cfg.state.hard_press_charge_enabled);
        assert_close(cfg.state.charge_pressure_threshold, 0.40);
        assert_eq!(cfg.state.full_charge_hold_ms, 1800);
        assert_eq!(cfg.cast_hand, CastHand::Auto);
        assert!(cfg.haptics_enabled);
        assert!(cfg.haptic_hover_ticks);
        assert_close(cfg.haptic_strength, DEFAULT_HAPTIC_STRENGTH);
        assert_eq!(cfg.settings_toggle_vk, 0x21);
        assert_close(cfg.overlay.wheel_radius_px, 110.0);
        assert_close(cfg.overlay.center_opacity, 0.0);
        assert_close(cfg.overlay.spell_anchor_x, 0.097);
        assert_close(cfg.overlay.spell_anchor_y, 0.791);
        assert_close(cfg.overlay.consumable_anchor_x, 0.097);
        assert_close(cfg.overlay.consumable_anchor_y, 0.893);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn out_of_range_settings_are_clamped_on_load() {
        let low = ModConfig::from_toml_str(
            "primary_pad_max_spells = 0\nprimary_pad_max_consumables = 0\nhardswap_max_weapons = 0\nprimary_pad_max_hardswaps = 0\ncenter_deadzone = -1.0\nfull_charge_hold_ms = 5\n",
        )
        .expect("out-of-range values should load");
        assert_eq!(low.state.primary_pad_max_spells, 1);
        assert_eq!(low.state.primary_pad_max_consumables, 1);
        assert_eq!(low.state.hardswap_max_weapons, 1);
        assert_eq!(low.state.primary_pad_max_hardswaps, 1);
        assert_close(low.state.center_deadzone, 0.0);
        assert_eq!(low.state.full_charge_hold_ms, MIN_FULL_CHARGE_HOLD_MS);

        let high = ModConfig::from_toml_str(
            "primary_pad_max_spells = 99\nprimary_pad_max_consumables = 99\nhardswap_max_weapons = 99\nprimary_pad_max_hardswaps = 99\ncenter_deadzone = 5.0\nfull_charge_hold_ms = 99999\n",
        )
        .expect("out-of-range values should load");
        assert_eq!(high.state.primary_pad_max_spells, MAX_PRIMARY_PAD_SPELLS);
        assert_eq!(
            high.state.primary_pad_max_consumables,
            MAX_PRIMARY_PAD_CONSUMABLES
        );
        assert_eq!(high.state.hardswap_max_weapons, MAX_HARDSWAP_WEAPONS);
        assert_eq!(high.state.primary_pad_max_hardswaps, MAX_HARDSWAP_WEAPONS);
        assert_close(high.state.center_deadzone, 0.75);
        assert_eq!(high.state.full_charge_hold_ms, MAX_FULL_CHARGE_HOLD_MS);

        // TOML can spell NaN; it loads as the "no deadzone" it always behaved as, and saves as 0.
        let nan = ModConfig::from_toml_str("center_deadzone = nan\n").expect("nan should load");
        assert_eq!(nan.state.center_deadzone, 0.0);
        assert_eq!(saved_table(&nan)["center_deadzone"].as_float(), Some(0.0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn overlay_floats_load_clamped_and_nan_loads_as_the_default() {
        let out_of_range = ModConfig::from_toml_str(
            "[overlay]\nopacity = 3.0\ncenter_opacity = -1.0\npad_corner_ratio = 0.9\nhdr_paper_white_nits = 9000.0\n",
        )
        .expect("out-of-range values should load");
        assert_close(out_of_range.overlay.opacity, 1.0);
        assert_close(out_of_range.overlay.center_opacity, 0.0);
        assert_close(out_of_range.overlay.pad_corner_ratio, 0.5);
        assert_close(
            out_of_range.overlay.hdr_paper_white_nits,
            MAX_HDR_PAPER_WHITE_NITS,
        );

        let low_hdr = ModConfig::from_toml_str("[overlay]\nhdr_paper_white_nits = 10.0\n")
            .expect("low hdr_paper_white_nits should load");
        assert_close(
            low_hdr.overlay.hdr_paper_white_nits,
            MIN_HDR_PAPER_WHITE_NITS,
        );

        let nan = ModConfig::from_toml_str(
            "[overlay]\nopacity = nan\ncenter_opacity = nan\npad_corner_ratio = -nan\nhdr_paper_white_nits = nan\n",
        )
        .expect("nan should load");
        let default = OverlayConfig::default();
        assert_close(nan.overlay.opacity, default.opacity);
        assert_close(nan.overlay.center_opacity, default.center_opacity);
        assert_close(nan.overlay.pad_corner_ratio, default.pad_corner_ratio);
        assert_close(
            nan.overlay.hdr_paper_white_nits,
            default.hdr_paper_white_nits,
        );

        // In-range values load unchanged.
        let edited = ModConfig::from_toml_str(
            "[overlay]\nopacity = 0.5\ncenter_opacity = 0.3\npad_corner_ratio = 0.25\n",
        )
        .expect("in-range values should load");
        assert_close(edited.overlay.opacity, 0.5);
        assert_close(edited.overlay.center_opacity, 0.3);
        assert_close(edited.overlay.pad_corner_ratio, 0.25);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn overlay_size_and_anchors_load_clamped_to_their_slider_bounds() {
        const ANCHOR_KEYS: [&str; 12] = [
            "spell_anchor_x",
            "spell_anchor_y",
            "consumable_anchor_x",
            "consumable_anchor_y",
            "right_weapon_anchor_x",
            "right_weapon_anchor_y",
            "left_weapon_anchor_x",
            "left_weapon_anchor_y",
            "right_anchor_x",
            "right_anchor_y",
            "left_anchor_x",
            "left_anchor_y",
        ];
        // Every anchor key set to `anchor`, and the size to `size`, as the file would hold them.
        let load = |size: &str, anchor: &str| {
            let mut contents = format!("[overlay]\nwheel_radius_px = {size}\n");
            for key in ANCHOR_KEYS {
                contents.push_str(&format!("{key} = {anchor}\n"));
            }
            let cfg = ModConfig::from_toml_str(&contents).expect("the values should load");
            let saved = saved_table(&cfg);
            let anchors: Vec<f32> = ANCHOR_KEYS
                .iter()
                .map(|key| saved["overlay"][*key].as_float().expect("anchor is saved") as f32)
                .collect();
            (cfg.overlay.wheel_radius_px, anchors)
        };
        #[track_caller]
        fn assert_all_close(actual: &[f32], expected: f32) {
            assert_eq!(actual.len(), 12);
            for &value in actual {
                assert_close(value, expected);
            }
        }

        let (size, anchors) = load("5.0", "-1.0");
        assert_close(size, WHEEL_RADIUS_PX_MIN);
        assert_all_close(&anchors, ANCHOR_MIN);
        // A size saved when the slider went down to 70 comes up to the minimum.
        let (size, _) = load("70.0", "0.5");
        assert_close(size, 90.0);

        let (size, anchors) = load("9999.0", "inf");
        assert_close(size, WHEEL_RADIUS_PX_MAX);
        assert_all_close(&anchors, ANCHOR_MAX);

        // In-range values, the bounds included, load unchanged.
        let (size, anchors) = load("125.0", "0.5");
        assert_close(size, 125.0);
        assert_all_close(&anchors, 0.5);
        let (size, anchors) = load("90.0", "0.02");
        assert_close(size, 90.0);
        assert_all_close(&anchors, 0.02);

        // NaN loads as each field's own default.
        let (size, anchors) = load("nan", "nan");
        let default = OverlayConfig::default();
        assert_close(size, default.wheel_radius_px);
        let default_anchors = saved_table(&ModConfig::default());
        for (key, anchor) in ANCHOR_KEYS.iter().zip(anchors) {
            assert_close(
                anchor,
                default_anchors["overlay"][*key].as_float().unwrap() as f32,
            );
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn invalid_values_are_reported_with_their_key() {
        for (contents, key) in [
            ("trigger_mode = \"Bogus\"\n", "trigger_mode"),
            ("primary_pad_max_spells = -3\n", "primary_pad_max_spells"),
            ("cast_hand = \"NotAValidHand\"\n", "cast_hand"),
            ("[overlay]\nopacity = \"x\"\n", "overlay.opacity"),
        ] {
            let err =
                ModConfig::from_toml_str(contents).expect_err("an invalid value must be rejected");
            assert!(err.contains(key), "error should name `{key}`: {err}");
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn duplicate_numeric_custom_spell_ids_are_rejected() {
        let dup_err =
            ModConfig::from_toml_str("[custom_spell_names]\n4000 = \"A\"\n04000 = \"B\"\n")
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
        let dir =
            std::env::temp_dir().join(format!("er_sc_test_{tag}_{}_{}", std::process::id(), nanos));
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
        // If a default is changed on purpose later, expect the released value for that field
        // here instead of editing the fixture.
        let loaded = ModConfig::from_toml_str(RELEASED_DEFAULT_TOML)
            .expect("released default config should load");
        assert_eq!(loaded, ModConfig::default());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn released_custom_config_loads_every_value() {
        let loaded = ModConfig::from_toml_str(RELEASED_CUSTOM_TOML)
            .expect("released custom config should load");
        let expected = ModConfig {
            state: StateConfig {
                left_pad_assignment: PadAssignment::Consumables,
                right_pad_assignment: PadAssignment::Hardswaps,
                left_pad_fallback: PadFallback::None,
                right_pad_fallback: PadFallback::None,
                primary_pad_max_spells: 7,
                primary_pad_max_consumables: 3,
                hardswap_hand: HardswapHand::MatchPad,
                hardswap_max_weapons: 9,
                primary_pad_max_hardswaps: 6,
                trigger_mode: TriggerMode::HoverOnly,
                lock_slot1_default_spell: false,
                lock_slot1_default_consumable: false,
                catalyst_heavy_casts_slot2: false,
                rotate_spell_zones_half_step: true,
                rotate_consumable_zones_half_step: true,
                rotate_hardswap_zones_half_step: true,
                center_deadzone: 0.33,
                hysteresis_deg: 4.5,
                pressure_click_threshold: 0.35,
                hard_press_charge_enabled: false,
                charge_pressure_threshold: 1.15,
                full_charge_hold_ms: 2100,
                min_cast_pulse_frames: 6,
            },
            cast_hand: CastHand::Left,
            haptics_enabled: false,
            haptic_hover_ticks: false,
            haptic_strength: 0.45,
            split_sprint_dodge: true,
            sprint_back_paddle: BackPaddle::L4,
            toggle_sprint: true,
            settings_toggle_vk: 0x22,
            overlay: OverlayConfig {
                enabled: false,
                always_show: true,
                fade_out_ms: 400,
                wheel_radius_px: 96.5,
                pad_corner_ratio: 0.21,
                opacity: 0.8,
                center_opacity: 0.45,
                spell_anchor_x: 0.111,
                spell_anchor_y: 0.777,
                consumable_anchor_x: 0.105,
                consumable_anchor_y: 0.912,
                right_weapon_anchor_x: 0.155,
                right_weapon_anchor_y: 0.85,
                left_weapon_anchor_x: 0.06,
                left_weapon_anchor_y: 0.848,
                right_anchor_x: 0.7,
                right_anchor_y: 0.6,
                left_anchor_x: 0.3,
                left_anchor_y: 0.65,
                show_fp_cost: false,
                show_slot_badges: false,
                hdr_paper_white_nits: DEFAULT_HDR_PAPER_WHITE_NITS,
            },
            custom_spell_names: Arc::new(BTreeMap::from([(4000, "Custom Pebble".to_string())])),
            custom_item_names: Arc::new(BTreeMap::from([(1014, "Crimson Estus".to_string())])),
            custom_weapon_names: Arc::new(BTreeMap::from([(3_000_000, "Baemore".to_string())])),
        };
        assert_eq!(loaded, expected);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn released_configs_save_back_to_the_same_keys_and_values() {
        for released in [RELEASED_DEFAULT_TOML, RELEASED_CUSTOM_TOML] {
            let loaded = ModConfig::from_toml_str(released).expect("released config should load");
            // Same flat key names, same tables, same values: only the key order may differ,
            // plus keys added after 8ed02ff taking their defaults.
            let mut expected = parse_table(released);
            expected.insert("left_pad_fallback".to_string(), "None".into());
            expected.insert("right_pad_fallback".to_string(), "None".into());
            expected["overlay"]
                .as_table_mut()
                .expect("overlay table")
                .insert(
                    "hdr_paper_white_nits".to_string(),
                    toml::Value::Float(DEFAULT_HDR_PAPER_WHITE_NITS as f64),
                );
            assert_eq!(saved_table(&loaded), expected);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn each_missing_key_takes_its_default_without_disturbing_other_keys() {
        let defaults = saved_table(&ModConfig::default());
        let mut custom = parse_table(RELEASED_CUSTOM_TOML);
        custom.insert("left_pad_fallback".to_string(), "DPad".into());
        custom.insert("right_pad_fallback".to_string(), "RightStick".into());
        custom["overlay"]
            .as_table_mut()
            .expect("overlay table")
            .insert(
                "hdr_paper_white_nits".to_string(),
                toml::Value::Float(320.0),
            );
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
            file["overlay"]
                .as_table_mut()
                .expect("overlay table")
                .remove(key);
            let mut expected = custom.clone();
            expected["overlay"]
                .as_table_mut()
                .expect("overlay table")
                .insert(key.clone(), default_overlay[key].clone());
            assert_eq!(load(&file), expected, "overlay key `{key}` missing");
        }
        assert_eq!(load(&toml::Table::new()), defaults, "empty file");
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn unknown_and_removed_keys_are_ignored() {
        let mut custom = parse_table(RELEASED_CUSTOM_TOML);
        custom.insert("left_pad_fallback".to_string(), "None".into());
        custom.insert("right_pad_fallback".to_string(), "None".into());
        custom["overlay"]
            .as_table_mut()
            .expect("overlay table")
            .insert(
                "hdr_paper_white_nits".to_string(),
                toml::Value::Float(DEFAULT_HDR_PAPER_WHITE_NITS as f64),
            );
        let mut file = parse_table(RELEASED_CUSTOM_TOML);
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
        file.insert(
            "unknown_table".to_string(),
            toml::Value::Table(custom.clone()),
        );
        file["overlay"]
            .as_table_mut()
            .expect("overlay table")
            .insert("unknown_overlay_key".to_string(), 0.5.into());

        let text = toml::to_string(&file).expect("table should serialize");
        let loaded = ModConfig::from_toml_str(&text)
            .unwrap_or_else(|e| panic!("unknown keys should be ignored: {e}\n{text}"));
        assert_eq!(saved_table(&loaded), custom);

        let legacy = ModConfig::from_toml_str(
            "cast_hand = \"Auto\"\ncenter_deadzone = 0.24\nswitch_spell_on_hover = true\nright_pad_layout = \"Radial8\"\nleft_pad_layout = \"Radial4\"\n",
        )
        .expect("legacy config keys should be ignored cleanly");
        let mut expected = ModConfig::default();
        expected.state.center_deadzone = 0.24;
        assert_eq!(legacy, expected);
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
            for table in [
                "[overlay]",
                "[custom_spell_names]",
                "[custom_item_names]",
                "[custom_weapon_names]",
            ] {
                assert!(pretty.contains(table), "missing {table} in:\n{pretty}");
            }
            assert_eq!(
                ModConfig::from_toml_str(&pretty).expect("saved text should load"),
                cfg
            );

            cfg.save(&path).expect("save should succeed");
            assert_eq!(
                ModConfig::load_or_create(&path).expect("saved file should load"),
                cfg
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn save_replaces_existing_file_and_leaves_no_temp_file() {
        let dir = fresh_temp_dir("save_replace");
        let path = dir.join("er-steamcontroller.toml");
        fs::write(&path, "cast_hand = \"Left\"\n").expect("should seed existing config");

        let mut cfg = ModConfig::default();
        cfg.state.primary_pad_max_spells = 7;
        Arc::make_mut(&mut cfg.custom_item_names).insert(1014, "Crimson Estus".to_string());
        cfg.save(&path)
            .expect("save over an existing file should succeed");

        let on_disk = fs::read_to_string(&path).expect("saved config should be readable");
        assert!(
            on_disk.starts_with(CONFIG_HEADER_COMMENT),
            "save() must write CONFIG_HEADER_COMMENT to disk"
        );
        let reloaded = ModConfig::load_or_create(&path).expect("saved config should load");
        assert_eq!(reloaded.cast_hand, CastHand::Auto);
        assert_eq!(reloaded.state.primary_pad_max_spells, 7);
        assert_eq!(
            reloaded.custom_item_names.get(&1014).map(String::as_str),
            Some("Crimson Estus")
        );
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("test dir should be readable")
            .map(|e| e.expect("dir entry").file_name())
            .collect();
        assert_eq!(
            entries,
            [std::ffi::OsString::from("er-steamcontroller.toml")]
        );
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
        assert_eq!(m1.state.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(m1.state.left_pad_assignment, PadAssignment::Disabled);
        assert!(m1.state.rotate_spell_zones_half_step);
        assert!(!m1.state.rotate_consumable_zones_half_step);

        // LeftFirst + secondary enabled -> Left = Spells, Right = SpellOverflow.
        let m2 =
            ModConfig::from_toml_str("split_order = \"LeftFirst\"\nsecondary_pad_enabled = true\n")
                .expect("legacy left-first enabled should parse");
        assert_eq!(m2.state.left_pad_assignment, PadAssignment::Spells);
        assert_eq!(m2.state.right_pad_assignment, PadAssignment::SpellOverflow);

        // LeftFirst + secondary disabled -> Left = Spells, Right = Disabled.
        let m3 = ModConfig::from_toml_str(
            "split_order = \"LeftFirst\"\nsecondary_pad_enabled = false\n",
        )
        .expect("legacy left-first disabled should parse");
        assert_eq!(m3.state.left_pad_assignment, PadAssignment::Spells);
        assert_eq!(m3.state.right_pad_assignment, PadAssignment::Disabled);

        // Explicit new per-pad keys take precedence over lingering legacy keys.
        let m4 = ModConfig::from_toml_str(
            "right_pad_assignment = \"Consumables\"\nleft_pad_assignment = \"Spells\"\nsplit_order = \"RightFirst\"\nsecondary_pad_enabled = false\nrotate_spell_zones_half_step = false\nrotate_zones_half_step = true\n",
        )
        .expect("explicit new keys should override legacy keys");
        assert_eq!(m4.state.right_pad_assignment, PadAssignment::Consumables);
        assert_eq!(m4.state.left_pad_assignment, PadAssignment::Spells);
        assert!(!m4.state.rotate_spell_zones_half_step);

        // Partial legacy configs: secondary_pad_enabled alone, rotate alone, and single new key + legacy.
        let m5 = ModConfig::from_toml_str("secondary_pad_enabled = false\n")
            .expect("secondary_pad_enabled alone should migrate");
        assert_eq!(m5.state.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(m5.state.left_pad_assignment, PadAssignment::Disabled);

        let m6 = ModConfig::from_toml_str("rotate_zones_half_step = true\n")
            .expect("rotate_zones_half_step alone should migrate");
        assert_eq!(m6.state.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(m6.state.left_pad_assignment, PadAssignment::SpellOverflow);
        assert!(m6.state.rotate_spell_zones_half_step);

        let m7 = ModConfig::from_toml_str(
            "left_pad_assignment = \"Consumables\"\nsplit_order = \"LeftFirst\"\nsecondary_pad_enabled = false\n",
        )
        .expect("single new key skips legacy pad migration");
        assert_eq!(m7.state.left_pad_assignment, PadAssignment::Consumables);
        assert_eq!(m7.state.right_pad_assignment, PadAssignment::Spells);

        // Legacy overlay.shared_anchor_x/y migrate into spell_anchor_x/y when absent,
        // while explicit spell_anchor_x/y take precedence.
        let m8 = ModConfig::from_toml_str(
            "[overlay]\nshared_anchor_x = 0.145\nshared_anchor_y = 0.805\n",
        )
        .expect("legacy shared_anchor should migrate");
        assert_close(m8.overlay.spell_anchor_x, 0.145);
        assert_close(m8.overlay.spell_anchor_y, 0.805);
        assert_close(m8.overlay.consumable_anchor_x, 0.097);
        assert_close(m8.overlay.consumable_anchor_y, 0.893);

        let m9 = ModConfig::from_toml_str(
            "[overlay]\nshared_anchor_x = 0.145\nspell_anchor_x = 0.222\nshared_anchor_y = 0.805\n",
        )
        .expect("explicit spell_anchor_x should override legacy shared_anchor_x");
        assert_close(m9.overlay.spell_anchor_x, 0.222);
        assert_close(m9.overlay.spell_anchor_y, 0.805);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn mistyped_legacy_key_is_ignored_without_blocking_other_migrations() {
        let cfg = ModConfig::from_toml_str(
            "rotate_zones_half_step = \"yes\"\nsecondary_pad_enabled = false\n[overlay]\nshared_anchor_x = 0.145\nshared_anchor_y = \"low\"\n",
        )
        .expect("a mistyped legacy key should be ignored like any unknown key");
        assert_eq!(cfg.state.right_pad_assignment, PadAssignment::Spells);
        assert_eq!(cfg.state.left_pad_assignment, PadAssignment::Disabled);
        assert!(!cfg.state.rotate_spell_zones_half_step);
        assert_close(cfg.overlay.spell_anchor_x, 0.145);
        assert_close(cfg.overlay.spell_anchor_y, 0.791);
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
        assert_eq!(
            on_disk, bad_toml,
            "malformed config file must not be overwritten"
        );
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
        assert_eq!(def.state.hardswap_hand, HardswapHand::RightActive);
        assert_eq!(def.state.hardswap_max_weapons, DEFAULT_HARDSWAP_MAX_WEAPONS);
        assert_eq!(
            def.state.primary_pad_max_hardswaps,
            DEFAULT_PRIMARY_PAD_MAX_HARDSWAPS
        );
        assert!(!def.state.rotate_hardswap_zones_half_step);
        assert_close(def.overlay.right_weapon_anchor_x, 0.146);
        assert_close(def.overlay.right_weapon_anchor_y, 0.841);
        assert_close(def.overlay.left_weapon_anchor_x, 0.047);
        assert_close(def.overlay.left_weapon_anchor_y, 0.841);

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
        assert_eq!(custom.state.right_pad_assignment, PadAssignment::Hardswaps);
        assert_eq!(
            custom.state.left_pad_assignment,
            PadAssignment::HardswapOverflow
        );
        assert_eq!(custom.state.hardswap_hand, HardswapHand::MatchPad);
        assert_eq!(custom.state.hardswap_max_weapons, 8);
        assert_eq!(custom.state.primary_pad_max_hardswaps, 5);
        assert!(custom.state.rotate_hardswap_zones_half_step);
        assert_close(custom.overlay.right_weapon_anchor_x, 0.155);
        assert_close(custom.overlay.left_weapon_anchor_x, 0.060);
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

    // Bugs caught: 0, False positives: 0
    #[test]
    fn pad_fallback_config_defaults_and_toml_round_trip() {
        let def = ModConfig::default();
        assert_eq!(def.state.left_pad_fallback, PadFallback::None);
        assert_eq!(def.state.right_pad_fallback, PadFallback::None);

        let parsed = ModConfig::from_toml_str(
            "left_pad_fallback = \"DPad\"\nright_pad_fallback = \"RightStick\"\n",
        )
        .expect("pad fallback TOML should parse cleanly");
        assert_eq!(parsed.state.left_pad_fallback, PadFallback::DPad);
        assert_eq!(parsed.state.right_pad_fallback, PadFallback::RightStick);

        let serialized = toml::to_string_pretty(&parsed).expect("serialize ModConfig");
        assert!(serialized.contains("left_pad_fallback = \"DPad\""));
        assert!(serialized.contains("right_pad_fallback = \"RightStick\""));
        let reparsed = ModConfig::from_toml_str(&serialized).expect("reparse serialized TOML");
        assert_eq!(reparsed.state.left_pad_fallback, PadFallback::DPad);
        assert_eq!(reparsed.state.right_pad_fallback, PadFallback::RightStick);
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn bundled_stock_toml_matches_default_config_and_keybind_header() {
        let stock = include_str!("../../../er-steamcontroller.toml").replace("\r\n", "\n");
        assert!(
            stock.starts_with(CONFIG_HEADER_COMMENT),
            "bundled er-steamcontroller.toml must start with CONFIG_HEADER_COMMENT"
        );

        let parsed = ModConfig::from_toml_str(&stock).expect("stock TOML should parse");
        let default = ModConfig::default();
        assert_eq!(parsed, default);

        // Every top-level and [overlay] key emitted by ModConfig::default() must appear in the
        // stock file so newly added settings do not silently drift out of the bundled config.
        let stock_table: toml::Table = toml::from_str(&stock).expect("stock TOML table");
        let default_table = saved_table(&default);
        let stock_keys: std::collections::BTreeSet<&str> =
            stock_table.keys().map(String::as_str).collect();
        let default_keys: std::collections::BTreeSet<&str> =
            default_table.keys().map(String::as_str).collect();
        assert_eq!(stock_keys, default_keys);

        let stock_overlay = stock_table["overlay"].as_table().expect("stock [overlay]");
        let default_overlay = default_table["overlay"]
            .as_table()
            .expect("default [overlay]");
        let stock_overlay_keys: std::collections::BTreeSet<&str> =
            stock_overlay.keys().map(String::as_str).collect();
        let default_overlay_keys: std::collections::BTreeSet<&str> =
            default_overlay.keys().map(String::as_str).collect();
        assert_eq!(stock_overlay_keys, default_overlay_keys);

        // Saved files keep the header comment listing F1-F12, Scroll Lock, Pause, and the
        // 6 navigation keys above the arrow keys, and round-trip cleanly.
        let saved = default.to_toml_string().expect("serialize with header");
        assert!(saved.starts_with(CONFIG_HEADER_COMMENT));
        for expected in [
            "Insert = 45",
            "Home = 36",
            "Page Up   = 33",
            "Delete = 46",
            "End  = 35",
            "Page Down = 34",
            "F1  = 112",
            "F12 = 123",
            "Scroll Lock = 145",
            "Pause = 19",
        ] {
            assert!(
                saved.contains(expected),
                "saved config header should document '{expected}'"
            );
        }
        assert_eq!(
            ModConfig::from_toml_str(&saved).expect("reparse saved TOML"),
            default
        );
    }
}
