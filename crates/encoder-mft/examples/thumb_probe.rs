//! Thumbnail probe (Slice 5 hotfix): decode the first frame of a clip with the
//! same `grab_thumbnail_rgba` the Library uses and report exact errors.
//!
//! Run: cargo run -p encoder-mft --example thumb_probe -- <file.mp4> [out.png]

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: thumb_probe <file.mp4> [out.png]");
        std::process::exit(2);
    };
    match encoder_mft::grab_thumbnail_rgba(&path, 320) {
        Ok(t) => {
            println!(
                "thumb_probe: OK {}x{} rgba={} bytes",
                t.width,
                t.height,
                t.rgba.len()
            );
            if let Some(out) = std::env::args().nth(2) {
                let mut bytes = Vec::new();
                {
                    let mut enc = png::Encoder::new(&mut bytes, t.width, t.height);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(png::BitDepth::Eight);
                    let mut w = enc.write_header().expect("png header");
                    w.write_image_data(&t.rgba).expect("png data");
                }
                std::fs::write(&out, bytes).expect("write png");
                println!("thumb_probe: wrote {out}");
            }
        }
        Err(e) => {
            println!("thumb_probe: ERR {e}");
            std::process::exit(1);
        }
    }
}
