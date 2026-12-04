//! In-process Steam Controller HID reader and non-blocking Triton haptic writer.
//!
//! Zero external helper executables or background daemons:
//! 1. On native Windows (or Proton when `winebus` exposes the controller), discovers
//!    Valve HID interfaces (`VID 0x28DE`) via `SetupAPI` + `HidD` (`UsagePage >= 0xFF00`)
//!    and reads reports passively through a read-only handle shared for reading and writing.
//! 2. Under Wine/Proton when Steam Input hides the physical controller from `winebus`
//!    (`SDL_GAMECONTROLLER_IGNORE_DEVICES`), automatically discovers Valve interfaces via
//!    `Z:\sys\class\hidraw\hidraw*\device\uevent` and reads `Z:\dev\hidrawN` passively the
//!    same way — zero double-input conflict with Steam Input and zero extra environment
//!    variables required.
//! 3. A separate non-blocking background writer thread opens a write handle to the active
//!    Triton controller interface to emit discrete `0x82` haptic pulses aligned 1:1 with cast
//!    events, falling back automatically to read-only operation if write access is unavailable.
//!
//! Every discovered interface gets a reader thread, and under Wine both backends are scanned
//! each time. Which reader drives the pad state when several stream at once is decided by the
//! ownership rule in `LiveHidState::apply_report` (`state.rs`).

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::Thread;
use std::time::{Duration, Instant};

