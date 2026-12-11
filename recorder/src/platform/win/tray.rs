//! Notification-area (tray) UI, global hotkeys and overlays.
//!
//! Ctrl+Alt+F12  start/stop recording (green border on the primary screen while recording)
//! Ctrl+Alt+F11  show/hide the technical info panel (microphone name and level)
//! Ctrl+Alt+F10  switch to the next microphone

use crate::audio::{self, DeviceInfo, Meter};
use crate::config::{self, Settings};
use crate::overlay::{Border, Info};
use crate::session::{Config, Session};
use crate::usb;
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_F10, VK_F11, VK_F12,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const ID_TOGGLE: usize = 1;
const ID_QUIT: usize = 2;
const TIMER_SLOW: usize = 1;
const TIMER_FAST: usize = 2;
const HK_REC: i32 = 1;
const HK_INFO: i32 = 2;
const HK_MIC: i32 = 3;

struct App {
    settings: Settings,
    /// Microphone chosen with Ctrl+Alt+F10 (device id); beats command line and file.
    mic_sel: Option<String>,
    /// Effective configuration as of the last refresh (for display).
    cfg: Config,
    mic: Option<DeviceInfo>,
    session: Option<Session>,
    /// Drive (or fixed output folder) currently available.
    drive: Option<PathBuf>,
    /// Drive the exe itself runs from, when it carries the key file.
    home: Option<PathBuf>,
    rec_root: Option<PathBuf>,
    icon_idle: HICON,
    icon_rec: HICON,
    taskbar_created: u32,
    error_shown: bool,
    border: Option<Border>,
    info: Option<Info>,
    info_pinned: bool,
    info_until: Option<Instant>,
    meter: Option<Meter>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn make_icon(rgb: (u8, u8, u8)) -> HICON {
    const N: usize = 32;
    let mut px = vec![0u8; N * N * 4];
    for y in 0..N {
        for x in 0..N {
            let d = (((x as f32 - 15.5).powi(2)) + ((y as f32 - 15.5).powi(2))).sqrt();
            let a = (15.5 - d).clamp(0.0, 1.0);
            let i = (y * N + x) * 4;
            px[i] = rgb.2;
            px[i + 1] = rgb.1;
            px[i + 2] = rgb.0;
            px[i + 3] = (a * 255.0) as u8;
        }
    }
    let mask = vec![0u8; N * N / 8];
    unsafe {
        let color = CreateBitmap(N as i32, N as i32, 1, 32, Some(px.as_ptr() as *const _));
        let m = CreateBitmap(N as i32, N as i32, 1, 1, Some(mask.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: m, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(m.into());
        icon
    }
}

fn copy_wide<const L: usize>(dst: &mut [u16; L], s: &str) {
    let mut n = 0;
    for (i, c) in s.encode_utf16().take(L - 1).enumerate() {
        dst[i] = c;
        n = i + 1;
    }
    dst[n] = 0;
}

fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn tray_add(hwnd: HWND, app: &App) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    n.uCallbackMessage = WM_TRAY;
    n.hIcon = app.icon_idle;
    copy_wide(&mut n.szTip, "Desktop recorder");
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &n);
    }
}

fn tray_update(hwnd: HWND, app: &App) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_ICON | NIF_TIP;
    n.hIcon = if app.session.is_some() { app.icon_rec } else { app.icon_idle };
    copy_wide(&mut n.szTip, &status_text(app));
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
    }
    if let Some(b) = &app.border {
        b.show(app.session.is_some());
    }
}

fn balloon(hwnd: HWND, error: bool, text: &str) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_INFO;
    n.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
    copy_wide(&mut n.szInfoTitle, "Desktop recorder");
    copy_wide(&mut n.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
    }
}

fn status_text(app: &App) -> String {
    match &app.session {
        Some(s) => {
            let mut t = String::from("REC");
            match &s.file {
                Some(f) => t += &format!(" -> {}", f.display()),
                None => t += " (stream only)",
            }
            match s.net_connected() {
                Some(true) => t += " | stream: connected",
                Some(false) => t += " | stream: connecting...",
                None => {}
            }
            if s.file_error().is_some() {
                t += " | FILE ERROR";
            }
            t
        }
        None => match &app.drive {
            Some(d) => format!("Idle | drive {}", d.display()),
            None => "Idle | no key drive".to_string(),
        },
    }
}

/// Configuration for the next session: command line > key file on the drive > defaults.
fn cfg_now(app: &App) -> Config {
    let file = match (&app.settings.out_dir, &app.drive) {
        (None, Some(d)) => Some(config::load(&d.join(&app.settings.key_file))),
        _ => None,
    };
    let mut c = app.settings.effective(file.as_ref());
    if let Some(m) = &app.mic_sel {
        c.mic = m.clone();
    }
    c
}

fn refresh_cfg(app: &mut App) {
    app.cfg = cfg_now(app);
    if app.mic.is_none() || app.mic.as_ref().map(|m| m.id.as_str()) != Some(app.cfg.mic.as_str()) {
        app.mic = audio::resolve_device(&app.cfg.mic).ok();
    }
}

