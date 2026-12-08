# Elden Ring Steam Controller Mod

Standalone single-DLL Elden Ring mod (`fromsoftware-rs` + `hudhook` DX12 overlay) that reads the **Steam Controller (2026 / Triton)** dual touchpads and rear paddles directly in-process for immediate **Spell casting**, **Consumables (Quick Item) use**, **Weapon Hardswaps (menu swaps)**, and decoupled **Split Sprint / Instant Dodge** (with optional **Toggle Sprint**)—with **no external background process**.

## Architecture

Everything runs inside a single Windows DLL (`er_steamcontroller.dll`):

- **`crates/core` (`er-sc-core`)** — Cross-platform pure Rust crate containing the Triton (`0x28de:0x1302/1303/1304/1305`) and legacy Valve HID report parser (including rear paddle bitmasks), dynamic N-slot touchpad zone solver with angular hysteresis, per-pad role splitter, catalyst/stance resolver, Order-of-Acquisition weapon sorter, cast/consumable/hardswap state machines, and Split Sprint / Toggle Sprint controller.
- **`crates/mod-dll` (`er_steamcontroller.dll`)** — 64-bit Windows MSVC DLL loaded via **Mod Engine 3 (`me3`)**:
  - **In-Process HID Reader & Aligned Haptics (`hid.rs`):**
    - On **native Windows**, enumerates Valve vendor HID interfaces (`VID 0x28DE`, `UsagePage >= 0xFF00`) via `SetupAPI` + `HidD` and reads reports passively (`GENERIC_READ`, `FILE_SHARE_READ | FILE_SHARE_WRITE`, one blocking read per report).
    - Under **Linux / Proton**, when Steam Input hides the physical controller from `winebus` via `SDL_GAMECONTROLLER_IGNORE_DEVICES` to prevent double inputs, automatically discovers Valve interfaces from `Z:\sys\class\hidraw\hidraw*\device\uevent` and reads `Z:\dev\hidrawN` through a read-only handle. These paths are only scanned when Wine is detected (`ntdll.dll` exports `wine_get_version`).
    - Under Proton both backends are scanned every time and every interface found is read, but one interface at a time supplies the pad input and is the haptic target: the first to send a state report. A Triton takes over from a legacy controller immediately, and any other streaming interface takes over once the current one has sent no state report for one second.
    - Never alters controller feature-report configuration so it runs alongside Steam Input with zero conflict and no extra environment variables. On Triton controllers, an optional non-blocking background writer sends short `0x82` haptic pulses aligned 1:1 with cast/item/hardswap triggers, Stage 2 charge locks, blocked cues, and zone crossings (automatically falling back to read-only if write access is unavailable).
  - **Game Integration (`game.rs`, `pad.rs`, `spells.rs`, `items.rs`, `weapons.rs`, `hardswap.rs`):** Hooks `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep` and before `ChrIns_PreBehavior`) and `CSTaskGroupIndex::ChrIns_PreBehaviorSafe` to read `EquipMagicData`, `EquipItemData`, `EquipInventoryData`, `SoloParamRepository` (`Magic`, `EquipParamGoods`, & `EquipParamWeapon`), `ChrAsm` weapon stance, and `FD4PadManager`. Selecting a spell or Quick Item writes `selected_slot` / `selected_quick_slot` directly and injects the matching native virtual digital press (`R1` / `R2` / `L1` / `L2` / `X`) into `CSInGamePad` (supporting **hold-to-charge** on chargeable spells and normal animation input buffering); Hardswaps invoke Elden Ring's native `EquipGear` routine while respecting vanilla menu-swap lockouts; Split Sprint / Dodge drives `CSChrActionRequestModule` dash flags directly from the rear paddle while suppressing hold-to-sprint on `B`/Circle.
  - **Native Icon & FMG Name Pipeline (`bhd.rs`, `game_files.rs`, `icons.rs`, `names.rs`):** Loads Elden Ring's own spell, item, and weapon icons (`menu/{low,hi}/00_solo.tpfbhd` plus optional `<dll_dir>/icons/<icon_id>.{dds,png}` overrides) and native `GoodsName` / `WeaponName` FMG display strings at runtime from the local game archives on background worker threads, with zero bundled game assets or keys. Spell names come from `GoodsName` as well (a spell's `EquipParamGoods` row has the same ID as its `Magic` row): a `[custom_spell_names]` entry wins, then the loaded `GoodsName` entry, and `Spell #<id>` is the fallback.
  - **In-Game DX12 Overlay (`overlay.rs`, `wheel_view.rs`):** Renders a non-interactive rounded-square overlay shaped like the Steam Controller trackpad and styled to match Elden Ring's native HUD—category-themed rings (amber/gold for Spells, sage/bronze for Consumables, forged steel/silver-gold for Hardswaps), native icons (with dimmed low-FP / empty states, live `xN` quantities, `+N` upgrade levels, and `RH`/`LH` equipped tags), serif typography scaled for 1080p–4K, Elden Ring vignette banners, and distortion-free thumb cursor tracking.

