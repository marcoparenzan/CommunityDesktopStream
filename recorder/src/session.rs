//! One recording session: screen + microphone -> (MP4 file) and (TCP stream).

use crate::audio::{self, Capture, CAPTURE_RATE};
use crate::encoder::{bgra_to_nv12, Encoder, TICKS};
use crate::net::{Net, Sender};
use crate::video::{Capturer, Grab};
use cds_proto::{Message, AUDIO_RATE};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::GetLocalTime;

#[derive(Clone)]
pub struct Config {
    pub monitor: usize,
    pub fps: u32,
    /// "none", "default", a list index or part of a device name.
    pub mic: String,
    pub stream: Option<String>,
    pub name: String,
    pub key_file: String,
    /// Fixed output folder; when set the USB key drive is not used.
    pub out_dir: Option<PathBuf>,
    pub auto: bool,
}

struct Shared {
    stop: AtomicBool,
    encoder: Mutex<Option<Encoder>>,
    file_error: Mutex<Option<String>>,
    mic_request: Mutex<Option<String>>,
}

impl Shared {
    fn fail_file(&self, what: &str, e: windows::core::Error) {
        let mut slot = self.file_error.lock().unwrap();
        if slot.is_none() {
            *slot = Some(format!("{what}: {e}"));
        }
        // Stop writing, but try to close what we have so the file stays playable.
        if let Some(enc) = self.encoder.lock().unwrap().take() {
            let _ = enc.finish();
        }
    }
}

pub struct Session {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    net: Option<Net>,
    pub file: Option<PathBuf>,
    pub started: Instant,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    has_audio: bool,
}

fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn timestamp_name(name: &str) -> String {
    let t = unsafe { GetLocalTime() };
    let clean: String =
        name.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
    format!(
        "{clean}_{:04}{:02}{:02}_{:02}{:02}{:02}.mp4",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

impl Session {
    /// `dest`: folder for the MP4, or `None` to stream only.
    pub fn start(cfg: &Config, dest: Option<PathBuf>) -> Result<Session, String> {
        let fps = cfg.fps.clamp(1, 60);
        let capturer = Capturer::new(cfg.monitor).map_err(|e| format!("screen capture: {e}"))?;
        let (w, h) = (capturer.width & !1, capturer.height & !1);

        let mic = if cfg.mic.eq_ignore_ascii_case("none") {
            None
        } else {
            let dev = audio::resolve_device(&cfg.mic)?;
            Some(Capture::new(Some(&dev.id)).map_err(|e| format!("microphone: {e}"))?)
        };

        let mut file = None;
        let mut encoder = None;
        if let Some(dir) = dest {
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = dir.join(timestamp_name(&cfg.name));
            let enc = Encoder::new(&path, w, h, fps, mic.as_ref().map(|_| CAPTURE_RATE))
                .map_err(|e| format!("video encoder: {e}"))?;
            encoder = Some(enc);
            file = Some(path);
        }

        let net = cfg
            .stream
            .clone()
            .map(|ep| Net::start(ep, cfg.name.clone(), file.is_some()));
        let sender = net.as_ref().map(|n| n.sender.clone());

        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            encoder: Mutex::new(encoder),
            file_error: Mutex::new(None),
            mic_request: Mutex::new(None),
        });
        let has_audio = mic.is_some();

        let mut threads = Vec::new();
        {
            let (sh, tx) = (shared.clone(), sender.clone());
            threads.push(thread::spawn(move || video_loop(capturer, sh, tx, fps, w, h)));
        }
        if let Some(mic) = mic {
            let (sh, tx) = (shared.clone(), sender);
            threads.push(thread::spawn(move || audio_loop(mic, sh, tx)));
        }
        Ok(Session { shared, threads, net, file, started: Instant::now(), width: w, height: h, fps, has_audio })
    }

    /// Switch the microphone while recording (id from `audio::list_devices`).
    pub fn set_mic(&self, device_id: String) -> Result<(), String> {
        if !self.has_audio {
            return Err("this recording has no audio track".into());
        }
        *self.shared.mic_request.lock().unwrap() = Some(device_id);
        Ok(())
    }

    pub fn net_connected(&self) -> Option<bool> {
        self.net.as_ref().map(|n| n.connected.load(Ordering::SeqCst))
    }

    /// Set once if writing the file failed (stick removed, disk full...).
    pub fn file_error(&self) -> Option<String> {
        self.shared.file_error.lock().unwrap().clone()
    }

    pub fn stop(mut self) -> Result<(), String> {
        self.shared.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        if let Some(n) = self.net.take() {
            n.stop();
        }
        let enc = self.shared.encoder.lock().unwrap().take();
        match enc {
            Some(e) => e.finish().map_err(|e| format!("finalizing file: {e}")),
            None => Ok(()),
        }
    }
}

