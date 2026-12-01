//! Fixed-size binary UDP protocol between the Linux Steam Controller bridge
//! and the Elden Ring mod DLL running inside Proton.

pub const DEFAULT_UDP_PORT: u16 = 47291;
pub const PACKET_MAGIC: [u8; 4] = *b"ERSC";
pub const PACKET_VERSION: u8 = 1;
pub const PACKET_SIZE: usize = 40;

pub const FLAG_CONNECTED: u8 = 1 << 0;
pub const FLAG_LEFT_TOUCH: u8 = 1 << 1;
pub const FLAG_LEFT_CLICK: u8 = 1 << 2;
pub const FLAG_RIGHT_TOUCH: u8 = 1 << 3;
pub const FLAG_RIGHT_CLICK: u8 = 1 << 4;
pub const FLAG_LEFT_GRIP: u8 = 1 << 5;
pub const FLAG_RIGHT_GRIP: u8 = 1 << 6;

/// Single touchpad contact sample in screen-space normalized coordinates.
///
/// - `x`: `-1.0` (left / West) to `+1.0` (right / East)
/// - `y`: `-1.0` (top / North) to `+1.0` (bottom / South)
/// - `pressure`: `0.0` (no force) to `~1.0+` (firm press)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PadSample {
    pub touched: bool,
    pub clicked: bool,
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

impl PadSample {
    /// Converts raw Triton HID signed 16-bit pad coordinates (Y-up on hardware)
    /// and unsigned 16-bit pressure into screen-space `[-1.0, 1.0]` coordinates (Y-down).
    pub fn from_triton_raw(
        touched: bool,
        clicked: bool,
        raw_x: i16,
        raw_y: i16,
        raw_pressure: u16,
    ) -> Self {
        let x = (raw_x as f32 / 32768.0).clamp(-1.0, 1.0);
        let y = (-(raw_y as f32) / 32768.0).clamp(-1.0, 1.0);
        let pressure = (raw_pressure as f32 / 32768.0).clamp(0.0, 2.0);
        Self {
            touched,
            clicked,
            x,
            y,
            pressure,
        }
    }

