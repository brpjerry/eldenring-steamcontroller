//! Raw HID report parser for Valve Steam Controller 2 ("Triton" / 2026) and
//! legacy Valve controllers (Steam Controller v1 / Steam Deck), plus sysfs
//! uevent parsing used for read-only Wine/Proton `Z:\sys\class\hidraw` discovery.
//!
//! Field offsets and button masks follow SDL3's `SDL_hidapi_steam_triton.c` and
//! `steam/controller_structs.h`.

use crate::state::PadSample;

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
pub const ID_TRITON_BATTERY_STATUS: u8 = 0x43;
pub const ID_TRITON_CONTROLLER_STATE_BLE: u8 = 0x45;
pub const ID_TRITON_WIRELESS_STATUS_X: u8 = 0x46;
pub const ID_TRITON_CONTROLLER_STATE_TIMESTAMP: u8 = 0x47;
pub const ID_TRITON_WIRELESS_STATUS: u8 = 0x79;

pub const TRITON_WIRELESS_DISCONNECT: u8 = 1;
pub const TRITON_WIRELESS_CONNECT: u8 = 2;

// Triton button bitmask flags (`TritonButtons`).
pub const TRITON_RIGHT_TOUCHPAD_TOUCH: u32 = 0x0020_0000;
pub const TRITON_RIGHT_TOUCHPAD_CLICK: u32 = 0x0040_0000;
pub const TRITON_LEFT_TOUCHPAD_TOUCH: u32 = 0x0200_0000;
pub const TRITON_LEFT_TOUCHPAD_CLICK: u32 = 0x0400_0000;
pub const TRITON_RIGHT_GRIP_TOUCH: u32 = 0x1000_0000;
pub const TRITON_LEFT_GRIP_TOUCH: u32 = 0x2000_0000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParsedReport {
    /// Touchpad state update from an active controller.
    State {
        left: PadSample,
        right: PadSample,
        left_grip_touched: bool,
        right_grip_touched: bool,
    },
    /// Wireless dongle link notification.
    Wireless { connected: bool },
    /// Battery or other non-state packet we intentionally ignore.
    Ignored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValveUeventInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: String,
    pub phys: String,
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

/// Parses a raw HID input report read from a Valve controller (Win32 HID or Linux hidraw).
///
/// Handles both raw Linux hidraw buffers and Win32 `ReadFile` buffers that prepend a
/// synthetic `0x00` Report ID byte on non-numbered report descriptors.
pub fn parse_report(pid: u16, data: &[u8]) -> ParsedReport {
    if data.is_empty() {
        return ParsedReport::Ignored;
    }

    // Windows `ReadFile` on unnumbered HID descriptors prepends a `0x00` report ID byte.
    let payload = if data[0] == 0x00 && data.len() > 1 {
        &data[1..]
    } else {
        data
    };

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
        ID_TRITON_BATTERY_STATUS => ParsedReport::Ignored,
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

    ParsedReport::State {
        left: PadSample::from_triton_raw(left_touched, left_clicked, left_x, left_y, left_pressure),
        right: PadSample::from_triton_raw(
            right_touched,
            right_clicked,
            right_x,
            right_y,
            right_pressure,
        ),
        left_grip_touched: (buttons & TRITON_LEFT_GRIP_TOUCH) != 0,
        right_grip_touched: (buttons & TRITON_RIGHT_GRIP_TOUCH) != 0,
    }
}

/// Best-effort parser for original Steam Controller (`ID_CONTROLLER_STATE = 1`)
/// and Steam Deck (`ID_CONTROLLER_DECK_STATE = 9`) using `ValveInReport_t`.
fn parse_legacy_valve_report(data: &[u8]) -> ParsedReport {
    // ValveInReportHeader_t: [ver_lo, ver_hi, ucType, ucLength]
    if data.len() < 4 || data[0] != 0x01 || data[1] != 0x00 {
        return ParsedReport::Ignored;
    }
    match data[2] {
        // ID_CONTROLLER_STATE (1)
        1 if data.len() >= 24 => {
            let buttons_lo = read_u32_le(data, 8);
            let left_touched = (buttons_lo & (1 << 19)) != 0;
            let right_touched = (buttons_lo & (1 << 20)) != 0;
            let left_clicked = (buttons_lo & (1 << 17)) != 0;
            let right_clicked = (buttons_lo & (1 << 18)) != 0;

            let left_x = read_i16_le(data, 16);
            let left_y = read_i16_le(data, 18);
            let right_x = read_i16_le(data, 20);
            let right_y = read_i16_le(data, 22);

            ParsedReport::State {
                left: PadSample::from_triton_raw(left_touched, left_clicked, left_x, left_y, 0),
                right: PadSample::from_triton_raw(right_touched, right_clicked, right_x, right_y, 0),
                left_grip_touched: false,
                right_grip_touched: false,
            }
        }
        // ID_CONTROLLER_DECK_STATE (9)
        9 if data.len() >= 60 => {
            let buttons_lo = read_u32_le(data, 8);
            let left_clicked = (buttons_lo & (1 << 17)) != 0;
            let right_clicked = (buttons_lo & (1 << 18)) != 0;
            let left_touched = (buttons_lo & (1 << 19)) != 0;
            let right_touched = (buttons_lo & (1 << 20)) != 0;

            let left_x = read_i16_le(data, 16);
            let left_y = read_i16_le(data, 18);
            let right_x = read_i16_le(data, 20);
            let right_y = read_i16_le(data, 22);
            let left_pressure = read_u16_le(data, 56);
            let right_pressure = read_u16_le(data, 58);

            ParsedReport::State {
                left: PadSample::from_triton_raw(
                    left_touched,
                    left_clicked,
                    left_x,
                    left_y,
                    left_pressure,
                ),
                right: PadSample::from_triton_raw(
                    right_touched,
                    right_clicked,
                    right_x,
                    right_y,
                    right_pressure,
                ),
                left_grip_touched: false,
                right_grip_touched: false,
            }
        }
        // ID_CONTROLLER_WIRELESS (3)
        3 if data.len() >= 5 => match data[4] {
            1 => ParsedReport::Wireless { connected: false },
            2 => ParsedReport::Wireless { connected: true },
            _ => ParsedReport::Ignored,
        },
        _ => ParsedReport::Ignored,
    }
}

/// Parses Linux `/sys/class/hidraw/hidrawN/device/uevent` text to identify Valve controllers.
pub fn parse_hidraw_uevent(uevent: &str) -> Option<ValveUeventInfo> {
    let mut vendor_id = None;
    let mut product_id = None;
    let mut name = String::new();
    let mut phys = String::new();

    for line in uevent.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(val) = line.strip_prefix("HID_ID=") {
            // Format: BBBB:VVVVVVVV:PPPPPPPP (hex)
            let parts: Vec<&str> = val.split(':').collect();
            if parts.len() == 3 {
                vendor_id = parse_hex_u16(parts[1]);
                product_id = parse_hex_u16(parts[2]);
            }
        } else if let Some(val) = line.strip_prefix("HID_NAME=") {
            name = val.to_string();
        } else if let Some(val) = line.strip_prefix("HID_PHYS=") {
            phys = val.to_string();
        }
    }

    let interface_num = parse_input_interface(&phys);

    Some(ValveUeventInfo {
        vendor_id: vendor_id?,
        product_id: product_id?,
        name,
        phys,
        interface_num,
    })
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some(0);
    }
    u16::from_str_radix(trimmed, 16).ok()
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
            TRITON_RIGHT_TOUCHPAD_TOUCH | TRITON_RIGHT_TOUCHPAD_CLICK | TRITON_LEFT_GRIP_TOUCH;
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
            ParsedReport::State {
                left,
                right,
                left_grip_touched,
                right_grip_touched,
            } => {
                assert!(!left.touched);
                assert!(!left.clicked);
                assert!(right.touched);
                assert!(right.clicked);
                assert!((right.x - 0.5).abs() < 0.001);
                assert!(right.y < -0.99);
                assert!((right.pressure - 1.0).abs() < 0.001);
                assert!(left_grip_touched);
                assert!(!right_grip_touched);
            }
            other => panic!("expected State, got {other:?}"),
        }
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
            ParsedReport::State { left, .. } => {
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
            ParsedReport::State { right, .. } => {
                assert!(right.touched);
                assert!(right.y < -0.99);
            }
            other => panic!("expected State, got {other:?}"),
        }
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
    }
}