fn video_loop(mut cap: Capturer, sh: Arc<Shared>, net: Option<Sender>, fps: u32, w: u32, h: u32) {
    com_init();
    let frame_dur = Duration::from_secs_f64(1.0 / fps as f64);
    let stream_every = Duration::from_millis(250);
    let start = Instant::now();
    let mut next_tick = start;
    let mut next_stream = start;
    let mut bgra: Vec<u8> = Vec::new();
    let mut nv12: Vec<u8> = Vec::new();
    let mut have_frame = false;
    let mut lost_since: Option<Instant> = None;

    while !sh.stop.load(Ordering::SeqCst) {
        // Collect frames until it is time to emit one.
        loop {
            let now = Instant::now();
            if now >= next_tick || sh.stop.load(Ordering::SeqCst) {
                break;
            }
            let wait = (next_tick - now).as_millis().max(1) as u32;
            match cap.grab(wait, &mut bgra) {
                Ok(Grab::Frame) => {
                    have_frame = true;
                    lost_since = None;
                }
                Ok(Grab::Timeout) => {}
                Err(_) => {
                    // Desktop switch (UAC, lock screen) or mode change: re-create.
                    lost_since.get_or_insert(now);
                    thread::sleep(Duration::from_millis(200));
                    if let Ok(c) = Capturer::new(cap.monitor()) {
                        if c.width == cap.width && c.height == cap.height {
                            cap = c;
                        }
                    }
                }
            }
        }
        if sh.stop.load(Ordering::SeqCst) {
            break;
        }
        let now = Instant::now();
        let ts = next_tick - start;
        next_tick += frame_dur;
        if next_tick + frame_dur * 4 < now {
            next_tick = now; // we fell far behind: resync instead of bursting
        }
        if !have_frame {
            continue;
        }

        let g = sh.encoder.lock().unwrap();
        let mut failure = None;
        if let Some(enc) = g.as_ref() {
            bgra_to_nv12(&bgra, cap.width as usize, w as usize, h as usize, &mut nv12);
            let t = (ts.as_secs_f64() * TICKS as f64) as i64;
            let d = (TICKS as f64 / fps as f64) as i64;
            if let Err(e) = enc.write_video(&nv12, t, d) {
                failure = Some(e);
            }
        }
        drop(g);
        if let Some(e) = failure {
            sh.fail_file("writing video", e);
        }

        if let Some(net) = &net {
            if now >= next_stream {
                next_stream = now + stream_every;
                if let Some(jpeg) = make_jpeg(&bgra, cap.width as usize, cap.height as usize) {
                    net.send(Message::Video(jpeg));
                }
            }
        }
    }
    let _ = lost_since;
}

/// Decimates to roughly 640 px wide and encodes as JPEG. Quality is secondary here.
fn make_jpeg(bgra: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    let step = (w / 640).max(1);
    let (ow, oh) = (w / step, h / step);
    if ow == 0 || oh == 0 {
        return None;
    }
    let mut rgb = Vec::with_capacity(ow * oh * 3);
    for y in 0..oh {
        let row = &bgra[y * step * w * 4..];
        for x in 0..ow {
            let i = x * step * 4;
            rgb.extend_from_slice(&[row[i + 2], row[i + 1], row[i]]);
        }
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, 50);
    enc.encode(&rgb, ow as u16, oh as u16, jpeg_encoder::ColorType::Rgb).ok()?;
    Some(out)
}

fn audio_loop(mut mic: Capture, sh: Arc<Shared>, net: Option<Sender>) {
    com_init();
    let ratio = (CAPTURE_RATE / AUDIO_RATE) as usize;
    let mut pending: Vec<i16> = Vec::new();
    loop {
        let stopping = sh.stop.load(Ordering::SeqCst);
        if let Some(id) = sh.mic_request.lock().unwrap().take() {
            // Keep the old device if the new one cannot be opened.
            if let Ok(new) = Capture::new(Some(&id)) {
                mic = new;
            }
        }
        match mic.read() {
            Ok(samples) if !samples.is_empty() => {
                let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                let mut failure = None;
                if let Some(enc) = sh.encoder.lock().unwrap().as_mut() {
                    if let Err(e) = enc.write_audio(&bytes, CAPTURE_RATE) {
                        failure = Some(e);
                    }
                }
                if let Some(e) = failure {
                    sh.fail_file("writing audio", e);
                }
                if let Some(net) = &net {
                    pending.extend_from_slice(&samples);
                    let usable = pending.len() / ratio * ratio;
                    let mut out = Vec::with_capacity(usable / ratio * 2);
                    for g in pending[..usable].chunks(ratio) {
                        let avg = (g.iter().map(|&s| s as i32).sum::<i32>() / ratio as i32) as i16;
                        out.extend_from_slice(&avg.to_le_bytes());
                    }
                    pending.drain(..usable);
                    net.send(Message::Audio(out));
                }
            }
            Ok(_) => {}
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
        if stopping {
            break;
        }
        thread::sleep(audio::POLL);
    }
}


