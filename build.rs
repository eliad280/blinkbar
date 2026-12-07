use std::path::Path;

// app.rc plus a VERSIONINFO block generated from the version in Cargo.toml,
// so the exe's file properties always show the release version
fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();

    let mut nums: Vec<u32> = version.split(['.', '-']).map(|p| p.parse().unwrap_or(0)).collect();
    nums.resize(4, 0);
    let comma = format!("{},{},{},{}", nums[0], nums[1], nums[2], nums[3]);

    // paths inside the generated .rc must be absolute (it lives in OUT_DIR)
    let abs = |f: &str| Path::new(&manifest_dir).join(f).to_string_lossy().replace('\\', "/");
    let rc = format!(
        r#"1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {comma}
PRODUCTVERSION {comma}
{{
    BLOCK "StringFileInfo"
    {{
        BLOCK "040904B0"
        {{
            VALUE "ProductName", "BlinkBar"
            VALUE "FileDescription", "BlinkBar"
            VALUE "FileVersion", "{version}"
            VALUE "ProductVersion", "{version}"
        }}
    }}
    BLOCK "VarFileInfo"
    {{
        VALUE "Translation", 0x409, 1200
    }}
}}
"#,
        icon = abs("icon.ico"),
        manifest = abs("app.manifest"),
    );
    let rc_path = Path::new(&out_dir).join("app_generated.rc");
    std::fs::write(&rc_path, rc).unwrap();

    for f in ["build.rs", "Cargo.toml", "icon.ico", "app.manifest"] {
        println!("cargo:rerun-if-changed={f}");
    }
    embed_resource::compile(&rc_path, embed_resource::NONE).manifest_required().unwrap();
}