use er_sc_core::{
    ParsedReport, VALVE_VENDOR_ID, frame_hid_output_report, is_supported_valve_pid,
    is_triton_puck, parse_hidraw_uevent, parse_report,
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
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{PCWSTR, s, w};

use crate::state::{
    ActiveHapticTarget, HapticMessage, HapticWriter, HidBackend, HidEffect, ReaderRetry,
    SharedState,
};

/// Rescan interval while no reader is open, so a newly plugged controller attaches quickly.
const SCAN_INTERVAL_IDLE: Duration = Duration::from_secs(2);
/// Rescan interval while at least one reader is open. A reader exiting wakes the manager, so
/// this only bounds how long an additional device waits to be noticed.
const SCAN_INTERVAL_ATTACHED: Duration = Duration::from_secs(10);

/// Report length of the Valve controllers' hidraw interfaces.
const HIDRAW_REPORT_LEN: usize = 64;
/// Smallest read buffer: a 64-byte report plus the report id byte Win32 prepends.
const MIN_READ_BUFFER_LEN: usize = HIDRAW_REPORT_LEN + 1;
/// Vendor-defined usage pages start here; Valve's controller input collections use one.
const VENDOR_USAGE_PAGE_MIN: u16 = 0xFF00;

#[derive(Debug, Clone)]
struct DiscoveredHidDevice {
    target: ActiveHapticTarget,
    report_len: usize,
}

/// Manager-side bookkeeping for one discovered device path.
#[derive(Default)]
struct ReaderSlot {
    /// A reader thread for the path is running.
    open: bool,
    retry: ReaderRetry,
}

type ReaderSlots = Arc<Mutex<HashMap<String, ReaderSlot>>>;

fn lock_slots(slots: &ReaderSlots) -> MutexGuard<'_, HashMap<String, ReaderSlot>> {
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Spawns the in-process HID manager thread (discovery, hotplug, passive report streaming)
/// and the dedicated non-blocking Triton haptic writer thread.
pub fn spawn_hid_reader(shared: Arc<SharedState>) {
    spawn_haptic_worker(shared.clone());

    if let Err(e) = std::thread::Builder::new()
        .name("er-sc-hid-mgr".to_string())
        .spawn(move || {
            let manager = std::thread::current();
            let slots = ReaderSlots::default();
            let mut known_win32_paths = HashSet::new();
            let mut last_logged_backend = String::new();
            // The hidraw paths are only touched under Wine: on native Windows `Z:` can be a
            // slow or unavailable network share.
            let under_wine = running_under_wine();
            info!(under_wine, "HID manager started");

            loop {
                // Both backends every scan under Wine: a controller Steam Input hides from
                // `winebus` is only reachable through hidraw even while another one is visible
                // to Win32. A device seen through both gets two readers, and the ownership rule
                // in `LiveHidState::apply_report` lets only one of them drive the pad state.
                let mut candidates = discover_win32_hid(&mut known_win32_paths);
                if under_wine {
                    candidates.extend(discover_wine_hidraw());
                }

                let backend_name = match (candidates.first(), candidates.last()) {
                    (Some(first), Some(last)) if first.target.backend != last.target.backend => {
                        format!(
                            "{} + {}",
                            first.target.backend.label(),
                            last.target.backend.label()
                        )
                    }
                    (Some(first), _) => first.target.backend.label().to_string(),
                    _ if under_wine => "Wine-hidraw (no controller found)".to_string(),
                    _ => "Win32-HID (no controller found)".to_string(),
                };

                if backend_name != last_logged_backend {
                    info!(
                        backend = %backend_name,
                        discovered = candidates.len(),
                        "In-process Steam Controller HID scan status"
                    );
                    last_logged_backend = backend_name.clone();
                }

                let now = Instant::now();
                let (open_count, next_retry) = {
                    let mut slots_guard = lock_slots(&slots);
                    // Retry state only matters while the device stays present.
                    slots_guard.retain(|path, slot| {
                        slot.open || candidates.iter().any(|dev| dev.target.path == *path)
                    });
                    for dev in candidates {
                        let path = dev.target.path.clone();
                        let slot = slots_guard.entry(path.clone()).or_default();
                        if slot.open || !slot.retry.due(now) {
                            continue;
                        }
                        slot.open = true;
                        if let Err(err) =
                            spawn_device_reader(dev, shared.clone(), slots.clone(), manager.clone())
                        {
                            slot.open = false;
                            if slot.retry.record_failure(&err.to_string(), now) {
                                warn!(%path, "Could not start HID reader thread: {err}");
                            }
                        }
                    }
                    let open_count = slots_guard.values().filter(|slot| slot.open).count();
                    // Published under the slots lock (as reader exits are), so the count
                    // always reflects the latest slot change.
                    if let Ok(mut hid) = shared.hid.lock() {
                        hid.backend = backend_name;
                        hid.open_device_count = open_count;
                    }
                    let next_retry = slots_guard
                        .values()
                        .filter(|slot| !slot.open)
                        .filter_map(|slot| slot.retry.retry_after())
                        .min();
                    (open_count, next_retry)
                };

                // A reader that exits unparks this thread, so a disconnect is followed by an
                // immediate rescan instead of waiting out the attached interval. A path in
                // backoff shortens the wait to its retry deadline.
                let interval = if open_count > 0 {
                    SCAN_INTERVAL_ATTACHED
                } else {
                    SCAN_INTERVAL_IDLE
                };
                std::thread::park_timeout(next_retry.map_or(interval, |at| {
                    interval.min(at.saturating_duration_since(Instant::now()))
                }));
            }
        })
    {
        warn!("Could not start HID manager thread: {e}");
    }
}

/// Wine's `ntdll.dll` exports `wine_get_version`; Windows' does not.
fn running_under_wine() -> bool {
    unsafe { GetModuleHandleW(w!("ntdll.dll")) }
        .is_ok_and(|ntdll| unsafe { GetProcAddress(ntdll, s!("wine_get_version")) }.is_some())
}

/// Opens a HID device path with `access` (0 for attribute queries only), sharing it for
/// reading and writing so other handles on the device keep working. The handle is synchronous:
/// each `read` blocks until one report arrives.
fn open_hid(path: &str, access: u32) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
}

fn spawn_device_reader(
    dev: DiscoveredHidDevice,
    shared: Arc<SharedState>,
    slots: ReaderSlots,
    manager: Thread,
) -> std::io::Result<()> {
    let thread_name = format!("er-sc-hid-{:04x}", dev.target.product_id);
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let path = &dev.target.path;
            let started_at = Instant::now();
            let Err(err) = run_device_read_loop(&dev, &shared, &slots);

            let (error_changed, effect) = {
                let mut slots = lock_slots(&slots);
                let slot = slots.entry(path.clone()).or_default();
                slot.open = false;
                let error_changed = slot.retry.record_failure(&err, started_at);
                let remaining = slots.values().filter(|slot| slot.open).count();
                // Still under the slots lock: the manager cannot start a replacement reader
                // for this path until the exit is published, so the exit never resets state
                // the replacement wrote.
                let effect = shared.hid.lock().map_or(HidEffect::None, |mut hid| {
                    hid.last_error = Some(format!("{path}: {err}"));
                    hid.reader_exited(path, remaining)
                });
                (error_changed, effect)
            };
            if error_changed {
                warn!(
                    %path,
                    backend = dev.target.backend.label(),
                    error = %err,
                    "HID reader stopped; retrying with backoff while the device stays present"
                );
            }
            shared.send_hid_effect(effect);
            manager.unpark();
        })
        .map(|_| ())
}

