//! Print the hardware video-encoder capabilities of this machine (not part of
//! the API). Run:  cargo run -p encoder-mft --example caps

fn main() {
    let caps = encoder_mft::detect_encoder_caps();
    println!(
        "hardware encoders: {}",
        if caps.any_hardware { "present" } else { "NONE" }
    );
    for (name, ok) in [("H.264", caps.h264), ("HEVC", caps.hevc), ("AV1", caps.av1)] {
        println!("  {name}: {}", if ok { "supported" } else { "no" });
    }
}
