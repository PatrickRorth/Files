fn main() {
    // Rebuild when an icon changes; otherwise Cargo keeps the old icon baked into files.exe.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
