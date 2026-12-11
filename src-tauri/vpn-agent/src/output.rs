//! The agent's one channel to the app: what used to be standard output.
//!
//! Standard output carries the protocol, so nothing else may write to it. The
//! OpenVPN core is third-party C++ that logs through a callback today, but a
//! compile flag or a future release could make it print, and one stray line
//! would desynchronise the app. So the first thing the agent does is take
//! standard output for itself: the protocol keeps a duplicate of it, and the
//! descriptor everything else writes to is pointed at standard error.

use huginndb_vpn_protocol::{write_line, Event, Level, VpnState};
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex};

/// Writes protocol events. Cheap to clone; every clone writes whole lines, so
/// events from different threads never interleave.
#[derive(Clone)]
pub struct Output(Arc<Mutex<File>>);

impl Output {
    /// Take standard output for the protocol and send everything else that
    /// would have gone there to standard error. Call once, first thing.
    pub fn take_stdout() -> io::Result<Self> {
        // SAFETY: plain descriptor calls on the process's own standard streams,
        // made before any other thread exists.
        let file = unsafe {
            let protocol = libc::dup(1);
            if protocol < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(2, 1) < 0 {
                return Err(io::Error::last_os_error());
            }
            file_from_fd(protocol)
        };
        Ok(Self(Arc::new(Mutex::new(file))))
    }

    pub fn emit(&self, event: &Event) {
        let mut file = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // If the app has gone, standard input closes too and the agent shuts
        // down; there is nobody left to report a failed write to.
        let _ = write_line(&mut *file, event);
    }

    pub fn state(&self, state: VpnState) {
        self.emit(&Event::State { state });
    }

    pub fn log(&self, level: Level, text: impl Into<String>) {
        self.emit(&Event::Log {
            level,
            text: text.into(),
        });
    }
}

#[cfg(unix)]
unsafe fn file_from_fd(fd: libc::c_int) -> File {
    use std::os::fd::FromRawFd;
    File::from_raw_fd(fd)
}

#[cfg(windows)]
unsafe fn file_from_fd(fd: libc::c_int) -> File {
    use std::os::windows::io::FromRawHandle;
    // The CRT descriptor keeps owning the handle; it is never closed through
    // the CRT, so the `File` is its only closer.
    File::from_raw_handle(libc::get_osfhandle(fd) as _)
}
