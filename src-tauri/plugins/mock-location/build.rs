const COMMANDS: &[&str] = &["start", "stop", "status", "locate"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