/// Streams reports from `dev` into `shared.hid` until the device fails; the error says why.
fn run_device_read_loop(
    dev: &DiscoveredHidDevice,
    shared: &SharedState,
    slots: &ReaderSlots,
) -> Result<Infallible, String> {
    let path = &dev.target.path;
    let mut file =
        open_hid(path, FILE_GENERIC_READ.0).map_err(|e| format!("open failed: {e}"))?;

    info!(
        %path,
        pid = format_args!("0x{:04x}", dev.target.product_id),
        backend = dev.target.backend.label(),
        report_len = dev.report_len,
        "Attached to Steam Controller HID device (read-only)"
    );

    if let Ok(mut hid) = shared.hid.lock() {
        hid.last_error = None;
    }

    // Unbuffered: each `read` returns exactly one report.
    let mut buf = vec![0u8; dev.report_len.max(MIN_READ_BUFFER_LEN)];
    let mut logged_first_packet = false;

    loop {
        let n = file.read(&mut buf).map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Err("HID input stream ended".to_string());
        }

        if !logged_first_packet {
            logged_first_packet = true;
            lock_slots(slots).entry(path.clone()).or_default().retry = ReaderRetry::default();
            info!(
                %path,
                len = n,
                report_id = format_args!("0x{:02x}", buf[0]),
                "Receiving live HID reports from Steam Controller"
            );
        }

        let report_id = if buf[0] == 0x00 && n > 1 { buf[1] } else { buf[0] };
        let parsed = parse_report(dev.target.product_id, &buf[..n]);
        if let ParsedReport::Wireless { connected } = parsed {
            debug!(%path, connected, "Wireless link event");
        }

        let now = Instant::now();
        let effect = shared.hid.lock().map_or(HidEffect::None, |mut hid| {
            hid.total_reports = hid.total_reports.saturating_add(1);
            hid.last_report_id = Some(report_id);
            hid.apply_report(&dev.target, parsed, now)
        });
        shared.send_hid_effect(effect);
    }
}

/// Discovers Valve vendor HID interfaces via native Windows SetupAPI + HidD. `known_paths`
/// carries the interface paths already logged and still present as of the previous scan, so
/// each interface is logged once per appearance.
fn discover_win32_hid(known_paths: &mut HashSet<String>) -> Vec<DiscoveredHidDevice> {
    let mut found = Vec::new();
    let mut seen_paths = HashSet::new();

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

        // `u32` elements give the buffer the detail struct's 4-byte alignment.
        let mut detail_buf = vec![0u32; (required_size as usize).div_ceil(4)];
        let detail_ptr = detail_buf
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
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

        // `DevicePath` is the NUL-terminated string SetupAPI wrote past the struct's end.
        let path = unsafe {
            String::from_utf16_lossy(
                PCWSTR(std::ptr::addr_of!((*detail_ptr).DevicePath).cast()).as_wide(),
            )
        };

        // Fast string filter before opening handle so we never touch unrelated HID devices
        // (covers both USB `vid_28de` and Windows Bluetooth HID `...28de_pid&...` paths).
        let lower = path.to_ascii_lowercase();
        if !lower.contains("vid_28de") && !lower.contains("28de_pid&") {
            continue;
        }

        let mut logged = known_paths.contains(&path);
        if let Some(dev) = probe_win32_hid_path(&path, &mut logged) {
            found.push(dev);
        }
        if logged {
            seen_paths.insert(path);
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    *known_paths = seen_paths;
    found
}

fn probe_win32_hid_path(path: &str, logged: &mut bool) -> Option<DiscoveredHidDevice> {
    // Access 0 queries attributes and caps without read or write access, which works even for
    // mouse and keyboard interfaces that deny both.
    let file = open_hid(path, 0).ok()?;
    let handle = HANDLE(file.as_raw_handle());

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

    if !std::mem::replace(logged, true) {
        debug!(
            path,
            pid = format_args!("0x{:04x}", attrs.ProductID),
            usage_page = format_args!("0x{:04x}", caps.UsagePage),
            usage = format_args!("0x{:04x}", caps.Usage),
            input_len = caps.InputReportByteLength,
            output_len = caps.OutputReportByteLength,
            "Found Win32 Valve HID interface"
        );
    }

    // Only read Valve vendor-defined HID input report interfaces (skip lizard mouse/keyboard
    // and feature-only collections that cannot deliver input reports).
    if caps.UsagePage < VENDOR_USAGE_PAGE_MIN || caps.InputReportByteLength == 0 {
        return None;
    }

    Some(DiscoveredHidDevice {
        target: ActiveHapticTarget {
            path: path.to_string(),
            product_id: attrs.ProductID,
            output_report_len: caps.OutputReportByteLength as usize,
            backend: HidBackend::Win32Hid,
        },
        report_len: caps.InputReportByteLength as usize,
    })
}

/// Wine / Proton: discovers Valve controllers via `Z:\sys\class\hidraw` and maps them to
/// `Z:\dev\hidrawN`.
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
            target: ActiveHapticTarget {
                path: format!(r"Z:\dev\{name_str}"),
                product_id: info.product_id,
                output_report_len: HIDRAW_REPORT_LEN,
                backend: HidBackend::WineHidraw,
            },
            report_len: HIDRAW_REPORT_LEN,
        });
    }

    found.sort_by(|a, b| a.target.path.cmp(&b.target.path));
    found
}

