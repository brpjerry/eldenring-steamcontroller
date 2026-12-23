//! Raw HID report parser for Valve Steam Controller 2 ("Triton" / 2026) and
//! legacy Valve controllers (Steam Controller v1 / Steam Deck), plus sysfs
//! uevent parsing used for read-only Wine/Proton `Z:\sys\class\hidraw` discovery.
//!
//! Field offsets and button masks follow SDL3's `SDL_hidapi_steam_triton.c` and
//! `steam/controller_structs.h`.

use serde::{Deserialize, Serialize};

use crate::roles::{PadSide, PerPad};
use crate::state::{PadSample, TouchpadState};

pub const VALVE_VENDOR_ID: u16 = 0x28de;

/// Steam Controller 2 (Triton) USB/BT/Puck product IDs.
pub const PID_TRITON_WIRED: u16 = 0x1302;
pub const PID_TRITON_BT: u16 = 0x1303;
pub const PID_TRITON_PUCK: u16 = 0x1304;
pub const PID_TRITON_NEREID: u16 = 0x1305;

/// Legacy Valve controller PIDs (best-effort fallback).
pub const PID_SC1_WIRED: u16 = 0x1102;
pub const PID_SC1_DONGLE: u16 = 0x1142;
pub const PID_STEAM_DECK: u16 = 0x1205;

// Triton report IDs (byte 0 of the HID input report).
pub const ID_TRITON_CONTROLLER_STATE: u8 = 0x42;
pub const ID_TRITON_CONTROLLER_STATE_BLE: u8 = 0x45;
pub const ID_TRITON_WIRELESS_STATUS_X: u8 = 0x46;
pub const ID_TRITON_CONTROLLER_STATE_TIMESTAMP: u8 = 0x47;
pub const ID_TRITON_WIRELESS_STATUS: u8 = 0x79;

pub const TRITON_WIRELESS_DISCONNECT: u8 = 1;
pub const TRITON_WIRELESS_CONNECT: u8 = 2;

// Triton button bitmask flags (`TritonButtons` in SDL3 `SDL_hidapi_steam_triton.c`).
pub const TRITON_BUTTON_R4: u32 = 0x0000_0080;
pub const TRITON_BUTTON_R5: u32 = 0x0000_0100;
pub const TRITON_BUTTON_L4: u32 = 0x0002_0000;
pub const TRITON_BUTTON_L5: u32 = 0x0004_0000;
pub const TRITON_RIGHT_TOUCHPAD_TOUCH: u32 = 0x0020_0000;
pub const TRITON_RIGHT_TOUCHPAD_CLICK: u32 = 0x0040_0000;
pub const TRITON_LEFT_TOUCHPAD_TOUCH: u32 = 0x0200_0000;
pub const TRITON_LEFT_TOUCHPAD_CLICK: u32 = 0x0400_0000;

// Legacy Valve rear paddle / grip bitmask flags (SDL3 `SDL_hidapi_steamdeck.c` / `SDL_hidapi_steam.c`).
pub const STEAMDECK_LBUTTON_L5: u32 = 0x0000_8000;
pub const STEAMDECK_LBUTTON_R5: u32 = 0x0001_0000;
pub const STEAMDECK_HBUTTON_L4: u32 = 0x0000_0200;
pub const STEAMDECK_HBUTTON_R4: u32 = 0x0000_0400;
pub const SC1_BUTTON_LEFT_GRIP: u32 = 0x0000_8000;
pub const SC1_BUTTON_RIGHT_GRIP: u32 = 0x0001_0000;

/// Live digital state of the four Steam Controller rear grip paddles (`L4`, `L5`, `R4`, `R5`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackPaddles {
    pub l4: bool,
    pub l5: bool,
    pub r4: bool,
    pub r5: bool,
}

/// Configurable rear paddle selector for dedicated Sprint in Split Sprint / Dodge mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BackPaddle {
    L4,
    L5,
    R4,
    #[default]
    R5,
}

impl BackPaddle {
    pub const ALL: [BackPaddle; 4] = [
        BackPaddle::L4,
        BackPaddle::L5,
        BackPaddle::R4,
        BackPaddle::R5,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BackPaddle::L4 => "L4 (Left Upper Paddle)",
            BackPaddle::L5 => "L5 (Left Lower Paddle)",
            BackPaddle::R4 => "R4 (Right Upper Paddle)",
            BackPaddle::R5 => "R5 (Right Lower Paddle)",
        }
    }

    pub const fn is_pressed(self, paddles: BackPaddles) -> bool {
        match self {
            BackPaddle::L4 => paddles.l4,
            BackPaddle::L5 => paddles.l5,
            BackPaddle::R4 => paddles.r4,
            BackPaddle::R5 => paddles.r5,
        }
    }
}

