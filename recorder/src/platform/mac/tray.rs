//! Menu-bar item, global hotkeys and overlays.
//!
//! ⌃⌥⌘R (or ⌃⌥F12)  start/stop recording (green border on the primary display while recording)
//! ⌃⌥⌘I (or ⌃⌥F11)  show/hide the technical info panel (microphone name and level)
//! ⌃⌥⌘M (or ⌃⌥F10)  switch to the next microphone
//!
//! The state machine (`tick`, `start`, `stop`, ...) mirrors the Windows tray; only the
//! shell around it (NSStatusItem, NSTimer, toast instead of balloons) differs.

use crate::audio::{self, DeviceInfo, Meter};
use crate::config::{self, Settings};
use crate::overlay::{Border, Info, Toast};
use crate::session::{Config, Session};
use crate::{sys, usb};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::NSTimer;
use std::cell::RefCell;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const TOAST_FOR: Duration = Duration::from_secs(4);

struct Ui {
    tray: TrayIcon,
    status: MenuItem,
    toggle: MenuItem,
    quit: MenuItem,
    _hotkeys: GlobalHotKeyManager,
    hk_rec: Vec<u32>,
    hk_info: Vec<u32>,
    hk_mic: Vec<u32>,
}

struct App {
    settings: Settings,
    /// Microphone chosen with ⌃⌥⌘M (device id); beats command line and file.
    mic_sel: Option<String>,
    /// Effective configuration as of the last refresh (for display).
    cfg: Config,
    mic: Option<DeviceInfo>,
    session: Option<Session>,
    /// Drive (or fixed output folder) currently available.
    drive: Option<PathBuf>,
    /// Volume the program itself runs from, when it carries the key file.
    home: Option<PathBuf>,
    rec_root: Option<PathBuf>,
    error_shown: bool,
    border: Option<Border>,
    info: Option<Info>,
    info_pinned: bool,
    info_until: Option<Instant>,
    meter: Option<Meter>,
    toast: Option<Toast>,
    toast_until: Option<Instant>,
    ui: Option<Ui>,
    shown_recording: Option<bool>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn make_icon(rgb: (u8, u8, u8)) -> Option<Icon> {
    const N: usize = 36;
    let mut px = vec![0u8; N * N * 4];
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let a = (c - 4.0 - d).clamp(0.0, 1.0);
            let i = (y * N + x) * 4;
            px[i..i + 4].copy_from_slice(&[rgb.0, rgb.1, rgb.2, (a * 255.0) as u8]);
        }
    }
    Icon::from_rgba(px, N as u32, N as u32).ok()
}

