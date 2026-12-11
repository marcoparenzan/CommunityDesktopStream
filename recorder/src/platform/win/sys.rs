//! Process setup and small OS services (COM, Media Foundation, console, clock).

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Console::{FreeConsole, GetConsoleProcessList, SetConsoleCtrlHandler};
use windows::Win32::System::SystemInformation::GetLocalTime;

pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// Process-wide setup; keep the returned guard alive until exit.
pub fn init() -> Result<super::encoder::MfRuntime, String> {
    unsafe {
        // Desktop Duplication needs a DPI-aware process on some setups.
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    thread_init();
    super::encoder::MfRuntime::start().map_err(|e| format!("Media Foundation not available: {e}"))
}

/// Per-thread setup for threads that use COM.
pub fn thread_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

static CTRL_C: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(_: u32) -> windows::core::BOOL {
    CTRL_C.store(true, Ordering::SeqCst);
    true.into()
}

pub fn install_ctrl_c() {
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }
}

pub fn ctrl_c() -> bool {
    CTRL_C.load(Ordering::SeqCst)
}

/// Tray mode: drop the console if it was created just for us (double-click).
pub fn detach_console() {
    unsafe {
        let mut pids = [0u32; 2];
        if GetConsoleProcessList(&mut pids) == 1 {
            let _ = FreeConsole();
        }
    }
}

pub fn local_time() -> LocalTime {
    let t = unsafe { GetLocalTime() };
    LocalTime { year: t.wYear, month: t.wMonth, day: t.wDay, hour: t.wHour, minute: t.wMinute, second: t.wSecond }
}

pub fn computer_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}