// Triton HID output report IDs & lengths (`ValveTritonOutReportMessageIDs` in SDL3
// `steam/controller_structs.h`, verified against Triton Puck `0x28DE:0x1304` HID descriptors).
pub const ID_OUT_REPORT_HAPTIC_COMMAND: u8 = 0x82;

pub const HID_HAPTIC_COMMAND_REPORT_BYTES: usize = 4;

// Triton haptic actuator side index (`MsgHapticCommand::side`: 0 = Left, 1 = Right, 2 = Both).
pub const TRITON_HAPTIC_SIDE_LEFT: u8 = 0x00;
pub const TRITON_HAPTIC_SIDE_RIGHT: u8 = 0x01;

// Triton discrete haptic command IDs (`haptic_type_t` in SDL3 `steam/controller_structs.h`).
pub const TRITON_HAPTIC_CMD_TICK: u8 = 1;
pub const TRITON_HAPTIC_CMD_CLICK: u8 = 2;

/// Default normalized haptic strength (`0.0..=1.0`).
pub const DEFAULT_HAPTIC_STRENGTH: f32 = 0.75;

/// Discrete haptic cue emitted on wheel input events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HapticEvent {
    /// Crisp click aligned 1:1 with a Stage 1 wheel action (spell cast, item use or hardswap).
    CastClick,
    /// Distinct firmer double-click aligned 1:1 with Stage 2 full-charge lock.
    ChargeLock,
    /// Subtle tick when crossing zone or center deadzone boundaries.
    HoverTick,
    /// Soft muted cue when an action press cannot fire (for example a missing catalyst or
    /// low FP).
    BlockedSoft,
}

impl HapticEvent {
    /// The Triton `ID_OUT_REPORT_HAPTIC_COMMAND` commands that play this cue, in order, as
    /// `(command, dB offset)` pairs; the offset goes to `haptic_strength_to_gain_db`.
    pub fn triton_commands(self) -> &'static [(u8, i8)] {
        match self {
            HapticEvent::CastClick => &[(TRITON_HAPTIC_CMD_CLICK, 0)],
            HapticEvent::ChargeLock => {
                &[(TRITON_HAPTIC_CMD_CLICK, 0), (TRITON_HAPTIC_CMD_CLICK, 3)]
            }
            HapticEvent::HoverTick => &[(TRITON_HAPTIC_CMD_TICK, -6)],
            HapticEvent::BlockedSoft => &[(TRITON_HAPTIC_CMD_TICK, -10)],
        }
    }
}

/// Maps a [`PadSide`] to Triton's `MsgHapticCommand::side` actuator index (`0 = Left`, `1 = Right`).
pub fn triton_haptic_side(side: PadSide) -> u8 {
    match side {
        PadSide::Left => TRITON_HAPTIC_SIDE_LEFT,
        PadSide::Right => TRITON_HAPTIC_SIDE_RIGHT,
    }
}

/// Maps normalized haptic strength (`0.0..=1.0`) plus a per-event dB offset to Triton's signed
/// `gain_db` byte (clamped to `[-24, +6]` dB).
pub fn haptic_strength_to_gain_db(strength: f32, offset_db: i8) -> i8 {
    let s = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        DEFAULT_HAPTIC_STRENGTH
    };
    let base_db = (-18.0 + 21.0 * s).round() as i32;
    (base_db + offset_db as i32).clamp(-24, 6) as i8
}

/// Encodes a 4-byte Triton `ID_OUT_REPORT_HAPTIC_COMMAND` (`0x82`) output report.
pub fn encode_triton_haptic_command(
    side: PadSide,
    command: u8,
    gain_db: i8,
) -> [u8; HID_HAPTIC_COMMAND_REPORT_BYTES] {
    [
        ID_OUT_REPORT_HAPTIC_COMMAND,
        triton_haptic_side(side),
        command,
        gain_db as u8,
    ]
}

