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
    jpeg::{JpegOptions, JpegQualityGateError, optimize_jpeg},
    png::{PngOptions, optimize_png},
    webp::{WebpOptions, optimize_webp},
};
use crate::metrics::{
    PerceptualGate, PerceptualReference, PerceptualScore, composite_rgba_on_bg,
    generate_butteraugli_heatmap, rgb_to_rgba,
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

    /// Apply the same optional threshold overrides in the CLI, REST API and WASM worker.
    pub fn custom_gate(
        self,
        min_ssim2: Option<f64>,
        max_butteraugli: Option<f64>,
    ) -> Option<PerceptualGate> {
        if min_ssim2.is_none() && max_butteraugli.is_none() {
            return None;
        }
        let base = self.gate().unwrap_or(PerceptualGate::VISUALLY_LOSSLESS);
        Some(PerceptualGate {
            min_ssimulacra2: min_ssim2.unwrap_or(base.min_ssimulacra2),
            max_butteraugli_pnorm3: max_butteraugli.unwrap_or(base.max_butteraugli_pnorm3),
            max_butteraugli_max: max_butteraugli
                .map(|v| (v * 2.3).max(2.0))
                .unwrap_or(base.max_butteraugli_max),
        })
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
    /// Optional custom gate for a perceptual preset. Incompatible with lossless mode.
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

    anyhow::ensure!(
        config.preset != Preset::Lossless || config.custom_gate.is_none(),
        "Cannot combine the lossless preset with custom perceptual thresholds"
    );
    let gate = config.custom_gate.or_else(|| config.preset.gate());
    if let Some(gate) = gate {
        anyhow::ensure!(
            gate.passes(&PerceptualScore::IDENTICAL),
            "Impossible perceptual gate: even the original image cannot pass {gate:?}"
        );
    }

    let decoded = decode_to_rgba(input, input_format)?;
    let finish = |output: CodecOutput, kept_original: bool| {
        let original_bytes = input.len();
        let minified_bytes = output.bytes.len();
        let saved_bytes = original_bytes as isize - minified_bytes as isize;
        on_progress(100, "Done");
        MinifyResult {
            bytes: output.bytes,
            input_format,
            output_format,
            width: decoded.width,
            height: decoded.height,
            has_alpha: decoded.has_alpha,
            original_bytes,
            minified_bytes,
            saved_bytes,
            saved_percent: saved_bytes as f64 / original_bytes as f64 * 100.0,
            kept_original,
            verdict: output.score.verdict().to_string(),
            score: output.score,
            strategy: output.strategy,
            iterations: output.iterations,
            #[cfg(not(target_arch = "wasm32"))]
            elapsed_ms: start.elapsed().as_millis() as u64,
            #[cfg(target_arch = "wasm32")]
            elapsed_ms: 0,
        }
    };
    let keep_original = |reason: &str, iterations| {
        finish(
            CodecOutput {
                bytes: input.to_vec(),
                score: PerceptualScore::IDENTICAL,
                strategy: format!("kept-original ({reason})"),
                iterations,
            },
            true,
        )
    };

    // Re-encoding decoded pixels as DCT JPEG is inherently lossy, even at Q100.
    if output_format == ImageFormat::Jpeg && gate.is_none() {
        anyhow::ensure!(
            input_format == ImageFormat::Jpeg,
            "Lossless conversion to JPEG is unsupported. Use PNG, WebP or a perceptual preset."
        );
        return Ok(keep_original("lossless JPEG", 0));
    }

    on_progress(14, "Analyzing perceptual baseline");
    // Match the JPEG encoder's white background when converting transparent inputs.
    let reference = if output_format == ImageFormat::Jpeg && decoded.has_alpha {
        let opaque = rgb_to_rgba(&composite_rgba_on_bg(&decoded.rgba, 255));
        PerceptualReference::from_rgba(&opaque, decoded.width, decoded.height)?
    } else {
        PerceptualReference::from_rgba(&decoded.rgba, decoded.width, decoded.height)?
    };

    let encoded = match output_format {
        ImageFormat::Png => optimize_png(
            (input_format == ImageFormat::Png).then_some(input),
            &decoded,
            &reference,
            PngOptions {
                gate,
                zopfli: config.ultra,
                oxipng_level: if config.ultra { 6 } else { 3 },
            },
            on_progress,
        ),
        ImageFormat::Jpeg => optimize_jpeg(
            &decoded,
            &reference,
            JpegOptions {
                gate,
                ultra: config.ultra,
            },
            on_progress,
        ),
        ImageFormat::Webp => optimize_webp(
            &decoded,
            &reference,
            WebpOptions {
                gate,
                method: if config.ultra { 6 } else { 4 },
            },
            on_progress,
        ),
    };

    let same_format = input_format == output_format;
    let mut candidate = match encoded {
        Ok(candidate) => candidate,
        Err(err) => {
            if same_format && let Some(miss) = err.downcast_ref::<JpegQualityGateError>() {
                return Ok(keep_original(
                    "no JPEG candidate met the perceptual gate",
                    miss.iterations,
                ));
            }
            return Err(err);
        }
    };
    if same_format && config.never_inflate && candidate.bytes.len() >= input.len() {
        return Ok(keep_original("already optimal", candidate.iterations));
    }

    // Score the actual bytes after all encoder optimizations, using the same displayed
    // geometry as compare_image_bytes. A codec's search score alone is insufficient.
    on_progress(97, "Verifying output");
    let verified = decode_to_rgba(&candidate.bytes, output_format)
        .context("Failed to decode encoded output for verification")?;
    let rejection = if (verified.width, verified.height) != (decoded.width, decoded.height) {
        Some("output dimensions differ from the displayed input")
    } else if pixels_lossless_equal(reference.orig_rgba(), &verified.rgba) {
        candidate.score = PerceptualScore::IDENTICAL;
        None
    } else if let Some(gate) = gate {
        candidate.score = reference.evaluate_rgba(&verified.rgba)?;
        (!gate.passes(&candidate.score)).then_some("output failed the perceptual gate")
    } else {
        Some("output failed lossless pixel verification")
    };
    if let Some(reason) = rejection {
        anyhow::ensure!(same_format, "Cannot convert to {output_format:?}: {reason}");
        return Ok(keep_original(reason, candidate.iterations));
    }
    Ok(finish(candidate, false))
}

/// Encoders may discard invisible RGB values where alpha is zero.
fn pixels_lossless_equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0)
            .all(|(a, b)| a[3] == b[3] && (a[3] == 0 || a[..3] == b[..3]))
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
