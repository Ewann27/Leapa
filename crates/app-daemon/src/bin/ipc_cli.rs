//! Tiny named-pipe client for the Leapa daemon IPC boundary (Slice 3c).
//!
//! Attaches to `\\.\pipe\leapa-daemon`, prints the daemon's `IpcEvent` lines
//! (first line is the `Snapshot`), optionally sends `IpcCommand` JSON lines,
//! and exits after `--seconds` (default 3 s, 0 = stay attached until Ctrl+C).
//!
//! Run:
//!   cargo run -p app-daemon --bin ipc_cli
//!   cargo run -p app-daemon --bin ipc_cli -- --seconds 4 --send '{"SaveClip":null}' --send '{"SetMicMuted":{"muted":true}}'

use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pipe = app_daemon::ipc::PIPE_NAME.to_string();
    let mut seconds = 3.0f32;
    let mut sends: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pipe" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    pipe = v.clone();
                }
            }
            "--seconds" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|v| v.parse::<f32>().ok()) {
                    seconds = v;
                }
            }
            "--send" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    sends.push(v.clone());
                }
            }
            "-h" | "--help" => {
                println!(
                    "ipc_cli [--pipe <name>] [--seconds <n>] [--send '<IpcCommand JSON>']...\n\
                     pipe default: {}",
                    app_daemon::ipc::PIPE_NAME
                );
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    // Connect (retry briefly — the daemon creates the pipe instance lazily).
    let mut stream = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)
        {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let Some(mut stream) = stream else {
        eprintln!("ipc_cli: could not connect to {pipe} (is leapa-daemon running?)");
        std::process::exit(1);
    };
    println!("ipc_cli: connected to {pipe}");

    let reader = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ipc_cli: clone handle failed: {e}");
            std::process::exit(1);
        }
    };
    std::thread::spawn(move || {
        let reader = BufReader::new(reader);
        for line in reader.lines() {
            match line {
                Ok(l) => println!("{l}"),
                Err(_) => break,
            }
        }
    });

    for cmd in &sends {
        std::thread::sleep(Duration::from_millis(200));
        if writeln!(stream, "{cmd}").is_err() || stream.flush().is_err() {
            eprintln!("ipc_cli: send failed: {cmd}");
            break;
        }
        println!("ipc_cli: sent {cmd}");
    }

    if seconds <= 0.0 {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    std::thread::sleep(Duration::from_secs_f32(seconds));
    println!("ipc_cli: done");
    std::process::exit(0);
}
