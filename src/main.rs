#![windows_subsystem = "windows"]

mod config;
mod core;
mod correlate;
mod platform;
mod render;

fn main() {
    if let Err(e) = platform::run() {
        platform::alert(&format!(
            "Download Buster を起動・実行できませんでした。\n{e}"
        ));
        std::process::exit(1)
    }
}
