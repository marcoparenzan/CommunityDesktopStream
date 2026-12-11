//! Multi-stream viewer: listens on a TCP port, shows up to N recorder streams in a
//! grid, each with a low-quality picture and an audio level bar.

use clap::Parser;
use cds_proto::{read_message, Message};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Parser, Clone)]
#[command(name = "viewer", version, about = "Shows up to N recorder streams side by side")]
struct Args {
    /// TCP port to listen on
    #[arg(long, default_value_t = cds_proto::DEFAULT_PORT)]
    port: u16,
    /// Address to listen on
    #[arg(long, default_value = "0.0.0.0")]
    bind: String,
    /// Maximum number of simultaneous streams (tiles)
    #[arg(long, default_value_t = 4)]
    streams: usize,
}

struct Frame {
    w: i32,
    h: i32,
    bgra: Vec<u8>,
}

#[derive(Default)]
struct Slot {
    occupied: bool,
    name: String,
    peer: String,
    saving: bool,
    frame: Option<Arc<Frame>>,
    last_video: Option<Instant>,
    level: f32,
    level_at: Option<Instant>,
}

static SLOTS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

const LEVEL_DECAY_PER_SEC: f32 = 1.5;

fn decayed_level(s: &Slot) -> f32 {
    match s.level_at {
        Some(t) => (s.level - t.elapsed().as_secs_f32() * LEVEL_DECAY_PER_SEC).max(0.0),
        None => 0.0,
    }
}

fn handle(mut conn: TcpStream, idx: usize) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let peer = conn.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let result = (|| -> std::io::Result<()> {
        match read_message(&mut conn)? {
            Message::Hello { saving, name } => {
                let mut g = SLOTS.lock().unwrap();
                let s = &mut g[idx];
                s.name = name;
                s.peer = peer;
                s.saving = saving;
            }
            _ => return Err(std::io::ErrorKind::InvalidData.into()),
        }
        loop {
            match read_message(&mut conn)? {
                Message::Video(jpeg) => {
                    if let Some(f) = decode(&jpeg) {
                        let mut g = SLOTS.lock().unwrap();
                        g[idx].frame = Some(Arc::new(f));
                        g[idx].last_video = Some(Instant::now());
                    }
                }
                Message::Audio(pcm) => {
                    let peak = pcm
                        .chunks_exact(2)
                        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
                        .max()
                        .unwrap_or(0) as f32
                        / 32768.0;
                    let mut g = SLOTS.lock().unwrap();
                    let s = &mut g[idx];
                    s.level = decayed_level(s).max(peak);
                    s.level_at = Some(Instant::now());
                }
                Message::Hello { .. } => {}
            }
        }
    })();
    let _ = result;
    *SLOTS.lock().unwrap().get_mut(idx).unwrap() = Slot::default();
}

fn decode(jpeg: &[u8]) -> Option<Frame> {
    let mut d = jpeg_decoder::Decoder::new(jpeg);
    d.read_info().ok()?;
    let info = d.info()?;
    if info.width == 0 || info.height == 0 || info.width as u32 * info.height as u32 > 8_000_000 {
        return None;
    }
    let px = d.decode().ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let mut bgra = Vec::with_capacity(w * h * 4);
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            for p in px.chunks_exact(3) {
                bgra.extend_from_slice(&[p[2], p[1], p[0], 255]);
            }
        }
        jpeg_decoder::PixelFormat::L8 => {
            for &p in &px {
                bgra.extend_from_slice(&[p, p, p, 255]);
            }
        }
        _ => return None,
    }
    Some(Frame { w: w as i32, h: h as i32, bgra })
}

fn listen(args: Args) -> std::io::Result<()> {
    let listener = TcpListener::bind((args.bind.as_str(), args.port))?;
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let idx = {
                let mut g = SLOTS.lock().unwrap();
                let free = g.iter().position(|s| !s.occupied);
                if let Some(i) = free {
                    g[i].occupied = true;
                }
                free
            };
            match idx {
                Some(i) => {
                    thread::spawn(move || handle(conn, i));
                }
                None => drop(conn), // all tiles busy
            }
        }
    });
    Ok(())
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

unsafe fn fill(hdc: HDC, r: RECT, c: COLORREF) {
    let br = CreateSolidBrush(c);
    FillRect(hdc, &r, br);
    let _ = DeleteObject(br.into());
}

