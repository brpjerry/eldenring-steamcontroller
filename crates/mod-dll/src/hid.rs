//! In-process Steam Controller HID reader and non-blocking Triton haptic writer.
//!
//! Zero external helper executables or background daemons:
//! 1. On native Windows (or Proton when `winebus` exposes the controller), discovers
//!    Valve HID interfaces (`VID 0x28DE`) via `SetupAPI` + `HidD` (`UsagePage >= 0xFF00`)
//!    and reads reports passively with `CreateFileW(GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE)`.
//! 2. Under Wine/Proton when Steam Input hides the physical controller from `winebus`
//!    (`SDL_GAMECONTROLLER_IGNORE_DEVICES`), automatically discovers Valve interfaces via
//!    `Z:\sys\class\hidraw\hidraw*\device\uevent` and opens `Z:\dev\hidrawN` passively
//!    using Win32 `CreateFileW` + overlapped `ReadFile` — zero double-input conflict with
//!    Steam Input and zero extra environment variables required.
//! 3. A separate non-blocking background writer thread opens a write handle to the active
//!    Triton controller interface to emit discrete `0x82` haptic pulses aligned 1:1 with cast
//!    events, falling back automatically to read-only operation if write access is unavailable.
//!
//! Every discovered interface gets a reader thread, and both backends are scanned each time.
//! Which reader drives the pad state when several stream at once is decided by the ownership
//! rule in `LiveHidState::apply_report` (`state.rs`).

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::Thread;
use std::time::{Duration, Instant};

