//! Finds the removable drive (USB stick / SD card) that carries the key file.

use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

pub struct DriveInfo {
    pub root: PathBuf,
    pub kind: &'static str,
    pub label: String,
    pub has_key: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn label_of(root: &str) -> String {
    let w = wide(root);
    let mut name = [0u16; 261];
    unsafe {
        if GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut name), None, None, None, None)
            .is_ok()
        {
            let n = name.iter().position(|&c| c == 0).unwrap_or(0);
            return String::from_utf16_lossy(&name[..n]);
        }
    }
    String::new()
}

/// Removable and fixed local drives (floppies, optical, network drives are skipped
/// because probing them can hang). A and B are skipped.
pub fn list_drives(key_file: &str) -> Vec<DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 2..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let w = wide(&root);
        let t = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        let kind = match t {
            DRIVE_REMOVABLE => "removable",
            DRIVE_FIXED => "fixed",
            _ => continue,
        };
        let has_key = Path::new(&root).join(key_file).is_file();
        out.push(DriveInfo { label: label_of(&root), root: PathBuf::from(root), kind, has_key });
    }
    out
}

/// First drive whose root contains `key_file`.
pub fn find_key_drive(key_file: &str) -> Option<PathBuf> {
    list_drives(key_file).into_iter().find(|d| d.has_key).map(|d| d.root)
}
