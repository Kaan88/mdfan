//! The pure part of fanctl, shared by the engine (`fanctld`) and the UI (`fanctl`): the config
//! format, the status block layout, and the engine logic ported from CoolerControl (`engine`, to
//! come). No hardware access, no threads, no I/O except reading and writing the config file.

pub mod config;
pub mod status;
