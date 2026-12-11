//! Embeds the brand icon (`assets/logo/mdfan.ico`) as the first resource (id 1) of
//! `mdfan-engine.exe`, so Windows shows it on the Task Manager entry, the UAC prompt and the
//! Alt-Tab list. Without a resource compiler the exe is built without the icon, with a
//! `cargo:warning` to say so; the tray icon does not depend on it.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match embed_resource::compile("mdfan-engine.rc", embed_resource::NONE) {
            embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
            embed_resource::CompilationResult::NotAttempted(why) => {
                println!("cargo:warning=the icon was not embedded (no resource compiler): {why}");
            }
            other => println!("cargo:warning=the icon was not embedded: {other:?}"),
        }
    }
}