/// Frames a HID output report for either Linux `hidraw` (exact descriptor payload size) or
/// native Win32 HID (`WriteFile` requires buffers padded to `caps.OutputReportByteLength`).
pub fn frame_hid_output_report(
    payload: &[u8],
    output_report_len: usize,
    pad_to_report_len: bool,
) -> Vec<u8> {
    if !pad_to_report_len || output_report_len <= payload.len() {
        return payload.to_vec();
    }
    let mut buf = vec![0u8; output_report_len];
    buf[..payload.len()].copy_from_slice(payload);
    buf
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParsedReport {
    /// Touchpad and rear-paddle state update from an active controller (`connected` is set).
    State(TouchpadState),
    /// Wireless dongle link notification.
    Wireless { connected: bool },
    /// Battery or other non-state packet we intentionally ignore.
    Ignored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValveUeventInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub interface_num: Option<u32>,
}

pub fn is_triton_puck(pid: u16) -> bool {
    matches!(pid, PID_TRITON_PUCK | PID_TRITON_NEREID)
}

pub fn is_triton_pid(pid: u16) -> bool {
    matches!(
        pid,
        PID_TRITON_WIRED | PID_TRITON_BT | PID_TRITON_PUCK | PID_TRITON_NEREID
    )
}

pub fn is_supported_valve_pid(pid: u16) -> bool {
    is_triton_pid(pid) || matches!(pid, PID_SC1_WIRED | PID_SC1_DONGLE | PID_STEAM_DECK)
}

/// Strips the synthetic `0x00` report id byte Win32 `ReadFile` prepends on unnumbered HID
/// descriptors, leaving the report starting with its own report id.
fn report_payload(data: &[u8]) -> &[u8] {
    match data {
        [0x00, payload @ ..] if !payload.is_empty() => payload,
        _ => data,
    }
}

/// The report id of a raw HID input report as `parse_report` reads it.
pub fn report_id(data: &[u8]) -> Option<u8> {
    report_payload(data).first().copied()
}

/// Parses a raw HID input report read from a Valve controller (Win32 HID or Linux hidraw).
///
/// Handles both raw Linux hidraw buffers and Win32 `ReadFile` buffers that prepend a
/// synthetic `0x00` Report ID byte on non-numbered report descriptors.
pub fn parse_report(pid: u16, data: &[u8]) -> ParsedReport {
    if data.is_empty() {
        return ParsedReport::Ignored;
    }
    let payload = report_payload(data);

    if is_triton_pid(pid) {
        parse_triton_report(payload)
    } else {
        parse_legacy_valve_report(payload)
    }
}

fn parse_triton_report(data: &[u8]) -> ParsedReport {
    match data[0] {
        ID_TRITON_CONTROLLER_STATE | ID_TRITON_CONTROLLER_STATE_BLE => {
            // 1 byte report_id + 1 seq + 4 buttons + 12 triggers/sticks + 12 pads = 30 bytes min
            if data.len() < 30 {
                return ParsedReport::Ignored;
            }
            let buttons = read_u32_le(data, 2);
            parse_triton_pads(buttons, data, 18)
        }
        ID_TRITON_CONTROLLER_STATE_TIMESTAMP => {
            // Same layout with an extra 2-byte `unTrackpadTimestamp` at bytes 18..20.
            if data.len() < 32 {
                return ParsedReport::Ignored;
            }
            let buttons = read_u32_le(data, 2);
            parse_triton_pads(buttons, data, 20)
        }
        ID_TRITON_WIRELESS_STATUS_X | ID_TRITON_WIRELESS_STATUS => {
            if data.len() < 2 {
                return ParsedReport::Ignored;
            }
            match data[1] {
                TRITON_WIRELESS_CONNECT => ParsedReport::Wireless { connected: true },
                TRITON_WIRELESS_DISCONNECT => ParsedReport::Wireless { connected: false },
                _ => ParsedReport::Ignored,
            }
        }
        // Battery status (0x43) and any other report.
        _ => ParsedReport::Ignored,
    }
}

fn parse_triton_pads(buttons: u32, data: &[u8], pad_offset: usize) -> ParsedReport {
    let left_x = read_i16_le(data, pad_offset);
    let left_y = read_i16_le(data, pad_offset + 2);
    let left_pressure = read_u16_le(data, pad_offset + 4);

    let right_x = read_i16_le(data, pad_offset + 6);
    let right_y = read_i16_le(data, pad_offset + 8);
    let right_pressure = read_u16_le(data, pad_offset + 10);

    let left_touched = (buttons & TRITON_LEFT_TOUCHPAD_TOUCH) != 0;
    let left_clicked = (buttons & TRITON_LEFT_TOUCHPAD_CLICK) != 0;
    let right_touched = (buttons & TRITON_RIGHT_TOUCHPAD_TOUCH) != 0;
    let right_clicked = (buttons & TRITON_RIGHT_TOUCHPAD_CLICK) != 0;

    let left = PadSample::from_hid_raw(left_touched, left_clicked, left_x, left_y, left_pressure);
    let right = PadSample::from_hid_raw(
        right_touched,
        right_clicked,
        right_x,
        right_y,
        right_pressure,
    );

    ParsedReport::State(TouchpadState {
        connected: true,
        pads: PerPad { left, right },
        back_paddles: BackPaddles {
            l4: (buttons & TRITON_BUTTON_L4) != 0,
            l5: (buttons & TRITON_BUTTON_L5) != 0,
            r4: (buttons & TRITON_BUTTON_R4) != 0,
            r5: (buttons & TRITON_BUTTON_R5) != 0,
        },
        raw_buttons: buttons,
    })
}

// `ValveInReport_t` trackpad bits in `buttons_lo`, shared by Steam Controller v1 and Steam Deck.
const LEGACY_LEFT_PAD_CLICK: u32 = 1 << 17;
const LEGACY_RIGHT_PAD_CLICK: u32 = 1 << 18;
const LEGACY_LEFT_PAD_TOUCH: u32 = 1 << 19;
const LEGACY_RIGHT_PAD_TOUCH: u32 = 1 << 20;

/// Best-effort parser for original Steam Controller (`ID_CONTROLLER_STATE = 1`)
/// and Steam Deck (`ID_CONTROLLER_DECK_STATE = 9`) using `ValveInReport_t`.
fn parse_legacy_valve_report(data: &[u8]) -> ParsedReport {
    // ValveInReportHeader_t: [ver_lo, ver_hi, ucType, ucLength]
    if data.len() < 4 || data[0] != 0x01 || data[1] != 0x00 {
        return ParsedReport::Ignored;
    }
    let is_deck = match data[2] {
        // ID_CONTROLLER_STATE (1)
        1 if data.len() >= 24 => false,
        // ID_CONTROLLER_DECK_STATE (9)
        9 if data.len() >= 60 => true,
        // ID_CONTROLLER_WIRELESS (3)
        3 if data.len() >= 5 => {
            return match data[4] {
                1 => ParsedReport::Wireless { connected: false },
                2 => ParsedReport::Wireless { connected: true },
                _ => ParsedReport::Ignored,
            };
        }
        _ => return ParsedReport::Ignored,
    };

    // Both layouts: buttons_lo at 8, left pad x/y at 16..20, right pad x/y at 20..24.
    let buttons_lo = read_u32_le(data, 8);
    let pad = |touch: u32, click: u32, offset: usize, pressure: u16| {
        PadSample::from_hid_raw(
            (buttons_lo & touch) != 0,
            (buttons_lo & click) != 0,
            read_i16_le(data, offset),
            read_i16_le(data, offset + 2),
            pressure,
        )
    };
    let ([left_pressure, right_pressure], back_paddles) = if is_deck {
        let buttons_hi = read_u32_le(data, 12);
        (
            [read_u16_le(data, 56), read_u16_le(data, 58)],
            BackPaddles {
                l4: (buttons_hi & STEAMDECK_HBUTTON_L4) != 0,
                l5: (buttons_lo & STEAMDECK_LBUTTON_L5) != 0,
                r4: (buttons_hi & STEAMDECK_HBUTTON_R4) != 0,
                r5: (buttons_lo & STEAMDECK_LBUTTON_R5) != 0,
            },
        )
    } else {
        // Steam Controller v1 has no pad pressure; its rear grips act as L5/R5.
        (
            [0, 0],
            BackPaddles {
                l4: false,
                l5: (buttons_lo & SC1_BUTTON_LEFT_GRIP) != 0,
                r4: false,
                r5: (buttons_lo & SC1_BUTTON_RIGHT_GRIP) != 0,
            },
        )
    };
    ParsedReport::State(TouchpadState {
        connected: true,
        pads: PerPad {
            left: pad(
                LEGACY_LEFT_PAD_TOUCH,
                LEGACY_LEFT_PAD_CLICK,
                16,
                left_pressure,
            ),
            right: pad(
                LEGACY_RIGHT_PAD_TOUCH,
                LEGACY_RIGHT_PAD_CLICK,
                20,
                right_pressure,
            ),
        },
        back_paddles,
        raw_buttons: buttons_lo,
    })
}

/// Parses Linux `/sys/class/hidraw/hidrawN/device/uevent` text to identify Valve controllers.
pub fn parse_hidraw_uevent(uevent: &str) -> Option<ValveUeventInfo> {
    let mut vendor_id = None;
    let mut product_id = None;
    let mut interface_num = None;

    for line in uevent.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(val) = line.strip_prefix("HID_ID=") {
            // Format: BBBB:VVVVVVVV:PPPPPPPP (hex)
            let parts: Vec<&str> = val.split(':').collect();
            if parts.len() == 3 {
                vendor_id = parse_hex_u16(parts[1]);
                product_id = parse_hex_u16(parts[2]);
            }
        } else if let Some(val) = line.strip_prefix("HID_PHYS=") {
            interface_num = parse_input_interface(val);
        }
    }

    Some(ValveUeventInfo {
        vendor_id: vendor_id?,
        product_id: product_id?,
        interface_num,
    })
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    u16::from_str_radix(s, 16).ok()
}