## Defaults

- **Cast Hand:** Auto-Detect Catalyst (`Auto`), automatically choosing the active hand and button (`R1`/`L1` for staves & seals, `R2`/`L2` for weapon catalysts like the Carian Sorcery Sword, respecting two-handed stance). Explicit `Right`, `Left`, and `PerPad` overrides remain available via the settings panel (`Page Up`) or `er-steamcontroller.toml`.
- **Trigger Mode & Dual-Stage Force Thresholds:** `Click` (`pressure_click_threshold = 0.20`, `hard_press_charge_enabled = true`, `charge_pressure_threshold = 0.40`, both with release hysteresis) — touch lightly to preview spells on the overlay, press past `0.20` (or hardware-click) to cast immediately (and hold to charge), and press harder past `0.40` to latch a full-charge cast on chargeable spells. `TouchRelease` casts on lift (move to the center deadzone before lifting to cancel when 2+ spells are on the pad). `TouchImmediate` casts on entering an occupied zone. `HoverOnly` disables touchpad spell casting and item use (switching Elden Ring's active slot on hover so regular buttons handle activation), while Hardswaps pads still execute on click / soft-press.
- **Reserved Shoulder Slots (Enabled by Default):**
  - **Lock Slot 1 to Default Spell** (`lock_slot1_default_spell = true`) pins Slot 1 to regular shoulder buttons (`R1`/`L1`) and excludes Slot 1 from the trackpad wheel (in `HoverOnly`, hovering temporarily selects a spell and lifting reverts to Slot 1).
  - **Catalyst Heavy Attack (R2) Casts Slot 2** (`catalyst_heavy_casts_slot2 = true`) replaces pure Staff/Seal `R2` heavy bonks with casting/charging Slot 2 and excludes Slot 2 from the wheel whenever the active pure catalyst in the `R2` hand can cast it (leaving melee weapons, weapon catalysts, and off-hand catalyst loadouts untouched with Slot 2 still accessible on the wheel).
  - Without a connected Steam Controller the game handles spell cycling, Quick Item cycling, and `R2` as usual: the slot locks (this one and the Quick Slot 1 lock below) write no slot and `R2` is not intercepted. Wheel previews still show the configured reservations.
- **Per-Pad Roles & Primary Pad Caps:** Each trackpad independently selects one of seven roles (`"Spells"`, `"Consumables"`, `"Hardswaps"`, `"SpellOverflow"`, `"ConsumableOverflow"`, `"HardswapOverflow"`, or `"Disabled"`), defaulting to `right_pad_assignment = "Spells"` and `left_pad_assignment = "SpellOverflow"`. Each pad splits its usable surface across the exact number of items assigned to it. When the matching `*Overflow` role is assigned to the other pad, the primary pad takes the first `primary_pad_max_spells` / `primary_pad_max_consumables` / `primary_pad_max_hardswaps` entries (all default `4`) and the rest overflow; without an overflow pad, the primary pad receives every entry in its category. A pad with a single item uses its full surface, with no center deadzone or transparent cutout. Set a pad to **Disabled** (`"Disabled"`) to keep it completely inert (e.g. for Steam Input D-pad bindings). Legacy `split_order`, `secondary_pad_enabled`, and `rotate_zones_half_step` keys are automatically migrated on load when the newer per-pad keys are absent.
- **Compact Stock-HUD Cross Alignment & Transparent Center:** In default tap-to-show mode (`always_show = false`), the compact overlay (`wheel_radius_px = 110`, `center_deadzone = 0.40`) uses per-category anchors aligned directly over Elden Ring's stock 16:9 bottom-left HUD cross:
  - **Top (Spells):** `spell_anchor_x = 0.097`, `spell_anchor_y = 0.791` (migrating automatically from legacy `shared_anchor_x/y`)
  - **Bottom (Consumables):** `consumable_anchor_x = 0.097`, `consumable_anchor_y = 0.893`
  - **Right Armament (Hardswaps):** `right_weapon_anchor_x = 0.146`, `right_weapon_anchor_y = 0.841`
  - **Left Armament (Hardswaps):** `left_weapon_anchor_x = 0.047`, `left_weapon_anchor_y = 0.841` (at the default **Overlay Size** of `110` with four weapons, viewport clamping shifts this wheel right to about `x = 0.069` so its West icon never clips; at the smallest size, `90`, to about `x = 0.057`, about 20 px right of the slot at 1080p)

  Each wheel uses a fully transparent center (`center_opacity = 0.0`, fading the deadzone fill and `R`/`L` emblem together; raise **Center Opacity** to restore them) so your active/default spell, flask, or equipped weapon shines straight through the center while larger, non-overlapping icons surround it. Wheel centers automatically clamp inside the viewport, and near the bottom edge the name banner automatically flips above the wheel so South icons stay unobstructed. Anchor sliders offer 3-decimal precision (`%.3f`), and **Always Show** renders non-disabled trackpads side-by-side at independent left/right anchors. Configs created by earlier versions keep their saved values (except an **Overlay Size** below `90`, which loads as `90`), while missing keys adopt the new defaults; click **Reset Defaults** (preserving `[custom_spell_names]`, `[custom_item_names]`, and `[custom_weapon_names]`) to adopt all of them.
- **Additional Options (`Page Up`):** **Rotate Spell / Consumable / Hardswap Zones Half-Step** (`rotate_spell_zones_half_step` / `rotate_consumable_zones_half_step` / `rotate_hardswap_zones_half_step`) rotates sectors by `(360 / N) / 2` degrees (e.g., 4 items align to corner quadrants; their icons stay as close to the center as on an unrotated wheel, so their inner corners can overlap the edge of the transparent center); **Aligned Haptics** (`haptics_enabled = true`, `haptic_hover_ticks = true`, `haptic_strength = 0.75`) fires crisp Triton click/double-click/tick cues at the exact cast, item, hardswap, and charge-lock points.
- **Multi-Slot Spells:** Automatically compacted so 2-slot / 3-slot spells never leave empty holes on your touchpads.
- **Consumables Pads (Quick Items):** Assign a pad to `"Consumables"` / `"ConsumableOverflow"` to use Quick Items from the trackpad with the same trigger modes (always a single `UseItem` tap, never charged), complete with a sage/bronze Quick Item wheel overlay showing live native `GoodsName` FMG names (overridable via `[custom_item_names]` by `EquipParamGoods` ID), live quantities (`xN` / red `0` when empty), FP costs, and empty-item dimming. Empty items, empty flasks, and items you lack the FP for are blocked with a soft haptic cue instead of being used. **Lock Slot 1 to Default Consumable** (`lock_slot1_default_consumable = true`) pins `X`/Square to the first equipped Quick Item and removes it from the wheel, so D-pad Down cycling snaps back to it while a Consumables pad is assigned; turn it off to keep the last used item selected.
- **Hardswaps Pads (Order of Acquisition):** Assign a pad to `"Hardswaps"` / `"HardswapOverflow"` to swap up to the first 10 armaments in acquisition order (`hardswap_max_weapons = 4`, configurable `1..=10`, matching Elden Ring's **Order of Acquisition (Ascending)** inventory sort) into your active Right- or Left-Hand armament slot via **Target Hand** (`Active Right Hand` / `Active Left Hand` / `Match Pad`; TOML `hardswap_hand = "RightActive"`, `"LeftActive"`, or `"MatchPad"`). Swaps reload the 3D weapon model cleanly, preserve exact upgrade level, affinity, and Ash of War, and immediately refresh catalyst auto-detection. Native `WeaponName` FMG names (overridable via `[custom_weapon_names]` by base `EquipParamWeapon` ID), `+N` upgrade badges, and `RH`/`LH` equipped tags render directly on the wheel. In `HoverOnly`, Hardswaps pads still execute on click / soft-press. With a `HardswapOverflow` pad assigned, the primary `Hardswaps` pad takes the first `primary_pad_max_hardswaps = 4` weapons (raise `hardswap_max_weapons` above it to populate the overflow wheel). Swaps respect Elden Ring's vanilla menu-swap lockouts (mid-attack/dodge, ladder, mid-throw) and are also refused while the character is dead; a blocked or already-equipped swap emits a soft haptic cue.
- **Split Sprint / Instant Dodge & Toggle Sprint (Opt-In):** Enable **Split Sprint / Dodge** (`split_sprint_dodge = false`) in the `Page Up` Movement section to decouple sprinting from `B`/Circle: pressing `B`/Circle dodges immediately on press without release lag and never initiates hold-to-sprint, while holding the configured Steam Controller rear paddle (`sprint_back_paddle = "R5"`, selectable across `L4`/`L5`/`R4`/`R5`) sprints directly on foot with zero accidental roll on early release (and drives Torrent boost/gallop and fast ladder climbing). While the settings panel is open or the Steam Controller is disconnected, `B`/Circle passes straight through unchanged. The game's pause menu keeps polling the pad, so Split Sprint stays active under it (closing that menu with a controller's `B` has only been checked with separate keyboard bindings so far). Once **Split Sprint / Dodge** is enabled, an optional **Toggle Sprint** checkbox (`toggle_sprint = false`, hidden and inert when Split Sprint / Dodge is unchecked) lets you tap the sprint paddle to latch sprint on/off. Off a ladder, the latch clears once the paddle is released and movement input has been neutral for `150 ms` (brief direction reversals keep it), including under the pause menu. Dodging, crouching (`L3`), mounting or dismounting Torrent, grabbing or leaving a ladder, opening the settings panel, and disconnecting also clear it.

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

From a Git checkout on Windows, build the DLL and create a snapshot zip in `dist/` (packaging needs [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) for the bundled `THIRD_PARTY_LICENSES.txt`: `cargo install --locked cargo-about`):
```powershell
cargo test --workspace --locked
if ($LASTEXITCODE -eq 0) {
    cargo build --release --locked --target x86_64-pc-windows-msvc -p er-steamcontroller-mod
    if ($LASTEXITCODE -eq 0) { ./scripts/package.ps1 -Snapshot }
}
```

The snapshot filename and its `source-revision` entry record the checkout's `HEAD`; packaging with uncommitted changes adds `-dirty` to both. Build and package from a clean commit when sharing a snapshot so the revision identifies its source.

## CI and Releases

`.github/workflows/ci.yml` runs rustfmt, unit tests, and clippy on Windows for every push to `main` and every pull request, and builds the packaged zip as a workflow artifact. `cargo fmt` doesn't see modules declared through `shared_modules!`, so CI also runs `rustfmt --edition 2024 --check` on every file under `crates/`; run the same locally before pushing.

`.github/workflows/release.yml` publishes a GitHub Release with `er-steamcontroller-<version>-windows-x64.zip` and `SHA256SUMS`, using the shared preflight/publish workflows in [`brpjerry/workflows`](https://github.com/brpjerry/workflows). To release, bump `version` in the root `Cargo.toml` and run `cargo update --workspace`, commit both `Cargo.toml` and `Cargo.lock`, merge, then tag the merged commit:

```sh
git tag -a vX.Y.Z -m "vX.Y.Z" && git push origin vX.Y.Z
```

Preflight checks that the tag matches the Cargo workspace version. Minor and patch tags skip re-running tests when CI already passed on that commit (or its merged PR); major tags and prereleases (`vX.Y.Z-rc.N`) always run them, and dispatching `release.yml` with `run-ci=true` forces them. Optional notes go in `release-notes/vX.Y.Z.md`; otherwise GitHub generates them.

## Steam Input Configuration

In Steam's Controller Layout for **ELDEN RING**, set both **Left Trackpad** and **Right Trackpad** behaviors to **None** (and disable Steam Input's trackpad click haptics if enabled) so Steam Input does not send conflicting inputs or double-click haptics while the mod's aligned Triton haptics drive the trackpads. All sticks, triggers, face buttons, gyro, and rear paddles continue working through Steam Input normally. If you enable **Split Sprint / Dodge**, leave your chosen sprint rear paddle (default `R5`) **Unbound** in Steam Input so Steam does not duplicate the press; the mod reads the rear paddle directly over HID.

## Mod Engine 3 (`me3`) Setup

Download `er-steamcontroller-<version>-windows-x64.zip` from [Releases](https://github.com/brpjerry/eldenring-steamcontroller/releases) and extract it into an `eldenring-mods/` folder beside your `me3` profile (e.g. `~/.config/me3/profiles/` on Linux, `%LOCALAPPDATA%\garyttierney\me3\config\profiles\` on Windows), so the DLL ends up at `eldenring-mods/er-steamcontroller/er_steamcontroller.dll`. Then add it to the profile (e.g. `eldenring-default.me3`); relative paths resolve from the profile's folder:

```toml
[[natives]]
path = "eldenring-mods/er-steamcontroller/er_steamcontroller.dll"
```

If you build from source instead, point `path` at the absolute path of `target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll` in your checkout, or copy the DLL into that folder.

Launch Elden Ring through `me3` as usual—no extra helper process needed.

In-game:
- Touch an assigned touchpad to bring up its wheel overlay and press a slice to act immediately:
  - **Spells** (default: Right = `Spells`, Left = `SpellOverflow`): with Slot 1 locked to `R1`/`L1` and Slot 2 reserved for pure-catalyst `R2`, the wheel appears once you have at least one non-reserved spell (3+ attuned spells when a pure catalyst in the `R2` hand casts Slot 2, or 2+ otherwise) and overflows to the left touchpad once more than 4 wheel spells are assigned.
  - **Consumables** (`Consumables` / `ConsumableOverflow`): tap a slice to use that Quick Item immediately via native `X`/Square injection; with Quick Slot 1 locked, your default flask/item stays pinned to `X`/Square and shines through the transparent center.
  - **Hardswaps** (`Hardswaps` / `HardswapOverflow`): tap a slice to swap one of the first weapons in your Order of Acquisition list straight into your active Right or Left hand.
  - **Movement (Opt-In):** enable **Split Sprint / Dodge** (and optional **Toggle Sprint**) to bind sprint to a Steam Controller back paddle (default `R5`) and turn `B`/Circle into an instant dodge with no hold-to-sprint delay.
- Press **`Page Up`** to open the live settings and diagnostics panel (reveals a cursor, tries to keep mouse input from reaching the game while open (see Known Limitations), auto-saves changes to `er-steamcontroller.toml` next to the DLL, and lets you tune pad roles, cast hand, trigger mode, primary-pad caps, deadzones, Split Sprint / Toggle Sprint, overlay position/scale, inspect live HID/back-paddle/FMG/hardswap telemetry, and trigger diagnostic actions). Configs created by earlier versions keep `F9` (`settings_toggle_vk = 120`); set `settings_toggle_vk = 33` (or click **Reset Defaults**) to switch to `Page Up`.
- Edit `er-steamcontroller.toml` by hand only while the game is closed: it is read once at startup, and auto-save rewrites the whole file (keys may come back in a different order). On load, the count settings (`primary_pad_max_*`, `hardswap_max_weapons`), `center_deadzone`, `full_charge_hold_ms`, and the overlay's size (`90`–`260`), anchors (`0.020`–`0.980`), opacities and corner rounding are clamped into their ranges. A current setting whose value does not parse as its type (a negative cap, for example) makes the whole file fail to load: the session then runs on defaults, the mod tries to copy the file to `er-steamcontroller.toml.bak`, and the log has the load error (for a wrong type it names the key, without a line or column) and whether the copy worked. Unknown keys, and legacy keys of the wrong type, are ignored instead.
- Logs are appended to `er-steamcontroller.log` next to the DLL. A log larger than 5 MiB is moved to `er-steamcontroller.log.old` (replacing the previous one) at the next start. Set `ER_STEAMCONTROLLER_LOG` (a `tracing` `EnvFilter` directive such as `er_steamcontroller=debug`) for more detail; the default is `info`.

## Known Limitations

- On Proton's Wayland driver, clicks and scrolling in the settings panel also reached the game when tested with synthetic (`ydotool`) pointer input: a click on the panel attacked or cast, and scrolling up switched spells. A physical mouse on that setup has not been tested.
- Spell, item, and weapon names are read from the English (`msg/engus`) message files only, whatever language the game runs in. Use `[custom_spell_names]`, `[custom_item_names]`, and `[custom_weapon_names]` for other names.
- Legacy Steam Controller (SC1) and Steam Deck controls are supported on a best-effort basis: the mod is developed and tested against the 2026 Steam Controller (Triton), and haptics are Triton-only.

## License & Credits

Copyright © 2026 brpjerry.

This project is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**—see [LICENSE](LICENSE)—with an explicit GPLv3 Section 7 linking exception for `fromsoftware-rs`—see [LICENSE-EXCEPTION](LICENSE-EXCEPTION).

Third-party library licenses, upstream credits (`fromsoftware-rs`, `hudhook`, Dear ImGui, MinHook, Rust crate dependencies), and protocol/format references (`SDL3`, `SoulsFormats`) are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). No FromSoftware or Bandai Namco game assets, icons, or encryption keys are distributed in this repository.
