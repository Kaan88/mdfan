//! A small log file, `%LOCALAPPDATA%\mdfan\engine.log`: start, stop, config changes, pauses and
//! errors, never one line per tick. Over 1 MB at start it moves to `engine.old.log`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

enum Entry {
    Line(String),
    Flush(mpsc::SyncSender<()>),
}
static QUEUE: OnceLock<mpsc::SyncSender<Entry>> = OnceLock::new();

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

const ROTATE_AT: u64 = 1024 * 1024;

fn path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("mdfan").join("engine.log"))
}

/// Makes the folder and rotates an overgrown log.
pub fn init() {
    QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(256);
        std::thread::spawn(move || {
            // No path under LOCALAPPDATA is touched before restriction succeeds.
            while crate::user_io::restrict_thread().is_err() {
                std::thread::sleep(Duration::from_secs(1));
            }
            rotate();
            while let Ok(entry) = rx.recv() {
                match entry {
                    Entry::Line(text) => append(&text),
                    Entry::Flush(ack) => { let _ = ack.try_send(()); }
                }
            }
        });
        tx
    });
}

pub fn write(text: &str) {
    if let Some(queue) = QUEUE.get() {
        let _ = queue.try_send(Entry::Line(text.into()));
    }
}

/// Called only after hand-back, or from a maintenance command.
pub fn flush() {
    if let Some(queue) = QUEUE.get() {
        let (tx, rx) = mpsc::sync_channel(1);
        if queue.try_send(Entry::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

fn rotate() {
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > ROTATE_AT) {
        let _ = std::fs::rename(&path, path.with_file_name("engine.old.log"));
    }
}

/// One line, with the local time. Errors writing the log are ignored: the log is not worth
/// stopping fan control for.
fn append(text: &str) {
    let Some(path) = path() else { return };
    let mut time = SYSTEMTIME { wYear: 0, wMonth: 0, wDayOfWeek: 0, wDay: 0, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0 };
    // SAFETY: GetLocalTime only fills the struct.
    unsafe { GetLocalTime(&mut time) };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {text}\n",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    );
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}
