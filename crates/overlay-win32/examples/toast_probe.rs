//! Visual probe for Slice 3a: the Leapa "Clip saved" toast, compact status
//! toasts, and the free screen position picker.
//!
//! Run:
//!   cargo run -p overlay-win32 --example toast_probe -- --config D:\leapa-test\toast-placement.json
//!   cargo run -p overlay-win32 --example toast_probe -- --config D:\leapa-test\toast-placement.json --pick
//!
//! Without `--pick` it shows the hero clip-saved toast followed by the compact
//! toasts and prints click-through diagnostics. With `--pick` it first opens
//! the full-screen picker (drag the preview, release to save, Esc cancels),
//! writes the chosen placement to the JSON config, then shows the toasts at
//! that position.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use overlay_win32::{PositionPicker, ToastKind, ToastPlacement, ToastWindow};

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

fn wait_until_hidden(toast: &mut ToastWindow) -> Duration {
    let t0 = Instant::now();
    loop {
        if !toast.pump() {
            break;
        }
        if t0.elapsed() > Duration::from_secs(10) {
            toast.hide();
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    t0.elapsed()
}

fn show_and_check(
    toast: &mut ToastWindow,
    kind: &ToastKind,
    placement: &ToastPlacement,
    duration_ms: u32,
) {
    match toast.show(kind, placement, duration_ms) {
        Ok(()) => {
            let (x, y, w, h) = toast.rect();
            let cx = x + w / 2;
            let cy = y + h / 2;
            println!(
                "toast: \"{}\"  rect=({x}, {y}, {w}x{h})  hwnd=0x{:x}  click_through_style={}  click_through_at_center={}  font={}",
                kind.line(),
                toast.hwnd_raw(),
                toast.is_click_through_style(),
                toast.click_through_at(cx, cy),
                toast.font_family(),
            );
            let took = wait_until_hidden(toast);
            println!(
                "  visible for {:.2}s (auto-faded); visible_now={}",
                took.as_secs_f64(),
                toast.is_visible()
            );
        }
        Err(e) => println!("toast \"{}\" FAILED: {e}", kind.line()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = PathBuf::from(
        arg_value(&args, "--config").unwrap_or_else(|| "overlay-toast-placement.json".into()),
    );
    let pick = args.iter().any(|a| a == "--pick");
    let no_demo = args.iter().any(|a| a == "--no-demo");
    let hold_ms: u32 = arg_value(&args, "--hold")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let mut placement = ToastPlacement::load(&config).unwrap_or_default();
    println!("=== leapa overlay toast probe ===");
    println!(
        "config: {}  loaded placement: anchor={} x={} y={} monitor={}",
        config.display(),
        placement.anchor.label(),
        placement.x,
        placement.y,
        placement.monitor
    );

    let mut toast = match ToastWindow::new() {
        Ok(t) => t,
        Err(e) => {
            println!("ToastWindow::new failed: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "toast window created: hwnd=0x{:x}  click_through_style={}  font={}",
        toast.hwnd_raw(),
        toast.is_click_through_style(),
        toast.font_family()
    );

    // --- free screen position picker ---------------------------------------
    if pick {
        let mut picker = match PositionPicker::new() {
            Ok(p) => p,
            Err(e) => {
                println!("PositionPicker::new failed: {e}");
                std::process::exit(1);
            }
        };
        println!(
            "picker idle: interactive={} (false = click-through style)",
            picker.is_interactive_now()
        );
        println!("PICKER: drag the toast preview across monitors (it snaps to corners/edges),");
        println!("        release the left mouse button to save; Esc or right-click cancels.");
        let preview = ToastKind::clip_saved(30);
        match picker.run(&placement, &preview) {
            Ok(outcome) => {
                println!(
                    "picker result: confirmed={} anchor={} x={} y={} monitor={}",
                    outcome.confirmed,
                    outcome.placement.anchor.label(),
                    outcome.placement.x,
                    outcome.placement.y,
                    outcome.placement.monitor
                );
                println!(
                    "picker after: interactive={} (false = restored WS_EX_TRANSPARENT)  click_through_style_restored={}",
                    picker.is_interactive_now(),
                    !picker.is_interactive_now()
                );
                if outcome.confirmed {
                    placement = outcome.placement;
                    match placement.save(&config) {
                        Ok(()) => println!("saved placement -> {}", config.display()),
                        Err(e) => println!("failed to save placement: {e}"),
                    }
                }
            }
            Err(e) => println!("picker failed: {e}"),
        }
    }

    // --- hero toast + click-through proof -----------------------------------
    let hero = ToastKind::clip_saved(30);
    if hold_ms > 0 {
        // Keep the hero toast on screen for `hold_ms` so a screen capture taken
        // in parallel (capture-engine dump_frame) can verify the real pixels.
        println!(
            "\nHOLDING hero toast \"{}\" at anchor={} monitor={} for {} ms (capture it now)",
            hero.line(),
            placement.anchor.label(),
            placement.monitor,
            hold_ms
        );
        match toast.show(&hero, &placement, hold_ms) {
            Ok(()) => {
                let (x, y, w, h) = toast.rect();
                println!(
                    "toast: \"{}\"  rect=({x}, {y}, {w}x{h})  hwnd=0x{:x}  click_through_style={}  click_through_at_center={}  font={}",
                    hero.line(),
                    toast.hwnd_raw(),
                    toast.is_click_through_style(),
                    toast.click_through_at(x + w / 2, y + h / 2),
                    toast.font_family()
                );
                let t0 = Instant::now();
                while toast.pump() {
                    std::thread::sleep(Duration::from_millis(8));
                }
                println!(
                    "  held for {:.2}s; visible_now={}",
                    t0.elapsed().as_secs_f64(),
                    toast.is_visible()
                );
            }
            Err(e) => println!("toast FAILED: {e}"),
        }
        println!("TOAST_PROBE_OK");
        return;
    }
    println!(
        "\nshowing hero toast \"{}\" at anchor={} monitor={}",
        hero.line(),
        placement.anchor.label(),
        placement.monitor
    );
    show_and_check(&mut toast, &hero, &placement, 0);

    if !no_demo {
        let compact = [
            ToastKind::BookmarkAdded,
            ToastKind::MicMuted,
            ToastKind::MicOn,
            ToastKind::EncoderWarning("H.264 unavailable, using software".into()),
            ToastKind::EncoderRecovered("hardware encoder active".into()),
            ToastKind::clip_saved(30),
        ];
        println!("\ncompact toast sequence:");
        for kind in &compact {
            show_and_check(&mut toast, kind, &placement, 1200);
        }
    }

    // Final click-through sanity check with a toast on screen.
    let _ = toast.show(&hero, &placement, 1500);
    let (x, y, w, h) = toast.rect();
    let (cx, cy) = (x + w / 2, y + h / 2);
    println!(
        "\nclick-through check with toast visible at ({x},{y},{w}x{h}): style_transparent={} window_at_center_is_overlay={}",
        toast.is_click_through_style(),
        !toast.click_through_at(cx, cy)
    );
    wait_until_hidden(&mut toast);
    println!("TOAST_PROBE_OK");
}
