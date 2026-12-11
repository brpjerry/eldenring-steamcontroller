/// Declares the modules the Windows-only modules below build on. On Windows they are private, so
/// rustc reports any item nothing uses as dead code. Other targets build them only for the unit
/// tests, without those callers, so there they stay public to keep that report quiet.
macro_rules! shared_modules {
    ($($name:ident),* $(,)?) => {$(
        #[cfg(windows)]
        mod $name;
        #[cfg(not(windows))]
        pub mod $name;
    )*};
}

shared_modules!(
    bhd, config, hardswap, hdr, icons, items, names, spells, state, weapons, wheel_view
);

#[cfg(windows)]
mod game;
#[cfg(windows)]
mod game_files;
#[cfg(windows)]
mod hid;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod pad;

#[cfg(windows)]
mod entrypoint {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use eldenring::cs::CSTaskImp;
    use eldenring::util::system::wait_for_system_init;
    use fromsoftware_shared::program::Program;
    use fromsoftware_shared::{FromStatic, InstanceError};
    use hudhook::Hudhook;
    use hudhook::hooks::dx12::ImguiDx12Hooks;
    use hudhook::windows::Win32::Foundation::HINSTANCE as HudHinstance;
    use tracing::{error, info, warn};
    use tracing_panic::panic_hook;
    use tracing_subscriber::EnvFilter;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

    use crate::config::ModConfig;
    use crate::game::register_game_task;
    use crate::hid::spawn_hid_reader;
    use crate::names::spawn_fmg_name_loader;
    use crate::overlay::WheelOverlay;
    use crate::state::SharedState;

    /// The log is appended across sessions; past this size it is moved aside on startup.
    const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

