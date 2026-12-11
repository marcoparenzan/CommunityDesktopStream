//! Process setup and small OS services (clock, host name, Ctrl+C, App Nap).

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

pub struct Guard;

/// Process-wide setup; keep the returned guard alive until exit.
pub fn init() -> Result<Guard, String> {
    // Opens the window-server connection: ScreenCaptureKit asserts without it in
    // processes that are not (yet) an NSApplication.
    let _ = objc2_core_graphics::CGMainDisplayID();
    Ok(Guard)
}

/// Nothing to do per thread on macOS (kept for parity with COM on Windows).
pub fn thread_init() {}

static CTRL_C: AtomicBool = AtomicBool::new(false);

/// Ctrl+C and SIGTERM.
pub fn install_ctrl_c() {
    let _ = ctrlc::set_handler(|| CTRL_C.store(true, Ordering::SeqCst));
}

pub fn ctrl_c() -> bool {
    CTRL_C.load(Ordering::SeqCst)
}

/// No console to detach from on macOS.
pub fn detach_console() {}

pub fn local_time() -> LocalTime {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut t);
        LocalTime {
            year: (t.tm_year + 1900) as u16,
            month: (t.tm_mon + 1) as u16,
            day: t.tm_mday as u16,
            hour: t.tm_hour as u16,
            minute: t.tm_min as u16,
            second: t.tm_sec as u16,
        }
    }
}

/// The name set in System Settings > General > Sharing, else the host name.
pub fn computer_name() -> Option<String> {
    let scutil = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    scutil.or_else(|| {
        let mut buf = [0u8; 256];
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut _, buf.len()) } == 0;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let s = String::from_utf8_lossy(&buf[..n]);
        let s = s.trim_end_matches(".local");
        (ok && !s.is_empty()).then(|| s.to_string())
    })
}

/// Keeps App Nap and idle sleep away while recording (a menu-bar app with no
/// visible window would otherwise be throttled).
pub struct Activity {
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Activity {
    pub fn begin(reason: &str) -> Activity {
        let info = NSProcessInfo::processInfo();
        let token = info.beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled,
            &NSString::from_str(reason),
        );
        Activity { token }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        unsafe { NSProcessInfo::processInfo().endActivity(&self.token) };
    }
}

// The token is an opaque object; NSProcessInfo is thread-safe.
unsafe impl Send for Activity {}
