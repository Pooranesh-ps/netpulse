//! NetPulse Widget: a small status pill in the bottom-left corner of the
//! screen, just above the taskbar.
//!
//!   ● 24 ms   ↓ 48 Mbps   ↑ 4.2 Mbps  ·  99.9% today
//!
//! * Live download and upload speed: the traffic this PC is already moving,
//!   read from Windows' adapter counters once a second (see `netspeed.rs`).
//!   No test data is sent. Right-click > "Show speed" turns it off.
//! * Plain Win32 and GDI drawing: no browser engine, no UI framework, one
//!   thread. It wakes every 2 s to read the latest check from shared memory
//!   (see `live.rs`) and repaints only when the text changes.
//! * Today's uptime comes from the history database, read every 5 minutes
//!   (and whenever the status changes) with a connection that is closed again
//!   straight away, so SQLite holds no memory in between.
//! * No taskbar button, never takes focus, and hides itself while a
//!   full-screen game, video or presentation is in front.
//! * Drag it anywhere; the position is remembered. Click it to open the
//!   dashboard. Right-click for a menu (Open dashboard, Move back to the
//!   corner, Hide).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("The NetPulse widget is available on Windows only. Use `netpulse-core status` instead.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    win::main()
}

#[cfg(windows)]
mod win {
    use netpulse_core::live::{Live, Shared, State};
    use netpulse_core::{apps, config, netspeed, platform, report, util};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
    use windows_sys::Win32::UI::Shell::SHQueryUserNotificationState;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const CLASS: &str = "NetPulseWidget";
    const MUTEX: &str = "Local\\NetPulseWidget.Instance";

    const TIMER_TICK: usize = 1;
    const TIMER_UPTIME: usize = 2;
    const TICK_MS: u32 = 1_000;
    /// How often today's uptime is re-read from the database.
    const UPTIME_EVERY: i64 = 300;
    /// A live result older than this (PC was asleep, Core stuck) is not shown.
    const STALE_SECS: i64 = 180;

    const MENU_OPEN: usize = 1;
    const MENU_CORNER: usize = 2;
    const MENU_HIDE: usize = 3;
    const MENU_SPEED: usize = 4;

    /// Sizes in pixels at 100% scaling (96 DPI).
    const HEIGHT: i32 = 26;
    const PAD: i32 = 10;
    const DOT: i32 = 8;
    const GAP: i32 = 7;
    const MARGIN: i32 = 8;
    const FONT_PT: i32 = 9;
    /// Space before each speed figure.
    const SPEED_GAP: i32 = 12;

    #[derive(Clone, PartialEq)]
    struct View {
        dot: (u8, u8, u8),
        main: String,
        extra: String,
    }

    struct S {
        data_dir: PathBuf,
        live: Option<Shared>,
        dpi: u32,
        font_bold: HFONT,
        font: HFONT,
        dark: bool,
        view: View,
        last_state: Option<State>,
        uptime: Option<f64>,
        uptime_at: i64,
        drag: Option<Drag>,
        hidden_for_fullscreen: bool,
        show_speed: bool,
        /// Last adapter counter reading and when it was taken.
        counters: Option<((u64, u64), Instant)>,
        /// Download and upload text, e.g. ("48 Mbps", "4.2 Mbps").
        speed: Option<(String, String)>,
    }

    #[derive(Clone, Copy)]
    struct Drag {
        start: POINT,
        win: POINT,
        moving: bool,
    }

    thread_local! {
        static ST: RefCell<Option<S>> = const { RefCell::new(None) };
    }

