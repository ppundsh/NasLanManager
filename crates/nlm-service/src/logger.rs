//! Minimal `log` backend: appends to `logs\service.log` (rotated at 5 MiB, one backup) and,
//! in console mode, also prints to stderr.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 5 * 1024 * 1024;

struct FileLogger {
    path: PathBuf,
    file: Mutex<Option<File>>,
    console: bool,
}

impl FileLogger {
    fn open(path: &Path) -> Option<File> {
        OpenOptions::new().create(true).append(true).open(path).ok()
    }

    fn rotate_if_needed(&self, slot: &mut Option<File>) {
        let too_big = slot
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .is_some_and(|m| m.len() > MAX_BYTES);
        if too_big {
            *slot = None;
            let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
            *slot = Self::open(&self.path);
        }
    }
}

impl Log for FileLogger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= Level::Debug
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        // Network input ends up in messages: control characters are shown, not written, so a
        // sender cannot forge log lines (CR) or hide text. Line feeds stay (multi-line
        // messages such as backtraces) but every continuation is indented.
        let msg: String = r
            .args()
            .to_string()
            .chars()
            .map(|c| {
                if c.is_control() && c != '\n' && c != '\t' {
                    '\u{fffd}'
                } else {
                    c
                }
            })
            .collect::<String>()
            .replace('\n', "\n    ");
        let line = format!("{} {:<5} {}: {}\n", crate::now(), r.level(), r.target(), msg);
        if self.console {
            eprint!("{line}");
        }
        if let Ok(mut slot) = self.file.lock() {
            self.rotate_if_needed(&mut slot);
            if let Some(f) = slot.as_mut() {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut slot) = self.file.lock() {
            if let Some(f) = slot.as_mut() {
                let _ = f.flush();
            }
        }
    }
}

pub fn init(log_dir: &Path, console: bool) {
    let _ = std::fs::create_dir_all(log_dir);
    let path = log_dir.join("service.log");
    let file = FileLogger::open(&path);
    let logger = FileLogger {
        path,
        file: Mutex::new(file),
        console,
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(if console { LevelFilter::Debug } else { LevelFilter::Info });
    }
}
