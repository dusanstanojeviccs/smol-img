//! World-class perceptually-guided JPEG minifier (100% MIT/BSD-licensed).
//!
//! Powered by **`mozjpeg-rs`** (pure-Rust MozJPEG with trellis quantization, overshoot deringing,
//! progressive scans, and 2-pass Huffman optimization) + **`zune-jpeg`** (SIMD decoder),
//! closed-loop verified by **SSIMULACRA2** and **Butteraugli**.
//!
//! Key innovations:
//! 1. **Perceptually-Guided Binary Search**: Binary searches JPEG quality `q` against precomputed
//!    `SSIMULACRA2` + `Butteraugli` references to hit the exact minimum bitrate with zero
//!    perceptible drop.
//! 2. **Automatic 4:2:0 → 4:4:4 Chroma Escalation**: Starts with 4:2:0 chroma subsampling for
//!    maximum compression. If sharp colorful edges (e.g. red text on dark backgrounds) fail
//!    Butteraugli/SSIM2 or require `Q >= 92`, automatically upgrades to 4:4:4 chroma!

use anyhow::{Context, Result};
use mozjpeg_rs::{Encoder as MozEncoder, Preset as MozPreset, Subsampling as MozSubsampling};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

use crate::codecs::{CodecOutput, DecodedImage};
use crate::metrics::{
    PerceptualGate, PerceptualReference, PerceptualScore, composite_rgba_on_bg, rgba_to_rgb,
};

/// Options controlling JPEG minification.
#[derive(Debug, Clone, Copy)]
pub struct JpegOptions {
    /// Required perceptual quality gate. Passing `None` is rejected because re-encoding
    /// pixels to DCT JPEG is inherently lossy.
    pub gate: Option<PerceptualGate>,
    /// Enable ultra mode: uses `Preset::ProgressiveSmallest` (exhaustive trellis + scan search).
    pub ultra: bool,
}

/// Error returned when no re-encoded JPEG candidate satisfies the requested [`PerceptualGate`].
#[derive(Debug, thiserror::Error)]
#[error(
    "No JPEG candidate satisfied the perceptual gate (required SSIMULACRA2 >= {:.2}, Butteraugli 3-norm <= {:.3}, max <= {:.3}{})",
    gate.min_ssimulacra2,
    gate.max_butteraugli_pnorm3,
    gate.max_butteraugli_max,
    best_score
        .map(|s| format!(
            ", best measured SSIMULACRA2 = {:.2}, Butteraugli 3-norm = {:.3}, max = {:.3}",
            s.ssimulacra2, s.butteraugli_pnorm3, s.butteraugli_max
        ))
        .unwrap_or_default()
)]
pub struct JpegQualityGateError {
    pub gate: PerceptualGate,
    pub best_score: Option<PerceptualScore>,
    pub iterations: u32,
}

/// Optimize an image to JPEG using perceptually-guided binary search.
pub fn optimize_jpeg(
    decoded: &DecodedImage,
    reference: &PerceptualReference,
    opts: JpegOptions,
    on_progress: crate::ProgressCallback<'_>,
) -> Result<CodecOutput> {
    let Some(gate) = opts.gate else {
        anyhow::bail!("Mathematically lossless JPEG encoding from decoded pixels is not supported");
    };

    // JPEG is opaque; if converting an RGBA image, composite cleanly over white.
    let rgb = if decoded.has_alpha {
        composite_rgba_on_bg(&decoded.rgba, 255)
    } else {
        rgba_to_rgb(&decoded.rgba)
    };

    let opaque_ref_owned = if decoded.has_alpha && reference.has_alpha() {
        Some(PerceptualReference::from_rgba(
            &crate::metrics::rgb_to_rgba(&rgb),
            decoded.width,
            decoded.height,
        )?)
    } else {
        None
    };
    let eval_ref = opaque_ref_owned.as_ref().unwrap_or(reference);

    let preset = if opts.ultra {
        MozPreset::ProgressiveSmallest
    } else {
        MozPreset::ProgressiveBalanced
    };

    let mut total_iters = 0u32;

    // 1. Primary search: mozjpeg-rs 4:2:0 with trellis quantization + overshoot deringing + progressive.
    let (mut best, mut best_failed) = search_mozjpeg(
        &rgb,
        decoded.width,
        decoded.height,
        MozSubsampling::S420,
        preset,
        eval_ref,
        gate,
        &mut total_iters,
        on_progress,
        25,
        75,
    )?;

    // 2. Smart Chroma Escalation:
    //    If 4:2:0 failed to clear the perceptual gate (or needed Q >= 92, a classic sign of
    //    chroma-subsampling blur on sharp colored edges/text), also search 4:4:4 and pick
    //    the smallest passing candidate!
    if best.as_ref().is_none_or(|cand| cand.quality >= 92) {
        let (cand_444, failed_444) = search_mozjpeg(
            &rgb,
            decoded.width,
            decoded.height,
            MozSubsampling::S444,
            preset,
            eval_ref,
            gate,
            &mut total_iters,
            on_progress,
            78,
            95,
        )?;
        if let Some(score) = failed_444
            && best_failed.is_none_or(|prev| score.ssimulacra2 > prev.ssimulacra2)
        {
            best_failed = Some(score);
        }
        if let Some(cand) = cand_444
            && best
                .as_ref()
                .is_none_or(|prev| cand.bytes.len() < prev.bytes.len())
        {
            best = Some(cand);
        }
    }

    let winner = best.ok_or(JpegQualityGateError {
        gate,
        best_score: best_failed,
        iterations: total_iters,
    })?;

    let sub_label = match winner.subsampling {
        MozSubsampling::S444 => "4:4:4",
        _ => "4:2:0",
    };

    Ok(CodecOutput {
        bytes: winner.bytes,
        score: winner.score,
        strategy: format!(
            "mozjpeg-trellis ({sub_label} Q{} progressive{})",
            winner.quality,
            if opts.ultra { "+ultra" } else { "" }
        ),
        iterations: total_iters,
    })
}

