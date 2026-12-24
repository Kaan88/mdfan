//! Asks for a newer mdfan release now and then, for the tray. This elevated process never goes
//! online: `mdfan.exe --check-update` does, with the desktop user's rights, and decides itself
//! whether today's check is due, turned off or left to Hub. Its exit code is the answer.

use std::io;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use fanctl_core::control::{CHECK_UPDATE_ARG, UPDATE_KNOWN, UPDATE_NEW, UPDATE_NONE, WINDOW_EXE};

use crate::{log, user_io};

/// Sign-in is busy, and the network may not be up yet.
const FIRST: Duration = Duration::from_secs(120);
const EVERY: Duration = Duration::from_secs(60 * 60);
/// The program gives its one download 15 seconds.
const LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    None,
    Known,
    New,
}

fn answer(code: u32) -> Option<Answer> {
    match u8::try_from(code).ok()? {
        UPDATE_NONE => Some(Answer::None),
        UPDATE_KNOWN => Some(Answer::Known),
        UPDATE_NEW => Some(Answer::New),
        _ => None,
    }
}

fn ask() -> io::Result<Answer> {
    let window = std::env::current_exe()?.with_file_name(WINDOW_EXE);
    match user_io::start_as_user(&window, CHECK_UPDATE_ARG, true)?.wait(LIMIT)? {
        Some(code) => answer(code).ok_or_else(|| io::Error::other(format!("it ended with code {code}"))),
        None => Err(io::Error::other("it did not finish in time")),
    }
}

/// Answers arrive here for as long as the engine runs. A check that could not run sends none,
/// so the menu keeps what the last one found.
pub fn start() -> Receiver<Answer> {
    let (answers, received) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        let mut last_error = String::new();
        std::thread::sleep(FIRST);
        loop {
            match ask() {
                Ok(answer) => {
                    last_error.clear();
                    if answers.send(answer).is_err() { return; }
                }
                Err(error) => {
                    let error = error.to_string();
                    if error != last_error {
                        log::write(&format!("the update check for the tray could not run: {error}"));
                        last_error = error;
                    }
                }
            }
            std::thread::sleep(EVERY);
        }
    });
    if let Err(error) = worker {
        log::write(&format!("the update check for the tray could not start: {error}"));
    }
    received
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_agreed_exit_codes_are_answers() {
        assert_eq!(answer(0), Some(Answer::None));
        assert_eq!(answer(10), Some(Answer::Known));
        assert_eq!(answer(11), Some(Answer::New));
        // A crash, an ended program or another version's meaning says nothing about updates.
        for code in [1, 2, 101, 256 + 11, 0xC000_0005] {
            assert_eq!(answer(code), None, "{code}");
        }
    }
}