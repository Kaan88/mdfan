//! Embeds the brand icon (`assets/logo/mdfan.ico`) as the first resource (id 1) of
//! `mdfan.exe`. The toolkit's window carries no icon of its own on Windows, so the app loads
//! this resource and sends it to its top-level window with `WM_SETICON`
//! (`app/icon.rs`). Without a resource compiler the exe is built without the icon, with a
//! `cargo:warning` to say so; the window still runs.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match embed_resource::compile("mdfan.rc", embed_resource::NONE) {
            embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
            embed_resource::CompilationResult::NotAttempted(why) => {
                println!("cargo:warning=the icon was not embedded (no resource compiler): {why}");
            }
            other => println!("cargo:warning=the icon was not embedded: {other:?}"),
        }
    }
}
