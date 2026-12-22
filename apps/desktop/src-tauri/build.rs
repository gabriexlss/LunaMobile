fn main() {
    let is_windows_target = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    if is_windows_target || cfg!(feature = "tauri-runtime") {
        #[cfg(any(target_os = "windows", feature = "tauri-runtime"))]
        tauri_build::build();
    }
}
