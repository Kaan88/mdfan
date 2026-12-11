//! Print the built-in default config (the translation of `balanced.json`) as TOML.
fn main() {
    print!("{}", fanctl_core::config::Config::balanced().to_toml());
}
