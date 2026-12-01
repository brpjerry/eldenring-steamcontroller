//! In-process, strictly read-only Steam Controller HID reader.
//!
//! Zero external helper executables or background daemons:
//! 1. On native Windows (or Proton when `winebus` exposes the controller), discovers
//!    Valve HID interfaces (`VID 0x28DE`) via `SetupAPI` + `HidD` (`UsagePage >= 0xFF00`)
//!    and reads reports passively with `CreateFileW(GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE)`.
//! 2. Under Wine/Proton when Steam Input hides the physical controller from `winebus`
//!    (`SDL_GAMECONTROLLER_IGNORE_DEVICES`), automatically discovers Valve interfaces via
//!    `Z:\sys\class\hidraw\hidraw*\device\uevent` and opens `Z:\dev\hidrawN` strictly
//!    read-only using Win32 `CreateFileW` + overlapped `ReadFile` — zero double-input
//!    conflict with Steam Input and zero extra environment variables required.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use er_sc_core::{
    PadSample, ParsedReport, VALVE_VENDOR_ID, is_supported_valve_pid, is_triton_puck,
    parse_hidraw_uevent, parse_report,
};
use tracing::{debug, info, warn};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes,
    HidD_GetHidGuid, HidD_GetPreparsedData, HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING, ReadFile,
};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::core::PCWSTR;

use crate::state::SharedState;

#[derive(Debug, Clone)]
struct DiscoveredHidDevice {
    path: String,
    product_id: u16,
    report_len: usize,
    backend_label: &'static str,
}

/// Spawns the in-process HID manager thread that handles discovery, hotplug, and
/// passive read-only report streaming for Steam Controller devices.
pub fn spawn_hid_reader(shared: Arc<SharedState>) {
    if let Err(e) = std::thread::Builder::new()
        .name("er-sc-hid-mgr".to_string())
        .spawn(move || {
            let active_paths: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
            let mut last_logged_backend = String::new();

            loop {
                let mut candidates = discover_win32_hid();
                if candidates.is_empty() {
                    candidates = discover_wine_hidraw();
                }

                let backend_name = if let Some(first) = candidates.first() {
                    first.backend_label.to_string()
                } else if Path::new(r"Z:\sys\class\hidraw").is_dir() {
                    "Wine-hidraw (no controller found)".to_string()
                } else {
                    "Win32-HID (no controller found)".to_string()
                };

                if backend_name != last_logged_backend {
                    info!(
                        backend = %backend_name,
                        discovered = candidates.len(),
                        "In-process Steam Controller HID scan status"
                    );
                    last_logged_backend = backend_name.clone();
                }

                for dev in candidates {
                    let already_open = active_paths
                        .lock()
                        .map(|s| s.contains(&dev.path))
                        .unwrap_or(false);
                    if already_open {
                        continue;
                    }

                    let path = dev.path.clone();
                    if let Ok(mut set) = active_paths.lock() {
                        set.insert(path.clone());
                    }

                    if let Err(err) =
                        spawn_device_reader(dev, shared.clone(), active_paths.clone())
                    {
                        if let Ok(mut set) = active_paths.lock() {
                            set.remove(&path);
                        }
                        warn!(%path, "Could not start HID reader thread: {err}");
                    }
                }

                let open_count = active_paths.lock().map(|s| s.len()).unwrap_or(0);
                if let Ok(mut hid) = shared.hid.lock() {
                    hid.backend = backend_name;
                    hid.open_device_count = open_count;
                }

                std::thread::sleep(Duration::from_secs(2));
            }
        })
    {
        warn!("Could not start HID manager thread: {e}");
    }
}

