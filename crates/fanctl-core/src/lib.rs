//! The pure part of mdfan, shared by the engine process (`fanctld`, `mdfan-engine.exe`) and the
//! window (`fanctl`, `mdfan.exe`): the config format, the status block layout and the window's
//! commands to the engine. No fan hardware access or threads. I/O is limited to the config file and board identity,
//! plus the clean environment for programs started elevated (`child_env`).
pub mod calibration;
pub mod config;
pub mod configurations;
pub mod control;
pub mod cooling_map;
pub mod fancontrol_import;
pub mod generator;
pub mod history;
pub mod hold;
#[cfg(windows)]
pub mod object_security;
#[cfg(windows)]
pub mod ownership;
#[cfg(windows)]
pub mod section_security;
pub mod status;

pub mod board;
#[cfg(windows)]
pub mod child_env;
#[cfg(windows)]
pub mod signin;
