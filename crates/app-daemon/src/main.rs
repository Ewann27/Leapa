//! `leapa-daemon` — headless orchestrator binary (Phase 3, Slice 3c).
//!
//! Wires capture + multi-track audio + encoder + replay ring + overlay HUD
//! (toast + quick panel) + system tray + hotkeys + the named-pipe IPC channel.
//! Reads `config.json` (created with defaults on first run) and runs until the
//! tray "Quit" item, Ctrl+C, or `--run-seconds`.
//!
//! Run:
//!   cargo run -p app-daemon --bin leapa-daemon -- --config D:\leapa-test\leapa-config.json
//!   cargo run -p app-daemon --bin leapa-daemon -- --config D:\leapa-test\leapa-config.json --run-seconds 20

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

fn print_usage() {
    println!(
        "leapa-daemon — headless orchestrator (Slice 3c)\n\
         \n\
         USAGE: leapa-daemon [--config <path>] [--run-seconds <n>]\n\
         \x20 --config <path>       config.json path (default ./leapa-config.json)\n\
         \x20 --run-seconds <n>     optional auto-shutdown after n seconds\n\
         \x20 -h, --help            show this help\n\
         \n\
         IPC: named pipe \\\\.\\pipe\\leapa-daemon (newline-delimited JSON:\n\
         \x20    client sends core_types::IpcCommand, daemon sends IpcEvent lines,\n\
         \x20    first line after attach is IpcEvent::Snapshot)."
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = PathBuf::from("leapa-config.json");
    let mut run_seconds: Option<f32> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 1;
                match args.get(i) {
                    Some(v) => config = PathBuf::from(v),
                    None => {
                        eprintln!("error: --config needs a path");
                        std::process::exit(2);
                    }
                }
            }
            "--run-seconds" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<f32>().ok()) {
                    Some(v) => run_seconds = Some(v),
                    None => {
                        eprintln!("error: --run-seconds needs a number");
                        std::process::exit(2);
                    }
                }
            }
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other => {
                eprintln!("error: unknown flag '{other}'\n");
                print_usage();
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if let Err(e) = app_daemon::engine::run(&config, run_seconds) {
        eprintln!("leapa-daemon fatal: {e}");
        std::process::exit(1);
    }
}