    /// Run `f` on the state. `f` must not call anything that sends messages
    /// back to the window (SetWindowPos, ShowWindow, menus, message boxes).
    fn with<R>(f: impl FnOnce(&mut S) -> R) -> Option<R> {
        ST.with(|s| s.borrow_mut().as_mut().map(f))
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn main() {
        let show = std::env::args().skip(1).any(|a| a == "--show");
        let data_dir = config::default_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);
        let hidden = apps::widget_hidden_flag(&data_dir);
        if show {
            let _ = std::fs::remove_file(&hidden);
        } else if hidden.exists() {
            return; // the user chose "Hide"
        }

        let name = w(MUTEX);
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if mutex.is_null() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return; // already showing
        }
        let _ = apps::ensure_core(&data_dir);

        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hinst = GetModuleHandleW(std::ptr::null());
            let class = w(CLASS);
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: LoadIconW(hinst, 1 as _),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_HAND),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            RegisterClassW(&wc);

            ST.with(|s| {
                *s.borrow_mut() = Some(S {
                    data_dir: data_dir.clone(),
                    live: Shared::open(false),
                    dpi: 96,
                    font_bold: std::ptr::null_mut(),
                    font: std::ptr::null_mut(),
                    dark: apps::dark_mode(),
                    view: View { dot: GREY, main: "Checking\u{2026}".into(), extra: String::new() },
                    last_state: None,
                    uptime: None,
                    uptime_at: 0,
                    drag: None,
                    hidden_for_fullscreen: false,
                    show_speed: !no_speed_file(&data_dir).exists(),
                    counters: None,
                    speed: None,
                })
            });

            let title = w("NetPulse");
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return;
            }
            SetLayeredWindowAttributes(hwnd, 0, 238, LWA_ALPHA);
            let dpi = GetDpiForWindow(hwnd).max(96);
            set_dpi(dpi);
            refresh_uptime(hwnd, false);
            tick(hwnd);
            place(hwnd, saved_pos());
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetTimer(hwnd, TIMER_TICK, TICK_MS, None);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            CloseHandle(mutex);
        }
    }

    const GREY: (u8, u8, u8) = (138, 138, 138);
    const GREEN: (u8, u8, u8) = (34, 197, 94);
    const AMBER: (u8, u8, u8) = (245, 158, 11);
    const RED: (u8, u8, u8) = (239, 68, 68);

    fn rgb((r, g, b): (u8, u8, u8)) -> u32 {
        r as u32 | (g as u32) << 8 | (b as u32) << 16
    }

    fn px(v: i32, dpi: u32) -> i32 {
        (v * dpi as i32 + 48) / 96
    }

    fn set_dpi(dpi: u32) {
        let face = w("Segoe UI");
        let h = -((FONT_PT * dpi as i32 + 36) / 72);
        let mk = |weight: i32| unsafe {
            CreateFontW(h, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32, 0, face.as_ptr())
        };
        let (bold, normal) = (mk(600), mk(400));
        with(|s| unsafe {
            if !s.font.is_null() {
                DeleteObject(s.font as HGDIOBJ);
                DeleteObject(s.font_bold as HGDIOBJ);
            }
            s.dpi = dpi;
            s.font = normal;
            s.font_bold = bold;
        });
    }

    /// What to show, from the shared live result and today's uptime.
    fn compute_view(running: bool, live: Option<Live>, uptime: Option<f64>, now: i64) -> View {
        let extra = uptime.map(fmt_uptime).unwrap_or_default();
        if !running {
            return View { dot: GREY, main: "Paused".into(), extra };
        }
        let Some(l) = live.filter(|l| now - l.ts <= STALE_SECS) else {
            return View { dot: GREY, main: "Checking\u{2026}".into(), extra };
        };
        let ms = l.latency_ms.map(|m| format!("{} ms", m.round().max(1.0) as u32));
        match l.state {
            State::Healthy => View { dot: GREEN, main: ms.unwrap_or_else(|| "Online".into()), extra },
            State::Degraded => View { dot: AMBER, main: ms.unwrap_or_else(|| "Unstable".into()), extra },
            State::Offline => View { dot: RED, main: "Offline".into(), extra },
        }
    }

    fn fmt_uptime(p: f64) -> String {
        if p >= 100.0 {
            "100% today".into()
        } else {
            // Round down, so a day with an outage never shows "100.0%".
            format!("{:.1}% today", (p * 10.0).floor() / 10.0)
        }
    }

    fn tick(hwnd: HWND) {
        let now = util::now_unix();
        let Some((dir, live, uptime, uptime_at, last_state)) =
            with(|s| (s.data_dir.clone(), s.live.as_ref().and_then(|l| l.read()), s.uptime, s.uptime_at, s.last_state))
        else {
            return;
        };
        let running = platform::is_running(&dir);
        let state = live.filter(|l| now - l.ts <= STALE_SECS).map(|l| l.state);
        let view = compute_view(running, live, uptime, now);
        // Re-read uptime on schedule, when the status changes, and at midnight.
        let midnight = util::local_midnight(now);
        if now - uptime_at >= UPTIME_EVERY || (state.is_some() && state != last_state) || uptime_at < midnight {
            refresh_uptime(hwnd, running);
        }
        let changed = with(|s| {
            s.last_state = state;
            if s.view != view {
                s.view = view;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
        if changed {
            resize(hwnd);
        } else if sample_speed() {
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
        }
        fullscreen_check(hwnd);
    }

    /// Read the adapter counters and update the speed text. Returns whether
    /// the text changed.
    fn sample_speed() -> bool {
        if !with(|s| s.show_speed && !s.hidden_for_fullscreen).unwrap_or(false) {
            return false;
        }
        let Some(now_tot) = netspeed::totals() else { return false };
        let now = Instant::now();
        with(|s| {
            let text = s.counters.map(|(before, at)| {
                let (down, up) = netspeed::rate(before, now_tot, now.duration_since(at).as_secs_f64());
                (netspeed::fmt_rate(down), netspeed::fmt_rate(up))
            });
            s.counters = Some((now_tot, now));
            if text.is_some() && text != s.speed {
                s.speed = text;
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    }

    fn no_speed_file(dir: &std::path::Path) -> PathBuf {
        dir.join("widget-no-speed")
    }

    /// Width of one speed slot ("↓ " plus the widest possible figure).
    fn speed_slot(hdc: HDC, s: &S) -> i32 {
        netspeed::WIDEST.iter().map(|t| text_width(hdc, s.font, &format!("\u{2193} {t}"))).max().unwrap_or(0)
    }

    fn text_width(hdc: HDC, font: HFONT, text: &str) -> i32 {
        unsafe {
            let t: Vec<u16> = text.encode_utf16().collect();
            let mut sz: SIZE = std::mem::zeroed();
            SelectObject(hdc, font as HGDIOBJ);
            GetTextExtentPoint32W(hdc, t.as_ptr(), t.len() as i32, &mut sz);
            sz.cx
        }
    }

    /// Ask the Core to save its buffered checks, then read today's uptime a
    /// moment later (TIMER_UPTIME), so the figure includes the last minutes.
    fn refresh_uptime(hwnd: HWND, running: bool) {
        with(|s| s.uptime_at = util::now_unix());
        if running {
            if let Some(dir) = with(|s| s.data_dir.clone()) {
                platform::request_flush(&dir);
            }
            unsafe { SetTimer(hwnd, TIMER_UPTIME, 500, None) };
        } else {
            read_uptime(hwnd);
        }
    }

    fn read_uptime(hwnd: HWND) {
        let Some(dir) = with(|s| s.data_dir.clone()) else { return };
        let path = dir.join("netpulse.db");
        let now = util::now_unix();
        let up = if path.exists() {
            rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|c| {
                    c.busy_timeout(Duration::from_secs(1))?;
                    c.execute_batch("PRAGMA cache_size = -64")?;
                    report::uptime_since(&c, util::local_midnight(now), now)
                })
                .unwrap_or(None)
        } else {
            None
        };
        // The connection is closed here: SQLite gives back its memory.
        with(|s| s.uptime = up);
        let running = with(|s| platform::is_running(&s.data_dir)).unwrap_or(false);
        let live = with(|s| s.live.as_ref().and_then(|l| l.read())).flatten();
        let view = compute_view(running, live, up, now);
        if with(|s| std::mem::replace(&mut s.view, view.clone()) != view).unwrap_or(false) {
            resize(hwnd);
        }
    }

    /// Hide while a full-screen app (game, video, presentation) is in front.
    fn fullscreen_check(hwnd: HWND) {
        let mut q = 0;
        let busy = unsafe { SHQueryUserNotificationState(&mut q) } == 0 && matches!(q, 2..=4);
        let was = with(|s| std::mem::replace(&mut s.hidden_for_fullscreen, busy)).unwrap_or(false);
        unsafe {
            if busy && !was {
                ShowWindow(hwnd, SW_HIDE);
            } else if !busy && was {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// Width needed for the current text, in pixels.
    fn measure(hdc: HDC) -> Option<(i32, i32)> {
        with(|s| unsafe {
            let ext = |font: HFONT, text: &str| {
                let t: Vec<u16> = text.encode_utf16().collect();
                let mut sz: SIZE = std::mem::zeroed();
                SelectObject(hdc, font as HGDIOBJ);
                GetTextExtentPoint32W(hdc, t.as_ptr(), t.len() as i32, &mut sz);
                sz.cx
            };
            let d = s.dpi;
            let mut width = px(PAD, d) + px(DOT, d) + px(GAP, d) + ext(s.font_bold, &s.view.main);
            if s.show_speed {
                width += 2 * (px(SPEED_GAP, d) + speed_slot(hdc, s));
            }
            if !s.view.extra.is_empty() {
                width += ext(s.font, &format!("  \u{00b7}  {}", s.view.extra));
            }
            width += px(PAD, d);
            (width, px(HEIGHT, d))
        })
    }

    /// Resize to fit the text, keeping the bottom-left corner where it is.
    fn resize(hwnd: HWND) {
        unsafe {
            let hdc = GetDC(hwnd);
            let Some((cw, ch)) = measure(hdc) else {
                ReleaseDC(hwnd, hdc);
                return;
            };
            ReleaseDC(hwnd, hdc);
            let mut r: RECT = std::mem::zeroed();
            GetWindowRect(hwnd, &mut r);
            if r.right - r.left != cw || r.bottom - r.top != ch {
                SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.bottom - ch, cw, ch, SWP_NOZORDER | SWP_NOACTIVATE);
                let rgn = CreateRoundRectRgn(0, 0, cw + 1, ch + 1, ch, ch);
                SetWindowRgn(hwnd, rgn, 1);
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }

    /// The work area (screen minus taskbar) of the monitor containing `p`.
    fn work_area(p: POINT, nearest: bool) -> Option<RECT> {
        unsafe {
            let flag = if nearest { MONITOR_DEFAULTTONEAREST } else { MONITOR_DEFAULTTONULL };
            let m = MonitorFromPoint(p, flag);
            if m.is_null() {
                return None;
            }
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            (GetMonitorInfoW(m, &mut mi) != 0).then_some(mi.rcWork)
        }
    }

    /// Put the widget at `pos` (its bottom-left corner), or in the default
    /// spot: bottom-left of the main screen, just above the taskbar.
    fn place(hwnd: HWND, pos: Option<POINT>) {
        unsafe {
            let hdc = GetDC(hwnd);
            let size = measure(hdc);
            ReleaseDC(hwnd, hdc);
            let Some((cw, ch)) = size else { return };
            let dpi = with(|s| s.dpi).unwrap_or(96);
            let (x, y) = match pos.and_then(|p| work_area(p, false).map(|wa| (p, wa))) {
                Some((p, wa)) => (p.x.clamp(wa.left, (wa.right - cw).max(wa.left)), p.y.clamp(wa.top + ch, wa.bottom)),
                None => {
                    let wa = work_area(POINT { x: 0, y: 0 }, true).unwrap_or(RECT { left: 0, top: 0, right: 800, bottom: 600 });
                    (wa.left + px(MARGIN, dpi), wa.bottom - px(MARGIN, dpi))
                }
            };
            SetWindowPos(hwnd, HWND_TOPMOST, x, y - ch, cw, ch, SWP_NOACTIVATE);
            let rgn = CreateRoundRectRgn(0, 0, cw + 1, ch + 1, ch, ch);
            SetWindowRgn(hwnd, rgn, 1);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }

    fn pos_file() -> PathBuf {
        config::default_data_dir().join("widget-position")
    }

    fn saved_pos() -> Option<POINT> {
        let s = std::fs::read_to_string(pos_file()).ok()?;
        let mut it = s.split_whitespace().map(|v| v.parse::<i32>().ok());
        Some(POINT { x: it.next()??, y: it.next()?? })
    }

    fn save_pos(hwnd: HWND) {
        let mut r: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetWindowRect(hwnd, &mut r) };
        let _ = std::fs::write(pos_file(), format!("{} {}\n", r.left, r.bottom));
    }

    fn paint(hwnd: HWND) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let (w_, h_) = (rc.right, rc.bottom);
            // Draw off-screen, then copy in one go (no flicker).
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w_, h_);
            let old_bmp = SelectObject(mem, bmp as HGDIOBJ);
            with(|s| {
                let (bg, border, fg, sub) = if s.dark {
                    ((32, 32, 32), (64, 64, 64), (243, 243, 243), (170, 170, 170))
                } else {
                    ((250, 250, 250), (210, 210, 210), (26, 26, 26), (96, 96, 96))
                };
                let d = s.dpi;
                let bgb = CreateSolidBrush(rgb(bg));
                FillRect(mem, &rc, bgb);
                DeleteObject(bgb as HGDIOBJ);
                // Border following the rounded shape.
                let pen = CreatePen(PS_SOLID, 1, rgb(border));
                let op = SelectObject(mem, pen as HGDIOBJ);
                let ob = SelectObject(mem, GetStockObject(NULL_BRUSH));
                RoundRect(mem, 0, 0, w_, h_, h_, h_);
                SelectObject(mem, ob);
                SelectObject(mem, op);
                DeleteObject(pen as HGDIOBJ);
                // Status dot.
                let x0 = px(PAD, d);
                let dot = px(DOT, d);
                let dy = (h_ - dot) / 2;
                let db = CreateSolidBrush(rgb(s.view.dot));
                let np = GetStockObject(NULL_PEN);
                let op = SelectObject(mem, np);
                let ob = SelectObject(mem, db as HGDIOBJ);
                Ellipse(mem, x0, dy, x0 + dot + 1, dy + dot + 1);
                SelectObject(mem, ob);
                SelectObject(mem, op);
                DeleteObject(db as HGDIOBJ);
                // Text.
                SetBkMode(mem, TRANSPARENT as _);
                let mut x = x0 + dot + px(GAP, d);
                let draw = |x: i32, font: HFONT, color: (u8, u8, u8), text: &str| -> i32 {
                    let t: Vec<u16> = text.encode_utf16().collect();
                    SelectObject(mem, font as HGDIOBJ);
                    SetTextColor(mem, rgb(color));
                    let mut r = RECT { left: x, top: 0, right: w_, bottom: h_ };
                    DrawTextW(mem, t.as_ptr(), t.len() as i32, &mut r, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                    let mut sz: SIZE = std::mem::zeroed();
                    GetTextExtentPoint32W(mem, t.as_ptr(), t.len() as i32, &mut sz);
                    x + sz.cx
                };
                x = draw(x, s.font_bold, fg, &s.view.main);
                if s.show_speed {
                    // Fixed slots, so the bar does not jump as numbers change.
                    let slot = speed_slot(mem, s);
                    let (down, up) = s.speed.clone().unwrap_or_else(|| ("\u{2026}".into(), "\u{2026}".into()));
                    for text in [format!("\u{2193} {down}"), format!("\u{2191} {up}")] {
                        x += px(SPEED_GAP, d);
                        draw(x, s.font, fg, &text);
                        x += slot;
                    }
                }
                if !s.view.extra.is_empty() {
                    draw(x, s.font, sub, &format!("  \u{00b7}  {}", s.view.extra));
                }
            });
            BitBlt(hdc, 0, 0, w_, h_, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            DeleteObject(bmp as HGDIOBJ);
            DeleteDC(mem);
            EndPaint(hwnd, &ps);
        }
    }

    fn open_dashboard() {
        let _ = apps::spawn("netpulse-dashboard", &[]);
    }

    fn menu(hwnd: HWND) {
        unsafe {
            let m = CreatePopupMenu();
            let speed_on = with(|s| s.show_speed).unwrap_or(true);
            let items: [(usize, &str, bool); 4] = [
                (MENU_OPEN, "Open dashboard", false),
                (MENU_SPEED, "Show speed", speed_on),
                (MENU_CORNER, "Move back to the corner", false),
                (MENU_HIDE, "Hide widget", false),
            ];
            for (i, (id, text, checked)) in items.iter().enumerate() {
                if i == 3 {
                    AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
                }
                let t = w(text);
                AppendMenuW(m, MF_STRING | if *checked { MF_CHECKED } else { 0 }, *id, t.as_ptr());
            }
            SetMenuDefaultItem(m, MENU_OPEN as u32, 0);
            let mut p: POINT = std::mem::zeroed();
            GetCursorPos(&mut p);
            // Needed so the menu closes when the user clicks elsewhere.
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, 0, hwnd, std::ptr::null());
            DestroyMenu(m);
            match cmd as usize {
                MENU_OPEN => open_dashboard(),
                MENU_CORNER => {
                    let _ = std::fs::remove_file(pos_file());
                    place(hwnd, None);
                }
                MENU_HIDE => hide(hwnd),
                MENU_SPEED => {
                    if let Some((dir, on)) = with(|s| {
                        s.show_speed = !s.show_speed;
                        s.counters = None;
                        s.speed = None;
                        (s.data_dir.clone(), s.show_speed)
                    }) {
                        let f = no_speed_file(&dir);
                        let _ = if on { std::fs::remove_file(f) } else { std::fs::write(f, b"") };
                    }
                    sample_speed();
                    resize(hwnd);
                }
                _ => {}
            }
        }
    }

    fn hide(hwnd: HWND) {
        let text = w(
            "Hide the NetPulse widget?\n\n\
             Monitoring keeps running in the background. To show the widget again, \
             open NetPulse from the Start menu and choose \"Show widget\".",
        );
        let title = w("NetPulse");
        let r = unsafe { MessageBoxW(hwnd, text.as_ptr(), title.as_ptr(), MB_OKCANCEL | MB_ICONINFORMATION) };
        if r == IDOK {
            if let Some(dir) = with(|s| s.data_dir.clone()) {
                let _ = std::fs::write(apps::widget_hidden_flag(&dir), b"");
            }
            unsafe { DestroyWindow(hwnd) };
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                paint(hwnd);
                0
            }
            WM_ERASEBKGND => 1,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_TIMER => {
                if wp == TIMER_UPTIME {
                    KillTimer(hwnd, TIMER_UPTIME);
                    read_uptime(hwnd);
                } else {
                    tick(hwnd);
                }
                0
            }
            WM_LBUTTONDOWN => {
                let mut c: POINT = std::mem::zeroed();
                GetCursorPos(&mut c);
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(hwnd, &mut r);
                with(|s| s.drag = Some(Drag { start: c, win: POINT { x: r.left, y: r.top }, moving: false }));
                SetCapture(hwnd);
                0
            }
            WM_MOUSEMOVE => {
                let Some(Some(mut d)) = with(|s| s.drag) else { return 0 };
                let mut c: POINT = std::mem::zeroed();
                GetCursorPos(&mut c);
                let (dx, dy) = (c.x - d.start.x, c.y - d.start.y);
                if !d.moving && (dx.abs() > GetSystemMetrics(SM_CXDRAG) || dy.abs() > GetSystemMetrics(SM_CYDRAG)) {
                    d.moving = true;
                    with(|s| s.drag = Some(d));
                }
                if d.moving {
                    SetWindowPos(hwnd, std::ptr::null_mut(), d.win.x + dx, d.win.y + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                0
            }
            WM_LBUTTONUP => {
                let d = with(|s| s.drag.take()).flatten();
                ReleaseCapture();
                match d {
                    Some(d) if d.moving => {
                        // Keep it fully on a screen, then remember the spot.
                        let mut r: RECT = std::mem::zeroed();
                        GetWindowRect(hwnd, &mut r);
                        place(hwnd, Some(POINT { x: r.left, y: r.bottom }));
                        save_pos(hwnd);
                    }
                    Some(_) => open_dashboard(),
                    None => {}
                }
                0
            }
            WM_CAPTURECHANGED => {
                with(|s| s.drag = None);
                0
            }
            WM_RBUTTONUP => {
                menu(hwnd);
                0
            }
            WM_DPICHANGED => {
                set_dpi((wp & 0xffff) as u32);
                let r = &*(lp as *const RECT);
                SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                place(hwnd, Some(POINT { x: r.left, y: r.bottom }));
                0
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                // Theme switched, taskbar moved or resized, or screens changed.
                with(|s| s.dark = apps::dark_mode());
                place(hwnd, saved_pos());
                0
            }
            WM_DESTROY => {
                with(|s| unsafe {
                    DeleteObject(s.font as HGDIOBJ);
                    DeleteObject(s.font_bold as HGDIOBJ);
                });
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
