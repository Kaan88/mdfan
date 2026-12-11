//! Build script shared by the three Windows executables.

pub fn embed(description: &str, filename: &str) {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo's OUT_DIR"));
    let icon = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/logo/mdfan.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=../../tools/version-resource.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let icon = icon.to_str().expect("UTF-8 icon path").replace('\\', "/");
    let major = env!("CARGO_PKG_VERSION_MAJOR");
    let minor = env!("CARGO_PKG_VERSION_MINOR");
    let patch = env!("CARGO_PKG_VERSION_PATCH");
    let version = env!("CARGO_PKG_VERSION");
    let numeric = format!("{major},{minor},{patch},0");
    let source = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "{description}"
            VALUE "FileVersion", "{version}"
            VALUE "OriginalFilename", "{filename}"
            VALUE "ProductName", "mdfan"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 0x04B0
    END
END
"#
    );
    let resource = output.join("mdfan.rc");
    std::fs::write(&resource, source).expect("write Windows resource");
    match embed_resource::compile(resource, embed_resource::NONE) {
        embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
        other => println!("cargo:warning=Windows resources were not embedded: {other:?}"),
    }
}
