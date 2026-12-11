#[path = "../../tools/version-resource.rs"]
mod version_resource;

fn main() {
    version_resource::embed("mdfan engine", "mdfan-engine.exe");
}
