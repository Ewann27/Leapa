//! Print every active audio-emitting app + its root PID (not part of the API).
//! Run:  cargo run -p audio-engine --example sessions

fn main() {
    match audio_engine::discover_audio_sessions() {
        Ok(apps) => {
            println!("discovered {} audio app(s):", apps.len());
            for a in &apps {
                println!(
                    "  root_pid={:<6} proc={:<22} session_pid={:<6} sys_sounds={} name={:?}",
                    a.root_pid, a.process_name, a.pid, a.is_system_sounds, a.name
                );
            }
            println!("SESSIONS_OK");
        }
        Err(e) => println!("discover failed: {e}"),
    }
    // Prove the IMMNotificationClient registration path works.
    match audio_engine::DeviceWatcher::register() {
        Ok(w) => println!("device watcher registered OK (changed={})", w.changed()),
        Err(e) => println!("device watcher failed: {e}"),
    }
}
