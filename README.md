# Elden Ring Steam Controller Mod

A standalone single-DLL Elden Ring mod for the **Steam Controller (2026 / Triton)** that reads both trackpads and rear paddles directly in-process—with no external background helper—to add radial touchpad wheels for **Spells**, **Consumables**, and **Weapon Hardswaps**, plus optional **Split Sprint / Instant Dodge** on a rear paddle.

## Features

- **Spell Casting:** Touch a trackpad to preview your attuned spells in a native-styled overlay; press lightly to cast (and hold to charge) or press harder to latch a full charge. By default, Slot 1 stays pinned to `R1`/`L1`, Slot 2 is cast with pure-catalyst `R2`, and remaining spells map to the right pad (overflowing to the left pad past 4).
- **Consumables (Quick Items):** Assign a pad to Quick Items to use flasks and items immediately, with live quantities and FP/empty dimming. Quick Slot 1 stays pinned to `X`/Square by default.
- **Weapon Hardswaps:** Assign a pad to Hardswaps to swap armaments from the start of your **Order of Acquisition (Ascending)** inventory straight into your active Right or Left hand, preserving upgrades, affinity, and Ashes of War.
- **Split Sprint / Instant Dodge (Opt-In):** Bind sprint (plus fast ladder climbing) to a rear paddle (default `R5`, with optional **Toggle Sprint**) so `B`/Circle dodges immediately on press without hold-to-sprint lag. On Torrent, keep using `B`/Circle.
- **Native HUD Feel & Aligned Haptics:** Compact, transparent-center wheels aligned over Elden Ring's bottom-left HUD using the game's own icons and names, paired with Triton haptics aligned to casts, charge locks, zone crossings, and blocked actions.

## Setup

### 1. Steam Input Configuration

In Steam's Controller Layout for **ELDEN RING**:
- Set both **Left Trackpad** and **Right Trackpad** behaviors to **None** (and disable Steam Input's trackpad click haptics if enabled) so Steam Input does not conflict with the mod's inputs or haptics.
- If you enable **Split Sprint / Dodge**, leave your chosen sprint rear paddle (default `R5`) **Unbound** in Steam Input.

All sticks, triggers, face buttons, gyro, and other rear paddles continue working through Steam Input normally.

### 2. Mod Engine 3 (`me3`) Installation

1. Download `er-steamcontroller-<version>-windows-x64.zip` from [Releases](https://github.com/brpjerry/eldenring-steamcontroller/releases).
2. Extract it into an `eldenring-mods/` folder beside your `me3` profile (`~/.config/me3/profiles/` on Linux, `%LOCALAPPDATA%\garyttierney\me3\config\profiles\` on Windows) so the DLL is at `eldenring-mods/er-steamcontroller/er_steamcontroller.dll`. **Updating an existing install?** Skip or back up `er-steamcontroller.toml` before extracting so you do not overwrite your saved settings, hotkey, or custom name overrides.
3. Add it to your `me3` profile (e.g. `eldenring-default.me3`):

```toml
[[natives]]
path = "eldenring-mods/er-steamcontroller/er_steamcontroller.dll"
```

4. Launch Elden Ring through `me3` as usual.

## Usage

- **Touchpad Wheels & Fallbacks:** Touch an assigned trackpad to show its wheel and press a slice to cast, use an item, or hardswap. Each pad can independently be set to `Spells`, `Consumables`, `Hardswaps`, an `*Overflow` role, or `Disabled`, with an optional per-pad fallback (`None`, `Left Stick`, `Right Stick`, or `D-pad`) that takes over automatically whenever that pad's assigned wheel is currently unavailable (for example, an empty overflow pad or no matching catalyst equipped).
- **In-Game Settings (`Page Up`):** Press `Page Up` anytime to open the live settings and diagnostics panel. You can configure pad roles, cast hand (`Auto` by default), trigger mode (`Click`, `TouchRelease`, `TouchImmediate`, or `HoverOnly`), dual-stage force thresholds, reserved slots, Split Sprint / Toggle Sprint, haptics, and overlay layout. Changes auto-save to `er-steamcontroller.toml` next to the DLL. *(Configs created by earlier versions keep `F9` until changed or reset.)*
- **Config & Logs:** A stock `er-steamcontroller.toml` is bundled in the release zip with a virtual-key reference table at the top so you can customize `settings_toggle_vk` (e.g., `F1`–`F12`, `Scroll Lock`, `Pause`, or `Insert`/`Home`/`Page Up`/`Delete`/`End`/`Page Down`) before launching the game. Only edit `er-steamcontroller.toml` while the game is closed, and keep your existing file when extracting an update over an older install. Logs are written to `er-steamcontroller.log` next to the DLL (set `ER_STEAMCONTROLLER_LOG=er_steamcontroller=debug` for verbose logging).

## Known Limitations

- On Proton's Wayland driver, clicks and scrolling in the settings panel also reached the game when tested with synthetic (`ydotool`) pointer input (a physical mouse on that setup has not been tested).
- Spell, item, and weapon names are read from the English (`msg/engus`) message files regardless of game language. Use `[custom_spell_names]`, `[custom_item_names]`, and `[custom_weapon_names]` in `er-steamcontroller.toml` for custom names.
- Legacy Steam Controller (SC1) and Steam Deck controls are supported on a best-effort basis; the mod is developed and tested against the 2026 Steam Controller (Triton), and haptics are Triton-only.

## Architecture, Configuration & Building

See [ARCHITECTURE.md](ARCHITECTURE.md) in the repository for the crate and hook architecture, full configuration and behavior reference, building from source, and the CI/release workflow.

## License & Credits

Copyright © 2026 brpjerry.

This project is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**—see [LICENSE](LICENSE)—with an explicit GPLv3 Section 7 linking exception for `fromsoftware-rs`—see [LICENSE-EXCEPTION](LICENSE-EXCEPTION).

Third-party library licenses, upstream credits (`fromsoftware-rs`, `hudhook`, Dear ImGui, MinHook, Rust crate dependencies), and protocol/format references (`SDL3`, `SoulsFormats`) are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). No FromSoftware or Bandai Namco game assets, icons, or encryption keys are distributed in this repository.