struct JpegCandidate {
    bytes: Vec<u8>,
    score: PerceptualScore,
    quality: u8,
    subsampling: MozSubsampling,
}

/// Binary search `mozjpeg-rs` quality to find the lowest bitrate passing [`PerceptualGate`].
///
/// Only returns `Some(candidate)` when `gate.passes(&candidate.score)` is true.
#[allow(clippy::too_many_arguments)]
fn search_mozjpeg(
    rgb: &[u8],
    width: u32,
    height: u32,
    subsampling: MozSubsampling,
    preset: MozPreset,
    eval_ref: &PerceptualReference,
    gate: PerceptualGate,
    iters: &mut u32,
    on_progress: crate::ProgressCallback<'_>,
    pct_start: u8,
    pct_end: u8,
) -> Result<(Option<JpegCandidate>, Option<PerceptualScore>)> {
    // Search the inclusive range, including Q100 when lower qualities fail.
    // Even the highest quality is eligible only if it passes every threshold.
    let (mut lo, mut hi) = (42u8, 100u8);
    let mut best_passing = None;
    let mut best_failed: Option<PerceptualScore> = None;
    for step in 0..6u8 {
        if lo > hi {
            break;
        }
        let pct = pct_start + ((pct_end - pct_start) as u16 * step as u16 / 6) as u8;
        on_progress(pct, "Finding optimal JPEG quality");
        let quality = lo + (hi - lo) / 2;
        *iters += 1;

        let bytes = encode_mozjpeg(rgb, width, height, quality, subsampling, preset)?;
        let decoded_rgb = decode_jpeg_rgb(&bytes)?;

        // Skip Butteraugli for early rejections. Fully score Q100 for error reporting.
        if quality < 100 && eval_ref.score_ssim2_rgb(&decoded_rgb)? < gate.min_ssimulacra2 {
            lo = quality + 1;
            continue;
        }

        let score = eval_ref.evaluate_rgb(&decoded_rgb)?;
        if gate.passes(&score) {
            best_passing = Some(JpegCandidate {
                bytes,
                score,
                quality,
                subsampling,
            });
            hi = quality - 1;
        } else {
            if best_failed.is_none_or(|prev| score.ssimulacra2 > prev.ssimulacra2) {
                best_failed = Some(score);
            }
            lo = quality + 1;
        }
    }

    Ok((best_passing, best_failed))
}

fn encode_mozjpeg(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    subsampling: MozSubsampling,
    preset: MozPreset,
) -> Result<Vec<u8>> {
    MozEncoder::new(preset)
        .quality(quality)
        .subsampling(subsampling)
        .overshoot_deringing(true)
        .optimize_huffman(true)
        .encode_rgb(rgb, width, height)
        .map_err(|e| anyhow::anyhow!("mozjpeg-rs encode error: {e:?}"))
}

fn decode_jpeg_rgb(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = JpegDecoder::new(ZCursor::new(bytes));
    decoder
        .decode()
        .map_err(|e| anyhow::anyhow!("zune-jpeg decode failed: {e:?}"))
        .context("Failed to decode candidate JPEG")
}
