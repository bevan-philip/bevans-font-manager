use std::path::PathBuf;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_resources();
    }
}

/// Embeds the application icon as icon resource 1, which GPUI's Windows
/// platform loads for the window and taskbar, and a version resource whose
/// FileDescription is the name the taskbar shows.
fn embed_windows_resources() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let version = env("CARGO_PKG_VERSION");
    let numbers: Vec<u16> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    let [major, minor, patch] = [0, 1, 2].map(|i| numbers.get(i).copied().unwrap_or(0));
    let icon = PathBuf::from(env("CARGO_MANIFEST_DIR")).join("assets/icon.ico");
    let icon = icon.display().to_string().replace('\\', "/");
    let rc = format!(
        r#"#include <winver.h>

1 ICON "{icon}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "080904B0"
    BEGIN
      VALUE "CompanyName", "Bevan Philip"
      VALUE "FileDescription", "Bevan's Font Manager"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "bfm-desktop"
      VALUE "OriginalFilename", "bfm-desktop.exe"
      VALUE "ProductName", "Bevan's Font Manager"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0809, 1200
  END
END
"#
    );
    let rc_path = PathBuf::from(env("OUT_DIR")).join("bfm.rc");
    std::fs::write(&rc_path, rc).expect("failed to write the resource script");
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_optional()
        .expect("failed to embed the Windows resources");
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}
