//! Passive, read-only Linux `/dev/hidraw*` discovery and polling for Valve Steam Controllers.
//!
//! Opening `hidraw` with `O_RDONLY | O_NONBLOCK` never sends HID feature reports and
//! receives a copy of incoming HID reports simultaneously alongside Steam Input.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::triton::{VALVE_VENDOR_ID, is_supported_valve_pid, is_triton_puck};

#[derive(Debug, Clone)]
pub struct HidrawDeviceInfo {
    pub dev_path: PathBuf,
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: String,
    pub phys: String,
    pub interface_num: Option<u32>,
}

pub struct OpenHidraw {
    pub info: HidrawDeviceInfo,
    pub file: File,
    pub active_wireless: bool,
}

impl OpenHidraw {
    pub fn read_report(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

/// Scans `/sys/class/hidraw` for supported Valve Steam Controller interfaces.
pub fn discover_steam_controllers() -> Vec<HidrawDeviceInfo> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
        return found;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("hidraw") {
            continue;
        }

        let uevent_path = entry.path().join("device/uevent");
        let Ok(uevent) = fs::read_to_string(&uevent_path) else {
            continue;
        };

        let Some(info) = parse_hidraw_uevent(&name_str, &uevent) else {
            continue;
        };

        if info.vendor_id != VALVE_VENDOR_ID || !is_supported_valve_pid(info.product_id) {
            continue;
        }

        // For the Triton Puck (0x1304 / 0x1305), interfaces 2..=5 are the 4 wireless
        // controller slots; interface 6 is the puck management interface.
        if is_triton_puck(info.product_id)
            && let Some(ifnum) = info.interface_num
            && !(2..=5).contains(&ifnum)
        {
            continue;
        }

        found.push(info);
    }

    found.sort_by(|a, b| a.dev_path.cmp(&b.dev_path));
    found
}

/// Opens a discovered `hidraw` node strictly read-only and non-blocking.
pub fn open_readonly(info: HidrawDeviceInfo) -> io::Result<OpenHidraw> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&info.dev_path)?;

    // Wired/BT controllers are immediately connected; Puck slots start idle until packets arrive.
    let active_wireless = !is_triton_puck(info.product_id);

    Ok(OpenHidraw {
        info,
        file,
        active_wireless,
    })
}

/// Waits up to `timeout_ms` for any open `hidraw` descriptor to become readable.
/// Returns indices of ready devices.
pub fn poll_readable(devices: &[OpenHidraw], timeout_ms: i32) -> io::Result<Vec<usize>> {
    if devices.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(1) as u64));
        return Ok(Vec::new());
    }

    let mut fds: Vec<libc::pollfd> = devices
        .iter()
        .map(|d| libc::pollfd {
            fd: d.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();

    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(Vec::new());
        }
        return Err(err);
    }
    if rc == 0 {
        return Ok(Vec::new());
    }

    let mut ready = Vec::new();
    for (idx, pfd) in fds.iter().enumerate() {
        if (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            ready.push(idx);
        }
    }
    Ok(ready)
}

fn parse_hidraw_uevent(hidraw_name: &str, uevent: &str) -> Option<HidrawDeviceInfo> {
    let mut vendor_id = None;
    let mut product_id = None;
    let mut name = String::new();
    let mut phys = String::new();

    for line in uevent.lines() {
        if let Some(val) = line.strip_prefix("HID_ID=") {
            // Format: BBBB:VVVVVVVV:PPPPPPPP (hex)
            let parts: Vec<&str> = val.split(':').collect();
            if parts.len() == 3 {
                vendor_id = u16::from_str_radix(parts[1].trim_start_matches('0'), 16)
                    .or_else(|_| u16::from_str_radix(parts[1], 16))
                    .ok();
                product_id = u16::from_str_radix(parts[2].trim_start_matches('0'), 16)
                    .or_else(|_| u16::from_str_radix(parts[2], 16))
                    .ok();
            }
        } else if let Some(val) = line.strip_prefix("HID_NAME=") {
            name = val.to_string();
        } else if let Some(val) = line.strip_prefix("HID_PHYS=") {
            phys = val.to_string();
        }
    }

    let interface_num = parse_input_interface(&phys);

    Some(HidrawDeviceInfo {
        dev_path: Path::new("/dev").join(hidraw_name),
        vendor_id: vendor_id?,
        product_id: product_id?,
        name,
        phys,
        interface_num,
    })
}

fn parse_input_interface(phys: &str) -> Option<u32> {
    // Typical Linux USB HID_PHYS: "usb-0000:00:14.0-1/input2"
    let suffix = phys.rsplit("/input").next()?;
    if suffix == phys {
        return None;
    }
    suffix.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let info = parse_hidraw_uevent("hidraw1", uevent).expect("should parse valid uevent");
        assert_eq!(info.dev_path, PathBuf::from("/dev/hidraw1"));
        assert_eq!(info.vendor_id, 0x28de);
        assert_eq!(info.product_id, 0x1304);
        assert_eq!(info.interface_num, Some(2));
    }
}
