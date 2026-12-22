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
    /// If `None`, uses near-lossless Q96 4:4:4 progressive encoding.
    pub gate: Option<PerceptualGate>,
    /// Enable ultra mode: uses `Preset::ProgressiveSmallest` (exhaustive trellis + scan search).
    pub ultra: bool,
}

/// Optimize an image to JPEG using perceptually-guided binary search.
pub fn optimize_jpeg(
    decoded: &DecodedImage,
    reference: &PerceptualReference,
    opts: JpegOptions,
    on_progress: crate::ProgressCallback<'_>,
) -> Result<CodecOutput> {
    // JPEG is opaque; if converting an RGBA image, composite cleanly over white.
    let rgb = if decoded.has_alpha {
        composite_rgba_on_bg(&decoded.rgba, 255)
    } else {
        rgba_to_rgb(&decoded.rgba)
    };

    let opaque_ref_owned = if decoded.has_alpha {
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

    let Some(gate) = opts.gate else {
        let bytes = encode_mozjpeg(&rgb, decoded.width, decoded.height, 96, MozSubsampling::S444, preset)?;
        let dec = decode_jpeg_rgb(&bytes)?;
        let score = eval_ref.evaluate_rgb(&dec)?;
        return Ok(CodecOutput {
            bytes,
            score,
            strategy: "mozjpeg-archival (4:4:4 Q96 progressive)".to_string(),
            iterations: 1,
        });
    };

    let mut total_iters = 0u32;

    // 1. Primary search: mozjpeg-rs 4:2:0 with trellis quantization + overshoot deringing + progressive.
    let res_420 = search_mozjpeg(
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
    //    the winner!
    let mut best = res_420;
    let needs_444 = match &best {
        None => true,
        Some(cand) => !gate.passes(&cand.score) || cand.quality >= 92,
    };

    if needs_444
        && let Some(cand_444) = search_mozjpeg(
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
        )?
    {
        best = match best {
            None => Some(cand_444),
            Some(prev) => {
                let prev_ok = gate.passes(&prev.score);
                let new_ok = gate.passes(&cand_444.score);
                if new_ok && !prev_ok {
                    Some(cand_444)
                } else if new_ok && prev_ok && cand_444.bytes.len() < prev.bytes.len() {
                    Some(cand_444)
                } else if !new_ok && !prev_ok && cand_444.score.ssimulacra2 > prev.score.ssimulacra2
                {
                    Some(cand_444)
                } else {
                    Some(prev)
                }
            }
        };
    }

    let winner = best.ok_or_else(|| anyhow::anyhow!("JPEG encoding produced no valid candidate"))?;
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
) -> Result<Option<JpegCandidate>> {
    let mut lo = 42u8;
    let mut hi = 97u8;
    let mut best_passing: Option<JpegCandidate> = None;
    let mut highest_seen: Option<JpegCandidate> = None;

    // 6-step binary search narrows [42..97] to 1 quality point precision!
    for step in 0..6u8 {
        if hi <= lo {
            break;
        }
        let pct = pct_start + ((pct_end - pct_start) as u16 * step as u16 / 6) as u8;
        on_progress(pct, "Finding optimal JPEG quality");
        let mid = lo + (hi - lo) / 2;
        *iters += 1;

        let bytes = encode_mozjpeg(rgb, width, height, mid, subsampling, preset)?;
        let decoded_rgb = decode_jpeg_rgb(&bytes)?;

        // Fast-path: check SSIMULACRA2 first; only run Butteraugli if SSIM2 passes.
        let ssim2 = eval_ref.score_ssim2_rgb(&decoded_rgb)?;
        if ssim2 < gate.min_ssimulacra2 {
            if step == 5 && best_passing.is_none() {
                let score = eval_ref.evaluate_rgb(&decoded_rgb)?;
                highest_seen = Some(JpegCandidate {
                    bytes,
                    score,
                    quality: mid,
                    subsampling,
                });
            }
            lo = mid.saturating_add(1);
            continue;
        }

        let score = eval_ref.evaluate_rgb(&decoded_rgb)?;
        let cand = JpegCandidate {
            bytes,
            score,
            quality: mid,
            subsampling,
        };

        if gate.passes(&score) {
            best_passing = Some(cand);
            hi = mid; // Push for smaller file size!
        } else {
            highest_seen = Some(cand);
            lo = mid.saturating_add(1);
        }
    }

    if best_passing.is_none() {
        *iters += 1;
        let bytes = encode_mozjpeg(rgb, width, height, 97, subsampling, preset)?;
        let decoded_rgb = decode_jpeg_rgb(&bytes)?;
        let score = eval_ref.evaluate_rgb(&decoded_rgb)?;
        let cand = JpegCandidate {
            bytes,
            score,
            quality: 97,
            subsampling,
        };
        if gate.passes(&score) {
            return Ok(Some(cand));
        }
        return Ok(Some(cand).or(highest_seen));
    }

    Ok(best_passing)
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
