//! Print the built-in default config (`Config::generic()`) as TOML. This is what the engine
//! and window use to seed `%APPDATA%\mdfan\configs\Default.toml` on a fresh install.
fn main() {
    print!("{}", fanctl_core::config::Config::generic().to_toml());
}
