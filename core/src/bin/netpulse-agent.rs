//! NetPulse Agent: a windowless launcher for the Microsoft Store (MSIX) package.
//!
//! A packaged app's startup task cannot pass arguments and would open a
//! console window for a console program, so the package starts this small
//! GUI-subsystem program instead. It starts `netpulse-core.exe run --quiet`
//! from its own folder with no window. netpulse-core keeps a single instance,
//! so starting it again while it already runs does nothing.
//!
//! At sign-in the package's startup task runs a copy named
//! `netpulse-startup.exe` (a startup task cannot pass arguments), which starts
//! monitoring silently; so does `--background`. Opened from the Start menu it
//! also says what NetPulse is doing.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, ExitCode};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let started_at_sign_in = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|stem| stem.ends_with("-startup"));
    let background = started_at_sign_in || std::env::args().skip(1).any(|a| a == "--background");

    let started = std::env::current_exe()
        .map(|p| p.with_file_name("netpulse-core.exe"))
        .and_then(|core| {
            Command::new(core)
                .args(["run", "--quiet"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
        });

    match started {
        Ok(_) if background => ExitCode::SUCCESS,
        Ok(_) => {
            message(
                "NetPulse is running",
                "NetPulse is now watching your internet connection in the background. \
                 It starts by itself every time you sign in and has no window.\n\n\
                 To see what it has recorded, open Terminal or PowerShell and run:\n\n\
                 \u{20}   netpulse-core status     (outages and quality, last 24 hours)\n\
                 \u{20}   netpulse-core once       (check the connection right now)\n\n\
                 To turn off starting at sign-in: Settings > Apps > Startup.",
                false,
            );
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
