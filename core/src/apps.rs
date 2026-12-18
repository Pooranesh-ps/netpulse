//! Starting NetPulse's programs from each other. They are installed side by
//! side, so each one is found next to the running executable.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;

/// `name` (without `.exe`) in the same folder as the running program.
pub fn sibling(name: &str) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}

/// Start a sibling program with no console window.
pub fn spawn(name: &str, args: &[&str]) -> io::Result<Child> {
    let mut cmd = std::process::Command::new(sibling(name)?);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
}

/// Start monitoring if it is not already running. NetPulse Core keeps a
/// single instance itself, so a race here is harmless.
pub fn ensure_core(data_dir: &Path) -> io::Result<bool> {
    if crate::platform::is_running(data_dir) {
        return Ok(false);
    }
    spawn("netpulse-core", &["run", "--quiet"]).map(|_| true)
}

/// The widget stays hidden while this file exists (the user chose "Hide").
pub fn widget_hidden_flag(data_dir: &Path) -> PathBuf {
    data_dir.join("widget-hidden")
}

/// Whether Windows is set to dark mode for apps
/// (Settings > Personalization > Colors).
#[cfg(windows)]
pub fn dark_mode() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = w(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val = w("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut data as *mut u32).cast(), &mut size)
    };
    r == 0 && data == 0
}
