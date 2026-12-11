//! Microphone capture through CoreAudio (cpal). Output is always 48 kHz, 16-bit,
//! mono: channels are mixed down and other rates are resampled linearly.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{DeviceId, SampleFormat, SizedSample};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub type Result<T> = std::result::Result<T, String>;

pub const CAPTURE_RATE: u32 = 48_000;
pub const POLL: Duration = Duration::from_millis(10);
/// Samples kept when nobody reads (2 s).
const MAX_PENDING: usize = 2 * CAPTURE_RATE as usize;

pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_id = host.default_input_device().and_then(|d| d.id().ok()).map(|i| i.to_string());
    let devs = host.input_devices().map_err(|e| e.to_string())?;
    Ok(devs
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            Some(DeviceInfo { is_default: default_id.as_deref() == Some(&id), name: d.to_string(), id })
        })
        .collect())
}

/// Resolves a microphone selector to a concrete device: "default", an exact device id,
/// a list index, or a case-insensitive part of the name.
pub fn resolve_device(selector: &str) -> std::result::Result<DeviceInfo, String> {
    let mut devs = list_devices()?;
    let pick = |devs: &mut Vec<DeviceInfo>, i: usize| devs.swap_remove(i);
    if selector.eq_ignore_ascii_case("default") {
        return match devs.iter().position(|d| d.is_default).or(if devs.is_empty() { None } else { Some(0) }) {
            Some(i) => Ok(pick(&mut devs, i)),
            None => Err("no audio input available".into()),
        };
    }
    if let Some(i) = devs.iter().position(|d| d.id == selector) {
        return Ok(pick(&mut devs, i));
    }
    if let Ok(i) = selector.parse::<usize>() {
        return if i < devs.len() { Ok(pick(&mut devs, i)) } else { Err(format!("no audio input #{i}")) };
    }
    let needle = selector.to_lowercase();
    let hits: Vec<usize> = (0..devs.len()).filter(|&i| devs[i].name.to_lowercase().contains(&needle)).collect();
    match hits.len() {
        1 => Ok(pick(&mut devs, hits[0])),
        0 => Err(format!("no audio input matches '{selector}'")),
        _ => Err(format!("'{selector}' matches more than one audio input; use the index")),
    }
}

/// Peak level meter on its own capture stream (CoreAudio allows several next to a recording).
pub struct Meter {
    level: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl Meter {
    pub fn start(device_id: String) -> Meter {
        let level = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (l, s) = (level.clone(), stop.clone());
        std::thread::spawn(move || {
            let Ok(mut cap) = Capture::new(Some(&device_id)) else { return };
            let mut cur = 0f32;
            while !s.load(Ordering::SeqCst) {
                let peak = cap
                    .read()
                    .map(|v| v.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0)
                    .unwrap_or(0.0);
                cur = peak.max(cur * 0.85);
                l.store(cur.to_bits(), Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        Meter { level, stop }
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::SeqCst))
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Mono f32 at any rate -> s16 at `CAPTURE_RATE`, linear interpolation.
struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
}

impl Resampler {
    fn push(&mut self, input: &[f32], out: &mut Vec<i16>) {
        let n = input.len();
        if n == 0 {
            return;
        }
        let to_i16 = |x: f32| (x.clamp(-1.0, 1.0) * 32767.0) as i16;
        if self.step == 1.0 {
            out.extend(input.iter().map(|&x| to_i16(x)));
            return;
        }
        // Position -1 is the last sample of the previous chunk.
        let at = |i: isize| if i < 0 { self.prev } else { input[i as usize] };
        while self.pos < (n - 1) as f64 {
            let i = self.pos.floor();
            let f = (self.pos - i) as f32;
            let (a, b) = (at(i as isize), at(i as isize + 1));
            out.push(to_i16(a + (b - a) * f));
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = input[n - 1];
    }
}

struct Shared {
    pending: Mutex<Vec<i16>>,
    failed: AtomicBool,
    stop: AtomicBool,
}

pub struct Capture {
    shared: Arc<Shared>,
}

fn find(host: &cpal::Host, device_id: Option<&str>) -> Result<cpal::Device> {
    match device_id {
        Some(id) => {
            let id = DeviceId::from_str(id).map_err(|e| e.to_string())?;
            host.device_by_id(&id).ok_or_else(|| "audio input not found".to_string())
        }
        None => host.default_input_device().ok_or_else(|| "no audio input available".to_string()),
    }
}

fn build<T: SizedSample + Send + 'static>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    sh: Arc<Shared>,
    to_f32: fn(T) -> f32,
) -> Result<cpal::Stream> {
    let channels = cfg.channels.max(1) as usize;
    let mut rs = Resampler { step: cfg.sample_rate as f64 / CAPTURE_RATE as f64, pos: 0.0, prev: 0.0 };
    let mut mono = Vec::new();
    let mut out = Vec::new();
    let err_sh = sh.clone();
    dev.build_input_stream::<T, _, _>(
        cfg.clone(),
        move |data: &[T], _| {
            mono.clear();
            mono.extend(
                data.chunks(channels).map(|f| f.iter().map(|&s| to_f32(s)).sum::<f32>() / channels as f32),
            );
            out.clear();
            rs.push(&mono, &mut out);
            let mut p = sh.pending.lock().unwrap();
            p.extend_from_slice(&out);
            if p.len() > MAX_PENDING {
                let extra = p.len() - MAX_PENDING;
                p.drain(..extra);
            }
        },
        move |_| err_sh.failed.store(true, Ordering::SeqCst),
        None,
    )
    .map_err(|e| e.to_string())
}

impl Capture {
    pub fn new(device_id: Option<&str>) -> Result<Self> {
        let shared =
            Arc::new(Shared { pending: Mutex::new(Vec::new()), failed: AtomicBool::new(false), stop: AtomicBool::new(false) });
        let id = device_id.map(str::to_string);
        let sh = shared.clone();
        let (tx, rx) = sync_channel::<Result<()>>(1);
        // A cpal stream is not Send: it lives on its own thread until we are dropped.
        std::thread::spawn(move || {
            let stream = (|| {
                let host = cpal::default_host();
                let dev = find(&host, id.as_deref())?;
                let sup = dev.default_input_config().map_err(|e| e.to_string())?;
                let cfg = sup.config();
                let s = match sup.sample_format() {
                    SampleFormat::F32 => build::<f32>(&dev, &cfg, sh.clone(), |x| x),
                    SampleFormat::I16 => build::<i16>(&dev, &cfg, sh.clone(), |x| x as f32 / 32768.0),
                    SampleFormat::I32 => build::<i32>(&dev, &cfg, sh.clone(), |x| x as f32 / 2_147_483_648.0),
                    f => Err(format!("unsupported sample format {f}")),
                }?;
                s.play().map_err(|e| e.to_string())?;
                Ok(s)
            })();
            match stream {
                Ok(s) => {
                    let _ = tx.send(Ok(()));
                    while !sh.stop.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    drop(s);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            }
        });
        rx.recv().map_err(|_| "audio thread ended".to_string())??;
        Ok(Self { shared })
    }

    /// Returns all samples captured since the last call (may be empty).
    pub fn read(&mut self) -> Result<Vec<i16>> {
        if self.shared.failed.load(Ordering::SeqCst) {
            return Err("audio input stopped".into());
        }
        Ok(std::mem::take(&mut *self.shared.pending.lock().unwrap()))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}