    /// # Safety
    /// Standard Windows DLL entrypoint called by the OS loader / `me3`.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllMain(
        hmodule: HMODULE,
        reason: u32,
        _reserved: *mut c_void,
    ) -> i32 {
        if reason != DLL_PROCESS_ATTACH {
            return 1;
        }

        let module_raw = hmodule.0 as usize;

        std::thread::spawn(move || start(module_raw));

        1
    }

    /// The mod's start sequence, on its own thread: logging, config, name loader, then (once the
    /// game's task scheduler is up) the HID reader, the game tasks and the overlay.
    fn start(module_raw: usize) {
        let dll_dir = resolve_dll_dir(HMODULE(module_raw as *mut c_void))
            .unwrap_or_else(|| PathBuf::from("."));
        init_logging(&dll_dir);
        info!(dir = %dll_dir.display(), "er_steamcontroller.dll attached");

        let config_path = dll_dir.join("er-steamcontroller.toml");
        let config = load_config(&config_path);
        let settings_toggle_vk = config.settings_toggle_vk;
        let shared = SharedState::new(config_path, config);
        // Begin loading native GoodsName & WeaponName FMG tables asynchronously on startup.
        spawn_fmg_name_loader(shared.clone());

        // Wait for Elden Ring's core engine singletons and task scheduler.
        let cs_task = match wait_for_cs_task(Duration::from_secs(60)) {
            Ok(t) => t,
            Err(e) => {
                error!("{e}");
                return;
            }
        };

        // Start the in-process read-only HID reader once the game scheduler is live.
        spawn_hid_reader(shared.clone());
        register_game_task(cs_task, shared.clone());

        // Install lightweight DXGI swapchain HDR observers before hudhook attaches so the
        // first rendered frame already knows the active SDR/HDR output mode.
        crate::hdr::install_hdr_hooks();

        // Attach DX12 ImGui overlay via hudhook.
        let overlay = WheelOverlay::new(shared, dll_dir);
        if let Err(e) = Hudhook::builder()
            .with::<ImguiDx12Hooks>(overlay)
            .with_hmodule(HudHinstance(module_raw as *mut c_void))
            .build()
            .apply()
        {
            error!("Failed to attach DX12 overlay hook (casting still active): {e:?}");
        } else {
            info!(
                settings_toggle_vk,
                "DX12 wheel overlay attached cleanly (default settings hotkey: 33 = Page Up)"
            );
        }
    }

    /// Installs the panic hook and the file logger in `dll_dir`, filtered by
    /// `ER_STEAMCONTROLLER_LOG` (default `info`), moving an oversized log aside first.
    fn init_logging(dll_dir: &Path) {
        std::panic::set_hook(Box::new(panic_hook));
        let (env_filter, invalid_log_env) = match std::env::var("ER_STEAMCONTROLLER_LOG") {
            Ok(raw) if !raw.trim().is_empty() => match EnvFilter::try_new(&raw) {
                Ok(filter) => (filter, None),
                Err(err) => (EnvFilter::new("info"), Some((raw, err.to_string()))),
            },
            _ => (EnvFilter::new("info"), None),
        };
        let log_rotate_result =
            crate::rotate_oversized_log(&dll_dir.join("er-steamcontroller.log"), MAX_LOG_BYTES);
        let logger = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_ansi(false);
        match tracing_appender::rolling::RollingFileAppender::builder()
            .rotation(tracing_appender::rolling::Rotation::NEVER)
            .filename_prefix("er-steamcontroller.log")
            .build(dll_dir)
        {
            Ok(appender) => {
                let _ = logger.with_writer(appender).try_init();
            }
            Err(e) => {
                let _ = logger.try_init();
                error!(dir = %dll_dir.display(), "Could not open mod log file: {e}");
            }
        }
        if let Err(e) = log_rotate_result {
            warn!(dir = %dll_dir.display(), "Could not rotate oversized mod log: {e}");
        }
        if let Some((raw, err)) = invalid_log_env {
            warn!(
                env = %raw,
                error = %err,
                "Invalid ER_STEAMCONTROLLER_LOG filter; falling back to info"
            );
        }
    }

    /// Loads the config at `config_path`, creating it when missing. An unreadable file is backed
    /// up next to it and the defaults are used.
    fn load_config(config_path: &Path) -> ModConfig {
        ModConfig::load_or_create(config_path).unwrap_or_else(|e| {
            let bak_path = config_path.with_extension("toml.bak");
            if !config_path.exists() {
                error!(
                    path = %config_path.display(),
                    "Using default settings (could not create config file): {e}"
                );
            } else if let Err(copy_err) = std::fs::copy(config_path, &bak_path) {
                error!(
                    path = %config_path.display(),
                    backup = %bak_path.display(),
                    "Using default settings (backing up the unreadable config failed: {copy_err}): {e}"
                );
            } else {
                error!(
                    path = %config_path.display(),
                    backup = %bak_path.display(),
                    "Using default settings (previous file backed up): {e}"
                );
            }
            ModConfig::default()
        })
    }

    fn wait_for_cs_task(timeout: Duration) -> Result<&'static CSTaskImp, String> {
        let start = Instant::now();
        wait_for_system_init(&Program::current(), timeout)
            .map_err(|e| format!("wait_for_system_init failed: {e:?}"))?;

        loop {
            match unsafe { CSTaskImp::instance() } {
                Ok(instance) => return Ok(instance),
                // `from-singleton` returns `NotFound` until Dantelion2 initializes at least one
                // singleton pointer, so retry both `NotFound` and `Null` until timeout.
                Err(e @ (InstanceError::NotFound(_) | InstanceError::Null(_))) => {
                    if start.elapsed() >= timeout {
                        return Err(format!("CSTaskImp unavailable after {timeout:?}: {e:?}"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    fn resolve_dll_dir(hmodule: HMODULE) -> Option<PathBuf> {
        let mut buf = vec![0u16; 32_768];
        let len = unsafe { GetModuleFileNameW(Some(hmodule), &mut buf) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(&buf[..len]));
        path.parent().map(PathBuf::from)
    }
}

/// Renames `log_path` to `<log_path>.old` (replacing any previous one) when it is larger than
/// `max_bytes`, so the appender starts a fresh file. A missing log is not an error.
#[cfg(any(windows, test))]
fn rotate_oversized_log(log_path: &std::path::Path, max_bytes: u64) -> std::io::Result<()> {
    match std::fs::metadata(log_path) {
        Ok(meta) if meta.len() > max_bytes => {
            let mut old_path = log_path.as_os_str().to_owned();
            old_path.push(".old");
            std::fs::rename(log_path, old_path)
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::rotate_oversized_log;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn oversized_log_moves_to_old_and_small_or_missing_log_is_kept() {
        let dir = std::env::temp_dir().join(format!("er-sc-log-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("er-steamcontroller.log");
        let old = dir.join("er-steamcontroller.log.old");

        // Missing log: nothing to do.
        let _ = std::fs::remove_file(&log);
        rotate_oversized_log(&log, 8).unwrap();
        assert!(!log.exists());

        // At the limit: kept in place.
        std::fs::write(&log, b"12345678").unwrap();
        rotate_oversized_log(&log, 8).unwrap();
        assert_eq!(std::fs::read(&log).unwrap(), b"12345678");

        // Over the limit: replaces any previous `.old` file.
        std::fs::write(&old, b"previous").unwrap();
        std::fs::write(&log, b"123456789").unwrap();
        rotate_oversized_log(&log, 8).unwrap();
        assert!(!log.exists());
        assert_eq!(std::fs::read(&old).unwrap(), b"123456789");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
