//! H.264 + AAC MP4 writer on top of AVAssetWriter (VideoToolbox hardware encoder).
//! Movie fragments are written every few seconds, so a pulled USB stick or a crash
//! loses seconds, not the whole file.

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2::Message;
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus,
    AVFileTypeMPEG4, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAllowFrameReorderingKey,
    AVVideoAverageBitRateKey, AVVideoCodecKey, AVVideoCodecTypeH264, AVVideoColorPrimariesKey,
    AVVideoColorPrimaries_ITU_R_709_2, AVVideoColorPropertiesKey, AVVideoCompressionPropertiesKey,
    AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalDurationKey,
    AVVideoProfileLevelH264MainAutoLevel, AVVideoProfileLevelKey, AVVideoTransferFunctionKey,
    AVVideoTransferFunction_ITU_R_709_2, AVVideoWidthKey, AVVideoYCbCrMatrixKey,
    AVVideoYCbCrMatrix_ITU_R_709_2,
};
use objc2_core_audio_types::{
    kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, AudioStreamBasicDescription,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{
    kCMBlockBufferAssureMemoryNowFlag, kCMTimeInvalid, CMAudioFormatDescriptionCreate, CMBlockBuffer,
    CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA, CVPixelBuffer, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBytesPerRow, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

pub type Result<T> = std::result::Result<T, String>;

pub const TICKS: i64 = 10_000_000; // 100 ns units, as on Windows
/// Seconds between movie fragments: what is lost at most if the stick is pulled.
const FRAGMENT_SECS: i64 = 2;

fn obj<T: Message>(r: Retained<T>) -> Retained<AnyObject> {
    unsafe { Retained::cast_unchecked(r) }
}

fn num_i(v: i32) -> Retained<AnyObject> {
    obj(NSNumber::numberWithInt(v))
}

fn num_f(v: f64) -> Retained<AnyObject> {
    obj(NSNumber::numberWithDouble(v))
}

fn dict(entries: Vec<(&NSString, Retained<AnyObject>)>) -> Retained<NSDictionary<NSString, AnyObject>> {
    let (keys, values): (Vec<&NSString>, Vec<Retained<AnyObject>>) = entries.into_iter().unzip();
    NSDictionary::from_retained_objects(&keys, &values)
}

/// CFString keys are toll-free bridged to NSString.
fn cf_key(s: &CFString) -> &NSString {
    unsafe { &*(s as *const CFString as *const NSString) }
}

fn ns(s: Option<&'static NSString>) -> &'static NSString {
    s.expect("AVFoundation constant missing")
}

fn nserr(w: &AVAssetWriter, what: &str) -> String {
    match unsafe { w.error() } {
        Some(e) => format!("{what}: {}", e.localizedDescription()),
        None => what.to_string(),
    }
}

fn cm_time(ticks: i64) -> CMTime {
    unsafe { CMTime::new(ticks, TICKS as i32) }
}

pub struct Encoder {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    audio: Option<(Retained<AVAssetWriterInput>, CFRetained<CMFormatDescription>, u32)>,
    audio_samples: i64,
    size: (usize, usize),
    /// Frames skipped because the encoder was busy.
    pub dropped: u64,
}

fn video_input(w: u32, h: u32, fps: u32) -> Retained<AVAssetWriterInput> {
    let bitrate = ((w as u64 * h as u64 * fps as u64) / 10).clamp(800_000, 12_000_000) as i32;
    unsafe {
        let compression = dict(vec![
            (ns(AVVideoAverageBitRateKey), num_i(bitrate)),
            (ns(AVVideoProfileLevelKey), obj(ns(AVVideoProfileLevelH264MainAutoLevel).retain())),
            (ns(AVVideoMaxKeyFrameIntervalDurationKey), num_f(FRAGMENT_SECS as f64)),
            (ns(AVVideoExpectedSourceFrameRateKey), num_i(fps as i32)),
            (ns(AVVideoAllowFrameReorderingKey), obj(NSNumber::numberWithBool(false))),
        ]);
        let color = dict(vec![
            (ns(AVVideoColorPrimariesKey), obj(ns(AVVideoColorPrimaries_ITU_R_709_2).retain())),
            (ns(AVVideoTransferFunctionKey), obj(ns(AVVideoTransferFunction_ITU_R_709_2).retain())),
            (ns(AVVideoYCbCrMatrixKey), obj(ns(AVVideoYCbCrMatrix_ITU_R_709_2).retain())),
        ]);
        let settings = dict(vec![
            (ns(AVVideoCodecKey), obj(ns(AVVideoCodecTypeH264).retain())),
            (ns(AVVideoWidthKey), num_i(w as i32)),
            (ns(AVVideoHeightKey), num_i(h as i32)),
            (ns(AVVideoCompressionPropertiesKey), obj(compression)),
            (ns(AVVideoColorPropertiesKey), obj(color)),
        ]);
        let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
            ns(AVMediaTypeVideo),
            Some(&settings),
        );
        input.setExpectsMediaDataInRealTime(true);
        input
    }
}

fn audio_input(rate: u32) -> Result<(Retained<AVAssetWriterInput>, CFRetained<CMFormatDescription>)> {
    unsafe {
        // AVAudioSettings keys (AVFAudio); their values are the key names.
        let settings = dict(vec![
            (&NSString::from_str("AVFormatIDKey"), num_i(objc2_core_audio_types::kAudioFormatMPEG4AAC as i32)),
            (&NSString::from_str("AVSampleRateKey"), num_f(rate as f64)),
            (&NSString::from_str("AVNumberOfChannelsKey"), num_i(1)),
            (&NSString::from_str("AVEncoderBitRateKey"), num_i(96_000)),
        ]);
        let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
            ns(AVMediaTypeAudio),
            Some(&settings),
        );
        input.setExpectsMediaDataInRealTime(true);

        let asbd = AudioStreamBasicDescription {
            mSampleRate: rate as f64,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 2,
            mFramesPerPacket: 1,
            mBytesPerFrame: 2,
            mChannelsPerFrame: 1,
            mBitsPerChannel: 16,
            mReserved: 0,
        };
        let mut fmt: *const CMFormatDescription = std::ptr::null();
        let st = CMAudioFormatDescriptionCreate(
            None,
            NonNull::from(&asbd),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            None,
            NonNull::from(&mut fmt),
        );
        let fmt = NonNull::new(fmt as *mut CMFormatDescription)
            .filter(|_| st == 0)
            .ok_or(format!("audio format description: {st}"))?;
        Ok((input, CFRetained::from_raw(fmt)))
    }
}

impl Encoder {
    /// `audio_rate`: `Some(hz)` adds an AAC track fed with 16-bit mono PCM.
    pub fn new(path: &Path, w: u32, h: u32, fps: u32, audio_rate: Option<u32>) -> Result<Self> {
        autoreleasepool(|_| unsafe {
            let url = NSURL::from_file_path(path).ok_or("bad file name")?;
            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url, ns(AVFileTypeMPEG4))
                .map_err(|e| e.localizedDescription().to_string())?;
            writer.setShouldOptimizeForNetworkUse(false);
            writer.setMovieFragmentInterval(cm_time(FRAGMENT_SECS * TICKS));

            let video = video_input(w, h, fps);
            if !writer.canAddInput(&video) {
                return Err("cannot add the H.264 track".into());
            }
            writer.addInput(&video);
            let attrs = dict(vec![
                (cf_key(kCVPixelBufferPixelFormatTypeKey), num_i(kCVPixelFormatType_32BGRA as i32)),
                (cf_key(kCVPixelBufferWidthKey), num_i(w as i32)),
                (cf_key(kCVPixelBufferHeightKey), num_i(h as i32)),
                (cf_key(kCVPixelBufferIOSurfacePropertiesKey), obj(NSDictionary::<NSString, AnyObject>::new())),
            ]);
            let adaptor =
                AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                    &video,
                    Some(&attrs),
                );

            let audio = match audio_rate {
                Some(rate) => {
                    let (input, fmt) = audio_input(rate)?;
                    if !writer.canAddInput(&input) {
                        return Err("cannot add the AAC track".into());
                    }
                    writer.addInput(&input);
                    Some((input, fmt, rate))
                }
                None => None,
            };
            if !writer.startWriting() {
                return Err(nserr(&writer, "cannot start writing"));
            }
            writer.startSessionAtSourceTime(cm_time(0));
            Ok(Self { writer, video, adaptor, audio, audio_samples: 0, size: (w as usize, h as usize), dropped: 0 })
        })
    }

    fn check(&self) -> Result<()> {
        if unsafe { self.writer.status() } == AVAssetWriterStatus::Failed {
            return Err(nserr(&self.writer, "writing failed"));
        }
        Ok(())
    }

    /// Tightly packed BGRA, `stride` pixels per row; cropped to the encoder size.
    pub fn write_frame(&mut self, bgra: &[u8], stride: usize, time: i64, _duration: i64) -> Result<()> {
        autoreleasepool(|_| unsafe {
            self.check()?;
            if !self.video.isReadyForMoreMediaData() {
                self.dropped += 1;
                return Ok(());
            }
            let pool: Retained<CVPixelBufferPool> = self.adaptor.pixelBufferPool().ok_or("no pixel buffer pool")?;
            let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
            let st = CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
            let pb = NonNull::new(out).filter(|_| st == 0).ok_or(format!("pixel buffer: {st}"))?;
            let pb: CFRetained<CVPixelBuffer> = CFRetained::from_raw(pb);
            let (w, h) = self.size;
            CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags::empty());
            let base = CVPixelBufferGetBaseAddress(&pb) as *mut u8;
            let pitch = CVPixelBufferGetBytesPerRow(&pb);
            for y in 0..h {
                std::ptr::copy_nonoverlapping(bgra.as_ptr().add(y * stride * 4), base.add(y * pitch), w * 4);
            }
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags::empty());
            if !self.adaptor.appendPixelBuffer_withPresentationTime(&pb, cm_time(time)) {
                return Err(nserr(&self.writer, "writing video"));
            }
            Ok(())
        })
    }

    /// 16-bit mono PCM, timestamped by sample count (so audio never drifts).
    pub fn write_audio(&mut self, pcm: &[u8], rate: u32) -> Result<()> {
        let Some((input, fmt, _)) = &self.audio else { return Ok(()) };
        let n = (pcm.len() / 2) as i64;
        if n == 0 {
            return Ok(());
        }
        let start = self.audio_samples;
        self.audio_samples += n;
        autoreleasepool(|_| unsafe {
            self.check()?;
            if !input.isReadyForMoreMediaData() {
                return Ok(()); // a short gap rather than blocking the capture
            }
            let mut bb: *mut CMBlockBuffer = std::ptr::null_mut();
            let st = CMBlockBuffer::create_with_memory_block(
                None,
                std::ptr::null_mut(),
                pcm.len(),
                None,
                std::ptr::null(),
                0,
                pcm.len(),
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut bb),
            );
            let bb = NonNull::new(bb).filter(|_| st == 0).ok_or(format!("audio block: {st}"))?;
            let bb: CFRetained<CMBlockBuffer> = CFRetained::from_raw(bb);
            CMBlockBuffer::replace_data_bytes(NonNull::new_unchecked(pcm.as_ptr() as *mut _), &bb, 0, pcm.len());
            let timing = CMSampleTimingInfo {
                duration: CMTime::new(1, rate as i32),
                presentationTimeStamp: CMTime::new(start, rate as i32),
                decodeTimeStamp: kCMTimeInvalid,
            };
            let mut sb: *mut CMSampleBuffer = std::ptr::null_mut();
            let size = 2usize;
            let st = CMSampleBuffer::create_ready(None, Some(&bb), Some(fmt), n as _, 1, &timing, 1, &size, NonNull::from(&mut sb));
            let sb = NonNull::new(sb).filter(|_| st == 0).ok_or(format!("audio sample: {st}"))?;
            let sb: CFRetained<CMSampleBuffer> = CFRetained::from_raw(sb);
            if !input.appendSampleBuffer(&sb) {
                return Err(nserr(&self.writer, "writing audio"));
            }
            Ok(())
        })
    }

    pub fn finish(self) -> Result<()> {
        autoreleasepool(|_| unsafe {
            self.check()?;
            self.video.markAsFinished();
            if let Some((a, _, _)) = &self.audio {
                a.markAsFinished();
            }
            let (tx, rx) = sync_channel(1);
            let block = block2::RcBlock::new(move || {
                let _ = tx.send(());
            });
            self.writer.finishWritingWithCompletionHandler(&block);
            rx.recv_timeout(Duration::from_secs(15)).map_err(|_| "finalizing timed out".to_string())?;
            match self.writer.status() {
                AVAssetWriterStatus::Completed => Ok(()),
                _ => Err(nserr(&self.writer, "finalizing failed")),
            }
        })
    }
}

