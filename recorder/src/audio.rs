//! Microphone capture through WASAPI (shared mode, polling).
//! Output is always 48 kHz, 16-bit, mono (Windows converts for us).

use std::time::Duration;
use windows::core::{Result, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    DEVICE_STATE_ACTIVE, WAVEFORMATEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;

pub const CAPTURE_RATE: u32 = 48_000;

pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

unsafe fn take_string(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    unsafe {
        let en = enumerator()?;
        let default_id = en
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()
            .and_then(|d| d.GetId().ok())
            .map(|p| take_string(p));
        let coll = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut out = Vec::new();
        for i in 0..coll.GetCount()? {
            let dev = coll.Item(i)?;
            let id = take_string(dev.GetId()?);
            let props = dev.OpenPropertyStore(STGM_READ)?;
            let v = props.GetValue(&PKEY_Device_FriendlyName)?;
            let name = PropVariantToStringAlloc(&v).map(|p| take_string(p)).unwrap_or_default();
            out.push(DeviceInfo { is_default: default_id.as_deref() == Some(&id), id, name });
        }
        Ok(out)
    }
}

/// Resolves a microphone selector to a concrete device: "default", an exact device id,
/// a list index, or a case-insensitive part of the name.
pub fn resolve_device(selector: &str) -> std::result::Result<DeviceInfo, String> {
    let mut devs = list_devices().map_err(|e| e.to_string())?;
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

/// Peak level meter on its own capture client (shared mode allows it next to a recording).
pub struct Meter {
    level: std::sync::Arc<std::sync::atomic::AtomicU32>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Meter {
    pub fn start(device_id: String) -> Meter {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let level = std::sync::Arc::new(AtomicU32::new(0));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (l, s) = (level.clone(), stop.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                );
            }
            let Ok(mut cap) = Capture::new(Some(&device_id)) else { return };
            let mut cur = 0f32;
            while !s.load(Ordering::SeqCst) {
                let peak = cap
                    .read()
                    .map(|v| v.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0)
                    .unwrap_or(0.0);
                cur = peak.max(cur * 0.85);
                l.store(cur.to_bits(), Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        });
        Meter { level, stop }
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(std::sync::atomic::Ordering::SeqCst))
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl Capture {
    pub fn new(device_id: Option<&str>) -> Result<Self> {
        unsafe {
            let en = enumerator()?;
            let dev: IMMDevice = match device_id {
                Some(id) => {
                    let w: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                    en.GetDevice(windows::core::PCWSTR(w.as_ptr()))?
                }
                None => en.GetDefaultAudioEndpoint(eCapture, eConsole)?,
            };
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: 1, // WAVE_FORMAT_PCM
                nChannels: 1,
                nSamplesPerSec: CAPTURE_RATE,
                nAvgBytesPerSec: CAPTURE_RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                10_000_000, // 1 s buffer
                0,
                &fmt,
                None,
            )?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture })
        }
    }

    /// Returns all samples captured since the last call (may be empty).
    pub fn read(&mut self) -> Result<Vec<i16>> {
        let mut out = Vec::new();
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let len = frames as usize;
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    out.extend(std::iter::repeat(0i16).take(len));
                } else {
                    let s = std::slice::from_raw_parts(data as *const i16, len);
                    out.extend_from_slice(s);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(out)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

pub const POLL: Duration = Duration::from_millis(10);



// COM objects here are created in the MTA and only used by one thread at a time.
unsafe impl Send for Capture {}