use er_sc_core::{
    HapticEvent, ParsedReport, TRITON_HAPTIC_CMD_CLICK, TRITON_HAPTIC_CMD_TICK,
    VALVE_VENDOR_ID, encode_triton_haptic_command, frame_hid_output_report,
    haptic_strength_to_gain_db, is_supported_valve_pid, is_triton_pid, is_triton_puck,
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
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::core::PCWSTR;

use crate::state::{
    ActiveHapticTarget, HapticMessage, HapticRequest, HidEffect, ReaderRetry, SharedState,
};

const STALE_HOVER_TICK_MAX_AGE: Duration = Duration::from_millis(40);
const CHARGE_LOCK_DOUBLE_PULSE_GAP: Duration = Duration::from_millis(45);
const HAPTIC_WRITE_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// Rescan interval while no reader is open, so a newly plugged controller attaches quickly.
const SCAN_INTERVAL_IDLE: Duration = Duration::from_secs(2);
/// Rescan interval while at least one reader is open. A reader exiting wakes the manager, so
/// this only bounds how long an additional device waits to be noticed.
const SCAN_INTERVAL_ATTACHED: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
struct DiscoveredHidDevice {
    target: ActiveHapticTarget,
    report_len: usize,
    backend_label: &'static str,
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

            loop {
                // Both backends every scan: a controller Steam Input hides from `winebus` is
                // only reachable through hidraw even while another one is visible to Win32.
                // A device seen through both gets two readers, and the ownership rule in
                // `LiveHidState::apply_report` lets only one of them drive the pad state.
                let mut candidates = discover_win32_hid(&mut known_win32_paths);
                candidates.extend(discover_wine_hidraw());

                let backend_name = match (candidates.first(), candidates.last()) {
                    (Some(first), Some(last)) if first.backend_label != last.backend_label => {
                        format!("{} + {}", first.backend_label, last.backend_label)
                    }
                    (Some(first), _) => first.backend_label.to_string(),
                    _ if Path::new(r"Z:\sys\class\hidraw").is_dir() => {
                        "Wine-hidraw (no controller found)".to_string()
                    }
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
                    backend = dev.backend_label,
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
    let wide_path = to_wide_null(path);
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
        %path,
        pid = format_args!("0x{:04x}", dev.target.product_id),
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
    };

    unsafe {
        let _ = CloseHandle(event);
        let _ = CloseHandle(handle);
    }

    result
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

    let result = inspect_win32_hid_handle(handle, path, logged);
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn inspect_win32_hid_handle(
    handle: HANDLE,
    path: &str,
    logged: &mut bool,
) -> Option<DiscoveredHidDevice> {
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
    if caps.UsagePage < 0xFF00 || caps.InputReportByteLength == 0 {
        return None;
    }

    Some(DiscoveredHidDevice {
        target: ActiveHapticTarget {
            path: path.to_string(),
            product_id: attrs.ProductID,
            output_report_len: caps.OutputReportByteLength as usize,
            is_win32_hid: true,
        },
        report_len: (caps.InputReportByteLength as usize).max(65),
        backend_label: "Win32-HID",
    })
}

/// Wine / Proton: discovers Valve controllers via `Z:\sys\class\hidraw` and maps them to
/// `Z:\dev\hidrawN` (opened via Win32 `CreateFileW`). Empty on native Windows.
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
                output_report_len: 64,
                is_win32_hid: false,
            },
            report_len: 64,
            backend_label: "Wine-hidraw",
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
            let mut cached: Option<(ActiveHapticTarget, HANDLE)> = None;
            let mut open_denied_paths: HashSet<String> = HashSet::new();
            let mut write_retry_after: HashMap<String, Instant> = HashMap::new();
            let mut write_verified = false;

            while let Ok(msg) = rx.recv() {
                // While haptics are disabled, every probe or pulse acts as the `CloseHandle`
                // that disabling them sent: a full queue drops that message, and the pulses
                // that filled it are still read after the setting changed.
                let msg = match msg {
                    HapticMessage::ProbeTarget | HapticMessage::Trigger(_)
                        if !shared.config.lock().is_ok_and(|c| c.haptics_enabled) =>
                    {
                        HapticMessage::CloseHandle
                    }
                    other => other,
                };
                match msg {
                    HapticMessage::Disconnect => {
                        close_cached_handle(&mut cached);
                        open_denied_paths.clear();
                        write_retry_after.clear();
                        write_verified = false;
                        set_haptics_status(&shared, false, "Idle (waiting for controller)");
                    }
                    HapticMessage::CloseHandle => {
                        close_cached_handle(&mut cached);
                        open_denied_paths.clear();
                        write_retry_after.clear();
                        write_verified = false;
                        set_haptics_status(&shared, false, "Disabled (read-only)");
                    }
                    HapticMessage::ProbeTarget => {
                        let _ = ensure_haptic_handle(
                            &shared,
                            &mut cached,
                            &mut open_denied_paths,
                            &mut write_retry_after,
                            &mut write_verified,
                        );
                    }
                    HapticMessage::Trigger(req) => {
                        // Reconcile the handle with the current owner before dropping a stale
                        // tick, so the pulses left in a full queue stand in for the
                        // `Disconnect` or `ProbeTarget` that queue dropped.
                        let Some((target, handle)) = ensure_haptic_handle(
                            &shared,
                            &mut cached,
                            &mut open_denied_paths,
                            &mut write_retry_after,
                            &mut write_verified,
                        ) else {
                            continue;
                        };
                        if req.event == HapticEvent::HoverTick
                            && req.created_at.elapsed() > STALE_HOVER_TICK_MAX_AGE
                        {
                            continue;
                        }
                        if let Err(err) = emit_triton_haptic(handle, &target, req) {
                            debug!(
                                path = %target.path,
                                error = %err,
                                "Triton haptic write failed; closing handle with retry backoff"
                            );
                            close_cached_handle(&mut cached);
                            write_verified = false;
                            write_retry_after
                                .insert(target.path, Instant::now() + HAPTIC_WRITE_RETRY_BACKOFF);
                            set_haptics_status(&shared, false, "Read-Only (write failed)");
                        } else if !write_verified {
                            write_verified = true;
                            set_haptics_status(&shared, true, "Read-Write (Haptics OK)");
                        }
                    }
                }
            }

            close_cached_handle(&mut cached);
        })
    {
        warn!("Could not start Triton haptic writer thread: {e}");
    }
}

