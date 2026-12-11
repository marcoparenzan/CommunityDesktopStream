//! H.264 + AAC fragmented-MP4 writer on top of the Media Foundation sink writer.
//! Fragmented MP4 stays playable if the USB stick is pulled or the PC loses power.

use std::path::Path;
use windows::core::{Result, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;

pub const TICKS: i64 = 10_000_000; // 100 ns units

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

pub struct Encoder {
    writer: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
    audio_samples: i64,
    size: (usize, usize),
    nv12: Vec<u8>,
}

fn video_types(w: u32, h: u32, fps: u32) -> Result<(IMFMediaType, IMFMediaType)> {
    unsafe {
        let bitrate = ((w as u64 * h as u64 * fps as u64) / 10).clamp(800_000, 12_000_000) as u32;
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        out.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        inp.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        Ok((out, inp))
    }
}

fn audio_types(rate: u32) -> Result<(IMFMediaType, IMFMediaType)> {
    unsafe {
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1)?;
        out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 12_000)?; // 96 kbit/s
        out.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 1)?;
        out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1)?;
        inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2)?;
        inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * 2)?;
        Ok((out, inp))
    }
}

fn create_writer(path: &Path, hardware: bool) -> Result<IMFSinkWriter> {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        let fmp4: GUID = MFTranscodeContainerType_FMPEG4;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &fmp4)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware as u32)?;
        MFCreateSinkWriterFromURL(PCWSTR(wide.as_ptr()), None, &attrs)
    }
}

impl Encoder {
    /// `audio_rate`: `Some(hz)` adds an AAC track fed with 16-bit mono PCM.
    pub fn new(path: &Path, w: u32, h: u32, fps: u32, audio_rate: Option<u32>) -> Result<Self> {
        let mut last = None;
        // Hardware encoders are quicker but not always usable; fall back to software.
        for hardware in [true, false] {
            match Self::try_new(path, w, h, fps, audio_rate, hardware) {
                Ok(e) => return Ok(e),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap())
    }

    fn try_new(path: &Path, w: u32, h: u32, fps: u32, audio_rate: Option<u32>, hw: bool) -> Result<Self> {
        let writer = create_writer(path, hw)?;
        unsafe {
            let (vo, vi) = video_types(w, h, fps)?;
            let video = writer.AddStream(&vo)?;
            writer.SetInputMediaType(video, &vi, None)?;
            let audio = match audio_rate {
                Some(rate) => {
                    let (ao, ai) = audio_types(rate)?;
                    let idx = writer.AddStream(&ao)?;
                    writer.SetInputMediaType(idx, &ai, None)?;
                    Some(idx)
                }
                None => None,
            };
            writer.BeginWriting()?;
            Ok(Self { writer, video, audio, audio_samples: 0, size: (w as usize, h as usize), nv12: Vec::new() })
        }
    }

    fn write(&self, stream: u32, data: &[u8], time: i64, duration: i64) -> Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.writer.WriteSample(stream, &sample)
        }
    }

    pub fn write_video(&self, nv12: &[u8], time: i64, duration: i64) -> Result<()> {
        self.write(self.video, nv12, time, duration)
    }

    /// Tightly packed BGRA, `stride` pixels per row; cropped to the encoder size.
    pub fn write_frame(&mut self, bgra: &[u8], stride: usize, time: i64, duration: i64) -> Result<()> {
        let (w, h) = self.size;
        let mut nv12 = std::mem::take(&mut self.nv12);
        bgra_to_nv12(bgra, stride, w, h, &mut nv12);
        let r = self.write_video(&nv12, time, duration);
        self.nv12 = nv12;
        r
    }

    /// 16-bit mono PCM, timestamped by sample count (so audio never drifts).
    pub fn write_audio(&mut self, pcm: &[u8], rate: u32) -> Result<()> {
        let Some(idx) = self.audio else { return Ok(()) };
        let n = (pcm.len() / 2) as i64;
        let time = self.audio_samples * TICKS / rate as i64;
        let dur = n * TICKS / rate as i64;
        self.audio_samples += n;
        self.write(idx, pcm, time, dur)
    }

    pub fn finish(self) -> Result<()> {
        unsafe { self.writer.Finalize() }
    }
}

/// BGRA (tightly packed) -> NV12, BT.601 limited range. `w` and `h` must be even.
pub fn bgra_to_nv12(bgra: &[u8], stride: usize, w: usize, h: usize, out: &mut Vec<u8>) {
    out.resize(w * h * 3 / 2, 0);
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    for y in 0..h {
        let row = &bgra[y * stride * 4..y * stride * 4 + w * 4];
        let yrow = &mut y_plane[y * w..(y + 1) * w];
        for x in 0..w {
            let (b, g, r) = (row[x * 4] as i32, row[x * 4 + 1] as i32, row[x * 4 + 2] as i32);
            yrow[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        }
    }
    for y in (0..h).step_by(2) {
        let r0 = &bgra[y * stride * 4..];
        let r1 = &bgra[(y + 1) * stride * 4..];
        let uv = &mut uv_plane[(y / 2) * w..(y / 2 + 1) * w];
        for x in (0..w).step_by(2) {
            let (mut b, mut g, mut r) = (0i32, 0i32, 0i32);
            for (row, dx) in [(r0, 0), (r0, 1), (r1, 0), (r1, 1)] {
                let i = (x + dx) * 4;
                b += row[i] as i32;
                g += row[i + 1] as i32;
                r += row[i + 2] as i32;
            }
            let (b, g, r) = (b / 4, g / 4, r / 4);
            uv[x] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            uv[x + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
}

pub struct MfRuntime;

impl MfRuntime {
    pub fn start() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self)
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

// The sink writer is free-threaded; access is serialised by a Mutex in the session.
unsafe impl Send for Encoder {}
