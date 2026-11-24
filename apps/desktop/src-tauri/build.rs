fn main() {
    // The update site address is compiled in (src/updates.rs).
    println!("cargo:rerun-if-env-changed=NC_UPDATE_URL");
    tauri_build::build();
}
