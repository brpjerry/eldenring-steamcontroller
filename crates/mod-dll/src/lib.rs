pub mod bhd;
pub mod config;
pub mod icons;
pub mod items;
pub mod spells;
pub mod state;
pub mod weapons;

#[cfg(windows)]
mod game;
#[cfg(windows)]
mod hid;
#[cfg(windows)]
mod overlay;

#[cfg(windows)]
mod entrypoint {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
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
    use crate::items::spawn_fmg_name_loader;
    use crate::overlay::SpellWheelOverlay;
    use crate::state::SharedState;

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

        std::thread::spawn(move || {
            let dll_dir = resolve_dll_dir(HMODULE(module_raw as *mut c_void))
                .unwrap_or_else(|| PathBuf::from("."));

            std::panic::set_hook(Box::new(panic_hook));
            let (env_filter, invalid_log_env) = match std::env::var("ER_STEAMCONTROLLER_LOG") {
                Ok(raw) if !raw.trim().is_empty() => match EnvFilter::try_new(&raw) {
                    Ok(filter) => (filter, None),
                    Err(err) => (EnvFilter::new("info"), Some((raw, err.to_string()))),
                },
                _ => (EnvFilter::new("info"), None),
            };
            let logger = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_ansi(false);
            match tracing_appender::rolling::RollingFileAppender::builder()
                .rotation(tracing_appender::rolling::Rotation::NEVER)
                .filename_prefix("er-steamcontroller.log")
                .build(&dll_dir)
            {
                Ok(appender) => {
                    let _ = logger.with_writer(appender).try_init();
                }
                Err(e) => {
                    let _ = logger.try_init();
                    error!(dir = %dll_dir.display(), "Could not open mod log file: {e}");
                }
            }
            if let Some((raw, err)) = invalid_log_env {
                warn!(
                    env = %raw,
                    error = %err,
                    "Invalid ER_STEAMCONTROLLER_LOG filter; falling back to info"
                );
            }

            info!(dir = %dll_dir.display(), "er_steamcontroller.dll attached");

            let config_path = dll_dir.join("er-steamcontroller.toml");
            let config = ModConfig::load_or_create(&config_path).unwrap_or_else(|e| {
                let bak_path = config_path.with_extension("toml.bak");
                if !config_path.exists() {
                    error!(
                        path = %config_path.display(),
                        "Using default settings (could not create config file): {e}"
                    );
                } else if let Err(copy_err) = std::fs::copy(&config_path, &bak_path) {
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
            });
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

            // Attach DX12 ImGui overlay via hudhook.
            let overlay = SpellWheelOverlay::new(shared, dll_dir);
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
                    "DX12 spell wheel overlay attached cleanly (default settings hotkey: 33 = Page Up)"
                );
            }
        });

        1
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
