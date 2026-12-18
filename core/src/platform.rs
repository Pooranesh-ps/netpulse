//! OS integration: sleeping between checks without polling, waking early on
//! network changes or a stop request, and single-instance protection.
//!
//! Windows: the main thread blocks in `WaitForMultipleObjects` on two
//! events. The OS sets the "network changed" event from its IP Helper
//! notifications (`NotifyIpInterfaceChange`, `NotifyRouteChange2`), and the
//! "stop" event is set by Ctrl+C / logoff / `netpulse-core stop`. The
//! "flush" event is set by the dashboard so recent checks are saved before it
//! reads the history. No thread of ours is ever spinning: between checks the
//! process uses no CPU.





#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Timeout,
    #[cfg_attr(not(windows), allow(dead_code))] // no change notifications on the dev platform
    NetworkChange,
    /// Someone (the dashboard) wants buffered checks written to disk now.
    #[cfg_attr(not(windows), allow(dead_code))]
    Flush,
    Stop,
}

pub use sys::{is_running, request_flush, request_stop_of_running_instance, Instance, Waiter};

#[cfg(windows)]
mod sys {
    use super::Wake;
    use std::io;
    use std::path::Path;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        CancelMibChangeNotify2, NotifyIpInterfaceChange, NotifyRouteChange2, MIB_IPFORWARD_ROW2,
        MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, SetEvent, WaitForMultipleObjects,
        WaitForSingleObject, EVENT_MODIFY_STATE,
    };

    // `Local\` = this logon session only. The default security descriptor
    // (from our own token) means other users cannot open these objects.
    const STOP_EVENT: &str = "Local\\NetPulseCore.Stop";
    const INSTANCE_MUTEX: &str = "Local\\NetPulseCore.Instance";
    const FLUSH_EVENT: &str = "Local\\NetPulseCore.Flush";
    const SYNCHRONIZE: u32 = 0x0010_0000;

    static STOP: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
    static DONE: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub struct Instance {
        mutex: HANDLE,
    }

    impl Instance {
        /// `Ok(None)` if another NetPulse Core is already running for this user.
        pub fn acquire(_data_dir: &Path) -> io::Result<Option<Instance>> {
            let name = wide(INSTANCE_MUTEX);
            let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe { CloseHandle(h) };
                return Ok(None);
            }
            Ok(Some(Instance { mutex: h }))
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.mutex) };
        }
    }

    pub struct Waiter {
        stop: HANDLE,
        net: HANDLE,
        flush: HANDLE,
        done: HANDLE,
        notify: Vec<HANDLE>,
    }

    unsafe extern "system" fn on_iface(ctx: *const core::ffi::c_void, _: *const MIB_IPINTERFACE_ROW, _: MIB_NOTIFICATION_TYPE) {
        SetEvent(ctx as HANDLE);
    }
    unsafe extern "system" fn on_route(ctx: *const core::ffi::c_void, _: *const MIB_IPFORWARD_ROW2, _: MIB_NOTIFICATION_TYPE) {
        SetEvent(ctx as HANDLE);
    }
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> windows_sys::core::BOOL {
        let stop = STOP.load(Ordering::SeqCst);
        if stop.is_null() {
            return 0;
        }
        SetEvent(stop);
        // For close/logoff/shutdown Windows ends the process when we return;
        // give the main loop up to 4 s to flush the database first.
        let done = DONE.load(Ordering::SeqCst);
        if !done.is_null() {
            WaitForSingleObject(done, 4000);
        }
        1
    }

    impl Waiter {
        pub fn new() -> io::Result<Waiter> {
            let name = wide(STOP_EVENT);
            let stop = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
            let net = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            let done = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            let flush_name = wide(FLUSH_EVENT);
            let flush = unsafe { CreateEventW(std::ptr::null(), 0, 0, flush_name.as_ptr()) };
            if stop.is_null() || net.is_null() || done.is_null() || flush.is_null() {
                return Err(io::Error::last_os_error());
            }
            STOP.store(stop, Ordering::SeqCst);
            DONE.store(done, Ordering::SeqCst);
            unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };

            let mut notify = Vec::new();
            let mut h: HANDLE = std::ptr::null_mut();
            if unsafe { NotifyIpInterfaceChange(AF_UNSPEC, Some(on_iface), net as _, false, &mut h) } == 0 {
                notify.push(h);
            } else {
                crate::warn!("interface change notifications unavailable; relying on timed checks");
            }
            let mut h: HANDLE = std::ptr::null_mut();
            if unsafe { NotifyRouteChange2(AF_INET, Some(on_route), net as _, false, &mut h) } == 0 {
                notify.push(h);
            }
            Ok(Waiter { stop, net, flush, done, notify })
        }

        pub fn wait(&self, timeout: Duration) -> Wake {
            let handles = [self.stop, self.net, self.flush];
            let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
            let r = unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, ms) };
            match r {
                x if x == WAIT_OBJECT_0 => Wake::Stop,
                x if x == WAIT_OBJECT_0 + 1 => Wake::NetworkChange,
                x if x == WAIT_OBJECT_0 + 2 => Wake::Flush,
                WAIT_TIMEOUT => Wake::Timeout,
                _ => {
                    // Should not happen; avoid a hot loop if it ever does.
                    std::thread::sleep(timeout.min(Duration::from_secs(5)));
                    Wake::Timeout
                }
            }
        }

        /// Tell a pending console-close handler that state is saved.
        pub fn finished(&self) {
            unsafe { SetEvent(self.done) };
        }
    }

    impl Drop for Waiter {
        fn drop(&mut self) {
            for h in self.notify.drain(..) {
                unsafe { CancelMibChangeNotify2(h) };
            }
            STOP.store(std::ptr::null_mut(), Ordering::SeqCst);
            DONE.store(std::ptr::null_mut(), Ordering::SeqCst);
            unsafe {
                CloseHandle(self.net);
                CloseHandle(self.stop);
                CloseHandle(self.flush);
                CloseHandle(self.done);
            }
        }
    }

    /// `Ok(true)` if a running instance was signalled.
    pub fn request_stop_of_running_instance(_data_dir: &Path) -> io::Result<bool> {
        let name = wide(STOP_EVENT);
        let h = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if h.is_null() {
            return Ok(false);
        }
        unsafe {
            SetEvent(h);
            CloseHandle(h);
        }
        Ok(true)
    }

    fn signal(name: &str) -> bool {
        let name = wide(name);
        let h = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if h.is_null() {
            return false;
        }
        unsafe {
            SetEvent(h);
            CloseHandle(h);
        }
        true
    }

    /// Ask the running NetPulse Core to write buffered checks now.
    /// `false` if it is not running.
    pub fn request_flush(_data_dir: &Path) -> bool {
        signal(FLUSH_EVENT)
    }

    /// Whether NetPulse Core is running for this user.
    pub fn is_running(_data_dir: &Path) -> bool {
        let name = wide(INSTANCE_MUTEX);
        let h = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
        if h.is_null() {
            return false;
        }
        unsafe { CloseHandle(h) };
        true
    }
}

