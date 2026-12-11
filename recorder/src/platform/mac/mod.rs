//! macOS backend: ScreenCaptureKit, AVAssetWriter (VideoToolbox H.264 + AAC), CoreAudio
//! through cpal, menu-bar item.

pub mod audio;
pub mod encoder;
pub mod overlay;
pub mod sys;
pub mod tray;
pub mod usb;
pub mod video;
