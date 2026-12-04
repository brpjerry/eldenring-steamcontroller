# Elden Ring Steam Controller Spell Casting Mod

Standalone single-DLL Elden Ring mod (`fromsoftware-rs` + `hudhook` DX12 overlay) that reads the **Steam Controller (2026 / Triton)** dual touchpads directly in-process and maps them to your attuned spell slots for immediate casting—with **no external background process**.

## Architecture

Everything runs inside a single Windows DLL (`er_steamcontroller.dll`):

- **`crates/core` (`er-sc-core`)** — Cross-platform pure Rust crate containing the Triton (`0x28de:0x1302/1303/1304/1305`) and legacy Valve HID report parser, dynamic N-spell touchpad zone solver with angular hysteresis, catalyst/stance resolver, multi-slot spell compaction, and cast state machine.
- **`crates/mod-dll` (`er_steamcontroller.dll`)** — 64-bit Windows MSVC DLL loaded via **Mod Engine 3 (`me3`)**:
  - **In-Process HID Reader & Aligned Haptics (`hid.rs`):**
    - On **native Windows**, enumerates Valve vendor HID interfaces (`VID 0x28DE`, `UsagePage >= 0xFF00`) via `SetupAPI` + `HidD` and reads reports passively (`GENERIC_READ`, `FILE_SHARE_READ | FILE_SHARE_WRITE`, `FILE_FLAG_OVERLAPPED`).
    - Under **Linux / Proton**, when Steam Input hides the physical controller from `winebus` via `SDL_GAMECONTROLLER_IGNORE_DEVICES` to prevent double inputs, automatically discovers Valve interfaces from `Z:\sys\class\hidraw\hidraw*\device\uevent` and opens `Z:\dev\hidrawN` via Win32 `CreateFileW` + overlapped `ReadFile`.
    - Never alters controller feature-report configuration so it runs alongside Steam Input with zero conflict and no extra environment variables. On Triton controllers, an optional non-blocking background writer sends short `0x82` haptic pulses aligned 1:1 with cast triggers, Stage 2 charge locks, and zone crossings (automatically falling back to read-only if write access is unavailable).
  - **Game Integration (`game.rs`):** Hooks `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep` and before `ChrIns_PreBehavior`) to read `EquipMagicData`, `SoloParamRepository` (`Magic`, `EquipParamGoods`, & `EquipParamWeapon`), `ChrAsm` weapon stance, and `FD4PadManager`. Selecting a spell writes `selected_slot` directly and injects the matching native virtual digital press (`R1` / `R2` / `L1` / `L2`) into `CSInGamePad`, supporting **hold-to-charge** on chargeable spells and normal animation input buffering.
  - **Native Spell Icon Pipeline (`bhd.rs`, `icons.rs`):** Loads Elden Ring's own spell icons at runtime from `Data0.bhd`/`Data0.bdt` (or loose/`me3`-redirected `menu/{low,hi}/00_solo.tpfbhd` and optional `<dll_dir>/icons/<icon_id>.{dds,png}` overrides) on a background worker thread, caching throttled DX12 ImGui textures with zero bundled game assets or keys.
  - **In-Game DX12 Overlay (`overlay.rs`):** Renders a non-interactive rounded-square overlay shaped like the Steam Controller trackpad and styled to match Elden Ring's native HUD—seamless clipped regions, native spell icons (with dimmed low-FP states and active-slot indicator), serif typography scaled for 1080p–4K, Elden Ring vignette banners, and distortion-free thumb cursor tracking.

## Defaults

