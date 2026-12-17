//! Windows shows a program's name and icon in Task Manager and when it asks whether the program may
//! use the network. Without them people see a bare file name and have no way to know whose it is.

/// The app's version, the one number that a release changes: every computer's page shows it.
fn app_version() -> String {
    let settings = "../../apps/desktop/src-tauri/tauri.conf.json";
    println!("cargo:rerun-if-changed={settings}");
    std::fs::read_to_string(settings)
        .ok()
        .and_then(|text| {
            let after = text.split("\"version\":").nth(1)?;
            Some(after.split('"').nth(1)?.to_string())
        })
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap_or_default())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let version = app_version();
    println!("cargo:rustc-env=NC_VERSION={version}");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let icon = "../../apps/desktop/src-tauri/icons/icon.ico";
        println!("cargo:rerun-if-changed={icon}");
        // 1.2.3 as Windows keeps it: four numbers of 16 bits each.
        let parts = version.split('.').map(|part| part.parse().unwrap_or(0));
        let number = parts
            .chain(std::iter::repeat(0u64))
            .take(4)
            .fold(0, |number, part| number << 16 | part);
        let mut program = tauri_winres::WindowsResource::new();
        program
            .set("FileDescription", "Ncompute background service")
            .set("ProductName", "Ncompute")
            .set("ProductVersion", &version)
            .set("FileVersion", &version)
            .set("CompanyName", "Ncompute")
            .set(
                "LegalCopyright",
                "Copyright 2026 Ncompute. All rights reserved.",
            )
            .set_version_info(tauri_winres::VersionInfo::FILEVERSION, number)
            .set_version_info(tauri_winres::VersionInfo::PRODUCTVERSION, number)
            .set_icon(icon);
        program
            .compile()
            .expect("the program's name and icon (needs the Windows SDK)");
    }
}
