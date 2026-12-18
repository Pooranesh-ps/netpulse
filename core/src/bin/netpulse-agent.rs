//! NetPulse Agent: a windowless launcher for the Microsoft Store (MSIX) package.
//!
//! A packaged app's startup task cannot pass arguments and would open a
//! console window for a console program, so the package starts this small
//! GUI-subsystem program instead. It starts `netpulse-core.exe run --quiet`
//! and the corner widget from its own folder with no window. Both keep a
//! single instance, so starting them again while they run does nothing.
//!
//! At sign-in the package's startup task runs a copy named
//! `netpulse-startup.exe` (a startup task cannot pass arguments), which starts
//! monitoring and the widget silently; so does `--background`. Opened from the
//! Start menu it also opens the dashboard.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use netpulse_core::{apps, config};
    use std::process::ExitCode;

    let started_at_sign_in = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|stem| stem.ends_with("-startup"));
    let background = started_at_sign_in || std::env::args().skip(1).any(|a| a == "--background");

    let data_dir = config::default_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let started = apps::ensure_core(&data_dir);
    // The widget exits by itself if the user chose "Hide".
    let _ = apps::spawn("netpulse-widget", &[]);

    match started {
        Ok(_) if background => ExitCode::SUCCESS,
        Ok(_) => {
            if let Err(e) = apps::spawn("netpulse-dashboard", &[]) {
                message("NetPulse", &format!("NetPulse is monitoring, but the dashboard could not open: {e}"), true);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if !background {
                message("NetPulse could not start", &format!("Could not start netpulse-core.exe: {e}"), true);
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(windows)]
fn message(title: &str, text: &str, error: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (t, b) = (wide(title), wide(text));
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(std::ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | icon);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("netpulse-agent is the Windows package launcher; run netpulse-core instead.");
    std::process::exit(2);
}
