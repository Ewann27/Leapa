//! Probe for the tray "Open App" pairing helper (Slice 5b):
//! focuses a running Leapa window or launches the shell executable.
//!
//! Run: cargo run -p app-daemon --example open_app

fn main() {
    let status = app_daemon::pairing::focus_or_launch_app();
    println!("open_app: {status}");
}
