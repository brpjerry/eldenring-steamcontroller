pub mod config;
pub mod spells;
pub mod state;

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
    use std::time::Duration;

    use eldenring::cs::CSTaskImp;
    use eldenring::util::system::wait_for_system_init;
    use fromsoftware_shared::program::Program;
    use hudhook::Hudhook;
    use hudhook::hooks::dx12::ImguiDx12Hooks;
    use hudhook::windows::Win32::Foundation::HINSTANCE as HudHinstance;
    use tracing::{error, info};
    use tracing_panic::panic_hook;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

    use crate::config::ModConfig;
    use crate::game::register_game_task;
    use crate::hid::spawn_hid_reader;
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
            let logger = tracing_subscriber::fmt().with_ansi(false);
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

            info!(dir = %dll_dir.display(), "er_steamcontroller.dll attached");

            let config_path = dll_dir.join("er-steamcontroller.toml");
            let config = ModConfig::load_or_create(&config_path).unwrap_or_else(|e| {
                error!(path = %config_path.display(), "Using default settings: {e}");
                ModConfig::default()
            });
            let shared = SharedState::new(config_path, config);

            // Wait for Elden Ring's core engine singletons and task scheduler.
            if let Err(e) = wait_for_system_init(&Program::current(), Duration::from_secs(60)) {
                error!("wait_for_system_init failed: {e:?}");
                return;
            }
            let cs_task = match CSTaskImp::wait_for_instance(Duration::from_secs(60)) {
                Ok(t) => t,
                Err(e) => {
                    error!("CSTaskImp::wait_for_instance failed: {e:?}");
                    return;
                }
            };

            // Start the in-process read-only HID reader once the game scheduler is live.
            spawn_hid_reader(shared.clone());
            register_game_task(cs_task, shared.clone());

            // Attach DX12 ImGui overlay via hudhook.
            let overlay = SpellWheelOverlay::new(shared);
            if let Err(e) = Hudhook::builder()
                .with::<ImguiDx12Hooks>(overlay)
                .with_hmodule(HudHinstance(module_raw as *mut c_void))
                .build()
                .apply()
            {
                error!("Failed to attach DX12 overlay hook (casting still active): {e:?}");
            } else {
                info!("DX12 spell wheel overlay attached cleanly (press F9 for settings)");
            }
        });

        1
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