// AVAssetWriter is used by one thread at a time: the session serialises access with
// a Mutex and joins its threads before `finish`.
unsafe impl Send for Encoder {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a synthetic clip (moving gradient + 1 kHz tone). Run with
    /// `cargo test -p recorder -- --ignored synthetic`; CDS_TEST_SECS sets the length
    /// and CDS_TEST_REALTIME=1 paces it like a real recording (for kill -9 tests).
    #[test]
    #[ignore]
    fn synthetic() {
        let secs: i64 = std::env::var("CDS_TEST_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
        let realtime = std::env::var_os("CDS_TEST_REALTIME").is_some();
        let (w, h, fps, rate) = (1280usize, 720usize, 15i64, 48_000u32);
        let path = std::env::temp_dir().join("cds-synthetic.mp4");
        let _ = std::fs::remove_file(&path);
        let mut enc = Encoder::new(&path, w as u32, h as u32, fps as u32, Some(rate)).unwrap();
        let mut bgra = vec![0u8; w * h * 4];
        let per_frame = rate as i64 / fps;
        let start = std::time::Instant::now();
        for f in 0..secs * fps {
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    bgra[i] = ((x as i64 + f * 8) % 256) as u8;
                    bgra[i + 1] = (y * 255 / h) as u8;
                    bgra[i + 2] = 128;
                    bgra[i + 3] = 255;
                }
            }
            enc.write_frame(&bgra, w, f * TICKS / fps, TICKS / fps).unwrap();
            let pcm: Vec<u8> = (0..per_frame)
                .flat_map(|n| {
                    let t = (f * per_frame + n) as f64 / rate as f64;
                    (((t * 1000.0 * std::f64::consts::TAU).sin() * 8000.0) as i16).to_le_bytes()
                })
                .collect();
            enc.write_audio(&pcm, rate).unwrap();
            if realtime {
                let due = Duration::from_millis(((f + 1) * 1000 / fps) as u64);
                if let Some(d) = due.checked_sub(start.elapsed()) {
                    std::thread::sleep(d);
                }
            }
        }
        let dropped = enc.dropped;
        enc.finish().unwrap();
        println!("wrote {} ({dropped} frames dropped)", path.display());
    }
}