- **Cast Hand:** Auto-Detect Catalyst (`Auto`), automatically choosing the active hand and button (`R1`/`L1` for staves & seals, `R2`/`L2` for weapon catalysts like the Carian Sorcery Sword, respecting two-handed stance). Explicit `Right`, `Left`, and `PerPad` overrides remain available via the settings panel (`Page Up`) or `er-steamcontroller.toml`.
- **Trigger Mode & Dual-Stage Force Thresholds:** `Click` (`pressure_click_threshold = 0.20`, `hard_press_charge_enabled = true`, `charge_pressure_threshold = 0.40`, both with release hysteresis) — touch lightly to preview spells on the overlay, press past `0.20` (or hardware-click) to cast immediately (and hold to charge), and press harder past `0.40` to latch a full-charge cast on chargeable spells. `TouchRelease` casts on lift (move to the center deadzone before lifting to cancel when 2+ spells are on the pad). `TouchImmediate` casts on entering an occupied zone. `HoverOnly` disables touchpad spell casting and item use (switching Elden Ring's active slot on hover so regular buttons handle activation), while Hardswaps pads still execute on click / soft-press.
- **Reserved Shoulder Slots (Enabled by Default):**
  - **Lock Slot 1 to Default Spell** (`lock_slot1_default_spell = true`) pins Slot 1 to regular shoulder buttons (`R1`/`L1`) and excludes Slot 1 from the trackpad wheel (in `HoverOnly`, hovering temporarily selects a spell and lifting reverts to Slot 1).
  - **Catalyst Heavy Attack (R2) Casts Slot 2** (`catalyst_heavy_casts_slot2 = true`) replaces pure Staff/Seal `R2` heavy bonks with casting/charging Slot 2 and excludes Slot 2 from the wheel whenever the active pure catalyst in the `R2` hand can cast it (leaving melee weapons, weapon catalysts, and off-hand catalyst loadouts untouched with Slot 2 still accessible on the wheel).
- **Per-Pad Roles & Primary Pad Cap:** Each trackpad has an independent role (`right_pad_assignment = "Spells"` and `left_pad_assignment = "SpellOverflow"` by default) and splits its usable surface across the exact number of wheel spells assigned to it. With a `SpellOverflow` pad assigned, the `Spells` pad takes the first `primary_pad_max_spells = 4` wheel spells (configurable `1..=12`) and the rest overflow; without one, the `Spells` pad receives every wheel spell. A pad with a single wheel spell uses its full surface, with no center deadzone or transparent center. Set a pad to **Disabled** (`"Disabled"`) to keep it completely inert (e.g. for Steam Input D-pad bindings). Legacy `split_order`, `secondary_pad_enabled`, and `rotate_zones_half_step` keys are automatically migrated on load when the newer per-pad keys are absent.
- **Compact Stock-HUD Alignment & Transparent Center:** In default tap-to-show mode (`always_show = false`), the compact overlay (`wheel_radius_px = 110`, `center_deadzone = 0.40`) uses per-category anchors aligned over Elden Ring's stock 16:9 bottom-left HUD slots — `spell_anchor_x = 0.097`, `spell_anchor_y = 0.791` for the Top Spell slot (migrating automatically from legacy `shared_anchor_x/y`) and `consumable_anchor_x = 0.097`, `consumable_anchor_y = 0.900` for the Bottom Quick Item slot — with a fully transparent center (`center_opacity = 0.0`, fading the deadzone fill and `R`/`L` emblem together; raise **Center Opacity** to restore them) so your active/default spell or flask shines straight through the center while larger, non-overlapping icons surround it. Near the bottom viewport edge, the name banner automatically flips above the wheel so South icons stay unobstructed. Anchor sliders offer 3-decimal precision (`%.3f`), and **Always Show** renders non-disabled trackpads side-by-side at independent left/right anchors. Configs created by earlier versions keep their saved values, while missing keys adopt the new defaults; click **Reset Defaults** (preserving `[custom_spell_names]`, `[custom_item_names]`, and `[custom_weapon_names]`) to adopt all of them.
- **Additional Options (`Page Up`):** **Rotate Spell / Consumable Zones Half-Step** (`rotate_spell_zones_half_step` / `rotate_consumable_zones_half_step`) rotates sectors by `(360 / N) / 2` degrees (e.g., 4 items align to corner quadrants); **Aligned Haptics** (`haptics_enabled = true`, `haptic_hover_ticks = true`, `haptic_strength = 0.75`) fires crisp Triton click/double-click/tick cues at the exact cast and charge-lock points.
- **Multi-Slot Spells:** Automatically compacted so 2-slot / 3-slot spells never leave empty holes on your touchpads.
- **Consumables Pads (Quick Items):** Assign a pad to `"Consumables"` / `"ConsumableOverflow"` to use Quick Items from the trackpad with the same trigger modes (always a single `UseItem` tap, never charged), complete with a sage/bronze Quick Item wheel overlay showing live native item names, quantities (`xN` / red `0` when empty), FP costs, and empty-item dimming. Empty items, empty flasks, and items you lack the FP for are blocked with a soft haptic cue instead of being used. **Lock Slot 1 to Default Consumable** (`lock_slot1_default_consumable = true`) pins `X`/Square to the first equipped Quick Item and removes it from the wheel, so D-pad Down cycling snaps back to it while a Consumables pad is assigned; turn it off to keep the last used item selected.
- **Hardswaps Pads (Recent Weapons):** Assign a pad to `"Hardswaps"` / `"HardswapOverflow"` to swap up to the top 10 most recently acquired armaments (`hardswap_max_weapons = 4`, configurable `1..=10`) into your active Right- or Left-Hand armament slot (`hardswap_hand = "RightActive"`, `"LeftActive"`, or `"MatchPad"`), preserving exact upgrade level, affinity, and Ash of War while updating catalyst auto-detection immediately. In `HoverOnly`, Hardswaps pads still execute on click / soft-press. With a `HardswapOverflow` pad assigned, the primary `Hardswaps` pad takes the first `primary_pad_max_hardswaps = 4` weapons (raise `hardswap_max_weapons` above it to populate the overflow wheel). Swaps respect Elden Ring's vanilla menu-swap lockouts (mid-dodge, ladder, mid-throw) and emit a soft haptic cue when blocked or already equipped. In tap-to-show mode, wheels anchor over the stock bottom-left Armament slots (`right_weapon_anchor_x/y = 0.142/0.846`, `left_weapon_anchor_x/y = 0.052/0.846`, automatically clamped inside the viewport); **Rotate Hardswap Zones Half-Step** is `rotate_hardswap_zones_half_step`.
- **Split Sprint / Instant Dodge & Toggle Sprint (Opt-In):** Enable **Split Sprint / Dodge** (`split_sprint_dodge = false`) in the `Page Up` Movement section to decouple sprinting from `B`/Circle: pressing `B`/Circle dodges immediately on press without release lag and never initiates hold-to-sprint, while holding the configured Steam Controller rear paddle (`sprint_back_paddle = "R5"`, selectable across `L4`/`L5`/`R4`/`R5`) sprints directly on foot with zero accidental roll on early release (and drives Torrent boost/gallop and fast ladder climbing). When menus or dialogs are open (or if the Steam Controller disconnects), `B`/Circle passes straight through unchanged. Once **Split Sprint / Dodge** is enabled, an optional **Toggle Sprint** checkbox (`toggle_sprint = false`, hidden and inert when Split Sprint / Dodge is unchecked) lets you tap the sprint paddle to latch sprint on/off with automatic cancellation on stopping movement for `>= 150 ms` (preserving brief direction reversals), dodging, crouching (`L3`), dismounting, exiting a ladder, opening a menu, or disconnecting.

## Building

Prerequisites on Linux (Arch example):
```bash
yay -S lld cargo-xwin
rustup target add x86_64-pc-windows-msvc
```

Build and run unit tests:
```bash
./scripts/build.sh
```

Output:
- `target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll`

## Steam Input Configuration

In Steam's Controller Layout for **ELDEN RING**, set both **Left Trackpad** and **Right Trackpad** behaviors to **None** (and disable Steam Input's trackpad click haptics if enabled) so Steam Input does not send conflicting inputs or double-click haptics while the mod's aligned Triton haptics drive the trackpads. All sticks, triggers, face buttons, gyro, and rear paddles continue working through Steam Input normally. If you enable **Split Sprint / Dodge**, leave your chosen sprint rear paddle (default `R5`) **Unbound** in Steam Input so Steam does not duplicate the press; the mod reads the rear paddle directly over HID.

