# Elden Ring Steam Controller Spell Casting Mod

Native Elden Ring DLL mod (`fromsoftware-rs` + `hudhook` DX12 overlay) paired with a lightweight, read-only Linux HID bridge (`er-sc-bridge`) that maps the **Steam Controller (2026 / Triton)** dual touchpads directly to your attuned spell slots for immediate casting.

## Architecture

Because Steam Input hides the physical `28de:1304` Steam Controller Puck from Proton so Elden Ring only sees Steam's virtual gamepad, this project splits cleanly into three crates:

- **`crates/protocol` (`er-sc-protocol`)** — Shared fixed-size binary UDP protocol (`127.0.0.1:47291`), touchpad zone layouts (including 8-way diagonals and 3×3 grid), angular hysteresis, multi-slot spell compaction, and cast state machine.
- **`crates/bridge` (`er-sc-bridge`)** — Native Linux binary that passively opens Valve Steam Controller `/dev/hidraw*` interfaces **read-only** (`O_RDONLY | O_NONBLOCK`). It never sends HID feature reports, so it runs alongside Steam Input with zero conflict.
- **`crates/mod-dll` (`er_steamcontroller.dll`)** — 64-bit Windows MSVC DLL loaded via **Mod Engine 3 (`me3`)**:
  - Hooks `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep` and before `ChrIns_PreBehavior`) to read `EquipMagicData`, `SoloParamRepository` (`Magic` & `EquipParamWeapon`), and `FD4PadManager`.
  - Immediately selects the target spell's raw slot in `EquipMagicData` and injects a native virtual digital button press (`R1` / `L1`) into `CSInGamePad`, supporting **hold-to-charge** on chargeable spells and normal animation input buffering.
  - Renders a non-interactive DirectX 12 ImGui radial/grid spell overlay showing your currently attuned spell names, school color (blue = Sorcery, gold = Incantation), FP cost, and live thumb position.

## Defaults

- **Cast Hand:** Right Hand (`R1`), configurable in-game (`F9`) or in `er-steamcontroller.toml` (`Right`, `Left`, `Auto` catalyst detection, or `PerPad`).
- **Right Touchpad:** `Radial8` — 8 wedges including diagonals (`N, NE, E, SE, S, SW, W, NW`) with a center deadzone (fits 8 spells on the right pad alone; `Radial8WithCenter` and `Grid3x3` fit 9).
- **Left Touchpad:** `Radial4` — overflow slots 9–12 (`N, E, S, W`).
- **Trigger Mode:** `Click` — touch to preview spells on the overlay, click the touchpad to cast immediately (and hold to charge). Also supports `TouchRelease` (center cancels) and `TouchImmediate`.
- **Multi-Slot Spells:** Automatically compacted so 2-slot / 3-slot spells never leave empty holes on your touchpads.

## Building

Prerequisites on Arch Linux:
```bash
yay -S lld cargo-xwin
rustup target add x86_64-pc-windows-msvc
```

Build everything (runs unit tests, compiles Linux `er-sc-bridge`, and cross-compiles `er_steamcontroller.dll`):
```bash
./scripts/build.sh
```

Outputs:
- Linux bridge: `target/release/er-sc-bridge`
- Windows DLL: `target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll`

## Testing the Steam Controller Bridge First

You can verify live touchpad reading before launching Elden Ring:
```bash
# List discovered Valve hidraw interfaces
./target/release/er-sc-bridge --list

# Stream live right/left touchpad coordinates, clicks, pressure, and resolved spell zones
./target/release/er-sc-bridge --monitor
```

## Steam Input Configuration

In Steam's Controller Layout for **ELDEN RING**, set both **Left Trackpad** and **Right Trackpad** behaviors to **None** (or unbind their clicks/directions) so Steam Input does not send conflicting mouse/D-pad inputs while you cast spells. All sticks, triggers, face buttons, gyro, and rear paddles continue working through Steam Input normally.

## Mod Engine 3 (`me3`) Setup

Add the built DLL to your `me3` profile (e.g., `~/.config/me3/profiles/eldenring-default.me3`):

```toml
[[natives]]
path = "/path/to/eldenring-steamcontroller/target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll"
```

Then launch the bridge alongside Elden Ring:
```bash
./scripts/dev-launch.sh
```

In-game:
- Touch either touchpad to bring up the spell wheel overlay; click a slice to immediately cast that spell.
- Press **`F9`** to open the live settings and diagnostics panel (change cast hand, trigger mode, pad layouts, deadzones, overlay position/scale, test-cast spells, and save `er-steamcontroller.toml` right next to the DLL).
- Logs are written to `er-steamcontroller.log` next to the DLL.