#[cfg(unix)]
mod sys {
    //! Development/test platform. SIGINT/SIGTERM are blocked and collected
    //! with `sigtimedwait`, which doubles as the sleep between checks.
    use super::Wake;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct Instance {
        _lock: File,
        pid_path: PathBuf,
    }

    impl Instance {
        pub fn acquire(data_dir: &Path) -> io::Result<Option<Instance>> {
            let pid_path = data_dir.join("netpulse-core.pid");
            let mut f = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&pid_path)?;
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Ok(None);
            }
            f.set_len(0)?;
            write!(f, "{}", std::process::id())?;
            f.flush()?;
            Ok(Some(Instance { _lock: f, pid_path }))
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.pid_path);
        }
    }

    pub struct Waiter {
        set: libc::sigset_t,
    }

    impl Waiter {
        pub fn new() -> io::Result<Waiter> {
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGINT);
                libc::sigaddset(&mut set, libc::SIGTERM);
                if libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Waiter { set })
            }
        }

        pub fn wait(&self, timeout: Duration) -> Wake {
            let ts = libc::timespec {
                tv_sec: timeout.as_secs() as libc::time_t,
                tv_nsec: timeout.subsec_nanos() as _,
            };
            let r = unsafe { libc::sigtimedwait(&self.set, std::ptr::null_mut(), &ts) };
            if r > 0 { Wake::Stop } else { Wake::Timeout }
        }

        pub fn finished(&self) {}
    }

    pub fn request_stop_of_running_instance(data_dir: &Path) -> io::Result<bool> {
        let mut s = String::new();
        match File::open(data_dir.join("netpulse-core.pid")) {
            Ok(mut f) => f.read_to_string(&mut s)?,
            Err(_) => return Ok(false),
        };
        let Ok(pid) = s.trim().parse::<i32>() else { return Ok(false) };
        Ok(unsafe { libc::kill(pid, libc::SIGTERM) } == 0)
    }

    /// Not supported on the development platform: the engine writes on its
    /// own schedule. Returns whether it is running.
    pub fn request_flush(data_dir: &Path) -> bool {
        is_running(data_dir)
    }

    pub fn is_running(data_dir: &Path) -> bool {
        let Ok(f) = File::open(data_dir.join("netpulse-core.pid")) else { return false };
        // The engine holds an exclusive lock for as long as it runs.
        let free = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0;
        if free {
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        }
        !free
    }
}

