use std::collections::BTreeMap;
use std::io::Cursor;

use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageFormat, RgbaImage};
use jxl_oxide::{InitializeResult, JxlImage, Render};

use crate::protocol::{CHUNK_SIZE, ImageMeta, ImageMode, ImageProfile};

pub const MAX_JXL_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_JXL_DIMENSION: u32 = 4096;
pub const MAX_JXL_PIXELS: u64 = 16_777_216;

pub fn validate_jxl_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        bail!("invalid JXL dimensions: {width}x{height}");
    }
    if width > MAX_JXL_DIMENSION || height > MAX_JXL_DIMENSION {
        bail!("JXL dimensions {width}x{height} exceed limit ({MAX_JXL_DIMENSION}px)");
    }
    let pixels = (width as u64).saturating_mul(height as u64);
    if pixels > MAX_JXL_PIXELS {
        bail!("JXL pixel count {pixels} exceeds limit ({MAX_JXL_PIXELS})");
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct EncodedImage {
    pub meta: ImageMeta,
    pub jxl_bytes: Vec<u8>,
    pub chunks: Vec<Vec<u8>>,
}

/// Build `EncodedImage` (with BLAKE3 `image_id` and 30KB chunks) from raw JXL bytes.
pub fn build_encoded_image(
    profile: ImageProfile,
    width: u32,
    height: u32,
    mode: ImageMode,
    jxl_bytes: Vec<u8>,
) -> EncodedImage {
    let image_id = blake3::hash(&jxl_bytes).to_hex().to_string();
    let total_bytes = jxl_bytes.len();
    let chunks: Vec<Vec<u8>> = jxl_bytes.chunks(CHUNK_SIZE).map(|c| c.to_vec()).collect();
    let chunk_count = chunks.len();

    EncodedImage {
        meta: ImageMeta {
            image_id,
            profile,
            width,
            height,
            total_bytes,
            chunk_count,
            mode,
            dht_key: None,
        },
        jxl_bytes,
        chunks,
    }
}

/// Decode a complete JXL binary into PNG bytes.
pub fn decode_jxl_to_png(jxl_bytes: &[u8]) -> Result<Vec<u8>> {
    if jxl_bytes.len() > MAX_JXL_INPUT_BYTES {
        bail!("JXL payload too large ({} bytes)", jxl_bytes.len());
    }
    let mut uninit = JxlImage::builder().build_uninit();
    uninit
        .feed_bytes(jxl_bytes)
        .map_err(|e| anyhow::anyhow!("jxl feed_bytes: {e}"))?;
    let mut img = match uninit
        .try_init()
        .map_err(|e| anyhow::anyhow!("jxl try_init: {e}"))?
    {
        InitializeResult::Initialized(img) => img,
        InitializeResult::NeedMoreData(_) => bail!("incomplete JXL header"),
    };
    validate_jxl_dimensions(img.width(), img.height())?;
    img.finalize()
        .map_err(|e| anyhow::anyhow!("jxl finalize: {e}"))?;
    let render = img
        .render_frame(0)
        .map_err(|e| anyhow::anyhow!("jxl render_frame: {e}"))?;
    render_to_png(&render)
}

/// Decode a complete JXL binary into `(width, height, rgba_bytes)`.
pub fn decode_jxl_to_rgba(jxl_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if jxl_bytes.len() > MAX_JXL_INPUT_BYTES {
        bail!("JXL payload too large ({} bytes)", jxl_bytes.len());
    }
    let mut uninit = JxlImage::builder().build_uninit();
    uninit
        .feed_bytes(jxl_bytes)
        .map_err(|e| anyhow::anyhow!("jxl feed_bytes: {e}"))?;
    let mut img = match uninit
        .try_init()
        .map_err(|e| anyhow::anyhow!("jxl try_init: {e}"))?
    {
        InitializeResult::Initialized(img) => img,
        InitializeResult::NeedMoreData(_) => bail!("incomplete JXL header"),
    };
    validate_jxl_dimensions(img.width(), img.height())?;
    img.finalize()
        .map_err(|e| anyhow::anyhow!("jxl finalize: {e}"))?;
    let render = img
        .render_frame(0)
        .map_err(|e| anyhow::anyhow!("jxl render_frame: {e}"))?;
    Ok(render_to_rgba(&render))
}

/// Progressive decoder that accepts out-of-order chunks and renders intermediate frames
/// according to `veilid_jxl_spec.md`.
pub struct ProgressiveJxlDecoder {
    expected_id: String,
    chunk_count: usize,
    mode: ImageMode,
    received_chunks: BTreeMap<usize, Vec<u8>>,
    next_expected_index: usize,
    pending_bytes: Vec<u8>,
    uninit: Option<jxl_oxide::UninitializedJxlImage>,
    initialized: Option<JxlImage>,
    contiguous_chunks_fed: usize,
}

#[derive(Debug, Clone)]
pub struct ProgressiveStep {
    pub received_count: usize,
    pub chunk_count: usize,
    pub png_bytes: Option<Vec<u8>>,
    pub is_complete: bool,
}

impl ProgressiveJxlDecoder {
    pub fn new(meta: &ImageMeta) -> Self {
        Self {
            expected_id: meta.image_id.clone(),
            chunk_count: meta.chunk_count,
            mode: meta.mode,
            received_chunks: BTreeMap::new(),
            next_expected_index: 0,
            pending_bytes: Vec::new(),
            uninit: Some(JxlImage::builder().build_uninit()),
            initialized: None,
            contiguous_chunks_fed: 0,
        }
    }

    pub fn push_chunk(&mut self, chunk_index: usize, data: Vec<u8>) -> Result<ProgressiveStep> {
        if chunk_index >= self.chunk_count {
            bail!("chunk_index {chunk_index} out of range ({})", self.chunk_count);
        }
        let current_bytes: usize = self.received_chunks.values().map(|c| c.len()).sum();
        if current_bytes.saturating_add(data.len()) > MAX_JXL_INPUT_BYTES {
            bail!("progressive JXL payload exceeds max size ({MAX_JXL_INPUT_BYTES} bytes)");
        }
        self.received_chunks.entry(chunk_index).or_insert(data);

        while let Some(chunk_data) = self.received_chunks.get(&self.next_expected_index) {
            self.pending_bytes.extend_from_slice(chunk_data);
            self.feed_pending()?;
            self.next_expected_index += 1;
            self.contiguous_chunks_fed += 1;
        }

        let is_complete = self.next_expected_index == self.chunk_count;
        if is_complete {
            let mut hasher = blake3::Hasher::new();
            for idx in 0..self.chunk_count {
                if let Some(c) = self.received_chunks.get(&idx) {
                    hasher.update(c);
                }
            }
            let actual_id = hasher.finalize().to_hex().to_string();
            if actual_id != self.expected_id {
                bail!("BLAKE3 mismatch: expected {}, got {actual_id}", self.expected_id);
            }

            if let Some(img) = self.initialized.as_mut() {
                img.finalize()
                    .map_err(|e| anyhow::anyhow!("jxl finalize: {e}"))?;
                let render = img
                    .render_frame(0)
                    .map_err(|e| anyhow::anyhow!("jxl render_frame: {e}"))?;
                let png = render_to_png(&render)?;
                return Ok(ProgressiveStep {
                    received_count: self.received_chunks.len(),
                    chunk_count: self.chunk_count,
                    png_bytes: Some(png),
                    is_complete: true,
                });
            }
        }

        let min_chunks_for_preview = match self.mode {
            ImageMode::Modular => 1,
            ImageMode::VarDct => 2,
        };

        let png_bytes = if self.contiguous_chunks_fed >= min_chunks_for_preview {
            if let Some(img) = self.initialized.as_mut() {
                match img.render_loading_frame() {
                    Ok(render) => render_to_png(&render).ok(),
                    Err(_) => None,
                }
            } else {
                None
            }
        } else {
            None
        };

        Ok(ProgressiveStep {
            received_count: self.received_chunks.len(),
            chunk_count: self.chunk_count,
            png_bytes,
            is_complete: false,
        })
    }

    fn feed_pending(&mut self) -> Result<()> {
        if self.pending_bytes.is_empty() {
            return Ok(());
        }

        if let Some(mut uninit) = self.uninit.take() {
            let consumed = uninit
                .feed_bytes(&self.pending_bytes)
                .map_err(|e| anyhow::anyhow!("jxl feed_bytes: {e}"))?;
            self.pending_bytes.drain(..consumed);
            match uninit
                .try_init()
                .map_err(|e| anyhow::anyhow!("jxl try_init: {e}"))?
            {
                InitializeResult::NeedMoreData(u) => {
                    self.uninit = Some(u);
                }
                InitializeResult::Initialized(img) => {
                    validate_jxl_dimensions(img.width(), img.height())?;
                    self.initialized = Some(img);
                }
            }
        }

        if let Some(img) = self.initialized.as_mut()
            && !self.pending_bytes.is_empty()
        {
            let consumed = img
                .feed_bytes(&self.pending_bytes)
                .map_err(|e| anyhow::anyhow!("jxl feed_bytes: {e}"))?;
            self.pending_bytes.drain(..consumed);
        }

        Ok(())
    }
}

pub fn render_to_rgba(render: &Render) -> (u32, u32, Vec<u8>) {
    let fb = render.image_all_channels();
    let w = fb.width() as u32;
    let h = fb.height() as u32;
    let ch = fb.channels();
    let buf = fb.buf();

    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };

    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) as usize) * ch;
            match ch {
                1 => {
                    let g = to_u8(buf[idx]);
                    rgba.extend_from_slice(&[g, g, g, 255]);
                }
                2 => {
                    let g = to_u8(buf[idx]);
                    let a = to_u8(buf[idx + 1]);
                    rgba.extend_from_slice(&[g, g, g, a]);
                }
                3 => {
                    rgba.extend_from_slice(&[
                        to_u8(buf[idx]),
                        to_u8(buf[idx + 1]),
                        to_u8(buf[idx + 2]),
                        255,
                    ]);
                }
                _ => {
                    rgba.extend_from_slice(&[
                        to_u8(buf[idx]),
                        to_u8(buf[idx + 1]),
                        to_u8(buf[idx + 2]),
                        to_u8(buf[idx + 3]),
                    ]);
                }
            }
        }
    }
    (w, h, rgba)
}

pub fn render_to_png(render: &Render) -> Result<Vec<u8>> {
    let (w, h, rgba_bytes) = render_to_rgba(render);
    let rgba = RgbaImage::from_raw(w, h, rgba_bytes)
        .context("failed to construct RgbaImage")?;
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(rgba)
        .write_to(&mut out, ImageFormat::Png)
        .context("failed to encode PNG")?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_or_zero_jxl_dimensions() {
        assert!(validate_jxl_dimensions(1600, 1200).is_ok());
        assert!(validate_jxl_dimensions(MAX_JXL_DIMENSION, MAX_JXL_DIMENSION).is_ok());
        assert!(validate_jxl_dimensions(0, 100).is_err());
        assert!(validate_jxl_dimensions(100, 0).is_err());
        assert!(validate_jxl_dimensions(MAX_JXL_DIMENSION + 1, 100).is_err());
        assert!(validate_jxl_dimensions(100, MAX_JXL_DIMENSION + 1).is_err());
    }

    #[test]
    fn rejects_oversized_jxl_payload() {
        let huge = vec![0u8; MAX_JXL_INPUT_BYTES + 1];
        assert!(decode_jxl_to_png(&huge).is_err());
        assert!(decode_jxl_to_rgba(&huge).is_err());
    }
}
