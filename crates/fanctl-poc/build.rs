#[path = "../../tools/version-resource.rs"]
mod version_resource;

fn main() {
    version_resource::embed("mdfan hardware diagnostic", "fanctl-poc.exe");
}
