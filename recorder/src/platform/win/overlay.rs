//! On-screen overlays on the primary monitor: a green recording border and a green
//! monochrome info panel. Both are excluded from screen capture, so they never end up
//! in the recording or the stream.

use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const GREEN: COLORREF = COLORREF(0x0000C800); // RGB(0,200,0)
const BORDER_PX: i32 = 6;
const WDA_EXCLUDEFROMCAPTURE: WINDOW_DISPLAY_AFFINITY = WINDOW_DISPLAY_AFFINITY(0x11);

fn screen() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

unsafe fn create(class: PCWSTR, x: i32, y: i32, w: i32, h: i32) -> Option<HWND> {
    let hinst = GetModuleHandleW(None).ok()?;
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        class,
        w!(""),
        WS_POPUP,
        x,
        y,
        w,
        h,
        None,
        None,
        Some(hinst.into()),
        None,
    )
    .ok()?;
    // Hide from every capture API (Windows 10 2004+; ignored on older systems).
    // CDS_SHOW_OVERLAYS_IN_CAPTURE=1 is a debugging switch (to screenshot the overlays).
    if std::env::var_os("CDS_SHOW_OVERLAYS_IN_CAPTURE").is_none() {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    Some(hwnd)
}

unsafe extern "system" fn plain_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn register(
class: PCWSTR, background: Option<HBRUSH>, proc: WNDPROC) {
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: hinst.into(),
            lpszClassName: class,
            hbrBackground: background.unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

unsafe fn show(hwnd: HWND, on: bool) {
    if on {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    } else {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

// ---------------------------------------------------------------- border

pub struct Border {
    hwnd: HWND,
}

impl Border {
    pub fn new() -> Option<Border> {
        unsafe {
            let class = w!("CdsBorder");
            register(class, Some(CreateSolidBrush(GREEN)), Some(plain_proc));
            let (sw, sh) = screen();
            let hwnd = create(class, 0, 0, sw, sh)?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            // Only the frame exists: outer rectangle minus inner rectangle.
            let outer = CreateRectRgn(0, 0, sw, sh);
            let inner = CreateRectRgn(BORDER_PX, BORDER_PX, sw - BORDER_PX, sh - BORDER_PX);
            CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
            let _ = DeleteObject(inner.into());
            SetWindowRgn(hwnd, Some(outer), true); // the window owns `outer` now
            Some(Border { hwnd })
        }
    }

    pub fn show(&self, on: bool) {
        unsafe { show(self.hwnd, on) }
    }
}

// ------------------------------------------------------------------ info

#[derive(Default)]
struct InfoState {
    lines: Vec<String>,
    level: f32,
}

thread_local! {
    static INFO: RefCell<InfoState> = RefCell::new(InfoState::default());
}

pub struct Info {
    hwnd: HWND,
    visible: bool,
}

const INFO_W: i32 = 640;
const LINE_H: i32 = 24;

unsafe extern "system" fn info_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let bg = CreateSolidBrush(COLORREF(0));
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(bg.into());
        let edge = CreateSolidBrush(GREEN);
        FrameRect(hdc, &rc, edge);
        let _ = DeleteObject(edge.into());

        let font = CreateFontW(
            20, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY, (FF_MODERN.0 | FIXED_PITCH.0) as u32, w!("Consolas"),
        );
        let old = SelectObject(hdc, font.into());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, GREEN);
        INFO.with(|i| {
            let i = i.borrow();
            for (n, line) in i.lines.iter().enumerate() {
                let wide: Vec<u16> = line.encode_utf16().collect();
                let _ = TextOutW(hdc, 12, 10 + n as i32 * LINE_H, &wide);
            }
            // Level bar, -60..0 dB, drawn under the text lines.
            let y = 10 + i.lines.len() as i32 * LINE_H + 6;
            let bar = RECT { left: 12, top: y, right: INFO_W - 12, bottom: y + 16 };
            let edge = CreateSolidBrush(GREEN);
            FrameRect(hdc, &bar, edge);
            let _ = DeleteObject(edge.into());
            let db = if i.level > 0.0001 { 20.0 * i.level.log10() } else { -60.0 };
            let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
            let fill = RECT {
                left: bar.left + 2,
                top: bar.top + 2,
                right: bar.left + 2 + ((bar.right - bar.left - 4) as f32 * frac) as i32,
                bottom: bar.bottom - 2,
            };
            let b = CreateSolidBrush(GREEN);
            FillRect(hdc, &fill, b);
            let _ = DeleteObject(b.into());
        });
        SelectObject(hdc, old);
        let _ = DeleteObject(font.into());
        let _ = EndPaint(hwnd, &ps);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

impl Info {
    pub fn new() -> Option<Info> {
        unsafe {
            let class = w!("CdsInfo");
            register(class, None, Some(info_proc));
            let hwnd = create(class, 24, 24, INFO_W, 10 * LINE_H + 40)?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
            Some(Info { hwnd, visible: false })
        }
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn show(&mut self, on: bool) {
        self.visible = on;
        unsafe { show(self.hwnd, on) }
    }

    pub fn update(&self, lines: Vec<String>, level: f32) {
        let n = lines.len() as i32;
        INFO.with(|i| {
            let mut i = i.borrow_mut();
            i.lines = lines;
            i.level = level;
        });
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                INFO_W,
                10 + n * LINE_H + 6 + 16 + 12,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}