fn destination(app: &App) -> Option<PathBuf> {
    match (&app.settings.out_dir, &app.drive) {
        (Some(d), _) => Some(d.clone()),
        (None, Some(root)) => Some(root.join("Recordings")),
        _ => None,
    }
}

fn start(hwnd: HWND, app: &mut App) {
    if app.session.is_some() {
        return;
    }
    refresh_cfg(app);
    let dest = destination(app);
    if dest.is_none() && app.cfg.stream.is_none() {
        balloon(hwnd, true, "No key drive found and no stream endpoint: nothing to record to.");
        return;
    }
    match Session::start(&app.cfg, dest) {
        Ok(s) => {
            app.rec_root = app.drive.clone();
            app.error_shown = false;
            let msg = match &s.file {
                Some(f) => format!("Recording to {}", f.display()),
                None => "No key drive: streaming only".to_string(),
            };
            app.session = Some(s);
            balloon(hwnd, false, &msg);
        }
        Err(e) => balloon(hwnd, true, &format!("Cannot start: {e}")),
    }
    tray_update(hwnd, app);
}

fn stop(hwnd: HWND, app: &mut App, reason: Option<&str>) {
    if let Some(s) = app.session.take() {
        let res = s.stop();
        match (res, reason) {
            (Err(e), _) => balloon(hwnd, true, &format!("Stopped, but: {e}")),
            (Ok(()), Some(r)) => balloon(hwnd, true, r),
            (Ok(()), None) => balloon(hwnd, false, "Recording stopped"),
        }
    }
    app.rec_root = None;
    tray_update(hwnd, app);
}

fn toggle(hwnd: HWND, app: &mut App) {
    if app.session.is_some() {
        stop(hwnd, app, None);
    } else {
        app.drive = find_drive(app);
        start(hwnd, app);
    }
}

fn find_drive(app: &App) -> Option<PathBuf> {
    if let Some(d) = &app.settings.out_dir {
        return Some(d.clone());
    }
    if let Some(h) = &app.home {
        if h.join(&app.settings.key_file).is_file() {
            return Some(h.clone());
        }
    }
    usb::find_key_drive(&app.settings.key_file)
}

fn tick(hwnd: HWND, app: &mut App) {
    let prev = app.drive.take();
    app.drive = find_drive(app);
    refresh_cfg(app);

    if app.session.is_none() {
        if app.settings.auto && prev.is_none() && app.drive.is_some() {
            start(hwnd, app);
        }
    } else if app.rec_root.is_some() && app.drive != app.rec_root {
        stop(hwnd, app, Some("Key drive removed: recording stopped"));
    } else if let Some(err) = app.session.as_ref().and_then(|s| s.file_error()) {
        if !app.error_shown {
            app.error_shown = true;
            balloon(hwnd, true, &format!("File recording failed ({err}). Streaming continues."));
        }
    }
    tray_update(hwnd, app);
}

fn shorten(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.to_string()
    } else {
        format!("...{}", s.chars().skip(n - (max - 3)).collect::<String>())
    }
}

/// Fast timer: overlay visibility, meter lifetime and panel contents.
fn ui_tick(app: &mut App) {
    let timed = app.info_until.is_some_and(|t| t > Instant::now());
    if !timed {
        app.info_until = None;
    }
    let want = app.info_pinned || timed;
    if let Some(info) = app.info.as_mut() {
        if info.visible() != want {
            info.show(want);
        }
    }
    if !want {
        app.meter = None;
        return;
    }
    if app.meter.is_none() {
        if let Some(m) = &app.mic {
            app.meter = Some(Meter::start(m.id.clone()));
        }
    }
    let level = app.meter.as_ref().map(|m| m.level()).unwrap_or(0.0);
    let db = if level > 0.0001 { 20.0 * level.log10() } else { -60.0 };
    let mut l = Vec::new();
    match &app.session {
        Some(s) => {
            let e = s.started.elapsed().as_secs();
            l.push(format!("STATE   REC {:02}:{:02}:{:02}", e / 3600, e / 60 % 60, e % 60));
            l.push(format!("SCREEN  {}x{} @ {} fps  monitor {}", s.width, s.height, s.fps, app.cfg.monitor));
            l.push(format!("FILE    {}", s.file.as_ref().map_or("(stream only)".into(), |f| shorten(&f.display().to_string(), 52))));
            l.push(format!(
                "STREAM  {} {}",
                app.cfg.stream.as_deref().unwrap_or("off"),
                match s.net_connected() {
                    Some(true) => "connected",
                    Some(false) => "connecting...",
                    None => "",
                }
            ));
        }
        None => {
            l.push("STATE   IDLE".into());
            l.push(format!("SCREEN  monitor {} @ {} fps", app.cfg.monitor, app.cfg.fps));
            l.push(format!(
                "DRIVE   {}",
                app.drive.as_ref().map_or("none".into(), |d| d.display().to_string())
            ));
            l.push(format!("STREAM  {}", app.cfg.stream.as_deref().unwrap_or("off")));
        }
    }
    l.push(format!("MIC     {}", shorten(app.mic.as_ref().map_or("(none)", |m| m.name.as_str()), 52)));
    l.push(format!("LEVEL   {:>4.0} dB", db));
    if let Some(info) = &app.info {
        info.update(l, level);
    }
}

