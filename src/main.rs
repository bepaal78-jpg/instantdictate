#![cfg_attr(not(test), windows_subsystem = "windows")]

mod animations;
mod app;
mod audio_capture;
mod hotkey_manager;
mod migrate;
mod overlay_ui;
mod settings_store;
mod settings_ui;
mod text_injector;
mod transcription_providers;
mod tray;
mod updater;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if migrate::run(&args) {
        return;
    }
    if args.iter().any(|a| a == "--settings") {
        settings_ui::run();
    } else {
        app::run(args.iter().any(|a| a == "--autostart"));
    }
}
