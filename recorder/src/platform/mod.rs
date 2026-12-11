//! Operating-system specific parts. Each backend provides the same modules:
//! `sys`, `video`, `encoder`, `audio`, `usb`, `overlay`, `tray`.

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;

#[cfg(not(any(windows, target_os = "macos")))]
compile_error!("the recorder supports Windows and macOS only");