## Mod Engine 3 (`me3`) Setup

Add the built DLL to your `me3` profile (e.g., `~/.config/me3/profiles/eldenring-default.me3`):

```toml
[[natives]]
path = "/path/to/eldenring-steamcontroller/target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll"
```

Launch Elden Ring through `me3` as usual—no extra helper process needed.

In-game:
- Touch the right touchpad to bring up the spell wheel overlay; press a slice to immediately cast that spell (with Slot 1 locked to `R1`/`L1` and Slot 2 reserved for pure-catalyst `R2`, the wheel appears once you have at least one non-reserved spell—3+ attuned spells when a pure catalyst in the `R2` hand casts Slot 2, or 2+ otherwise—and overflows to the left touchpad once more than 4 wheel spells are assigned).
- Press **`Page Up`** to open the live settings and diagnostics panel (reveals a cursor, blocks mouse input from reaching the game while open, auto-saves changes to `er-steamcontroller.toml` next to the DLL, and lets you tune pad roles, cast hand, trigger mode, primary-pad max spells, deadzones, overlay position/scale, inspect live HID backend/reports, and test-cast spells). Configs created by earlier versions keep `F9` (`settings_toggle_vk = 120`); set `settings_toggle_vk = 33` (or click **Reset Defaults**) to switch to `Page Up`.
- Edit `er-steamcontroller.toml` by hand only while the game is closed: it is read once at startup, and auto-save rewrites the whole file.
- Logs are written to `er-steamcontroller.log` next to the DLL. Set `ER_STEAMCONTROLLER_LOG` (a `tracing` `EnvFilter` directive such as `er_steamcontroller=debug`) for more detail; the default is `info`.

## License & Credits

Copyright © 2026 brpjerry.

This project is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**—see [LICENSE](LICENSE)—with an explicit GPLv3 Section 7 linking exception for `fromsoftware-rs`—see [LICENSE-EXCEPTION](LICENSE-EXCEPTION).

Third-party library licenses, upstream credits (`fromsoftware-rs`, `hudhook`, Dear ImGui, MinHook, Rust crate dependencies), and protocol/data references (`SoulsMods/Paramdex`, `SDL3`, `SoulsFormats`) are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). No FromSoftware or Bandai Namco game assets, icons, or encryption keys are distributed in this repository.
