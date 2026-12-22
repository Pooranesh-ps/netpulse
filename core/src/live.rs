//! The result of the latest check, shared in memory between NetPulse Core and
//! the corner widget.
//!
//! Checks are written to the database in batches (every 10 minutes), so the
//! database alone cannot tell the widget what is happening right now. Instead
//! the Core copies a few numbers into a small named shared memory block
//! (`Local\NetPulseCore.Live`, so only the same user's session can open it)
//! after every check. Nothing touches the disk, and reading it costs the
//! widget a few memory loads.
//!
//! A sequence counter guards against reading half an update: the writer makes
//! it odd while writing and even when done; the reader retries if it changed.

use crate::monitor::{Sample, Verdict};

/// What the widget needs from the latest check.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Live {
    /// When the check ran (Unix seconds).
    pub ts: i64,
    pub state: State,
    /// Average round trip in ms, if anything answered a ping.
    pub latency_ms: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Healthy,
    Degraded,
    Offline,
}

impl Live {
    pub fn from_sample(s: &Sample) -> Live {
        let state = match s.verdict {
            Verdict::Healthy => State::Healthy,
            Verdict::Degraded(_) => State::Degraded,
            Verdict::Offline(_) => State::Offline,
        };
        Live { ts: s.ts, state, latency_ms: s.latency_ms.map(|l| l as f32) }
    }
}

/// Memory layout of the shared block (C layout, 24 bytes). Only the Windows
/// build shares it; the development build uses it in tests.
#[cfg_attr(not(windows), allow(dead_code))]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Block {
    seq: u32,
    /// 0 = no check yet, 1 healthy, 2 degraded, 3 offline.
    state: u32,
    ts: i64,
    /// NaN when there is no latency.
    latency_ms: f32,
    _pad: u32,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn encode(l: &Live) -> Block {
    Block {
        seq: 0,
        state: match l.state {
            State::Healthy => 1,
            State::Degraded => 2,
            State::Offline => 3,
        },
        ts: l.ts,
        latency_ms: l.latency_ms.unwrap_or(f32::NAN),
        _pad: 0,
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn decode(b: &Block) -> Option<Live> {
    let state = match b.state {
        1 => State::Healthy,
        2 => State::Degraded,
        3 => State::Offline,
        _ => return None,
    };
    let latency_ms = (b.latency_ms.is_finite() && b.latency_ms >= 0.0).then_some(b.latency_ms);
    Some(Live { ts: b.ts, state, latency_ms })
}

pub use sys::Shared;

#[cfg(windows)]
mod sys {
    use super::{decode, encode, Block, Live};
    use std::sync::atomic::{fence, AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
        MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    };

    const NAME: &str = "Local\\NetPulseCore.Live";

    /// A view of the shared block. Both sides create it if it does not exist
    /// yet, so the widget and the Core can start in either order.
    pub struct Shared {
        map: HANDLE,
        view: *mut Block,
    }

    // The view is only touched through volatile reads/writes plus the
    // sequence counter, so moving it between threads is fine.
    unsafe impl Send for Shared {}

    impl Shared {
        pub fn open(write: bool) -> Option<Shared> {
            let name: Vec<u16> = NAME.encode_utf16().chain(Some(0)).collect();
            let size = std::mem::size_of::<Block>() as u32;
            unsafe {
                let map = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, size, name.as_ptr());
                if map.is_null() {
                    return None;
                }
                let access = if write { FILE_MAP_WRITE } else { FILE_MAP_READ };
                let view = MapViewOfFile(map, access, 0, 0, size as usize).Value as *mut Block;
                if view.is_null() {
                    CloseHandle(map);
                    return None;
                }
                Some(Shared { map, view })
            }
        }

        fn seq(&self) -> &AtomicU32 {
            // `seq` is the first field and 4-byte aligned in a page-aligned view.
            unsafe { &*(self.view as *const AtomicU32) }
        }

        pub fn publish(&self, l: &Live) {
            let b = encode(l);
            let seq = self.seq();
            let s = seq.load(Ordering::Relaxed).wrapping_add(1) | 1; // odd: writing
            seq.store(s, Ordering::Relaxed);
            fence(Ordering::Release);
            unsafe {
                std::ptr::addr_of_mut!((*self.view).state).write_volatile(b.state);
                std::ptr::addr_of_mut!((*self.view).ts).write_volatile(b.ts);
                std::ptr::addr_of_mut!((*self.view).latency_ms).write_volatile(b.latency_ms);
            }
            seq.store(s.wrapping_add(1), Ordering::Release); // even: done
        }

        pub fn read(&self) -> Option<Live> {
            for _ in 0..8 {
                let before = self.seq().load(Ordering::Acquire);
                if before & 1 == 1 {
                    std::thread::yield_now();
                    continue;
                }
                let b = unsafe {
                    Block {
                        seq: before,
                        state: std::ptr::addr_of!((*self.view).state).read_volatile(),
                        ts: std::ptr::addr_of!((*self.view).ts).read_volatile(),
                        latency_ms: std::ptr::addr_of!((*self.view).latency_ms).read_volatile(),
                        _pad: 0,
                    }
                };
                fence(Ordering::Acquire);
                if self.seq().load(Ordering::Relaxed) == before {
                    return decode(&b);
                }
            }
            None
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.cast() });
                CloseHandle(self.map);
            }
        }
    }
}

#[cfg(unix)]
mod sys {
    //! Development platform: there is no widget, so this does nothing.
    use super::Live;

    pub struct Shared;

    impl Shared {
        pub fn open(_write: bool) -> Option<Shared> {
            Some(Shared)
        }
        pub fn publish(&self, _l: &Live) {}
        pub fn read(&self) -> Option<Live> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let l = Live { ts: 1_766_000_000, state: State::Degraded, latency_ms: Some(23.5) };
        assert_eq!(decode(&encode(&l)), Some(l));
        let n = Live { ts: 5, state: State::Offline, latency_ms: None };
        assert_eq!(decode(&encode(&n)), Some(n));
        assert_eq!(decode(&Block::default()), None);
    }
}