/// Replaces the Windows balloon tip: a toast on screen plus a line on stderr.
fn balloon(app: &mut App, error: bool, text: &str) {
    eprintln!("{}{text}", if error { "error: " } else { "" });
    if let Some(t) = &app.toast {
        t.show(error, text);
        app.toast_until = Some(Instant::now() + TOAST_FOR);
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

fn tray_update(app: &mut App) {
    let recording = app.session.is_some();
    let text = status_text(app);
    if let Some(ui) = &app.ui {
        ui.status.set_text(&text);
        let _ = ui.tray.set_tooltip(Some(&text));
        if app.shown_recording != Some(recording) {
            let _ = ui.tray.set_icon(make_icon(if recording { (220, 30, 30) } else { (140, 140, 140) }));
            ui.toggle.set_text(if recording { "Stop recording  (⌃⌥⌘R)" } else { "Start recording  (⌃⌥⌘R)" });
        }
    }
    if app.shown_recording != Some(recording) {
        app.shown_recording = Some(recording);
        if let Some(b) = &app.border {
            b.show(recording);
        }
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

fn start(app: &mut App) {
    if app.session.is_some() {
        return;
    }
    refresh_cfg(app);
    let dest = destination(app);
    if dest.is_none() && app.cfg.stream.is_none() {
        balloon(app, true, "No key drive found and no stream endpoint: nothing to record to.");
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
            balloon(app, false, &msg);
        }
        Err(e) => balloon(app, true, &format!("Cannot start: {e}")),
    }
    tray_update(app);
}

fn stop(app: &mut App, reason: Option<&str>) {
    if let Some(s) = app.session.take() {
        let res = s.stop();
        match (res, reason) {
            (Err(e), _) => balloon(app, true, &format!("Stopped, but: {e}")),
            (Ok(()), Some(r)) => balloon(app, true, r),
            (Ok(()), None) => balloon(app, false, "Recording stopped"),
        }
    }
    app.rec_root = None;
    tray_update(app);
}

fn toggle(app: &mut App) {
    if app.session.is_some() {
        stop(app, None);
    } else {
        app.drive = find_drive(app);
        start(app);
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

fn tick(app: &mut App) {
    let prev = app.drive.take();
    app.drive = find_drive(app);
    refresh_cfg(app);

    if app.session.is_none() {
        if app.settings.auto && prev.is_none() && app.drive.is_some() {
            start(app);
        }
    } else if app.rec_root.is_some() && app.drive != app.rec_root {
        stop(app, Some("Key drive removed: recording stopped"));
    } else if let Some(err) = app.session.as_ref().and_then(|s| s.file_error()) {
        if !app.error_shown {
            app.error_shown = true;
            balloon(app, true, &format!("File recording failed ({err}). Streaming continues."));
        }
    }
    tray_update(app);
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
    if app.toast_until.is_some_and(|t| t <= Instant::now()) {
        app.toast_until = None;
        if let Some(t) = &app.toast {
            t.hide();
        }
    }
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

fn cycle_mic(app: &mut App) {
    let devs = audio::list_devices().unwrap_or_default();
    if devs.len() < 2 {
        balloon(app, true, "Only one audio input available");
        return;
    }
    let cur = app.mic.as_ref().map(|m| m.id.clone());
    let pos = devs.iter().position(|d| Some(&d.id) == cur.as_ref()).unwrap_or(0);
    let next = &devs[(pos + 1) % devs.len()];
    if let Some(s) = &app.session {
        if let Err(e) = s.set_mic(next.id.clone()) {
            balloon(app, true, &format!("Cannot switch microphone: {e}"));
            return;
        }
    }
    app.mic_sel = Some(next.id.clone());
    app.mic = Some(DeviceInfo { id: next.id.clone(), name: next.name.clone(), is_default: next.is_default });
    app.cfg.mic = next.id.clone();
    app.meter = None; // restarted on the new device by ui_tick
    app.info_until = Some(Instant::now() + Duration::from_secs(4));
    let msg = format!("Microphone: {}", next.name);
    balloon(app, false, &msg);
}

fn quit(app: &mut App) {
    stop(app, None);
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).terminate(None);
    }
}

/// Menu clicks and hotkeys, polled from the fast timer.
fn events(app: &mut App) {
    let Some(ui) = &app.ui else { return };
    let (toggle_id, quit_id) = (ui.toggle.id().clone(), ui.quit.id().clone());
    let (rec, info, mic) = (ui.hk_rec.clone(), ui.hk_info.clone(), ui.hk_mic.clone());
    while let Ok(e) = MenuEvent::receiver().try_recv() {
        if e.id == toggle_id {
            toggle(app);
        } else if e.id == quit_id {
            return quit(app);
        }
    }
    while let Ok(e) = GlobalHotKeyEvent::receiver().try_recv() {
        if e.state != HotKeyState::Pressed {
            continue;
        }
        if rec.contains(&e.id) {
            toggle(app);
        } else if info.contains(&e.id) {
            app.info_pinned = !app.info_pinned;
            app.info_until = None;
        } else if mic.contains(&e.id) {
            cycle_mic(app);
        }
    }
    if sys::ctrl_c() {
        quit(app);
    }
}

/// Menu-bar item and hotkeys need the running NSApplication: built from the main
/// queue once `run` has started.
fn build_ui(app: &mut App) -> Result<(), String> {
    let status = MenuItem::new("Idle", false, None);
    let toggle = MenuItem::new("Start recording  (⌃⌥⌘R)", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[&status, &PredefinedMenuItem::separator(), &toggle, &quit]).map_err(|e| e.to_string())?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Desktop recorder")
        .with_icon(make_icon((140, 140, 140)).ok_or("icon")?)
        .build()
        .map_err(|e| e.to_string())?;

    let hotkeys = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
    let hyper = Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META);
    let classic = Some(Modifiers::CONTROL | Modifiers::ALT);
    let mut failed = Vec::new();
    let mut register = |keys: [(Option<Modifiers>, Code, &'static str); 2]| -> Vec<u32> {
        keys.into_iter()
            .filter_map(|(m, c, name)| {
                let hk = HotKey::new(m, c);
                match hotkeys.register(hk) {
                    Ok(()) => Some(hk.id()),
                    Err(_) => {
                        failed.push(name);
                        None
                    }
                }
            })
            .collect()
    };
    let hk_rec = register([(hyper, Code::KeyR, "⌃⌥⌘R"), (classic, Code::F12, "⌃⌥F12")]);
    let hk_info = register([(hyper, Code::KeyI, "⌃⌥⌘I"), (classic, Code::F11, "⌃⌥F11")]);
    let hk_mic = register([(hyper, Code::KeyM, "⌃⌥⌘M"), (classic, Code::F10, "⌃⌥F10")]);
    app.ui = Some(Ui { tray, status, toggle, quit, _hotkeys: hotkeys, hk_rec, hk_info, hk_mic });
    if !failed.is_empty() {
        balloon(app, true, &format!("Hotkey {} already in use", failed.join(", ")));
    }
    Ok(())
}

fn every(secs: f64, f: fn(&mut App)) {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| {
        with_app(f);
    });
    unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(secs, true, &block) };
}

pub fn run(mut settings: Settings) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("tray mode must run on the main thread")?;

    // One recorder per user session.
    let lock_path = std::env::temp_dir().join("cds-recorder.lock");
    let lock = std::fs::File::create(&lock_path).map_err(|e| format!("{}: {e}", lock_path.display()))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }

    // When started from a stick that carries the key file: that stick is the target
    // and recording starts by itself.
    let home = std::env::current_exe()
        .ok()
        .and_then(|exe| usb::volume_of(&exe))
        .filter(|root| root.join(&settings.key_file).is_file());
    if home.is_some() && settings.out_dir.is_none() {
        settings.auto = true;
    }
    sys::install_ctrl_c();

    let ns_app = NSApplication::sharedApplication(mtm);
    ns_app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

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
        error_shown: false,
        border: Border::new(),
        info: Info::new(),
        info_pinned: false,
        info_until: None,
        meter: None,
        toast: Toast::new(),
        toast_until: None,
        ui: None,
        shown_recording: None,
    };
    APP.with(|a| *a.borrow_mut() = Some(app));

    DispatchQueue::main().exec_async(|| {
        with_app(|app| {
            if let Err(e) = build_ui(app) {
                balloon(app, true, &format!("Menu-bar item unavailable: {e}"));
            }
            tick(app);
        });
    });
    every(1.0, tick);
    every(0.15, |app| {
        events(app);
        ui_tick(app);
    });
    ns_app.run();
    drop(lock);
    Ok(())
}
