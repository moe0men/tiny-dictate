#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(error) = tiny_dictate_lib::run() {
        eprintln!("tiny-dictate: {error}");
        std::process::exit(1);
    }
}
