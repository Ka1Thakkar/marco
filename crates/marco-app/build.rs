fn main() {
    // The page is embedded at compile time: rebuild whenever ui/dist changes.
    println!("cargo:rerun-if-changed=../../ui/dist");
    tauri_build::build()
}
