fn main() {
    // Without this Cargo keeps the old icon in the exe after the files change
    println!("cargo:rerun-if-changed=../src-tauri/icons");
    tauri_build::build()
}