fn ensure_haptic_handle(
    shared: &SharedState,
    cached: &mut Option<(ActiveHapticTarget, HANDLE)>,
    open_denied_paths: &mut HashSet<String>,
    write_retry_after: &mut HashMap<String, Instant>,
    write_verified: &mut bool,
) -> Option<(ActiveHapticTarget, HANDLE)> {
    let Some(target) = shared.hid.lock().ok().and_then(|h| h.active_target.clone()) else {
        close_cached_handle(cached);
        open_denied_paths.clear();
        write_retry_after.clear();
        *write_verified = false;
        set_haptics_status(shared, false, "Idle (waiting for controller)");
        return None;
    };

    if !is_triton_pid(target.product_id) {
        close_cached_handle(cached);
        *write_verified = false;
        set_haptics_status(shared, false, "Read-Only (non-Triton controller)");
        return None;
    }

    if target.is_win32_hid && target.output_report_len == 0 {
        close_cached_handle(cached);
        *write_verified = false;
        set_haptics_status(shared, false, "Read-Only (no output report)");
        return None;
    }

    if let Some((cached_target, handle)) = cached.as_ref()
        && *cached_target == target
    {
        return Some((cached_target.clone(), *handle));
    }

    close_cached_handle(cached);
    *write_verified = false;
    if open_denied_paths.contains(&target.path) {
        return None;
    }
    if write_retry_after
        .get(&target.path)
        .is_some_and(|&until| Instant::now() < until)
    {
        return None;
    }

    let wide = to_wide_null(&target.path);
    match unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    } {
        Ok(handle) => {
            info!(
                path = %target.path,
                pid = format_args!("0x{:04x}", target.product_id),
                win32_hid = target.is_win32_hid,
                output_len = target.output_report_len,
                "Opened Triton HID write handle for aligned haptics"
            );
            write_retry_after.remove(&target.path);
            set_haptics_status(shared, false, "Read-Write (untested)");
            *cached = Some((target.clone(), handle));
            Some((target, handle))
        }
        Err(e) => {
            info!(
                path = %target.path,
                error = %e,
                "HID write unavailable; continuing read-only without haptics"
            );
            open_denied_paths.insert(target.path);
            set_haptics_status(shared, false, "Read-Only (write unavailable)");
            None
        }
    }
}

fn emit_triton_haptic(
    handle: HANDLE,
    target: &ActiveHapticTarget,
    req: HapticRequest,
) -> Result<(), String> {
    match req.event {
        HapticEvent::CastClick => {
            let pkt = encode_triton_haptic_command(
                req.side,
                TRITON_HAPTIC_CMD_CLICK,
                haptic_strength_to_gain_db(req.strength, 0),
            );
            write_hid_output_report(handle, target, &pkt)
        }
        HapticEvent::ChargeLock => {
            let first = encode_triton_haptic_command(
                req.side,
                TRITON_HAPTIC_CMD_CLICK,
                haptic_strength_to_gain_db(req.strength, 0),
            );
            write_hid_output_report(handle, target, &first)?;
            std::thread::sleep(CHARGE_LOCK_DOUBLE_PULSE_GAP);
            let second = encode_triton_haptic_command(
                req.side,
                TRITON_HAPTIC_CMD_CLICK,
                haptic_strength_to_gain_db(req.strength, 3),
            );
            write_hid_output_report(handle, target, &second)
        }
        HapticEvent::HoverTick => {
            let pkt = encode_triton_haptic_command(
                req.side,
                TRITON_HAPTIC_CMD_TICK,
                haptic_strength_to_gain_db(req.strength, -6),
            );
            write_hid_output_report(handle, target, &pkt)
        }
        HapticEvent::BlockedSoft => {
            let pkt = encode_triton_haptic_command(
                req.side,
                TRITON_HAPTIC_CMD_TICK,
                haptic_strength_to_gain_db(req.strength, -10),
            );
            write_hid_output_report(handle, target, &pkt)
        }
    }
}

fn write_hid_output_report(
    handle: HANDLE,
    target: &ActiveHapticTarget,
    payload: &[u8],
) -> Result<(), String> {
    let framed = frame_hid_output_report(payload, target.output_report_len, target.is_win32_hid);
    let mut bytes_written: u32 = 0;
    unsafe { WriteFile(handle, Some(&framed), Some(&mut bytes_written), None) }
        .map_err(|e| format!("WriteFile failed: {e}"))?;
    if (bytes_written as usize) < payload.len() {
        return Err(format!(
            "short HID write ({bytes_written} < {} bytes)",
            payload.len()
        ));
    }
    Ok(())
}

fn close_cached_handle(cached: &mut Option<(ActiveHapticTarget, HANDLE)>) {
    if let Some((_, handle)) = cached.take() {
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}

fn set_haptics_status(shared: &SharedState, ok: bool, status: &str) {
    if let Ok(mut hid) = shared.hid.lock() {
        hid.haptics_ok = ok;
        hid.haptics_status = status.to_string();
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}
