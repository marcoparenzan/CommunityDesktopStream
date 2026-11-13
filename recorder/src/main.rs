//! Desktop + microphone recorder: saves MP4 on a key-marked USB drive and streams
//! to a TCP viewer at the same time. Lives in the system tray.

mod audio;
mod config;
mod overlay;
mod encoder;
mod net;
mod session;
mod tray;
mod usb;
mod video;

use clap::{Args, Parser, Subcommand};
use config::Settings;
use session::Session;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Console::{
    FreeConsole, GetConsoleProcessList, SetConsoleCtrlHandler,
};

#[derive(Parser)]
#[command(name = "recorder", version, about = "Screen + microphone recorder with USB-key drive and TCP streaming")]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    run: RunArgs,
}

#[derive(Subcommand)]
enum Cmd {
    /// List audio inputs, monitors and drives
    List {
        /// Key file name used to mark the recording drive
        #[arg(long, default_value = "recorder.key")]
        key_file: String,
    },
    /// Run (this is also the default when no command is given)
    Run(RunArgs),
}

#[derive(Args, Clone)]
struct RunArgs {
    /// Audio input: "default", "none", an index from `list`, or part of its name
    #[arg(long)]
    mic: Option<String>,
    /// Stream to this TCP endpoint, e.g. 192.168.1.10:7000
    #[arg(long)]
    stream: Option<String>,
    /// Name shown by the viewer (default: computer name)
    #[arg(long)]
    name: Option<String>,
    /// Monitor index from `list` (default: the primary monitor)
    #[arg(long)]
    monitor: Option<usize>,
    /// Frames per second of the saved video
    #[arg(long)]
    fps: Option<u32>,
    /// File (in the drive root) that identifies the recording drive
    #[arg(long, default_value = "recorder.key")]
    key_file: String,
    /// Record into this folder instead of looking for the key drive
    #[arg(long)]
    out: Option<PathBuf>,
    /// Start recording automatically when the key drive appears
    #[arg(long)]
    auto: bool,
    /// No tray icon: record immediately, stop with Ctrl+C (or --duration)
    #[arg(long)]
    no_tray: bool,
    /// With --no-tray: stop after this many seconds
    #[arg(long)]
    duration: Option<u64>,
}

fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn list(key_file: &str) {
    println!("Audio inputs (use --mic <index|name>):");
    match audio::list_devices() {
        Ok(d) if d.is_empty() => println!("  (none)"),
        Ok(d) => {
            for (i, x) in d.iter().enumerate() {
                println!("  [{i}] {}{}", x.name, if x.is_default { "  (default)" } else { "" });
            }
        }
        Err(e) => println!("  error: {e}"),
    }
    println!("\nMonitors (use --monitor <index>):");
    match video::list_monitors() {
        Ok(m) => {
            for x in m {
                println!("  [{}] {} {}x{}{}", x.index, x.name, x.width, x.height, if x.index == video::primary_index() { "  (primary)" } else { "" });
            }
        }
        Err(e) => println!("  error: {e}"),
    }
    println!("\nDrives (key file '{key_file}' marks the recording drive):");
    for d in usb::list_drives(key_file) {
        println!(
            "  {} {:<9} {}{}",
            d.root.display(),
            d.kind,
            d.label,
            if d.has_key { "   <-- KEY FOUND" } else { "" }
        );
    }
}

static CTRL_C: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(_: u32) -> windows::core::BOOL {
    CTRL_C.store(true, Ordering::SeqCst);
    true.into()
}

fn settings_from(a: &RunArgs) -> Settings {
    Settings {
        mic: a.mic.clone(),
        stream: a.stream.clone(),
        name: a.name.clone(),
        monitor: a.monitor,
        fps: a.fps,
        key_file: a.key_file.clone(),
        out_dir: a.out.clone(),
        auto: a.auto,
    }
}
fn run_headless(a: &RunArgs) -> Result<(), String> {
    let st = settings_from(a);
    let drive = match &st.out_dir {
        Some(d) => Some(d.clone()),
        None => usb::find_key_drive(&st.key_file),
    };
    let file = match (&st.out_dir, &drive) {
        (None, Some(d)) => Some(config::load(&d.join(&st.key_file))),
        _ => None,
    };
    let cfg = st.effective(file.as_ref());
    let dest = match (&st.out_dir, &drive) {
        (Some(d), _) => Some(d.clone()),
        (None, Some(r)) => Some(r.join("Recordings")),
        _ => None,
    };
    if dest.is_none() && cfg.stream.is_none() {
        return Err(format!(
            "no drive with '{}' found and no --stream: nothing to record to",
            cfg.key_file
        ));
    }
    let s = Session::start(&cfg, dest)?;
    match &s.file {
        Some(f) => println!("Recording to {}", f.display()),
        None => println!("No key drive: streaming only"),
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }
    let end = a.duration.map(|d| Instant::now() + Duration::from_secs(d));
    while !CTRL_C.load(Ordering::SeqCst) && end.map_or(true, |e| Instant::now() < e) {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(e) = s.file_error() {
            eprintln!("file error: {e}");
        }
    }
    println!("Stopping...");
    s.stop()
}

fn main() {
    unsafe {
        // Desktop Duplication needs a DPI-aware process on some setups.
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    com_init();
    let _mf = match encoder::MfRuntime::start() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("Media Foundation not available: {e}");
            std::process::exit(1);
        }
    };
    let cli = Cli::parse();
    let result = match cli.cmd {
        Some(Cmd::List { key_file }) => {
            list(&key_file);
            Ok(())
        }
        Some(Cmd::Run(a)) => run(a),
        None => run(cli.run),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run(a: RunArgs) -> Result<(), String> {
    if a.no_tray {
        return run_headless(&a);
    }
    // Tray mode: drop the console if it was created just for us (double-click).
    unsafe {
        let mut pids = [0u32; 2];
        if GetConsoleProcessList(&mut pids) == 1 {
            let _ = FreeConsole();
        }
    }
    tray::run(settings_from(&a))
}