fn spawn_device_reader(
    dev: DiscoveredHidDevice,
    shared: Arc<SharedState>,
    active_paths: Arc<Mutex<HashSet<String>>>,
) -> std::io::Result<()> {
    let thread_name = format!("er-sc-hid-{:04x}", dev.product_id);
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            if let Err(err) = run_device_read_loop(&dev, &shared) {
                warn!(
                    path = %dev.path,
                    backend = dev.backend_label,
                    error = %err,
                    "HID reader stopped; will retry on next rescan"
                );
                if let Ok(mut hid) = shared.hid.lock() {
                    hid.last_error = Some(format!("{}: {err}", dev.path));
                }
            }

            if let Ok(mut set) = active_paths.lock() {
                set.remove(&dev.path);
            }
            let remaining = active_paths.lock().map(|s| s.len()).unwrap_or(0);
            if let Ok(mut hid) = shared.hid.lock() {
                hid.open_device_count = remaining;
                if remaining == 0 {
                    hid.state.connected = false;
                    hid.state.left = PadSample::default();
                    hid.state.right = PadSample::default();
                }
            }
        })
        .map(|_| ())
}

fn run_device_read_loop(dev: &DiscoveredHidDevice, shared: &SharedState) -> Result<(), String> {
    let wide_path = to_wide_null(&dev.path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .map_err(|e| format!("CreateFileW failed: {e}"))?;

    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| {
        unsafe {
            let _ = CloseHandle(handle);
        }
        format!("CreateEventW failed: {e}")
    })?;

    info!(
        path = %dev.path,
        pid = format_args!("0x{:04x}", dev.product_id),
        backend = dev.backend_label,
        report_len = dev.report_len,
        "Attached to Steam Controller HID device (read-only)"
    );

    if let Ok(mut hid) = shared.hid.lock() {
        hid.last_error = None;
    }

    let mut buf = vec![0u8; dev.report_len.max(65)];
    let mut logged_first_packet = false;

    let result = loop {
        unsafe {
            let _ = ResetEvent(event);
        }
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut bytes_read: u32 = 0;

        let read_res = unsafe {
            ReadFile(
                handle,
                Some(&mut buf),
                Some(&mut bytes_read),
                Some(&mut overlapped),
            )
        };

        let n = match read_res {
            Ok(()) => bytes_read as usize,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                match unsafe { GetOverlappedResult(handle, &overlapped, &mut bytes_read, true) } {
                    Ok(()) => bytes_read as usize,
                    Err(ge) => break Err(format!("GetOverlappedResult failed: {ge}")),
                }
            }
            Err(e) => break Err(format!("ReadFile failed: {e}")),
        };

        if n == 0 {
            break Err("HID input stream ended".to_string());
        }

        if !logged_first_packet {
            logged_first_packet = true;
            info!(
                path = %dev.path,
                len = n,
                report_id = format_args!("0x{:02x}", buf[0]),
                "Receiving live HID reports from Steam Controller"
            );
        }

        let report_id = if buf[0] == 0x00 && n > 1 { buf[1] } else { buf[0] };
        let parsed = parse_report(dev.product_id, &buf[..n]);

        if let Ok(mut hid) = shared.hid.lock() {
            hid.total_reports = hid.total_reports.saturating_add(1);
            hid.last_report_id = Some(report_id);

            match parsed {
                ParsedReport::State {
                    left,
                    right,
                    left_grip_touched,
                    right_grip_touched,
                } => {
                    hid.last_report_at = Some(Instant::now());
                    hid.state.connected = true;
                    hid.state.left = left;
                    hid.state.right = right;
                    hid.state.left_grip_touched = left_grip_touched;
                    hid.state.right_grip_touched = right_grip_touched;
                }
                ParsedReport::Wireless { connected } => {
                    debug!(path = %dev.path, connected, "Wireless link event");
                    if connected {
                        hid.state.connected = true;
                    } else {
                        hid.state.connected = false;
                        hid.state.left = PadSample::default();
                        hid.state.right = PadSample::default();
                    }
                }
                ParsedReport::Ignored => {}
            }
        }
    };

    unsafe {
        let _ = CloseHandle(event);
        let _ = CloseHandle(handle);
    }

    result
}

