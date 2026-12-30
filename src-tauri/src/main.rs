#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Some(code) = tiny_dictate_lib::run_update_helper() {
        std::process::exit(code);
    }
    if let Err(error) = tiny_dictate_lib::run() {
        eprintln!("tiny-dictate: {error}");
        std::process::exit(1);
    }
}
