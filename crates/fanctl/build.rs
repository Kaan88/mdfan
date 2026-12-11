#[path = "../../tools/version-resource.rs"]
mod version_resource;

fn main() {
    version_resource::embed("mdfan fan controller", "mdfan.exe");
}