/// Discovers Valve vendor HID interfaces via native Windows SetupAPI + HidD.
fn discover_win32_hid() -> Vec<DiscoveredHidDevice> {
    let mut found = Vec::new();

    let hid_guid = unsafe { HidD_GetHidGuid() };
    let Ok(dev_info) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }) else {
        return found;
    };

    let mut index = 0u32;
    loop {
        let mut iface_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };

        let ok = unsafe {
            SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, index, &mut iface_data)
        };
        if ok.is_err() {
            break;
        }
        index += 1;

        let mut required_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            )
        };
        if required_size == 0 {
            continue;
        }

        let mut detail_buf = vec![0u8; required_size as usize];
        let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            (*detail_ptr).cbSize =
                std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }

        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                required_size,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }

        let path = unsafe {
            let start = std::ptr::addr_of!((*detail_ptr).DevicePath) as *const u16;
            let mut len = 0usize;
            while *start.add(len) != 0 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(start, len))
                .to_string_lossy()
                .into_owned()
        };

        // Fast string filter before opening handle so we never touch unrelated HID devices
        // (covers both USB `vid_28de` and Windows Bluetooth HID `...28de_pid&...` paths).
        let lower = path.to_ascii_lowercase();
        if !lower.contains("vid_28de") && !lower.contains("28de_pid&") {
            continue;
        }

        if let Some(dev) = probe_win32_hid_path(&path) {
            found.push(dev);
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    found
}

fn probe_win32_hid_path(path: &str) -> Option<DiscoveredHidDevice> {
    let wide = to_wide_null(path);
    // Open with dwDesiredAccess = 0 first to query attributes & caps safely (works even
    // for mouse/keyboard interfaces without triggering access-denied errors).
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .ok()?;

    let result = inspect_win32_hid_handle(handle, path);
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn inspect_win32_hid_handle(handle: HANDLE, path: &str) -> Option<DiscoveredHidDevice> {
    let mut attrs = HIDD_ATTRIBUTES {
        Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    if !unsafe { HidD_GetAttributes(handle, &mut attrs) } {
        return None;
    }
    if attrs.VendorID != VALVE_VENDOR_ID || !is_supported_valve_pid(attrs.ProductID) {
        return None;
    }

    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(handle, &mut preparsed) } {
        return None;
    }

    let mut caps = HIDP_CAPS::default();
    let status = unsafe { HidP_GetCaps(preparsed, &mut caps) };
    unsafe {
        let _ = HidD_FreePreparsedData(preparsed);
    }
    if status != HIDP_STATUS_SUCCESS {
        return None;
    }

    debug!(
        path,
        pid = format_args!("0x{:04x}", attrs.ProductID),
        usage_page = format_args!("0x{:04x}", caps.UsagePage),
        usage = format_args!("0x{:04x}", caps.Usage),
        input_len = caps.InputReportByteLength,
        "Found Win32 Valve HID interface"
    );

    // Only read Valve vendor-defined HID input report interfaces (skip lizard mouse/keyboard
    // and feature-only collections that cannot deliver input reports).
    if caps.UsagePage < 0xFF00 || caps.InputReportByteLength == 0 {
        return None;
    }

    Some(DiscoveredHidDevice {
        path: path.to_string(),
        product_id: attrs.ProductID,
        report_len: (caps.InputReportByteLength as usize).max(65),
        backend_label: "Win32-HID",
    })
}

/// Wine / Proton fallback: discovers Valve controllers via `Z:\sys\class\hidraw`
/// and maps them to `Z:\dev\hidrawN` (opened read-only via Win32 `CreateFileW`).
fn discover_wine_hidraw() -> Vec<DiscoveredHidDevice> {
    let mut found = Vec::new();
    let sys_hidraw = Path::new(r"Z:\sys\class\hidraw");
    let Ok(entries) = fs::read_dir(sys_hidraw) else {
        return found;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("hidraw") {
            continue;
        }

        let uevent_path = entry.path().join("device").join("uevent");
        let Ok(uevent) = fs::read_to_string(&uevent_path) else {
            continue;
        };

        let Some(info) = parse_hidraw_uevent(&uevent) else {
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

        found.push(DiscoveredHidDevice {
            path: format!(r"Z:\dev\{name_str}"),
            product_id: info.product_id,
            report_len: 64,
            backend_label: "Wine-hidraw",
        });
    }

    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}
