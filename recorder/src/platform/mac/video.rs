//! Desktop capture through ScreenCaptureKit (includes the mouse cursor). The
//! recorder's own windows (border, info panel, menu-bar item) are filtered out.

use super::sys::Activity;
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGDirectDisplayID, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMode,
    CGGetActiveDisplayList, CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess,
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamOutput, SCStreamOutputType,
};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, String>;

/// The hardware H.264 encoder stops at 4096 px; larger screens are scaled down by
/// ScreenCaptureKit on the GPU.
const MAX_SIDE: usize = 3840;
/// Upper bound for frame delivery; the session repeats frames to reach its own fps.
const MAX_RATE: i32 = 30;

pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

fn displays() -> Vec<CGDirectDisplayID> {
    let mut ids = [0 as CGDirectDisplayID; 16];
    let mut n = 0u32;
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    ids[..n as usize].to_vec()
}

/// Size in pixels (not points) of the current mode.
fn pixel_size(id: CGDirectDisplayID) -> (usize, usize) {
    let mode = CGDisplayCopyDisplayMode(id);
    (CGDisplayMode::pixel_width(mode.as_deref()), CGDisplayMode::pixel_height(mode.as_deref()))
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    Ok(displays()
        .into_iter()
        .enumerate()
        .map(|(index, id)| {
            let (w, h) = pixel_size(id);
            let kind = if CGDisplayIsBuiltin(id) { "built-in display" } else { "display" };
            MonitorInfo { index, name: format!("{kind} {id}"), width: w as u32, height: h as u32 }
        })
        .collect())
}

/// Index of the main display (the one with the menu bar).
pub fn primary_index() -> usize {
    let main = CGMainDisplayID();
    displays().iter().position(|&d| d == main).unwrap_or(0)
}

/// Latest frame delivered by ScreenCaptureKit.
#[derive(Default)]
struct Latest {
    frame: Option<CFRetained<CVPixelBuffer>>,
    seq: u64,
    error: Option<String>,
}

#[derive(Default)]
struct Slot {
    latest: Mutex<Latest>,
    ready: Condvar,
}

// CVPixelBuffers are reference counted and safe to hand between threads.
unsafe impl Send for Latest {}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[ivars = Arc<Slot>]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            autoreleasepool(|_| {
                // Idle frames (nothing changed) carry no image.
                let Some(pb) = (unsafe { sample.image_buffer() }) else { return };
                let slot = self.ivars();
                let mut l = slot.latest.lock().unwrap();
                l.frame = Some(pb);
                l.seq += 1;
                slot.ready.notify_all();
            });
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let slot = self.ivars();
            slot.latest.lock().unwrap().error = Some(error.localizedDescription().to_string());
            slot.ready.notify_all();
        }
    }
);

impl StreamOutput {
    fn new(slot: Arc<Slot>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(slot);
        unsafe { msg_send![super(this), init] }
    }
}

struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}

fn shareable_content() -> Result<Retained<SCShareableContent>> {
    let (tx, rx) = sync_channel(1);
    let block = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let r = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(c),
            None => Err(unsafe { error.as_ref() }
                .map_or("no shareable content".into(), |e| e.localizedDescription().to_string())),
        };
        let _ = tx.send(SendBox(r));
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, false, &block,
        )
    };
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "ScreenCaptureKit did not answer".to_string())?.0
}

/// Runs an async ScreenCaptureKit call that reports through an `NSError*` block.
fn wait_completion(call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<()> {
    let (tx, rx) = sync_channel(1);
    let block = RcBlock::new(move |error: *mut NSError| {
        let r = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(r);
    });
    call(&block);
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err("ScreenCaptureKit did not answer".into()),
    }
}

pub struct Capturer {
    monitor: usize,
    stream: Retained<SCStream>,
    _output: Retained<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
    slot: Arc<Slot>,
    seen: u64,
    _awake: Activity,
    pub width: u32,
    pub height: u32,
}

pub enum Grab {
    /// Screen content copied into the caller's buffer.
    Frame,
    /// Nothing changed within the timeout.
    Timeout,
}

