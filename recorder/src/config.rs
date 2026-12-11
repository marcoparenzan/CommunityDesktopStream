//! Settings: command line first, then the `recorder.key` file found on the drive.
//!
//! The key file doubles as configuration. Format: `name = value` lines, `#` comments.
//! Keys: `stream` (HOST:PORT), `name`, `mic` (default | none | index | name), `fps`, `monitor`.

use crate::session::Config;
use crate::video;
use std::path::{Path, PathBuf};

#[derive(Default, Clone)]
pub struct FileCfg {
    pub stream: Option<String>,
    pub name: Option<String>,
    pub mic: Option<String>,
    pub fps: Option<u32>,
    pub monitor: Option<usize>,
}

pub fn load(path: &Path) -> FileCfg {
    let mut c = FileCfg::default();
    let Ok(text) = std::fs::read_to_string(path) else { return c };
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().trim_matches('"').to_string();
        if v.is_empty() {
            continue;
        }
        match k.trim().to_lowercase().as_str() {
            "stream" => c.stream = Some(v),
            "name" => c.name = Some(v),
            "mic" => c.mic = Some(v),
            "fps" => c.fps = v.parse().ok(),
            "monitor" => c.monitor = v.parse().ok(),
            _ => {}
        }
    }
    c
}

#[derive(Clone)]
pub struct Settings {
    pub mic: Option<String>,
    pub stream: Option<String>,
    pub name: Option<String>,
    pub monitor: Option<usize>,
    pub fps: Option<u32>,
    pub key_file: String,
    pub out_dir: Option<PathBuf>,
    pub auto: bool,
}

impl Settings {
    /// Command line wins over the file; the file wins over built-in defaults.
    pub fn effective(&self, file: Option<&FileCfg>) -> Config {
        let empty = FileCfg::default();
        let f = file.unwrap_or(&empty);
        Config {
            monitor: self.monitor.or(f.monitor).unwrap_or_else(video::primary_index),
            fps: self.fps.or(f.fps).unwrap_or(15),
            mic: self.mic.clone().or(f.mic.clone()).unwrap_or_else(|| "default".into()),
            stream: self.stream.clone().or(f.stream.clone()),
            name: self
                .name
                .clone()
                .or(f.name.clone())
                .or_else(crate::sys::computer_name)
                .unwrap_or_else(|| "recorder".into()),
            key_file: self.key_file.clone(),
            out_dir: self.out_dir.clone(),
            auto: self.auto,
        }
    }
}
