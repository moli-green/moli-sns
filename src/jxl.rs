use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use image::{DynamicImage, GenericImageView, ImageFormat};
use tempfile::TempDir;

use moli_core::jxl::{EncodedImage, build_encoded_image};
use moli_core::protocol::{CHUNK_SIZE, ImageMode, ImageProfile};

/// Trait abstracting JXL encoding so `cjxl` CLI can later be swapped for a pure-Rust/Wasm encoder.
pub trait JxlEncoder: Send + Sync {
    fn encode_profile(&self, raw_image_bytes: &[u8], profile: ImageProfile) -> Result<EncodedImage>;
}

#[derive(Debug, Default, Clone)]
pub struct CjxlCliEncoder;

impl JxlEncoder for CjxlCliEncoder {
    fn encode_profile(&self, raw_image_bytes: &[u8], profile: ImageProfile) -> Result<EncodedImage> {
        let img = image::load_from_memory(raw_image_bytes)
            .context("failed to decode input image")?;

        let max_edge = match profile {
            ImageProfile::Thumb => 512,
            ImageProfile::Main => 1600,
            ImageProfile::Orig => u32::MAX,
        };

        let resized = resize_max_edge(&img, max_edge);
        let (width, height) = resized.dimensions();

        let (jxl_bytes, mode, final_w, final_h) = match profile {
            ImageProfile::Thumb => encode_thumb_with_limit(&img, &resized, width, height)?,
            ImageProfile::Main => encode_main_with_limit(&resized, width, height)?,
            ImageProfile::Orig => {
                let (bytes, mode) = dual_mode_compete(&resized, 2.0)?;
                (bytes, mode, width, height)
            }
        };

        Ok(build_encoded_image(profile, final_w, final_h, mode, jxl_bytes))
    }
}

fn resize_max_edge(img: &DynamicImage, max_edge: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    let longest = w.max(h);
    if longest <= max_edge {
        return DynamicImage::ImageRgba8(img.to_rgba8());
    }
    img.resize(max_edge, max_edge, image::imageops::FilterType::Lanczos3)
}

fn encode_thumb_with_limit(
    orig: &DynamicImage,
    first_resized: &DynamicImage,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, ImageMode, u32, u32)> {
    let mut distance = 3.0_f32;
    while distance <= 5.01 {
        let (bytes, mode) = dual_mode_compete(first_resized, distance)?;
        if bytes.len() <= CHUNK_SIZE {
            return Ok((bytes, mode, w, h));
        }
        distance += 0.5;
    }

    let smaller = resize_max_edge(orig, 384);
    let (sw, sh) = smaller.dimensions();
    let mut distance = 3.5_f32;
    while distance <= 5.51 {
        let (bytes, mode) = dual_mode_compete(&smaller, distance)?;
        if bytes.len() <= CHUNK_SIZE {
            return Ok((bytes, mode, sw, sh));
        }
        distance += 0.5;
    }

    let (bytes, mode) = dual_mode_compete(&smaller, 6.0)?;
    if bytes.len() > CHUNK_SIZE {
        bail!(
            "thumbnail still exceeds CHUNK_SIZE ({} > {})",
            bytes.len(),
            CHUNK_SIZE
        );
    }
    Ok((bytes, mode, sw, sh))
}

fn encode_main_with_limit(
    resized: &DynamicImage,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, ImageMode, u32, u32)> {
    let (bytes, mode) = dual_mode_compete(resized, 3.0)?;
    if bytes.len() <= 204_800 {
        return Ok((bytes, mode, w, h));
    }
    let (bytes2, mode2) = dual_mode_compete(resized, 3.5)?;
    Ok((bytes2, mode2, w, h))
}

fn dual_mode_compete(img: &DynamicImage, distance: f32) -> Result<(Vec<u8>, ImageMode)> {
    let tmp = TempDir::new().context("failed to create temp dir")?;
    let input_png = tmp.path().join("input.png");
    img.save_with_format(&input_png, ImageFormat::Png)
        .context("failed to write temporary PNG")?;

    let vardct_path = tmp.path().join("out_vardct.jxl");
    let modular_path = tmp.path().join("out_modular.jxl");

    run_cjxl(&input_png, &vardct_path, distance, 0)?;
    run_cjxl(&input_png, &modular_path, distance, 1)?;

    let vardct_bytes = std::fs::read(&vardct_path).context("failed to read vardct jxl")?;
    let modular_bytes = std::fs::read(&modular_path).context("failed to read modular jxl")?;

    if vardct_bytes.len() <= modular_bytes.len() {
        Ok((vardct_bytes, ImageMode::VarDct))
    } else {
        Ok((modular_bytes, ImageMode::Modular))
    }
}

fn run_cjxl(input: &Path, output: &Path, distance: f32, modular: u8) -> Result<()> {
    let status = Command::new("cjxl")
        .arg(input)
        .arg(output)
        .arg("-p")
        .arg("-e")
        .arg("7")
        .arg("-d")
        .arg(format!("{distance:.1}"))
        .arg("-m")
        .arg(modular.to_string())
        .arg("--quiet")
        .output()
        .context("failed to execute cjxl")?;

    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        bail!("cjxl failed: {stderr}");
    }
    Ok(())
}

/// Encode a square 128x128 avatar into compact JXL bytes (<= 16 KB).
pub fn encode_avatar_jxl(raw_image_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(raw_image_bytes)
        .context("failed to decode avatar image")?;
    let (w, h) = img.dimensions();
    let side = w.min(h);
    let x0 = (w - side) / 2;
    let y0 = (h - side) / 2;
    let cropped = img.crop_imm(x0, y0, side, side);
    let resized = cropped.resize_exact(128, 128, image::imageops::FilterType::Lanczos3);

    for d in [3.0_f32, 4.0, 5.0] {
        let (bytes, _) = dual_mode_compete(&resized, d)?;
        if bytes.len() <= 16_384 {
            return Ok(bytes);
        }
    }
    let (bytes, _) = dual_mode_compete(&resized, 6.0)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;
    use moli_core::jxl::{ProgressiveJxlDecoder, decode_jxl_to_png};
    use std::io::Cursor;

    fn make_sample_png(width: u32, height: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let r = ((x * 255) / width.max(1)) as u8;
                let g = ((y * 255) / height.max(1)) as u8;
                let b = if (x / 16 + y / 16) % 2 == 0 { 200 } else { 40 };
                img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
            }
        }
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn test_encode_and_progressive_decode() {
        let sample = make_sample_png(800, 600);
        let encoder = CjxlCliEncoder;

        let thumb = encoder.encode_profile(&sample, ImageProfile::Thumb).unwrap();
        assert!(thumb.meta.total_bytes <= CHUNK_SIZE);
        assert_eq!(thumb.meta.chunk_count, 1);
        let thumb_png = decode_jxl_to_png(&thumb.jxl_bytes).unwrap();
        assert!(!thumb_png.is_empty());

        let main = encoder.encode_profile(&sample, ImageProfile::Main).unwrap();
        assert!(main.meta.chunk_count >= 1);

        let mut decoder = ProgressiveJxlDecoder::new(&main.meta);
        let mut final_png = None;
        for (idx, chunk) in main.chunks.iter().enumerate() {
            let step = decoder.push_chunk(idx, chunk.clone()).unwrap();
            if step.is_complete {
                final_png = step.png_bytes;
            }
        }
        assert!(final_png.is_some());
    }
}