unsafe fn text(hdc: HDC, x: i32, y: i32, s: &str, c: COLORREF) {
    SetTextColor(hdc, c);
    let w: Vec<u16> = s.encode_utf16().collect();
    let _ = TextOutW(hdc, x, y, &w);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc_win = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let (cw, ch) = (rc.right.max(1), rc.bottom.max(1));
    let hdc = CreateCompatibleDC(Some(hdc_win));
    let bmp = CreateCompatibleBitmap(hdc_win, cw, ch);
    let old = SelectObject(hdc, bmp.into());
    SetBkMode(hdc, TRANSPARENT);
    SelectObject(hdc, GetStockObject(DEFAULT_GUI_FONT));
    fill(hdc, RECT { left: 0, top: 0, right: cw, bottom: ch }, rgb(24, 24, 24));

    // Snapshot under the lock; draw without it.
    let snap: Vec<_> = {
        let g = SLOTS.lock().unwrap();
        g.iter()
            .map(|s| {
                (
                    s.occupied,
                    s.name.clone(),
                    s.peer.clone(),
                    s.saving,
                    s.frame.clone(),
                    s.last_video,
                    decayed_level(s),
                )
            })
            .collect()
    };
    let n = snap.len().max(1);
    let cols = (n as f32).sqrt().ceil() as i32;
    let rows = (n as i32 + cols - 1) / cols;
    let (tw, th) = (cw / cols, ch / rows);
    const STRIP: i32 = 40;
    SetStretchBltMode(hdc, HALFTONE);

    for (i, (occ, name, peer, saving, frame, last_video, level)) in snap.iter().enumerate() {
        let (col, row) = (i as i32 % cols, i as i32 / cols);
        let tile = RECT {
            left: col * tw + 4,
            top: row * th + 4,
            right: (col + 1) * tw - 4,
            bottom: (row + 1) * th - 4,
        };
        fill(hdc, tile, rgb(0, 0, 0));
        let area = RECT { bottom: tile.bottom - STRIP, ..tile };
        let (aw, ah) = (area.right - area.left, area.bottom - area.top);

        if !*occ {
            text(hdc, tile.left + 12, tile.top + 12, &format!("Stream {} - waiting...", i + 1), rgb(120, 120, 120));
            continue;
        }
        let stale = last_video.map_or(true, |t| t.elapsed() > Duration::from_secs(3));
        if let Some(f) = frame {
            let scale = (aw as f32 / f.w as f32).min(ah as f32 / f.h as f32);
            let (dw, dh) = ((f.w as f32 * scale) as i32, (f.h as f32 * scale) as i32);
            let (dx, dy) = (area.left + (aw - dw) / 2, area.top + (ah - dh) / 2);
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: f.w,
                    biHeight: -f.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            StretchDIBits(
                hdc, dx, dy, dw, dh, 0, 0, f.w, f.h,
                Some(f.bgra.as_ptr() as *const _), &bi, DIB_RGB_COLORS, SRCCOPY,
            );
        }
        if stale {
            text(hdc, area.left + 12, area.top + 12, "NO SIGNAL", rgb(230, 80, 80));
        }

        // Label line.
        let label = format!("{}   {}", name, peer);
        text(hdc, tile.left + 6, tile.bottom - STRIP + 4, &label, rgb(220, 220, 220));
        if *saving {
            text(hdc, tile.right - 90, tile.bottom - STRIP + 4, "REC to disk", rgb(230, 80, 80));
        }
        // Audio level bar: -60 dB .. 0 dB.
        let bar = RECT {
            left: tile.left + 6,
            top: tile.bottom - 18,
            right: tile.right - 6,
            bottom: tile.bottom - 6,
        };
        fill(hdc, bar, rgb(50, 50, 50));
        let db = if *level > 0.0001 { 20.0 * level.log10() } else { -60.0 };
        let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let full = (bar.right - bar.left) as f32;
        for (from, to, c) in [
            (0.0f32, 0.7f32, rgb(60, 200, 90)),
            (0.7, 0.9, rgb(230, 200, 50)),
            (0.9, 1.0, rgb(230, 70, 60)),
        ] {
            if frac > from {
                let r = RECT {
                    left: bar.left + (full * from) as i32,
                    right: bar.left + (full * frac.min(to)) as i32,
                    ..bar
                };
                fill(hdc, r, c);
            }
        }
    }

    let _ = BitBlt(hdc_win, 0, 0, cw, ch, Some(hdc), 0, 0, SRCCOPY);
    SelectObject(hdc, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(hdc);
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("error: {msg}");
    let w: Vec<u16> = msg.encode_utf16().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(w.as_ptr()), w!("Desktop viewer"), MB_ICONERROR);
    }
    std::process::exit(1);
}

pub fn main() {
    let args = Args::parse();
    let n = args.streams.clamp(1, 16);
    {
        let mut g = SLOTS.lock().unwrap();
        g.resize_with(n, Slot::default);
    }
    if let Err(e) = listen(args.clone()) {
        fail(&format!("cannot listen on {}:{}: {e}", args.bind, args.port));
    }
    unsafe {
        // Drop the console if it was created just for us (double-click).
        let mut pids = [0u32; 2];
        if GetConsoleProcessList(&mut pids) == 1 {
            let _ = FreeConsole();
        }
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("CdsViewer");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let title: Vec<u16> = format!("Desktop viewer - port {} - {} streams", args.port, n)
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            760,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_else(|e| fail(&e.to_string()));
        SetTimer(Some(hwnd), 1, 100, None);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}
