//! File I/O and TOML validation run with the user's limited rights. The window thread only
//! enqueues selections and consumes completed snapshots.
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::{Duration, Instant};
use fanctl_core::board::BoardDescription;
use fanctl_core::configurations::Name;
use crate::config_file::ConfigFile;
use crate::daemon::ConfigLoad;

type Menu = (Vec<Name>, Option<Name>);
struct Update {
    config: Option<ConfigLoad>,
    menu: Option<Menu>,
}

pub struct ConfigWorker {
    pub files: std::sync::Arc<crate::file_inputs::FileInputs>,
    select: SyncSender<Name>,
    updates: Receiver<Update>,
    menu: Menu,
    disconnected: bool,
}

impl ConfigWorker {
    pub fn start(board: Option<&'static BoardDescription>) -> Self {
        let (select, requests) = mpsc::sync_channel(1);
        let (replies, updates) = mpsc::sync_channel(2);
        std::thread::spawn(move || {
            let mut last_error = String::new();
            while let Err(error) = crate::user_io::restrict_thread() {
                let message = format!("Cannot access configurations with user rights: {error}");
                if message != last_error {
                    last_error.clone_from(&message);
                    if replies.send(Update { config: Some(Err(message)), menu: None }).is_err() { return; }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            let mut file = ConfigFile::new(board);
            let mut refresh = Instant::now();
            let mut selected = None;
            loop {
                let refused = selected.take().and_then(|name| file.switch(&name).err().map(|e| format!("{name}: {e}")));
                let config = refused.map(Err).or_else(|| file.poll());
                let menu = if config.is_some() || Instant::now() >= refresh {
                    refresh = Instant::now() + Duration::from_secs(5);
                    file.menu_entries().ok()
                } else { None };
                if (config.is_some() || menu.is_some()) && replies.send(Update { config, menu }).is_err() { break; }
                match requests.recv_timeout(Duration::from_millis(500)) {
                    Ok(name) => selected = Some(name),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        Self { files: crate::file_inputs::FileInputs::start(), select, updates, menu: Menu::default(), disconnected: false }
    }

    pub fn menu(&self) -> Menu { self.menu.clone() }

    pub fn switch(&self, name: &Name) -> Result<(), String> {
        self.select.try_send(name.clone()).map_err(|e| e.to_string())
    }

    pub fn poll(&mut self) -> Option<ConfigLoad> {
        loop {
            match self.updates.try_recv() {
                Ok(update) => {
                    if let Some(menu) = update.menu { self.menu = menu; }
                    if let Some(Ok((config, _, _))) = &update.config { self.files.configure(config); }
                    if update.config.is_some() { return update.config; }
                }
                Err(TryRecvError::Disconnected) if !self.disconnected => {
                    self.disconnected = true;
                    return Some(Err("Configuration worker stopped".into()));
                }
                Err(_) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_can_poll_while_the_file_worker_has_no_result() {
        let (select, requests) = mpsc::sync_channel(1);
        let (replies, updates) = mpsc::sync_channel(1);
        let mut worker = ConfigWorker { files: Default::default(), select, updates, menu: Menu::default(), disconnected: false };
        assert!(worker.poll().is_none());
        worker.switch(&Name::default()).unwrap();
        assert!(worker.switch(&Name::default()).is_err());
        assert_eq!(requests.recv().unwrap(), Name::default());
        replies.send(Update { config: Some(Err("read failed".into())), menu: None }).unwrap();
        assert!(matches!(worker.poll(), Some(Err(e)) if e == "read failed"));
    }
}
