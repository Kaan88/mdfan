//! Print the built-in default config (`Config::generic()`) as TOML. This is what the engine
//! and the window use while there is no `%APPDATA%\mdfan\config.toml`.
fn main() {
    print!("{}", fanctl_core::config::Config::generic().to_toml());
}