    pub fn radius(&self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

/// Complete Steam Controller touchpad state packet transmitted over localhost UDP.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TouchpadPacket {
    pub seq: u32,
    pub timestamp_ms: u32,
    pub connected: bool,
    pub left_grip_touched: bool,
    pub right_grip_touched: bool,
    pub left: PadSample,
    pub right: PadSample,
}

impl TouchpadPacket {
    /// Serializes this packet into a fixed 40-byte little-endian wire buffer.
    ///
    /// Wire layout:
    /// - `0..4`:   magic `"ERSC"`
    /// - `4`:      version (`1`)
    /// - `5`:      flags bitmask (`FLAG_*`)
    /// - `6..8`:   reserved (`0`)
    /// - `8..12`:  `seq: u32`
    /// - `12..16`: `timestamp_ms: u32`
    /// - `16..20`: `left.x: f32`
    /// - `20..24`: `left.y: f32`
    /// - `24..28`: `left.pressure: f32`
    /// - `28..32`: `right.x: f32`
    /// - `32..36`: `right.y: f32`
    /// - `36..40`: `right.pressure: f32`
    pub fn encode(&self) -> [u8; PACKET_SIZE] {
        let mut buf = [0u8; PACKET_SIZE];
        buf[0..4].copy_from_slice(&PACKET_MAGIC);
        buf[4] = PACKET_VERSION;

        let mut flags = 0u8;
        if self.connected {
            flags |= FLAG_CONNECTED;
        }
        if self.left.touched {
            flags |= FLAG_LEFT_TOUCH;
        }
        if self.left.clicked {
            flags |= FLAG_LEFT_CLICK;
        }
        if self.right.touched {
            flags |= FLAG_RIGHT_TOUCH;
        }
        if self.right.clicked {
            flags |= FLAG_RIGHT_CLICK;
        }
        if self.left_grip_touched {
            flags |= FLAG_LEFT_GRIP;
        }
        if self.right_grip_touched {
            flags |= FLAG_RIGHT_GRIP;
        }
        buf[5] = flags;

        buf[8..12].copy_from_slice(&self.seq.to_le_bytes());
        buf[12..16].copy_from_slice(&self.timestamp_ms.to_le_bytes());
        buf[16..20].copy_from_slice(&self.left.x.to_le_bytes());
        buf[20..24].copy_from_slice(&self.left.y.to_le_bytes());
        buf[24..28].copy_from_slice(&self.left.pressure.to_le_bytes());
        buf[28..32].copy_from_slice(&self.right.x.to_le_bytes());
        buf[32..36].copy_from_slice(&self.right.y.to_le_bytes());
        buf[36..40].copy_from_slice(&self.right.pressure.to_le_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < PACKET_SIZE {
            return None;
        }
        if bytes[0..4] != PACKET_MAGIC || bytes[4] != PACKET_VERSION {
            return None;
        }

        let flags = bytes[5];
        let read_u32 = |offset: usize| -> u32 {
            u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
        };
        let read_f32 = |offset: usize| -> f32 {
            let v = f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            if v.is_finite() { v } else { 0.0 }
        };

        Some(Self {
            seq: read_u32(8),
            timestamp_ms: read_u32(12),
            connected: (flags & FLAG_CONNECTED) != 0,
            left_grip_touched: (flags & FLAG_LEFT_GRIP) != 0,
            right_grip_touched: (flags & FLAG_RIGHT_GRIP) != 0,
            left: PadSample {
                touched: (flags & FLAG_LEFT_TOUCH) != 0,
                clicked: (flags & FLAG_LEFT_CLICK) != 0,
                x: read_f32(16).clamp(-1.0, 1.0),
                y: read_f32(20).clamp(-1.0, 1.0),
                pressure: read_f32(24).clamp(0.0, 2.0),
            },
            right: PadSample {
                touched: (flags & FLAG_RIGHT_TOUCH) != 0,
                clicked: (flags & FLAG_RIGHT_CLICK) != 0,
                x: read_f32(28).clamp(-1.0, 1.0),
                y: read_f32(32).clamp(-1.0, 1.0),
                pressure: read_f32(36).clamp(0.0, 2.0),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn packet_roundtrip_preserves_all_fields() {
        let packet = TouchpadPacket {
            seq: 123456,
            timestamp_ms: 987654,
            connected: true,
            left_grip_touched: true,
            right_grip_touched: false,
            left: PadSample {
                touched: true,
                clicked: false,
                x: -0.75,
                y: 0.25,
                pressure: 0.42,
            },
            right: PadSample {
                touched: true,
                clicked: true,
                x: 0.5,
                y: -0.9,
                pressure: 1.0,
            },
        };

        let encoded = packet.encode();
        let decoded = TouchpadPacket::decode(&encoded).expect("valid packet should decode");
        assert_eq!(decoded, packet);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn packet_rejects_bad_magic_version_or_short_buffer() {
        let valid = TouchpadPacket::default().encode();
        assert!(TouchpadPacket::decode(&valid[..PACKET_SIZE - 1]).is_none());

        let mut bad_magic = valid;
        bad_magic[0] = b'X';
        assert!(TouchpadPacket::decode(&bad_magic).is_none());

        let mut bad_ver = valid;
        bad_ver[4] = PACKET_VERSION + 1;
        assert!(TouchpadPacket::decode(&bad_ver).is_none());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn triton_raw_flips_y_axis_to_screen_space() {
        // Hardware top edge (+Y) should map to screen North (-1.0).
        let top = PadSample::from_triton_raw(true, false, 0, 32767, 16384);
        assert!(top.y < -0.99);
        assert!(top.x.abs() < 0.001);
        assert!((top.pressure - 0.5).abs() < 0.001);

        // Hardware bottom-right (+X, -Y) should map to screen SE (+1.0, +1.0).
        let bottom_right = PadSample::from_triton_raw(true, true, 32767, -32768, 32768);
        assert!(bottom_right.x > 0.99);
        assert!(bottom_right.y > 0.99);
        assert!(bottom_right.clicked);
    }
}
