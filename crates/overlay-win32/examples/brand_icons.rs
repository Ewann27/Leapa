//! Writes the Leapa brand icon files (PNG + ICO) for the Tauri shell and
//! bundle from the same Direct2D brand tile used by the tray icon.
//!
//! Usage: `cargo run -p overlay-win32 --example brand_icons -- <out_dir>`

use std::fs;
use std::io::Write;
use std::path::PathBuf;

fn png_bytes(size: u32) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let img = overlay_win32::render_brand_icon_rgba(size)?;
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.width, img.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?;
        writer.write_image_data(&img.rgba)?;
    }
    Ok(out)
}

fn ico_bytes(sizes: &[u32]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut images = Vec::new();
    for &s in sizes {
        images.push((s, png_bytes(s)?));
    }
    let mut out = Vec::new();
    out.write_all(&0u16.to_le_bytes())?; // reserved
    out.write_all(&1u16.to_le_bytes())?; // type = icon
    out.write_all(&(images.len() as u16).to_le_bytes())?;
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, data) in &images {
        let dim = if *s >= 256 { 0u8 } else { *s as u8 };
        out.write_all(&[dim, dim, 0, 0])?;
        out.write_all(&1u16.to_le_bytes())?; // planes
        out.write_all(&32u16.to_le_bytes())?; // bpp
        out.write_all(&(data.len() as u32).to_le_bytes())?;
        out.write_all(&offset.to_le_bytes())?;
        offset += data.len() as u32;
    }
    for (_, data) in &images {
        out.write_all(data)?;
    }
    Ok(out)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir: PathBuf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("src-tauri/icons"));
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("32x32.png"), png_bytes(32)?)?;
    fs::write(dir.join("128x128.png"), png_bytes(128)?)?;
    fs::write(dir.join("128x128@2x.png"), png_bytes(256)?)?;
    fs::write(dir.join("icon.png"), png_bytes(256)?)?;
    fs::write(dir.join("icon.ico"), ico_bytes(&[16, 32, 48, 256])?)?;
    println!("icons written to {}", dir.display());
    Ok(())
}
