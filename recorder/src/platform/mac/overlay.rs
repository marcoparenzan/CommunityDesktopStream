//! On-screen overlays on the primary display: a green recording border, a green
//! monochrome info panel and a one-line toast (in place of Windows balloons).
//! They belong to this app, which the capture filter excludes, so they never end up
//! in the recording or the stream. All of this runs on the main thread.

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSFontWeightRegular, NSScreen, NSScreenSaverWindowLevel, NSTextField,
    NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

const BORDER_PX: f64 = 6.0;
const INFO_W: f64 = 640.0;
const LINE_H: f64 = 22.0;
const PAD: f64 = 12.0;

fn green(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 200.0 / 255.0, 0.0, alpha)
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("overlays live on the main thread")
}

/// Frame of the primary display (the one with the menu bar), in screen coordinates.
fn primary_frame(mtm: MainThreadMarker) -> NSRect {
    NSScreen::screens(mtm).firstObject().map_or(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)), |s| s.frame())
}

fn overlay_window(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSWindow> {
    unsafe {
        let w = NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        );
        w.setReleasedWhenClosed(false);
        w.setOpaque(false);
        w.setBackgroundColor(Some(&NSColor::clearColor()));
        w.setHasShadow(false);
        w.setIgnoresMouseEvents(true);
        w.setLevel(NSScreenSaverWindowLevel);
        w.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // Honoured by older capture APIs; ScreenCaptureKit relies on the app filter.
        if std::env::var_os("CDS_SHOW_OVERLAYS_IN_CAPTURE").is_none() {
            w.setSharingType(NSWindowSharingType::None);
        }
        w
    }
}

fn layer_view(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSView> {
    let v = NSView::initWithFrame(mtm.alloc(), frame);
    v.setWantsLayer(true);
    v
}

fn show(w: &NSWindow, on: bool) {
    if on {
        w.orderFrontRegardless();
    } else {
        w.orderOut(None);
    }
}

// ---------------------------------------------------------------- border

pub struct Border {
    window: Retained<NSWindow>,
}

impl Border {
    pub fn new() -> Option<Border> {
        let mtm = mtm();
        let frame = primary_frame(mtm);
        let window = overlay_window(mtm, frame);
        let view = layer_view(mtm, NSRect::new(NSPoint::new(0.0, 0.0), frame.size));
        let layer = view.layer()?;
        layer.setBorderWidth(BORDER_PX);
        layer.setBorderColor(Some(&green(1.0).CGColor()));
        window.setContentView(Some(&view));
        Some(Border { window })
    }

    pub fn show(&self, on: bool) {
        show(&self.window, on)
    }
}

// ------------------------------------------------------------------ info

pub struct Info {
    window: Retained<NSWindow>,
    text: Retained<NSTextField>,
    bar: Retained<NSView>,
    fill: Retained<NSView>,
    visible: bool,
}

fn label(mtm: MainThreadMarker, size: f64) -> Retained<NSTextField> {
    let t = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    t.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(size, unsafe { NSFontWeightRegular })));
    t.setTextColor(Some(&green(1.0)));
    t
}

/// Black panel with a green frame, anchored at the top-left of the primary display.
fn panel(mtm: MainThreadMarker, w: f64, h: f64) -> (Retained<NSWindow>, Retained<NSView>) {
    let s = primary_frame(mtm);
    let frame = NSRect::new(NSPoint::new(s.origin.x + 24.0, s.origin.y + s.size.height - 48.0 - h), NSSize::new(w, h));
    let window = overlay_window(mtm, frame);
    let view = layer_view(mtm, NSRect::new(NSPoint::new(0.0, 0.0), frame.size));
    if let Some(l) = view.layer() {
        l.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.92).CGColor()));
        l.setBorderWidth(1.0);
        l.setBorderColor(Some(&green(1.0).CGColor()));
    }
    window.setContentView(Some(&view));
    (window, view)
}

/// Top-left of the primary display, or top-centre with `centred`.
fn set_frame(w: &NSWindow, width: f64, height: f64, centred: bool) {
    let s = primary_frame(mtm());
    let x = if centred { s.origin.x + (s.size.width - width) / 2.0 } else { s.origin.x + 24.0 };
    let f = NSRect::new(NSPoint::new(x, s.origin.y + s.size.height - 48.0 - height), NSSize::new(width, height));
    w.setFrame_display(f, true);
}

impl Info {
    pub fn new() -> Option<Info> {
        let mtm = mtm();
        let (window, view) = panel(mtm, INFO_W, 200.0);
        let text = label(mtm, 15.0);
        view.addSubview(&text);
        let bar = layer_view(mtm, NSRect::new(NSPoint::new(PAD, PAD), NSSize::new(INFO_W - 2.0 * PAD, 16.0)));
        if let Some(l) = bar.layer() {
            l.setBorderWidth(1.0);
            l.setBorderColor(Some(&green(1.0).CGColor()));
        }
        let fill = layer_view(mtm, NSRect::new(NSPoint::new(2.0, 2.0), NSSize::new(0.0, 12.0)));
        if let Some(l) = fill.layer() {
            l.setBackgroundColor(Some(&green(1.0).CGColor()));
        }
        bar.addSubview(&fill);
        view.addSubview(&bar);
        Some(Info { window, text, bar, fill, visible: false })
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn show(&mut self, on: bool) {
        self.visible = on;
        show(&self.window, on)
    }

    pub fn update(&self, lines: Vec<String>, level: f32) {
        let text_h = lines.len() as f64 * LINE_H;
        let h = PAD + 16.0 + 8.0 + text_h + PAD;
        set_frame(&self.window, INFO_W, h, false);
        self.text.setStringValue(&NSString::from_str(&lines.join("\n")));
        self.text.setFrame(NSRect::new(NSPoint::new(PAD, PAD + 16.0 + 8.0), NSSize::new(INFO_W - 2.0 * PAD, text_h)));
        // Level bar, -60..0 dB, under the text lines.
        let db = if level > 0.0001 { 20.0 * level.log10() } else { -60.0 };
        let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0) as f64;
        let inner = self.bar.frame().size.width - 4.0;
        self.fill.setFrame(NSRect::new(NSPoint::new(2.0, 2.0), NSSize::new(inner * frac, 12.0)));
    }
}

// ----------------------------------------------------------------- toast

/// One line of text for a few seconds, in place of the Windows balloon tips.
pub struct Toast {
    window: Retained<NSWindow>,
    text: Retained<NSTextField>,
}

impl Toast {
    pub fn new() -> Option<Toast> {
        let mtm = mtm();
        let (window, view) = panel(mtm, INFO_W, 40.0);
        let text = label(mtm, 14.0);
        view.addSubview(&text);
        Some(Toast { window, text })
    }

    pub fn show(&self, error: bool, msg: &str) {
        let color = if error {
            NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.35, 0.3, 1.0)
        } else {
            green(1.0)
        };
        self.text.setTextColor(Some(&color));
        self.text.setStringValue(&NSString::from_str(msg));
        let width = (msg.chars().count() as f64 * 8.6 + 2.0 * PAD).clamp(240.0, 1000.0);
        set_frame(&self.window, width, 40.0, true);
        self.text.setFrame(NSRect::new(NSPoint::new(PAD, 10.0), NSSize::new(width - 2.0 * PAD, 20.0)));
        show(&self.window, true);
    }

    pub fn hide(&self) {
        show(&self.window, false);
    }
}