fn spawn_haptic_worker(shared: Arc<SharedState>) {
    let Some(rx) = shared.take_haptic_receiver() else {
        return;
    };

    if let Err(e) = std::thread::Builder::new()
        .name("er-sc-hid-haptics".to_string())
        .spawn(move || {
            let mut writer = HapticWriter::<File>::default();
            let mut published = writer.status();

            while let Ok(msg) = rx.recv() {
                let enabled = shared.config.lock().is_ok_and(|c| c.haptics_enabled);
                let (generation, target) = shared
                    .hid
                    .lock()
                    .map(|hid| (hid.owner_generation, hid.active_target.clone()))
                    .unwrap_or_default();
                let now = Instant::now();
                writer.ensure(enabled, generation, target.as_ref(), now, open_write_handle);
                if let HapticMessage::Trigger(req) = msg
                    && let Some(target) = &target
                    && let Err(err) = writer.emit(&req, now, |file, payload| {
                        write_hid_output_report(file, target, payload)
                    })
                {
                    debug!(
                        path = %target.path,
                        error = %err,
                        "Triton haptic write failed; closing handle with retry backoff"
                    );
                }

                if writer.status() != published {
                    published = writer.status();
                    if let Ok(mut hid) = shared.hid.lock() {
                        hid.haptics_ok = published.0;
                        hid.haptics_status = published.1.to_string();
                    }
                }
            }
        })
    {
        warn!("Could not start Triton haptic writer thread: {e}");
    }
}

fn open_write_handle(target: &ActiveHapticTarget) -> Option<File> {
    match open_hid(&target.path, FILE_GENERIC_WRITE.0) {
        Ok(file) => {
            info!(
                path = %target.path,
                pid = format_args!("0x{:04x}", target.product_id),
                backend = target.backend.label(),
                output_len = target.output_report_len,
                "Opened Triton HID write handle for aligned haptics"
            );
            Some(file)
        }
        Err(e) => {
            info!(
                path = %target.path,
                error = %e,
                "HID write unavailable; continuing read-only without haptics"
            );
            None
        }
    }
}

fn write_hid_output_report(
    mut file: &File,
    target: &ActiveHapticTarget,
    payload: &[u8],
) -> Result<(), String> {
    let framed = frame_hid_output_report(
        payload,
        target.output_report_len,
        target.backend == HidBackend::Win32Hid,
    );
    let written = file.write(&framed).map_err(|e| format!("write failed: {e}"))?;
    if written < payload.len() {
        return Err(format!(
            "short HID write ({written} < {} bytes)",
            payload.len()
        ));
    }
    Ok(())
}