fn cycle_mic(hwnd: HWND, app: &mut App) {
    let devs = audio::list_devices().unwrap_or_default();
    if devs.len() < 2 {
        balloon(hwnd, true, "Only one audio input available");
        return;
    }
    let cur = app.mic.as_ref().map(|m| m.id.clone());
    let pos = devs.iter().position(|d| Some(&d.id) == cur.as_ref()).unwrap_or(0);
    let next = &devs[(pos + 1) % devs.len()];
    if let Some(s) = &app.session {
        if let Err(e) = s.set_mic(next.id.clone()) {
            balloon(hwnd, true, &format!("Cannot switch microphone: {e}"));
            return;
        }
    }
    app.mic_sel = Some(next.id.clone());
    app.mic = Some(DeviceInfo { id: next.id.clone(), name: next.name.clone(), is_default: next.is_default });
    app.cfg.mic = next.id.clone();
    app.meter = None; // restarted on the new device by ui_tick
    app.info_until = Some(Instant::now() + Duration::from_secs(4));
    balloon(hwnd, false, &format!("Microphone: {}", next.name));
}

fn show_menu(hwnd: HWND) {
    let (recording, label) = APP
        .with(|a| a.borrow().as_ref().map(|app| (app.session.is_some(), status_text(app))))
        .unwrap_or((false, String::new()));
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let wl: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(wl.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let toggle = if recording { w!("Stop recording\tCtrl+Alt+F12") } else { w!("Start recording\tCtrl+Alt+F12") };
        let _ = AppendMenuW(menu, MF_STRING, ID_TOGGLE, toggle);
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lp.0 & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            match wp.0 & 0xFFFF {
                ID_TOGGLE => {
                    with_app(|app| toggle(hwnd, app));
                }
                ID_QUIT => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            with_app(|app| match wp.0 as i32 {
                HK_REC => toggle(hwnd, app),
                HK_INFO => {
                    app.info_pinned = !app.info_pinned;
                    app.info_until = None;
                }
                HK_MIC => cycle_mic(hwnd, app),
                _ => {}
            });
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_SLOW => {
                    with_app(|app| tick(hwnd, app));
                }
                TIMER_FAST => {
                    with_app(ui_tick);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|app| {
                stop(hwnd, app, None);
                app.border = None;
            });
            let n = nid(hwnd);
            let _ = Shell_NotifyIconW(NIM_DELETE, &n);
            PostQuitMessage(0);
            LRESULT(0)
        }
        m => {
            let created = with_app(|a| a.taskbar_created).unwrap_or(0);
            if created != 0 && m == created {
                // Explorer restarted: put the icon back.
                with_app(|app| {
                    tray_add(hwnd, app);
                    tray_update(hwnd, app);
                });
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, m, wp, lp)
        }
    }
}

pub fn run(mut settings: Settings) -> Result<(), String> {
    unsafe {
        // One recorder per user session.
        let _single = CreateMutexW(None, true, w!("Local\\CdsRecorderSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }

        // When started from a stick that carries the key file: that stick is the target
        // and recording starts by itself.
        let home = std::env::current_exe().ok().and_then(|exe| {
            let mut c = exe.components();
            let root: PathBuf = c.next().into_iter().chain(c.next()).collect();
            root.join(&settings.key_file).is_file().then_some(root)
        });
        if home.is_some() && settings.out_dir.is_none() {
            settings.auto = true;
        }

        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = w!("CdsRecorderTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err("RegisterClassW failed".into());
        }
        let cfg = settings.effective(None);
        let app = App {
            settings,
            mic_sel: None,
            cfg,
            mic: None,
            session: None,
            drive: None,
            home,
            rec_root: None,
            icon_idle: make_icon((140, 140, 140)),
            icon_rec: make_icon((220, 30, 30)),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            error_shown: false,
            border: Border::new(),
            info: Info::new(),
            info_pinned: false,
            info_until: None,
            meter: None,
        };
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Desktop recorder"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        tray_add(hwnd, &app);
        APP.with(|a| *a.borrow_mut() = Some(app));

        let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let mut failed = Vec::new();
        for (id, vk, name) in [(HK_REC, VK_F12, "F12"), (HK_INFO, VK_F11, "F11"), (HK_MIC, VK_F10, "F10")] {
            if RegisterHotKey(Some(hwnd), id, mods, vk.0 as u32).is_err() {
                failed.push(name);
            }
        }
        if !failed.is_empty() {
            with_app(|_| balloon(hwnd, true, &format!("Hotkey Ctrl+Alt+{} already in use", failed.join(", "))));
        }

        with_app(|app| tick(hwnd, app));
        SetTimer(Some(hwnd), TIMER_SLOW, 1000, None);
        SetTimer(Some(hwnd), TIMER_FAST, 150, None);

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    Ok(())
}
