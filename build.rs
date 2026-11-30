fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=resources/app.manifest");

    #[cfg(target_os = "windows")]
    embed_windows_resources();
}

#[cfg(target_os = "windows")]
fn embed_windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let version = env!("CARGO_PKG_VERSION");
    let numeric_version = parse_file_version(version);
    let icon_path = escape_rc_path(&manifest_dir.join("icons").join("icon.ico"));
    let app_manifest_path = escape_rc_path(&manifest_dir.join("resources").join("app.manifest"));

    let rc_content = format!(
        r#"#pragma code_page(65001)

1 ICON "{icon_path}"
1 24 "{app_manifest_path}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "nerhZ\0"
            VALUE "FileDescription", "Windows Audio Switcher\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "Windows Audio Switcher\0"
            VALUE "OriginalFilename", "Windows Audio Switcher.exe\0"
            VALUE "ProductName", "Windows Audio Switcher\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#,
        major = numeric_version.0,
        minor = numeric_version.1,
        patch = numeric_version.2,
    );

    let rc_path = out_dir.join("app.rc");
    std::fs::write(&rc_path, rc_content).expect("failed to write generated app.rc");
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_optional()
        .expect("failed to compile Windows resources");
}

#[cfg(target_os = "windows")]
fn parse_file_version(version: &str) -> (u16, u16, u16) {
    // Strip any prerelease / build suffix (e.g. "1.2.3-1" -> "1.2.3").
    let core = version.split(['-', '+']).next().unwrap_or("0.0.0");
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

#[cfg(target_os = "windows")]
fn escape_rc_path(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\")
}
