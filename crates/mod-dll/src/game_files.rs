//! The game's install directory as seen by the mod's background threads: one Oodle (`oo2core`)
//! load and one `Data0.bhd` key search, RSA decryption and parse per process, shared by the icon
//! worker ([`crate::icons`]) and the name loader ([`crate::names`]).

use std::borrow::Cow;
use std::ffi::c_void;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tracing::{info, warn};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetModuleHandleExW, GetProcAddress, LoadLibraryW};
use windows::core::{HSTRING, s};

use crate::bhd::{Bhd5Archive, decompress_dcx, decrypt_bhd5, extract_rsa_keys_from_reader};

pub(crate) struct GameFiles {
    exe_path: PathBuf,
    pub(crate) dir: PathBuf,
    oodle: Option<OodleDecompressor>,
    data0: OnceLock<Result<Bhd5Archive, String>>,
}

impl GameFiles {
    /// The process-wide instance for the running game, created (and Oodle loaded) on the first
    /// call. `None` when the path of the game executable cannot be resolved.
    pub(crate) fn get() -> Option<&'static Self> {
        static RUNNING_GAME: OnceLock<Option<GameFiles>> = OnceLock::new();
        RUNNING_GAME
            .get_or_init(|| Self::new(std::env::current_exe().ok()?))
            .as_ref()
    }

    /// `exe_path` is the game executable, which holds the archive RSA keys and sits in the game
    /// directory.
    pub(crate) fn new(exe_path: PathBuf) -> Option<Self> {
        let dir = exe_path.parent()?.to_path_buf();
        let oodle = OodleDecompressor::load(&dir);
        if oodle.is_none() {
            warn!("No usable oo2core_*_win64.dll; KRAK-compressed icons and names unavailable");
        }
        Some(Self {
            exe_path,
            dir,
            oodle,
            data0: OnceLock::new(),
        })
    }

    /// Returns the parsed `Data0.bhd` index and a `Data0.bdt` handle of the caller's own. The
    /// RSA keys are read from the executable and the index is decrypted on the first call only;
    /// later calls, from any thread, reuse that result (a failure included).
    pub(crate) fn open_data0(&self) -> Result<(&Bhd5Archive, File), String> {
        let archive = self
            .data0
            .get_or_init(|| {
                let exe_file = File::open(&self.exe_path)
                    .map_err(|e| format!("open eldenring.exe failed: {e}"))?;
                let keys = extract_rsa_keys_from_reader(exe_file)?;
                if keys.is_empty() {
                    return Err("no RSA public keys found in eldenring.exe".to_string());
                }
                let bhd_raw = fs::read(self.dir.join("Data0.bhd"))
                    .map_err(|e| format!("read Data0.bhd failed: {e}"))?;
                let archive = Bhd5Archive::parse(decrypt_bhd5(&bhd_raw, &keys)?)?;
                info!("Decrypted and indexed Data0.bhd");
                Ok(archive)
            })
            .as_ref()
            .map_err(String::clone)?;
        let bdt_file = File::open(self.dir.join("Data0.bdt"))
            .map_err(|e| format!("open Data0.bdt failed: {e}"))?;
        Ok((archive, bdt_file))
    }

    /// Unwraps a `DCX` container from the game's files, using Oodle for `KRAK` payloads.
    pub(crate) fn decompress_dcx<'a>(&self, raw: &'a [u8]) -> Result<Cow<'a, [u8]>, String> {
        decompress_dcx(raw, |compressed, uncompressed_size| match &self.oodle {
            Some(oodle) => oodle.decompress(compressed, uncompressed_size),
            None => Err("Oodle decompressor unavailable for KRAK payload".to_string()),
        })
    }
}

type OodleDecompressFn = unsafe extern "C" fn(
    comp_buf: *const c_void,
    comp_buf_size: isize,
    raw_buf: *mut c_void,
    raw_len: isize,
    fuzz_safe: i32,
    check_crc: i32,
    verbosity: i32,
    dec_buf_base: *mut c_void,
    dec_buf_size: isize,
    cb: *mut c_void,
    cb_user: *mut c_void,
    tlm_decoder: *mut c_void,
    scratch_size: isize,
    thread_phase: i32,
) -> isize;

struct OodleDecompressor {
    func: OodleDecompressFn,
}

impl OodleDecompressor {
    /// Uses a copy of `oo2core` the game has already loaded, else loads one from `game_dir`.
    /// Both take a module reference that is never released, so the function pointer stays valid.
    fn load(game_dir: &Path) -> Option<Self> {
        const DLL_NAMES: [&str; 3] = [
            "oo2core_6_win64.dll",
            "oo2core_8_win64.dll",
            "oo2core_9_win64.dll",
        ];
        let loaded = DLL_NAMES.iter().filter_map(|&name| {
            let mut module = HMODULE::default();
            unsafe { GetModuleHandleExW(0, &HSTRING::from(name), &mut module) }.ok()?;
            Some(module)
        });
        let on_disk = DLL_NAMES
            .iter()
            .map(|name| game_dir.join(name))
            .filter(|path| path.is_file())
            .filter_map(|path| unsafe { LoadLibraryW(&HSTRING::from(path.as_path())) }.ok());
        loaded.chain(on_disk).find_map(|module| {
            let sym = unsafe { GetProcAddress(module, s!("OodleLZ_Decompress")) }?;
            let func: OodleDecompressFn = unsafe { std::mem::transmute(sym) };
            Some(Self { func })
        })
    }

    fn decompress(&self, compressed: &[u8], uncompressed_size: usize) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; uncompressed_size];
        let written = unsafe {
            (self.func)(
                compressed.as_ptr().cast(),
                compressed.len() as isize,
                out.as_mut_ptr().cast(),
                uncompressed_size as isize,
                1, // OodleLZ_FuzzSafe_Yes
                0, // OodleLZ_CheckCRC_No
                0, // OodleLZ_Verbosity_None
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                0, // OodleLZ_Decode_Unthreaded
            )
        };
        if written <= 0 || (written as usize) > uncompressed_size {
            return Err(format!(
                "OodleLZ_Decompress returned {written} (expected {uncompressed_size})"
            ));
        }
        out.truncate(written as usize);
        Ok(out)
    }
}