impl Capturer {
    pub fn new(monitor: usize) -> Result<Self> {
        if !CGPreflightScreenCaptureAccess() {
            CGRequestScreenCaptureAccess();
            return Err("no permission: allow this app in System Settings > Privacy & Security > \
                        Screen & System Audio Recording, then start it again"
                .into());
        }
        let id = *displays().get(monitor).ok_or("monitor index out of range")?;
        let (pw, ph) = pixel_size(id);
        let scale = (MAX_SIDE as f64 / pw.max(ph) as f64).min(1.0);
        let (w, h) = (((pw as f64 * scale) as usize) & !1, ((ph as f64 * scale) as usize) & !1);

        autoreleasepool(|_| unsafe {
            let content = shareable_content()?;
            let display: Retained<SCDisplay> = content
                .displays()
                .iter()
                .find(|d| d.displayID() == id)
                .ok_or("display not available to ScreenCaptureKit")?;
            // Exclude our own windows (overlays, menu-bar item). The debugging switch
            // CDS_SHOW_OVERLAYS_IN_CAPTURE=1 keeps them, to photograph the overlays.
            let me = std::process::id() as i32;
            let own: Vec<_> = if std::env::var_os("CDS_SHOW_OVERLAYS_IN_CAPTURE").is_some() {
                Vec::new()
            } else {
                content.applications().iter().filter(|a| a.processID() == me).collect()
            };
            let filter = SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&own),
                &NSArray::new(),
            );

            let cfg = SCStreamConfiguration::new();
            cfg.setWidth(w);
            cfg.setHeight(h);
            cfg.setPixelFormat(kCVPixelFormatType_32BGRA);
            cfg.setShowsCursor(true);
            cfg.setMinimumFrameInterval(CMTime::new(1, MAX_RATE));
            cfg.setQueueDepth(5);
            // Display P3 content would look oversaturated once tagged as BT.709 video.
            cfg.setColorSpaceName(kCGColorSpaceSRGB);

            let slot = Arc::new(Slot::default());
            let output = StreamOutput::new(slot.clone());
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &cfg,
                Some(ProtocolObject::from_ref(&*output)),
            );
            let queue = DispatchQueue::new("cds.capture", None);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| e.localizedDescription().to_string())?;
            wait_completion(|b| stream.startCaptureWithCompletionHandler(Some(b)))?;
            Ok(Self {
                monitor,
                stream,
                _output: output,
                _queue: queue,
                slot,
                seen: 0,
                _awake: Activity::begin("Recording the screen"),
                width: w as u32,
                height: h as u32,
            })
        })
    }

    pub fn monitor(&self) -> usize {
        self.monitor
    }

    /// Waits up to `timeout_ms` for a new frame; copies it as tightly packed BGRA
    /// (`width * height * 4` bytes) into `buf`.
    pub fn grab(&mut self, timeout_ms: u32, buf: &mut Vec<u8>) -> Result<Grab> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let pb = {
            let mut l = self.slot.latest.lock().unwrap();
            loop {
                if let Some(e) = &l.error {
                    return Err(format!("capture stopped: {e}"));
                }
                if l.seq != self.seen {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    return Ok(Grab::Timeout);
                }
                l = self.slot.ready.wait_timeout(l, deadline - now).unwrap().0;
            }
            self.seen = l.seq;
            l.frame.clone().ok_or("no frame")?
        };
        let (w, h) = (self.width as usize, self.height as usize);
        if CVPixelBufferGetWidth(&pb) < w || CVPixelBufferGetHeight(&pb) < h {
            return Err("unexpected frame size".into());
        }
        unsafe {
            if CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags::ReadOnly) != 0 {
                return Err("cannot read the frame".into());
            }
            let base = CVPixelBufferGetBaseAddress(&pb) as *const u8;
            let pitch = CVPixelBufferGetBytesPerRow(&pb);
            let row = w * 4;
            buf.resize(row * h, 0);
            for y in 0..h {
                std::ptr::copy_nonoverlapping(base.add(y * pitch), buf.as_mut_ptr().add(y * row), row);
            }
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags::ReadOnly);
        }
        Ok(Grab::Frame)
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        let _ = wait_completion(|b| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(b)) });
    }
}

// The stream is driven by ScreenCaptureKit's own queue; we only touch it from the
// one thread that owns the Capturer.
unsafe impl Send for Capturer {}
