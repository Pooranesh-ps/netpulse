//! NetPulse Dashboard: the full history window (chart, outage list, live
//! check). It uses the WebView2 runtime that ships with Windows 10/11, so the
//! program itself stays small. It runs only while it is open; closing it
//! frees its memory. The always-on view is the small widget.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("The NetPulse dashboard is available on Windows only. Use `netpulse-core status` instead.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    win::main()
}

#[cfg(windows)]
mod win {
    use netpulse_core::config::{self, Config};
    use netpulse_core::monitor::{Mode, Monitor};
    use netpulse_core::{apps, platform, report, util};
    use std::path::PathBuf;
    use std::time::Duration;
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
    use tao::platform::windows::IconExtWindows;
    use tao::window::{Icon, WindowBuilder};
    use wry::{WebContext, WebViewBuilder};

    const HTML: &str = include_str!("../../dashboard/index.html");
    pub const TITLE: &str = "NetPulse Dashboard";
    const VERSION: &str = env!("CARGO_PKG_VERSION");

    enum Msg {
        Script(String),
    }

    pub fn main() {
        if focus_existing() {
            return;
        }
        let _single = SingleInstance::acquire();
        let data_dir = config::default_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);
        let _ = apps::ensure_core(&data_dir);

        let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        let window = match WindowBuilder::new()
            .with_title(TITLE)
            .with_inner_size(LogicalSize::new(1040.0, 780.0))
            .with_min_inner_size(LogicalSize::new(640.0, 480.0))
            .with_window_icon(Icon::from_resource(1, None).ok())
            .build(&event_loop)
        {
            Ok(w) => w,
            Err(e) => return fatal(&format!("Could not open the window: {e}")),
        };

        // Keep WebView2's cache in our own data folder: the install folder of
        // a Store app is read-only.
        let mut ctx = WebContext::new(Some(data_dir.join("WebView2")));
        let dd = data_dir.clone();
        let ipc_proxy = proxy.clone();
        let webview = WebViewBuilder::new_with_web_context(&mut ctx)
            .with_html(HTML)
            // `--speedtest` starts a speed test as soon as the window opens
            // (used by the automated Windows test).
            .with_initialization_script(if std::env::args().any(|a| a == "--speedtest") {
                "window.__SPEEDTEST__ = true;"
            } else {
                ""
            })
            .with_devtools(false)
            .with_background_color(background())
            .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
            .with_ipc_handler(move |req| handle(req.body(), &dd, &ipc_proxy))
            .build(&window);
        let webview = match webview {
            Ok(w) => w,
            Err(e) => {
                return fatal(&format!(
                    "The dashboard needs the Microsoft Edge WebView2 Runtime, which is part of Windows 11 \
                     and most Windows 10 PCs, but it could not be started:\n\n{e}\n\n\
                     You can install it free from Microsoft: search for \"WebView2 Runtime\".\n\n\
                     Monitoring is not affected."
                ))
            }
        };

        event_loop.run(move |event, _, flow| {
            *flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(Msg::Script(js)) => {
                    let _ = webview.evaluate_script(&js);
                }
                Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
                _ => {}
            }
            let _ = &window;
        });
    }

    fn handle(msg: &str, data_dir: &PathBuf, proxy: &EventLoopProxy<Msg>) {
        let proxy = proxy.clone();
        let data_dir = data_dir.clone();
        match msg {
            "refresh" => {
                std::thread::spawn(move || refresh(&data_dir, &proxy));
            }
            "check" => {
                std::thread::spawn(move || {
                    let (cfg, _) = Config::load(&data_dir.join("netpulse.conf"));
                    let s = Monitor::new().check(&cfg, Mode::Full, util::now_unix());
                    let _ = proxy.send_event(Msg::Script(format!("NP.checkResult({})", report::sample_json(&s))));
                });
            }
            "start" => {
                std::thread::spawn(move || {
                    let _ = apps::ensure_core(&data_dir);
                    std::thread::sleep(Duration::from_millis(1500));
                    refresh(&data_dir, &proxy);
                });
            }
            "widget" => {
                let _ = apps::spawn("netpulse-widget", &["--show"]);
            }
            "folder" => {
                let _ = std::process::Command::new("explorer.exe").arg(&data_dir).spawn();
            }
            _ => {}
        }
    }

    fn refresh(data_dir: &std::path::Path, proxy: &EventLoopProxy<Msg>) {
        let running = platform::is_running(data_dir);
        if running && platform::request_flush(data_dir) {
            // Give the monitor a moment to write the checks it holds in memory.
            std::thread::sleep(Duration::from_millis(300));
        }
        let now = util::now_unix();
        let path = data_dir.join("netpulse.db");
        let doc = if path.exists() {
            rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|c| {
                    c.busy_timeout(Duration::from_secs(2))?;
                    report::build(&c, now, running, VERSION)
                })
                .unwrap_or_else(|_| report::empty(now, running, VERSION))
        } else {
            report::empty(now, running, VERSION)
        };
        let _ = proxy.send_event(Msg::Script(format!("NP.render({doc})")));
    }

    fn background() -> (u8, u8, u8, u8) {
        if dark_mode() { (11, 11, 11, 255) } else { (246, 246, 244, 255) }
    }

    fn dark_mode() -> bool {
        netpulse_core::apps::dark_mode()
    }

    fn fatal(text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (t, b) = (w("NetPulse"), w(text));
        unsafe { MessageBoxW(std::ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR) };
    }

    const MUTEX: &str = "Local\\NetPulseDashboard.Instance";

    struct SingleInstance(windows_sys::Win32::Foundation::HANDLE);
    impl SingleInstance {
        fn acquire() -> SingleInstance {
            let name: Vec<u16> = MUTEX.encode_utf16().chain(Some(0)).collect();
            SingleInstance(unsafe { windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 0, name.as_ptr()) })
        }
    }
    impl Drop for SingleInstance {
        fn drop(&mut self) {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }

    /// If the dashboard is already open, bring it to the front instead of
    /// opening a second one.
    fn focus_existing() -> bool {
        use windows_sys::Win32::System::Threading::OpenMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
        let name: Vec<u16> = MUTEX.encode_utf16().chain(Some(0)).collect();
        let h = unsafe { OpenMutexW(0x0010_0000, 0, name.as_ptr()) };
        if h.is_null() {
            return false;
        }
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
        let title: Vec<u16> = TITLE.encode_utf16().chain(Some(0)).collect();
        let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if !hwnd.is_null() {
            unsafe {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
        true
    }
}