fn parse_input_interface(phys: &str) -> Option<u32> {
    // Typical Linux USB HID_PHYS: "usb-0000:00:14.0-1/input2"
    let suffix = phys.rsplit("/input").next()?;
    if suffix == phys {
        return None;
    }
    suffix.parse::<u32>().ok()
}

fn read_u16_le(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

fn read_i16_le(buf: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([buf[offset], buf[offset + 1]])
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_triton_0x42_state_report_offsets_accurately() {
        let mut pkt = [0u8; 64];
        pkt[0] = ID_TRITON_CONTROLLER_STATE;
        pkt[1] = 42; // seq_num
        let buttons =
            TRITON_LEFT_TOUCHPAD_TOUCH | TRITON_RIGHT_TOUCHPAD_TOUCH | TRITON_RIGHT_TOUCHPAD_CLICK;
        pkt[2..6].copy_from_slice(&buttons.to_le_bytes());

        // Left pad at bytes 18..24
        pkt[18..20].copy_from_slice(&(-16384i16).to_le_bytes());
        pkt[20..22].copy_from_slice(&(16384i16).to_le_bytes());
        pkt[22..24].copy_from_slice(&(8192u16).to_le_bytes());

        // Right pad at bytes 24..30
        pkt[24..26].copy_from_slice(&(16384i16).to_le_bytes());
        pkt[26..28].copy_from_slice(&(32767i16).to_le_bytes());
        pkt[28..30].copy_from_slice(&(32768u16).to_le_bytes());

        match parse_report(PID_TRITON_PUCK, &pkt) {
            ParsedReport::State(TouchpadState {
                pads: PerPad { left, right },
                back_paddles,
                raw_buttons,
                ..
            }) => {
                assert!(left.touched);
                assert!(!left.clicked);
                assert!((left.x + 0.5).abs() < 0.001);
                assert!((left.y + 0.5).abs() < 0.001);
                assert!((left.pressure - 0.25).abs() < 0.001);
                assert!(right.touched);
                assert!(right.clicked);
                assert!((right.x - 0.5).abs() < 0.001);
                assert!(right.y < -0.99);
                assert!((right.pressure - 1.0).abs() < 0.001);
                assert_eq!(back_paddles, BackPaddles::default());
                assert_eq!(raw_buttons, buttons);
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    /// The bytes of a report in `testdata`, written in hex. `scripts/test_triton_uhid_sim.py`
    /// checks that the simulator sends exactly these bytes.
    fn simulator_report(hex: &str) -> Vec<u8> {
        let hex: String = hex.split_whitespace().collect();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_the_report_of_the_virtual_controller() {
        let report = simulator_report(include_str!("../testdata/triton_sim_report.hex"));

        match parse_report(PID_TRITON_WIRED, &report) {
            ParsedReport::State(TouchpadState {
                pads: PerPad { left, right },
                back_paddles,
                ..
            }) => {
                assert!(left.touched && !left.clicked);
                assert!((left.x + 0.25).abs() < 1e-3 && (left.y - 0.5).abs() < 1e-3);
                assert!((left.pressure - 0.12).abs() < 1e-3);
                assert!(right.touched && right.clicked);
                assert!((right.x - 0.75).abs() < 1e-3 && (right.y + 0.8).abs() < 1e-3);
                assert!((right.pressure - 0.45).abs() < 1e-3);
                assert_eq!(back_paddles, BackPaddles::default());
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_the_back_paddles_of_the_virtual_controller() {
        let mut lines = include_str!("../testdata/triton_sim_paddles.txt").lines();
        for (name, pressed) in [
            ("l4", BackPaddle::L4),
            ("l5", BackPaddle::L5),
            ("r4", BackPaddle::R4),
            ("r5", BackPaddle::R5),
        ] {
            let (paddle, report) = lines.next().unwrap().split_once(' ').unwrap();
            assert_eq!(paddle, name);
            match parse_report(PID_TRITON_WIRED, &simulator_report(report)) {
                ParsedReport::State(TouchpadState {
                    pads, back_paddles, ..
                }) => {
                    for paddle in BackPaddle::ALL {
                        assert_eq!(
                            paddle.is_pressed(back_paddles),
                            paddle == pressed,
                            "{paddle:?} in the report of {name}"
                        );
                    }
                    assert!(!pads.left.touched && !pads.left.clicked);
                    assert!(!pads.right.touched && !pads.right.clicked);
                }
                other => panic!("expected State for {name}, got {other:?}"),
            }
        }
        assert_eq!(lines.next(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_triton_and_legacy_back_paddles_across_all_report_ids() {
        // Triton 0x42, 0x45 (BLE), and 0x47 (timestamped) all read L4/L5/R4/R5 from bytes 2..6.
        for report_id in [
            ID_TRITON_CONTROLLER_STATE,
            ID_TRITON_CONTROLLER_STATE_BLE,
            ID_TRITON_CONTROLLER_STATE_TIMESTAMP,
        ] {
            for (mask, expected_paddle) in [
                (TRITON_BUTTON_L4, BackPaddle::L4),
                (TRITON_BUTTON_L5, BackPaddle::L5),
                (TRITON_BUTTON_R4, BackPaddle::R4),
                (TRITON_BUTTON_R5, BackPaddle::R5),
            ] {
                let mut pkt = [0u8; 64];
                pkt[0] = report_id;
                pkt[2..6].copy_from_slice(&mask.to_le_bytes());
                match parse_report(PID_TRITON_PUCK, &pkt) {
                    ParsedReport::State(TouchpadState {
                        back_paddles,
                        raw_buttons,
                        ..
                    }) => {
                        assert_eq!(raw_buttons, mask);
                        for paddle in BackPaddle::ALL {
                            assert_eq!(
                                paddle.is_pressed(back_paddles),
                                paddle == expected_paddle,
                                "report 0x{report_id:02x} mask 0x{mask:08x} paddle {paddle:?}"
                            );
                        }
                    }
                    other => panic!("expected State for 0x{report_id:02x}, got {other:?}"),
                }
            }
        }

        // Steam Deck (ID_CONTROLLER_DECK_STATE = 9) reads L5/R5 from buttons_lo and L4/R4 from buttons_hi.
        let mut deck = [0u8; 64];
        deck[0] = 0x01;
        deck[1] = 0x00;
        deck[2] = 9;
        deck[8..12].copy_from_slice(&(STEAMDECK_LBUTTON_L5 | STEAMDECK_LBUTTON_R5).to_le_bytes());
        deck[12..16].copy_from_slice(&(STEAMDECK_HBUTTON_L4 | STEAMDECK_HBUTTON_R4).to_le_bytes());
        match parse_report(PID_STEAM_DECK, &deck) {
            ParsedReport::State(TouchpadState { back_paddles, .. }) => {
                assert_eq!(
                    back_paddles,
                    BackPaddles {
                        l4: true,
                        l5: true,
                        r4: true,
                        r5: true,
                    }
                );
            }
            other => panic!("expected Steam Deck State, got {other:?}"),
        }

        // Steam Controller v1 (ID_CONTROLLER_STATE = 1) maps left/right rear grips to L5/R5.
        let mut sc1 = [0u8; 64];
        sc1[0] = 0x01;
        sc1[1] = 0x00;
        sc1[2] = 1;
        sc1[8..12].copy_from_slice(&SC1_BUTTON_RIGHT_GRIP.to_le_bytes());
        match parse_report(PID_SC1_DONGLE, &sc1) {
            ParsedReport::State(TouchpadState { back_paddles, .. }) => {
                assert!(BackPaddle::R5.is_pressed(back_paddles));
                assert!(!BackPaddle::L5.is_pressed(back_paddles));
            }
            other => panic!("expected SC1 State, got {other:?}"),
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_legacy_sc1_and_deck_trackpads() {
        // Shared `ValveInReport_t` layout: left pad touched + clicked, right pad touched only.
        let legacy = |report_type: u8| {
            let mut pkt = [0u8; 64];
            pkt[0] = 0x01;
            pkt[2] = report_type;
            pkt[8..12].copy_from_slice(&((1u32 << 17) | (1 << 19) | (1 << 20)).to_le_bytes());
            pkt[16..18].copy_from_slice(&(16384i16).to_le_bytes());
            pkt[18..20].copy_from_slice(&(-16384i16).to_le_bytes());
            pkt[20..22].copy_from_slice(&(-32768i16).to_le_bytes());
            pkt[22..24].copy_from_slice(&(32767i16).to_le_bytes());
            pkt[56..58].copy_from_slice(&(16384u16).to_le_bytes());
            pkt[58..60].copy_from_slice(&(32768u16).to_le_bytes());
            pkt
        };
        for (pid, report_type, pressures) in [
            (PID_SC1_DONGLE, 1, [0.0, 0.0]),
            (PID_STEAM_DECK, 9, [0.5, 1.0]),
        ] {
            match parse_report(pid, &legacy(report_type)) {
                ParsedReport::State(TouchpadState {
                    pads: PerPad { left, right },
                    ..
                }) => {
                    assert!(left.touched && left.clicked, "type {report_type}");
                    assert!(right.touched && !right.clicked, "type {report_type}");
                    assert!((left.x - 0.5).abs() < 1e-3 && (left.y - 0.5).abs() < 1e-3);
                    assert!((right.x + 1.0).abs() < 1e-3 && right.y < -0.99);
                    assert!(
                        (left.pressure - pressures[0]).abs() < 1e-3,
                        "type {report_type}"
                    );
                    assert!(
                        (right.pressure - pressures[1]).abs() < 1e-3,
                        "type {report_type}"
                    );
                }
                other => panic!("expected State for type {report_type}, got {other:?}"),
            }
        }

        // Right pad click bit alone.
        let mut right_click = legacy(1);
        right_click[8..12].copy_from_slice(&(1u32 << 18).to_le_bytes());
        match parse_report(PID_SC1_DONGLE, &right_click) {
            ParsedReport::State(TouchpadState {
                pads: PerPad { left, right },
                ..
            }) => {
                assert!(right.clicked && !right.touched && !left.clicked && !left.touched);
            }
            other => panic!("expected SC1 State, got {other:?}"),
        }

        // Truncated state reports and legacy wireless notifications.
        assert_eq!(
            parse_report(PID_STEAM_DECK, &legacy(9)[..59]),
            ParsedReport::Ignored
        );
        assert_eq!(
            parse_report(PID_SC1_DONGLE, &legacy(1)[..23]),
            ParsedReport::Ignored
        );
        assert_eq!(
            parse_report(PID_SC1_DONGLE, &[0x01, 0x00, 3, 1, 2]),
            ParsedReport::Wireless { connected: true }
        );
        assert_eq!(
            parse_report(PID_SC1_DONGLE, &[0x01, 0x00, 3, 1, 1]),
            ParsedReport::Wireless { connected: false }
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_triton_0x47_timestamped_report_with_extra_2byte_field() {
        let mut pkt = [0u8; 64];
        pkt[0] = ID_TRITON_CONTROLLER_STATE_TIMESTAMP;
        let buttons = TRITON_LEFT_TOUCHPAD_TOUCH | TRITON_LEFT_TOUCHPAD_CLICK;
        pkt[2..6].copy_from_slice(&buttons.to_le_bytes());

        // Bytes 18..20 are unTrackpadTimestamp (skipped)
        pkt[18..20].copy_from_slice(&0xBEEFu16.to_le_bytes());
        // Left pad at bytes 20..26
        pkt[20..22].copy_from_slice(&(0i16).to_le_bytes());
        pkt[22..24].copy_from_slice(&(-32768i16).to_le_bytes()); // bottom (South -> y = +1.0)
        pkt[24..26].copy_from_slice(&(16384u16).to_le_bytes());

        match parse_report(PID_TRITON_PUCK, &pkt) {
            ParsedReport::State(TouchpadState {
                pads: PerPad { left, .. },
                ..
            }) => {
                assert!(left.touched);
                assert!(left.clicked);
                assert!(left.x.abs() < 0.001);
                assert!(left.y > 0.99);
                assert!((left.pressure - 0.5).abs() < 0.001);
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn handles_windows_leading_zero_report_id_byte() {
        let mut pkt = [0u8; 65];
        pkt[0] = 0x00; // Win32 ReadFile synthetic report ID 0
        pkt[1] = ID_TRITON_CONTROLLER_STATE;
        let buttons = TRITON_RIGHT_TOUCHPAD_TOUCH;
        pkt[3..7].copy_from_slice(&buttons.to_le_bytes());
        pkt[25..27].copy_from_slice(&(0i16).to_le_bytes());
        pkt[27..29].copy_from_slice(&(32767i16).to_le_bytes()); // North -> y = -1.0

        match parse_report(PID_TRITON_PUCK, &pkt) {
            ParsedReport::State(TouchpadState {
                pads: PerPad { right, .. },
                ..
            }) => {
                assert!(right.touched);
                assert!(right.y < -0.99);
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn report_id_skips_the_win32_prefix_like_the_parser() {
        assert_eq!(report_id(&[]), None);
        assert_eq!(report_id(&[ID_TRITON_CONTROLLER_STATE, 0]), Some(0x42));
        assert_eq!(report_id(&[0x00, ID_TRITON_CONTROLLER_STATE]), Some(0x42));
        // A lone `0x00` is the report itself, as `parse_report` treats it.
        assert_eq!(report_id(&[0x00]), Some(0x00));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn haptic_events_map_to_their_triton_commands() {
        let click = TRITON_HAPTIC_CMD_CLICK;
        let tick = TRITON_HAPTIC_CMD_TICK;
        assert_eq!(HapticEvent::CastClick.triton_commands(), [(click, 0)]);
        // The charge lock is a double click, the second one firmer.
        assert_eq!(
            HapticEvent::ChargeLock.triton_commands(),
            [(click, 0), (click, 3)]
        );
        assert_eq!(HapticEvent::HoverTick.triton_commands(), [(tick, -6)]);
        assert_eq!(HapticEvent::BlockedSoft.triton_commands(), [(tick, -10)]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_triton_wireless_connect_and_disconnect() {
        assert_eq!(
            parse_report(
                PID_TRITON_PUCK,
                &[ID_TRITON_WIRELESS_STATUS, TRITON_WIRELESS_CONNECT]
            ),
            ParsedReport::Wireless { connected: true }
        );
        assert_eq!(
            parse_report(
                PID_TRITON_PUCK,
                &[ID_TRITON_WIRELESS_STATUS_X, TRITON_WIRELESS_DISCONNECT]
            ),
            ParsedReport::Wireless { connected: false }
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parses_steam_controller_puck_uevent_and_interface_number() {
        let uevent = "\
DRIVER=hid-steam
HID_ID=0003:000028DE:00001304
HID_NAME=Valve Software Steam Controller Puck
HID_PHYS=usb-0000:00:14.0-1/input2
HID_UNIQ=
";
        let info = parse_hidraw_uevent(uevent).expect("should parse valid uevent");
        assert_eq!(info.vendor_id, 0x28de);
        assert_eq!(info.product_id, 0x1304);
        assert_eq!(info.interface_num, Some(2));

        // A malformed (empty) hex field rejects the device instead of reading as ID 0.
        assert_eq!(parse_hidraw_uevent("HID_ID=0003::00001304\n"), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn encodes_triton_haptic_command_reports_accurately() {
        assert_eq!(
            encode_triton_haptic_command(PadSide::Left, TRITON_HAPTIC_CMD_CLICK, -2),
            [0x82, 0x00, 0x02, (-2i8) as u8]
        );
        assert_eq!(
            encode_triton_haptic_command(PadSide::Right, TRITON_HAPTIC_CMD_TICK, 3),
            [0x82, 0x01, 0x01, 0x03]
        );

        // Gain mapping scales monotonically and clamps within [-24, +6] dB.
        assert_eq!(haptic_strength_to_gain_db(0.0, 0), -18);
        assert_eq!(haptic_strength_to_gain_db(0.75, 0), -2);
        assert_eq!(haptic_strength_to_gain_db(1.0, 0), 3);
        assert_eq!(haptic_strength_to_gain_db(1.0, 10), 6);
        assert_eq!(haptic_strength_to_gain_db(0.0, -20), -24);
        assert_eq!(
            haptic_strength_to_gain_db(f32::NAN, 0),
            haptic_strength_to_gain_db(DEFAULT_HAPTIC_STRENGTH, 0)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn frames_hid_output_reports_for_hidraw_and_win32_padding() {
        let cmd = encode_triton_haptic_command(PadSide::Right, TRITON_HAPTIC_CMD_CLICK, 0);

        // Linux / Wine hidraw sends the exact descriptor-sized 4-byte report.
        let hidraw = frame_hid_output_report(&cmd, 64, false);
        assert_eq!(hidraw, cmd);

        // Native Win32 HID zero-pads to OutputReportByteLength (64 bytes).
        let win32 = frame_hid_output_report(&cmd, 64, true);
        assert_eq!(win32.len(), 64);
        assert_eq!(&win32[..4], &cmd);
        assert!(win32[4..].iter().all(|&b| b == 0));

        // Never truncates if output_report_len is smaller than the payload.
        let short = frame_hid_output_report(&cmd, 2, true);
        assert_eq!(short, cmd);
    }
}
