//! **smol-img** — Melt your image bytes with zero perceptible quality loss!
//!
//! 100% MIT/BSD/Apache-2.0 licensed image minifier for PNG, JPEG, and WebP driven by a
//! closed-loop dual human-visual-system (HVS) quality gate (**SSIMULACRA2** + **Butteraugli**)
//! with automatic **ICC → sRGB** color management (`moxcms`).

pub mod codecs;
pub mod metrics;
#[cfg(feature = "cli")]
pub mod mcp;
#[cfg(feature = "cli")]
pub mod server;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::codecs::{
    CodecOutput, ImageFormat, decode_to_rgba,
    jpeg::{JpegOptions, optimize_jpeg},
    png::{PngOptions, optimize_png},
    webp::{WebpOptions, optimize_webp},
};
use crate::metrics::{
    PerceptualGate, PerceptualReference, PerceptualScore, generate_butteraugli_heatmap,
};

/// High-level compression preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    /// **Visually Lossless (Default)**: Indistinguishable to human eyes.
    /// Gate: SSIMULACRA2 >= 88.0, Butteraugli 3-norm <= 1.15, max <= 2.8.
    #[default]
    VisuallyLossless,
    /// **Balanced (TinyPNG sweet spot)**: Maximum web savings with no practical quality drop.
    /// Gate: SSIMULACRA2 >= 82.0, Butteraugli 3-norm <= 1.55, max <= 5.0.
    Balanced,
    /// **Strict Archival**: Flicker-test transparent quality.
    /// Gate: SSIMULACRA2 >= 91.0, Butteraugli 3-norm <= 0.95, max <= 2.0.
    Strict,
    /// **Mathematically Lossless**: Bit-for-bit exact pixels (SSIMULACRA2 = 100.0, Butteraugli = 0.0).
    Lossless,
}

impl Preset {
    /// Resolve preset into its [`PerceptualGate`] (`None` for strict lossless).
    pub fn gate(self) -> Option<PerceptualGate> {
        match self {
            Self::VisuallyLossless => Some(PerceptualGate::VISUALLY_LOSSLESS),
            Self::Balanced => Some(PerceptualGate::BALANCED),
            Self::Strict => Some(PerceptualGate::STRICT),
            Self::Lossless => None,
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "visually-lossless" | "visual" | "default" | "high" => Some(Self::VisuallyLossless),
            "balanced" | "tinypng" | "web" | "smol" => Some(Self::Balanced),
            "strict" | "archival" | "flicker" => Some(Self::Strict),
            "lossless" | "exact" => Some(Self::Lossless),
            _ => None,
        }
    }
}

/// Configuration for a minification job.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct MinifyConfig {
    /// Perceptual quality preset.
    pub preset: Preset,
    /// Optional custom perceptual gate overriding `preset`.
    pub custom_gate: Option<PerceptualGate>,
    /// Optional output format conversion (`None` keeps original format).
    pub output_format: Option<ImageFormat>,
    /// Extra compression effort: enables Zopfli for PNG, ProgressiveSmallest trellis for JPEG, method=6 for WebP.
    pub ultra: bool,
    /// If true and output is same format as input, never return a file larger than the input.
    pub never_inflate: bool,
}

impl Default for MinifyConfig {
    fn default() -> Self {
        Self {
            preset: Preset::VisuallyLossless,
            custom_gate: None,
            output_format: None,
            ultra: false,
            never_inflate: true,
        }
    }
}

/// Complete result of minifying an image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MinifyResult {
    /// Minified image bytes (omitted from JSON summaries).
    #[serde(skip)]
    pub bytes: Vec<u8>,
    pub input_format: ImageFormat,
    pub output_format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub original_bytes: usize,
    pub minified_bytes: usize,
    pub saved_bytes: isize,
    pub saved_percent: f64,
    pub kept_original: bool,
    pub score: PerceptualScore,
    pub verdict: String,
    pub strategy: String,
    pub iterations: u32,
    pub elapsed_ms: u64,
}

/// Progress callback: `(percent 0..=100, human_stage_label)`.
pub type ProgressCallback<'a> = &'a dyn Fn(u8, &str);

/// Minify an image from raw bytes with full perceptual quality guarantees.
pub fn minify_bytes(input: &[u8], config: MinifyConfig) -> Result<MinifyResult> {
    minify_bytes_with_progress(input, config, &|_, _| {})
}

