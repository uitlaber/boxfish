//! Puts the icon and the version of `boxfish.exe` into its Windows resources.

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=assets/logo/boxfish.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let var = |name: &str| env::var(name).expect("set by Cargo");
    let version = var("CARGO_PKG_VERSION");
    let numbers = [
        "CARGO_PKG_VERSION_MAJOR",
        "CARGO_PKG_VERSION_MINOR",
        "CARGO_PKG_VERSION_PATCH",
    ]
    .map(var)
    .join(",");
    let description = var("CARGO_PKG_DESCRIPTION").replace('"', "\"\"");
    let icon = PathBuf::from(var("CARGO_MANIFEST_DIR")).join("assets/logo/boxfish.ico");
    // The example that writes the icon is built by this script too, so a
    // missing file must not stop the build.
    let icon = if icon.exists() {
        format!(
            "1 ICON \"{}\"",
            icon.display().to_string().replace('\\', "/")
        )
    } else {
        println!("cargo::warning=assets/logo/boxfish.ico is missing: run the make_icon example");
        String::new()
    };
    // Icon 1 is the one GPUI gives its windows. 041904b0: Russian, Unicode.
    let script = format!(
        r#"#pragma code_page(65001)
{icon}
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "041904b0"
    BEGIN
      VALUE "ProductName", "Boxfish"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "InternalName", "boxfish"
      VALUE "OriginalFilename", "boxfish.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0419, 1200
  END
END
"#
    );
    let path = PathBuf::from(var("OUT_DIR")).join("boxfish.rc");
    fs::write(&path, script).expect("OUT_DIR is writable");
    embed_resource::compile(&path, embed_resource::NONE)
        .manifest_required()
        .expect("the Windows resource compiler");
}
