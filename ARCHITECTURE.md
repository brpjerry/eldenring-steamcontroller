# Architecture & Implementation Details

This document covers the internal architecture, configuration reference, build instructions, and CI/release workflow for **Elden Ring Steam Controller Mod**. For end-user installation and usage, see [README.md](README.md).

## Architecture

Everything runs inside a single 64-bit Windows DLL (`er_steamcontroller.dll`) built with `fromsoftware-rs` and `hudhook` (DX12 overlay), with no external background process.

### Workspace Crates

- **`crates/core` (`er-sc-core`)** — Cross-platform pure Rust crate containing:
  - Triton (`0x28de:0x1302/1303/1304/1305`) and legacy Valve HID report parser (including rear paddle bitmasks)
  - Dynamic N-slot touchpad zone solver with angular hysteresis
  - Per-pad role splitter and wheel layout solver
  - Catalyst and two-handed stance resolver
  - Order-of-Acquisition weapon sorter
  - Cast, consumable, and hardswap state machines
  - Split Sprint / Toggle Sprint controller
- **`crates/mod-dll` (`er_steamcontroller.dll`)** — 64-bit Windows MSVC DLL loaded via **Mod Engine 3 (`me3`)**:
  - **In-Process HID Reader & Aligned Haptics (`hid.rs`):**
    - On **native Windows**, enumerates Valve vendor HID interfaces (`VID 0x28DE`, `UsagePage >= 0xFF00`) via `SetupAPI` + `HidD` and reads reports passively (`GENERIC_READ`, `FILE_SHARE_READ | FILE_SHARE_WRITE`, one blocking read per report).
    - Under **Linux / Proton**, when Steam Input hides the physical controller from `winebus` via `SDL_GAMECONTROLLER_IGNORE_DEVICES` to prevent double inputs, automatically discovers Valve interfaces from `Z:\sys\class\hidraw\hidraw*\device\uevent` and reads `Z:\dev\hidrawN` through a read-only handle. These paths are only scanned when Wine is detected (`ntdll.dll` exports `wine_get_version`).
    - Under Proton both backends are scanned every time and every interface found is read, but one interface at a time supplies the pad input and is the haptic target: the first to send a state report. A Triton takes over from a legacy controller immediately, and any other streaming interface takes over once the current one has sent no state report for one second.
    - Never alters controller feature-report configuration so it runs alongside Steam Input with zero conflict and no extra environment variables. On Triton controllers, an optional non-blocking background writer sends short `0x82` haptic pulses aligned 1:1 with cast/item/hardswap triggers, Stage 2 charge locks, blocked cues, and zone crossings (automatically falling back to read-only if write access is unavailable).
  - **Game Integration (`game.rs`, `pad.rs`, `spells.rs`, `items.rs`, `weapons.rs`, `hardswap.rs`):**
    - Hooks `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep` and before `ChrIns_PreBehavior`) and `CSTaskGroupIndex::ChrIns_PreBehaviorSafe` to read `EquipMagicData`, `EquipItemData`, `EquipInventoryData`, `SoloParamRepository` (`Magic`, `EquipParamGoods`, & `EquipParamWeapon`), `ChrAsm` weapon stance, and `FD4PadManager`.
    - Selecting a spell or Quick Item writes `selected_slot` / `selected_quick_slot` directly and injects the matching native virtual digital press (`R1` / `R2` / `L1` / `L2` / `X`) into `CSInGamePad` (supporting **hold-to-charge** on chargeable spells and normal animation input buffering).
    - Hardswaps invoke Elden Ring's native `EquipGear` routine while respecting vanilla menu-swap lockouts.
    - Split Sprint / Dodge makes the game sprint on foot from the rear paddle by setting the game's own dodge button timer (`CS::PadManipulator`) past its 0.4 s hold limit just before the character update reads it, while suppressing hold-to-sprint on `B`/Circle. Writing the `dash` flag of `CSChrActionRequestModule` from a task does nothing: the game clears, sets and reads that flag within one call.
  - **Native Icon & FMG Name Pipeline (`bhd.rs`, `game_files.rs`, `icons.rs`, `names.rs`):**
    - Loads Elden Ring's own spell, item, and weapon icons (`menu/{low,hi}/00_solo.tpfbhd` plus optional `<dll_dir>/icons/<icon_id>.{dds,png}` overrides) and native `GoodsName` / `WeaponName` FMG display strings at runtime from the local game archives on background worker threads, with zero bundled game assets or keys.
    - Spell names come from `GoodsName` as well (a spell's `EquipParamGoods` row has the same ID as its `Magic` row): a `[custom_spell_names]` entry wins, then the loaded `GoodsName` entry, and `Spell #<id>` is the fallback.
  - **In-Game DX12 Overlay (`overlay.rs`, `wheel_view.rs`):**
    - Renders a non-interactive rounded-square overlay shaped like the Steam Controller trackpad and styled to match Elden Ring's native HUD—category-themed rings (amber/gold for Spells, sage/bronze for Consumables, forged steel/silver-gold for Hardswaps), native icons (with dimmed low-FP / empty states, live `xN` quantities, `+N` upgrade levels, and `RH`/`LH` equipped tags), serif typography scaled for 1080p–4K, Elden Ring vignette banners, and distortion-free thumb cursor tracking.

## Configuration & Behavior Reference

All settings live in `er-steamcontroller.toml` next to the DLL and can be edited live via the in-game settings panel (`Page Up`).

### Cast Hand & Trigger Modes

- **Cast Hand:** Defaults to Auto-Detect Catalyst (`Auto`), automatically choosing the active hand and button (`R1`/`L1` for staves & seals, `R2`/`L2` for weapon catalysts like the Carian Sorcery Sword, respecting two-handed stance). Explicit `Right`, `Left`, and `PerPad` overrides are also supported.
- **Trigger Mode & Dual-Stage Force Thresholds:**
  - `Click` (default): `pressure_click_threshold = 0.20`, `hard_press_charge_enabled = true`, `charge_pressure_threshold = 0.40`, both with release hysteresis. Touch lightly to preview on the overlay, press past `0.20` (or hardware-click) to act immediately (and hold to charge), and press past `0.40` to latch a full-charge cast on chargeable spells. Stage 2 full-charge holds detect cast completion dynamically from live animation and FP telemetry (automatically adapting to slow spells like Loretta's Greatbow, Dexterity/cast-speed buffs, Cerulean Hidden Tear, and stagger interruptions), with `full_charge_hold_ms` (default `1800 ms`) serving as the fallback hold timer when cast start is not observed.
  - `TouchRelease`: Acts on lift (move to the center deadzone before lifting to cancel when 2+ items are on the pad).
  - `TouchImmediate`: Acts on entering an occupied zone.
  - `HoverOnly`: Disables touchpad spell casting and item use (switching Elden Ring's active slot on hover so regular buttons handle activation), while Hardswaps pads still execute on click / soft-press.

### Reserved Shoulder Slots

- **Lock Slot 1 to Default Spell** (`lock_slot1_default_spell = true`): Pins Slot 1 to regular shoulder buttons (`R1`/`L1`) and excludes Slot 1 from the trackpad wheel. In `HoverOnly`, hovering temporarily selects a spell and lifting reverts to Slot 1.
- **Catalyst Heavy Attack (R2) Casts Slot 2** (`catalyst_heavy_casts_slot2 = true`): Replaces pure Staff/Seal `R2` heavy attacks with casting/charging Slot 2 and excludes Slot 2 from the wheel whenever the active pure catalyst in the `R2` hand can cast it (leaving melee weapons, weapon catalysts, and off-hand catalyst loadouts untouched with Slot 2 still accessible on the wheel).
- **Lock Slot 1 to Default Consumable** (`lock_slot1_default_consumable = true`): Pins `X`/Square to the first equipped Quick Item and removes it from the wheel while an active (non-fallback) Consumables wheel is present, so D-pad Down cycling snaps back to it until every Consumables pad is in fallback; turn it off to keep the last used item selected.
- **Disconnected Controller Behavior:** Without a connected Steam Controller, the game handles spell cycling, Quick Item cycling, and `R2` as usual: slot locks write no slot and `R2` is not intercepted. Wheel previews still show the configured reservations.
- **Wheel Visibility:** With Slot 1 locked and Slot 2 reserved for pure-catalyst `R2`, the spell wheel appears once you have at least one non-reserved spell (3+ attuned spells when a pure catalyst in the `R2` hand casts Slot 2, or 2+ otherwise). Multi-slot spells (2-slot / 3-slot) are automatically compacted so they never leave empty holes on the touchpads.

### Per-Pad Roles & Primary Pad Caps

- Each trackpad independently selects one of seven roles: `"Spells"`, `"Consumables"`, `"Hardswaps"`, `"SpellOverflow"`, `"ConsumableOverflow"`, `"HardswapOverflow"`, or `"Disabled"`.
- Defaults: `right_pad_assignment = "Spells"`, `left_pad_assignment = "SpellOverflow"`.
- Each pad splits its usable surface across the exact number of items assigned to it.
- When the matching `*Overflow` role is assigned to the other pad, the primary pad takes the first `primary_pad_max_spells` / `primary_pad_max_consumables` / `primary_pad_max_hardswaps` entries (all default `4`) and the rest overflow; without an overflow pad, the primary pad receives every entry in its category.
- A pad with a single item uses its full surface, with no center deadzone or transparent cutout.
- Setting a pad to `"Disabled"` keeps it completely inert (e.g. for Steam Input D-pad bindings).
- **Per-Pad Fallbacks:** Each non-`Disabled` pad also has an optional fallback (`right_pad_fallback`, `left_pad_fallback`, default `"None"`, options `"None"`, `"LeftStick"`, `"RightStick"`, `"DPad"`). When a pad's assigned wheel is currently unavailable (0 slots on that pad, no active matching catalyst for any spell on that pad, or Hardswaps unavailable), the fallback automatically owns that pad, suppresses its wheel overlay, and injects virtual Left Stick (`MoveForwards`/`MoveBackwards`/`MoveLeft`/`MoveRight`), Right Stick (`MoveCameraUp`/`MoveCameraDown`/`MoveCameraLeft`/`MoveCameraRight`) into `CSInGamePad`, or D-pad inputs (held level for at least `min_cast_pulse_frames`, single-frame tap and menu-edge pulses, 200 ms / 67 ms menu auto-repeat, and 500 ms Up/Down long-hold jump-to-Slot-1) into both `CSInGamePad` and `CSMenuViewerPad` with mid-touch handoff suppression in both directions and click haptics on D-pad presses when `haptics_enabled` is true. `lock_slot1_default_spell` and `lock_slot1_default_consumable` automatically stand down while no pad has an active (non-fallback) wheel for that category; while an active wheel of that category is present on another pad, its Slot 1 lock still takes precedence (matching the physical D-pad).
- Legacy `split_order`, `secondary_pad_enabled`, and `rotate_zones_half_step` keys are automatically migrated on load when the newer per-pad keys are absent.

### Consumables & Hardswaps Details

- **Consumables Pads:** Uses Quick Items via a single `UseItem` tap (never charged). Displays native `GoodsName` FMG names (overridable via `[custom_item_names]` by `EquipParamGoods` ID), live quantities (`xN` / red `0` when empty), FP costs, and empty-item dimming. Empty items, empty flasks, and items you lack the FP for are blocked with a soft haptic cue instead of being used.
- **Hardswaps Pads:** Swaps up to the first 10 armaments in acquisition order (`hardswap_max_weapons = 4`, configurable `1..=10`, matching Elden Ring's **Order of Acquisition (Ascending)** inventory sort) into your active Right- or Left-Hand armament slot via `hardswap_hand = "RightActive" | "LeftActive" | "MatchPad"` (**Active Right Hand** / **Active Left Hand** / **Match Pad**). Swaps reload the 3D weapon model cleanly, preserve exact upgrade level, affinity, and Ash of War, and immediately refresh catalyst auto-detection. Native `WeaponName` FMG names (overridable via `[custom_weapon_names]` by base `EquipParamWeapon` ID), `+N` upgrade badges, and `RH`/`LH` equipped tags render on the wheel. With a `HardswapOverflow` pad assigned, the primary `Hardswaps` pad takes the first `primary_pad_max_hardswaps = 4` weapons (raise `hardswap_max_weapons` above it to populate the overflow wheel). Swaps respect Elden Ring's vanilla menu-swap lockouts (mid-attack/dodge, ladder, mid-throw) and are also refused while the character is dead; a blocked or already-equipped swap emits a soft haptic cue.

### Overlay Layout, Anchors & Haptics

- **Tap-to-Show Stock-HUD Anchors:** In default tap-to-show mode (`always_show = false`), the compact overlay (`wheel_radius_px = 110`, `center_deadzone = 0.40`) aligns over Elden Ring's stock 16:9 bottom-left HUD cross:
  - **Top (Spells):** `spell_anchor_x = 0.097`, `spell_anchor_y = 0.791` (migrating automatically from legacy `shared_anchor_x/y`)
  - **Bottom (Consumables):** `consumable_anchor_x = 0.097`, `consumable_anchor_y = 0.893`
  - **Right Armament (Hardswaps):** `right_weapon_anchor_x = 0.146`, `right_weapon_anchor_y = 0.841`
  - **Left Armament (Hardswaps):** `left_weapon_anchor_x = 0.047`, `left_weapon_anchor_y = 0.841` (at the default **Overlay Size** of `110` with four weapons, viewport clamping shifts this wheel right to about `x = 0.069` so its West icon never clips; at the smallest size, `90`, to about `x = 0.057`, about 20 px right of the slot at 1080p)
- **Transparent Center & Clamping:** Each wheel defaults to `center_opacity = 0.0` (fading the deadzone fill and `R`/`L` emblem together; raise **Center Opacity** to restore them) so the stock HUD slot shows straight through. Wheel centers clamp inside the viewport, and near the bottom edge the name banner automatically flips above the wheel so South icons stay unobstructed. Anchor sliders use 3-decimal precision (`%.3f`), and **Always Show** renders non-disabled trackpads side-by-side at independent left/right anchors.
- **HDR Output & Brightness:** Automatically detects HDR10 PQ (`DXGI_FORMAT_R10G10B10A2_UNORM` / `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`) and scRGB (`DXGI_FORMAT_R16G16B16A16_FLOAT` / `DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709`) swapchains via lightweight `IDXGISwapChain3` hooks (`hdr.rs`). In HDR10 PQ, overlay colors, every ImGui style color, the settings pointer, and uploaded icon textures are encoded directly to `overlay.hdr_paper_white_nits` (`80`–`600` nits, default `200`) once per DX12 `TextureHeap` lifetime so dark details and highlights preserve exact ST.2084 contrast without leaking duplicate GPU textures; lowering brightness previews immediately via vertex tinting, while raising brightness above the startup level takes full effect on icons after the next display reset or restart. In scRGB, sRGB values convert to linear BT.709 fixed at `80` nits due to UNORM vertex/texture bounds.
- **Zone Rotation:** `rotate_spell_zones_half_step`, `rotate_consumable_zones_half_step`, and `rotate_hardswap_zones_half_step` rotate sectors by `(360 / N) / 2` degrees (e.g., 4 items align to corner quadrants; their icons stay as close to the center as on an unrotated wheel, so their inner corners can overlap the edge of the transparent center).
- **Aligned Haptics:** `haptics_enabled = true`, `haptic_hover_ticks = true`, `haptic_strength = 0.75` fires Triton click/double-click/tick cues (using 0-indexed actuator sides `0 = Left`, `1 = Right`) at cast, item, hardswap, charge-lock, and D-pad fallback press/long-hold points.

### Split Sprint / Instant Dodge & Toggle Sprint

- **Split Sprint / Dodge** (`split_sprint_dodge = false`, opt-in): Decouples sprinting from `B`/Circle so pressing `B`/Circle dodges immediately on press without release lag and never initiates hold-to-sprint, while holding `sprint_back_paddle` (default `"R5"`, selectable across `L4`/`L5`/`R4`/`R5`) sprints directly on foot with zero accidental roll on early release (and drives fast ladder climbing). On Torrent the paddle does nothing and `B`/Circle works as on foot.
- While the settings panel is open or the Steam Controller is disconnected, `B`/Circle passes straight through unchanged. The game's pause menu keeps polling the pad, so Split Sprint stays active under it (closing that menu with a controller's `B` has only been checked with separate keyboard bindings so far).
- **Toggle Sprint** (`toggle_sprint = false`, hidden and inert when `split_sprint_dodge` is disabled): Lets you tap the sprint paddle to latch sprint on/off. Only another tap turns it off (or turning off either setting). It pauses while you stand still, during an instant dodge, on Torrent, while the settings panel is open, during loading screens and while the controller is disconnected, then carries on. On a ladder it climbs fast, but only while you steer (with a `150 ms` grace for changes of direction), because the game drops off a ladder only when `B` is tapped with the stick neutral and the dodge button was up before it. Pressing the paddle on Torrent does not change the latch.

### Config Loading, Clamping, Hotkey & Logging

- **Settings Panel Hotkey:** Defaults to `Page Up` (`settings_toggle_vk = 33`). Configs created by earlier versions keep `F9` (`settings_toggle_vk = 120`); set `settings_toggle_vk = 33` or click **Reset Defaults** to switch. Clicking **Reset Defaults** preserves `[custom_spell_names]`, `[custom_item_names]`, and `[custom_weapon_names]`. A stock `er-steamcontroller.toml` (bundled in the release zip) and auto-saved configs include a header comment listing common Windows virtual-key codes (`F1`–`F12`, `Scroll Lock`, `Pause`, and the 6 navigation keys `Insert`/`Home`/`Page Up`/`Delete`/`End`/`Page Down`).
- **Manual Editing & Validation:** Edit `er-steamcontroller.toml` by hand only while the game is closed: it is read once at startup, and auto-save rewrites the whole file (keys may come back in a different order).
- **Clamping on Load:** Count settings (`primary_pad_max_*`, `hardswap_max_weapons`), `center_deadzone`, `full_charge_hold_ms`, overlay size (`90`–`260`), anchors (`0.020`–`0.980`), opacities, and corner rounding are clamped into their valid ranges. Configs created by earlier versions keep their saved values (except an **Overlay Size** below `90`, which loads as `90`), while missing keys adopt the current defaults.
- **Parse Failures:** A current setting whose value does not parse as its type (a negative cap, for example) makes the whole file fail to load: the session runs on defaults, the mod tries to copy the file to `er-steamcontroller.toml.bak`, and the log records the load error (for a wrong type it names the key, without a line or column) and whether the backup copy succeeded. Unknown keys, and legacy keys of the wrong type, are ignored instead.
- **Logging:** Logs are appended to `er-steamcontroller.log` next to the DLL. A log larger than 5 MiB is moved to `er-steamcontroller.log.old` (replacing the previous one) at the next start. Set `ER_STEAMCONTROLLER_LOG` (a `tracing` `EnvFilter` directive such as `er_steamcontroller=debug`) for more detail; the default is `info`.

## Building from Source

### Linux Cross-Build (Arch Example)

Prerequisites:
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

To load a local build in `me3`, point `[[natives]].path` in your profile at the absolute path of `target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll` or copy the DLL into `eldenring-mods/er-steamcontroller/`.

### Windows Build & Snapshot Packaging

From a Git checkout on Windows, build the DLL and create a snapshot zip in `dist/` (packaging requires [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) for the bundled `THIRD_PARTY_LICENSES.txt`: `cargo install --locked cargo-about`):

```powershell
cargo test --workspace --locked
if ($LASTEXITCODE -eq 0) {
    cargo build --release --locked --target x86_64-pc-windows-msvc -p er-steamcontroller-mod
    if ($LASTEXITCODE -eq 0) { ./scripts/package.ps1 -Snapshot }
}
```

The snapshot filename and its `source-revision` entry record the checkout's `HEAD`; packaging with uncommitted changes adds `-dirty` to both. Build and package from a clean commit when sharing a snapshot so the revision identifies its source.

## Testing Without a Controller

`scripts/triton_uhid_sim.py` creates a virtual Steam Controller 2 on Linux and plays scripted touchpad gestures and back paddle presses on it. Use it to check wheels, casts, item use, hardswaps, Split Sprint, Toggle Sprint and connect/disconnect handling in the running game under Proton when no controller is at hand, or when a gesture has to be repeated exactly. It needs Python 3.10 or later and no extra packages.

```bash
# Wait for the mod to find the controller, preview the right wheel's top item, then press it
scripts/triton_uhid_sim.py idle:3000 hover:right:0:-0.8:600 click:right:0:-0.8:250 idle:500

# Hold the R5 paddle for 5 seconds
scripts/triton_uhid_sim.py idle:3000 paddle:r5:down idle:5000 paddle:r5:up

# Read commands from stdin, one per line, until "quit"
scripts/triton_uhid_sim.py --stdin
```

`--help` lists the commands. The mod looks for a new controller every 2 seconds, or every 10 seconds while another one is attached, so start with a pause that covers that. Its log says `Receiving live HID reports from Steam Controller` once it reads the controller. The controller exists while the script runs and is removed when it ends or is stopped with `Ctrl+C`. It is a real input device for the whole system, so Steam and other programs see it too.

A paddle stays down while other commands play, until it is released or the script ends. To check Split Sprint, hold the sprint paddle that way and move the character with the keyboard or another controller, because the simulator can't move a stick. Watch the character speed up: the log line `Sprint state changed` only shows what the mod asked for, not what the game did.

**Access:** the script opens `/dev/uhid` for reading and writing, which only root may do on most systems. Instead of running it as root, load the `uhid` kernel module and give the logged-in user access with a udev rule such as `/etc/udev/rules.d/70-uhid.rules` (any program you run can then create input devices):

```
KERNEL=="uhid", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uhid"
```

The game also has to be able to read the new `/dev/hidrawN`. Steam's udev rules (`60-steam-input.rules`) allow that with `KERNELS=="000[356]:28DE:*"`, where `0006` is the virtual bus. Run the script as the user who runs the game: it stops with an error if it can't read the device itself.

**What it can't show:**

- How a real controller behaves while idle. The simulator sends 125 reports per second without a pause; whether a real one keeps sending when nobody touches it has to be checked on hardware.
- All other buttons, sticks, triggers and motion, which are always sent as released or zero.
- Haptics: the script ignores what the mod sends to the controller.
- Bluetooth, the wireless Puck and legacy controllers. It acts as one wired controller that sends report `0x42`.
- The native Windows HID path, because `/dev/uhid` exists only on Linux.

Its tests create no device: `python3 scripts/test_triton_uhid_sim.py`. They and the parser tests in `crates/core` share the reports in `crates/core/testdata/triton_sim_*`, so a layout change on either side fails a test. CI runs both.

## CI and Releases

- **CI (`.github/workflows/ci.yml`):** Runs rustfmt, unit tests, and clippy on Windows and the controller simulator's tests on Linux for every push to `main` and every pull request, and builds the packaged zip as a workflow artifact. `cargo fmt` does not see modules declared through `shared_modules!`, so CI also runs `rustfmt --edition 2024 --check` on every file under `crates/`; run the same locally before pushing.
- **Releases (`.github/workflows/release.yml`):** Publishes a GitHub Release with `er-steamcontroller-<version>-windows-x64.zip` and `SHA256SUMS`, using the shared preflight/publish workflows in [`brpjerry/workflows`](https://github.com/brpjerry/workflows).
  1. Bump `version` in the root `Cargo.toml` and run `cargo update --workspace`.
  2. Commit both `Cargo.toml` and `Cargo.lock` and merge to `main`.
  3. Tag the merged commit:
     ```sh
     git tag -a vX.Y.Z -m "vX.Y.Z" && git push origin vX.Y.Z
     ```
  4. Preflight checks that the tag matches the Cargo workspace version. Minor and patch tags skip re-running tests when CI already passed on that commit (or its merged PR); major tags and prereleases (`vX.Y.Z-rc.N`) always run them, and dispatching `release.yml` with `run-ci=true` forces them. Optional notes go in `release-notes/vX.Y.Z.md`; otherwise GitHub generates them.
