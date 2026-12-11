//! The pure part of mdfan, shared by the engine process (`fanctld`, `mdfan-engine.exe`) and the
//! window (`fanctl`, `mdfan.exe`): the config format, the status block layout and the window's
//! commands to the engine. No hardware access, no threads, no I/O except the config file.

pub mod config;
pub mod control;
pub mod fancontrol_import;
pub mod status;
