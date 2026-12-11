//! Finds the mounted volume (USB stick / SD card) that carries the key file.

use std::path::{Path, PathBuf};

pub struct DriveInfo {
    pub root: PathBuf,
    pub kind: &'static str,
    pub label: String,
    pub has_key: bool,
}

/// File system type of a mount point, `None` for non-local (network) volumes.
fn local_fs(root: &Path) -> Option<&'static str> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(root.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 || s.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return None;
    }
    let n = s.f_fstypename.iter().position(|&c| c == 0).unwrap_or(0);
    let t: Vec<u8> = s.f_fstypename[..n].iter().map(|&c| c as u8).collect();
    Some(match t.as_slice() {
        b"msdos" => "fat",
        b"exfat" => "exfat",
        b"apfs" => "apfs",
        b"hfs" => "hfs",
        b"ntfs" => "ntfs",
        _ => "other",
    })
}

/// Local volumes under /Volumes, except the boot volume (network shares are skipped
/// because probing them can hang).
pub fn list_drives(key_file: &str) -> Vec<DriveInfo> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/Volumes") else { return out };
    for e in dir.flatten() {
        let root = e.path();
        if root.canonicalize().map_or(true, |c| c == Path::new("/")) {
            continue;
        }
        let Some(kind) = local_fs(&root) else { continue };
        let has_key = root.join(key_file).is_file();
        out.push(DriveInfo { label: e.file_name().to_string_lossy().into_owned(), root, kind, has_key });
    }
    out.sort_by(|a, b| a.root.cmp(&b.root));
    out
}

/// First volume whose root contains `key_file`.
pub fn find_key_drive(key_file: &str) -> Option<PathBuf> {
    list_drives(key_file).into_iter().find(|d| d.has_key).map(|d| d.root)
}

/// `/Volumes/<name>` when the program runs from a volume (also from inside an .app).
pub fn volume_of(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    let mut c = path.components();
    let (root, vols, name) = (c.next()?, c.next()?, c.next()?);
    (vols.as_os_str() == "Volumes").then(|| [root, vols, name].iter().collect())
}