/// Minify an image from raw bytes while reporting real-time progress `(0..=100, stage)`.
pub fn minify_bytes_with_progress(
    input: &[u8],
    config: MinifyConfig,
    on_progress: ProgressCallback<'_>,
) -> Result<MinifyResult> {
    #[cfg(not(target_arch = "wasm32"))]
    let start = Instant::now();

    on_progress(5, "Decoding image");
    let input_format = ImageFormat::detect(input).ok_or_else(|| {
        anyhow::anyhow!("Unsupported or unrecognized image format (supported: PNG, JPEG, WebP)")
    })?;
    let output_format = config.output_format.unwrap_or(input_format);

    let decoded = decode_to_rgba(input, input_format)?;
    on_progress(14, "Analyzing perceptual baseline");
    let reference = PerceptualReference::from_rgba(&decoded.rgba, decoded.width, decoded.height)?;

    let gate = match config.custom_gate {
        Some(g) => Some(g),
        None => config.preset.gate(),
    };

    let codec_out: CodecOutput = match output_format {
        ImageFormat::Png => optimize_png(
            if input_format == ImageFormat::Png {
                Some(input)
            } else {
                None
            },
            &decoded,
            &reference,
            PngOptions {
                gate,
                zopfli: config.ultra,
                oxipng_level: if config.ultra { 6 } else { 3 },
            },
            on_progress,
        )?,
        ImageFormat::Jpeg => optimize_jpeg(
            &decoded,
            &reference,
            JpegOptions {
                gate,
                ultra: config.ultra,
            },
            on_progress,
        )?,
        ImageFormat::Webp => optimize_webp(
            &decoded,
            &reference,
            WebpOptions {
                gate,
                method: if config.ultra { 6 } else { 4 },
            },
            on_progress,
        )?,
    };

    on_progress(100, "Done");

    let original_bytes = input.len();
    let (final_bytes, final_score, final_strategy, kept_original) = if config.never_inflate
        && input_format == output_format
        && codec_out.bytes.len() >= original_bytes
    {
        (
            input.to_vec(),
            PerceptualScore::IDENTICAL,
            "kept-original (already optimal)".to_string(),
            true,
        )
    } else {
        (codec_out.bytes, codec_out.score, codec_out.strategy, false)
    };

    let minified_bytes = final_bytes.len();
    let saved_bytes = original_bytes as isize - minified_bytes as isize;
    let saved_percent = if original_bytes > 0 {
        (saved_bytes as f64 / original_bytes as f64) * 100.0
    } else {
        0.0
    };

    Ok(MinifyResult {
        bytes: final_bytes,
        input_format,
        output_format,
        width: decoded.width,
        height: decoded.height,
        has_alpha: decoded.has_alpha,
        original_bytes,
        minified_bytes,
        saved_bytes,
        saved_percent,
        kept_original,
        verdict: final_score.verdict().to_string(),
        score: final_score,
        strategy: final_strategy,
        iterations: codec_out.iterations,
        elapsed_ms: {
            #[cfg(not(target_arch = "wasm32"))]
            {
                start.elapsed().as_millis() as u64
            }
            #[cfg(target_arch = "wasm32")]
            {
                0
            }
        },
    })
}

/// Compare two image byte buffers in color-managed sRGB space and return full perceptual
/// similarity metrics + optional Butteraugli heatmap PNG.
pub fn compare_image_bytes(
    orig_bytes: &[u8],
    cand_bytes: &[u8],
    with_heatmap_png: bool,
) -> Result<(PerceptualScore, Option<Vec<u8>>)> {
    let orig_fmt = ImageFormat::detect(orig_bytes)
        .ok_or_else(|| anyhow::anyhow!("Unsupported original image format"))?;
    let cand_fmt = ImageFormat::detect(cand_bytes)
        .ok_or_else(|| anyhow::anyhow!("Unsupported candidate image format"))?;

    let orig = decode_to_rgba(orig_bytes, orig_fmt)?;
    let cand = decode_to_rgba(cand_bytes, cand_fmt)?;

    anyhow::ensure!(
        orig.width == cand.width && orig.height == cand.height,
        "Image dimensions mismatch: {}x{} vs {}x{}",
        orig.width,
        orig.height,
        cand.width,
        cand.height
    );

    if with_heatmap_png {
        let (heatmap_rgb, score) =
            generate_butteraugli_heatmap(&orig.rgba, &cand.rgba, orig.width, orig.height)?;
        let mut png_buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_buf, orig.width, orig.height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .context("heatmap PNG header failed")?;
            writer
                .write_image_data(&heatmap_rgb)
                .context("heatmap PNG write failed")?;
        }
        Ok((score, Some(png_buf)))
    } else {
        let reference = PerceptualReference::from_rgba(&orig.rgba, orig.width, orig.height)?;
        let score = reference.evaluate_rgba(&cand.rgba)?;
        Ok((score, None))
    }
}
