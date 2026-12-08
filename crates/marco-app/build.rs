fn main() {
    // The page is embedded at compile time: rebuild whenever ui/ changes.
    println!("cargo:rerun-if-changed=../../ui");
    tauri_build::build()
}
