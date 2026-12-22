//! World-class perceptually-guided WebP minifier.
//!
//! - On native targets: powered by `libwebp` (`method = 4..6`, SharpYUV, auto-filter, alpha)
//!   raced against lossless `VP8L`.
//! - On `wasm32`: powered by pure-Rust `oxideav-webp` (RFC 9649 lossy `VP8` + `ALPH` and
//!   lossless `VP8L`) with the exact same closed-loop `SSIMULACRA2` + `Butteraugli` binary search!

use anyhow::Result;

use crate::codecs::{CodecOutput, DecodedImage};
use crate::metrics::{PerceptualGate, PerceptualReference, PerceptualScore};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
#[cfg(not(target_arch = "wasm32"))]
use crate::metrics::rgba_to_rgb;
#[cfg(not(target_arch = "wasm32"))]
use webp::{Decoder as WebpDecoder, Encoder as WebpEncoder, WebPConfig};

/// Options controlling WebP minification.
#[derive(Debug, Clone, Copy)]
pub struct WebpOptions {
    /// If `None`, performs strictly lossless VP8L compression.
    pub gate: Option<PerceptualGate>,
    /// Effort level (`4` = fast/balanced, `6` = maximum compression efficiency).
    pub method: i32,
}

/// Optimize an image to WebP using perceptually-guided binary search + lossless VP8L race.
#[cfg(not(target_arch = "wasm32"))]
pub fn optimize_webp(
    decoded: &DecodedImage,
    reference: &PerceptualReference,
    opts: WebpOptions,
    on_progress: crate::ProgressCallback<'_>,
) -> Result<CodecOutput> {
    let rgb_owned = if !decoded.has_alpha {
        Some(rgba_to_rgb(&decoded.rgba))
    } else {
        None
    };

    let encoder = if let Some(ref rgb) = rgb_owned {
        WebpEncoder::from_rgb(rgb, decoded.width, decoded.height)
    } else {
        WebpEncoder::from_rgba(&decoded.rgba, decoded.width, decoded.height)
    };

    // Lossless-only fast path
    let Some(gate) = opts.gate else {
        let lossless = encode_webp_lossless(&encoder, opts.method)?;
        return Ok(CodecOutput {
            bytes: lossless,
            score: PerceptualScore::IDENTICAL,
            strategy: format!("webp-lossless (VP8L method={})", opts.method),
            iterations: 1,
        });
    };

    let mut iterations = 0u32;
    let mut lo = 45.0_f32;
    let mut hi = 98.0_f32;
    let mut best_lossy: Option<(Vec<u8>, PerceptualScore, f32)> = None;

    // 6-step binary search narrows quality to ~0.8 resolution.
    for step in 0..6u8 {
        on_progress(24 + step * 10, "Finding optimal WebP quality");
        let mid = (lo + hi) * 0.5;
        iterations += 1;

        let bytes = encode_webp_lossy(&encoder, mid, opts.method, decoded.has_alpha)?;
        let cand_rgba = decode_webp_rgba(&bytes)?;

        // Fast early-reject via SSIMULACRA2 before running Butteraugli.
        let ssim2 = reference.score_ssim2_rgba(&cand_rgba)?;
        if ssim2 < gate.min_ssimulacra2 {
            lo = mid;
            continue;
        }

        let score = reference.evaluate_rgba(&cand_rgba)?;
        if gate.passes(&score) {
            best_lossy = Some((bytes, score, mid));
            hi = mid;
        } else {
            lo = mid;
        }
    }

    // Also compute Lossless WebP (VP8L) and pick whichever is strictly smaller.
    on_progress(86, "Checking lossless WebP");
    iterations += 1;
    let lossless_bytes = encode_webp_lossless(&encoder, opts.method)?;

    if let Some((lossy_bytes, lossy_score, q)) = best_lossy
        && lossy_bytes.len() < lossless_bytes.len()
    {
        return Ok(CodecOutput {
            bytes: lossy_bytes,
            score: lossy_score,
            strategy: format!("webp-lossy (Q{q:.1}, method={}, SharpYUV)", opts.method),
            iterations,
        });
    }

    Ok(CodecOutput {
        bytes: lossless_bytes,
        score: PerceptualScore::IDENTICAL,
        strategy: format!(
            "webp-lossless (VP8L method={}, beat lossy or fallback)",
            opts.method
        ),
        iterations,
    })
}

/// Pure-Rust WebP optimizer for browser WASM (`oxideav-webp`: VP8 lossy + VP8L lossless).
#[cfg(target_arch = "wasm32")]
pub fn optimize_webp(
    decoded: &DecodedImage,
    reference: &PerceptualReference,
    opts: WebpOptions,
    on_progress: crate::ProgressCallback<'_>,
) -> Result<CodecOutput> {
    let effort = if opts.method >= 6 { 4u8 } else { 2u8 };

    let encode_lossless = || -> Result<Vec<u8>> {
        let eo = oxideav_webp::EncodeOptions::default().with_effort(effort);
        if decoded.has_alpha {
            oxideav_webp::encode_rgba8(decoded.width, decoded.height, &decoded.rgba, &eo)
        } else {
            let rgb = crate::metrics::rgba_to_rgb(&decoded.rgba);
            oxideav_webp::encode_rgb8(decoded.width, decoded.height, &rgb, &eo)
        }
        .map_err(|e| anyhow::anyhow!("WebP lossless encode failed: {e:?}"))
    };

    let Some(gate) = opts.gate else {
        let lossless = encode_lossless()?;
        return Ok(CodecOutput {
            bytes: lossless,
            score: PerceptualScore::IDENTICAL,
            strategy: "webp-lossless (pure-Rust VP8L)".to_string(),
            iterations: 1,
        });
    };

    let rgb_owned = if !decoded.has_alpha {
        Some(crate::metrics::rgba_to_rgb(&decoded.rgba))
    } else {
        None
    };

    let mut iterations = 0u32;
    let mut lo = 45.0_f32;
    let mut hi = 98.0_f32;
    let mut best_lossy: Option<(Vec<u8>, PerceptualScore, f32)> = None;

    for step in 0..6u8 {
        on_progress(24 + step * 10, "Finding optimal WebP quality");
        let mid = (lo + hi) * 0.5;
        iterations += 1;

        let eo = oxideav_webp::EncodeOptions::default()
            .with_quality(mid)
            .with_effort(effort);
        let bytes = if let Some(ref rgb) = rgb_owned {
            oxideav_webp::encode_rgb8(decoded.width, decoded.height, rgb, &eo)
        } else {
            oxideav_webp::encode_rgba8(decoded.width, decoded.height, &decoded.rgba, &eo)
        }
        .map_err(|e| anyhow::anyhow!("WebP lossy encode failed: {e:?}"))?;

        let cand_rgba = oxideav_webp::decode(&bytes)
            .map_err(|e| anyhow::anyhow!("WebP candidate decode failed: {e:?}"))?
            .to_rgba8();

        let ssim2 = reference.score_ssim2_rgba(&cand_rgba)?;
        if ssim2 < gate.min_ssimulacra2 {
            lo = mid;
            continue;
        }

        let score = reference.evaluate_rgba(&cand_rgba)?;
        if gate.passes(&score) {
            best_lossy = Some((bytes, score, mid));
            hi = mid;
        } else {
            lo = mid;
        }
    }

    on_progress(86, "Checking lossless WebP");
    iterations += 1;
    let lossless_bytes = encode_lossless()?;

    if let Some((lossy_bytes, lossy_score, q)) = best_lossy
        && lossy_bytes.len() < lossless_bytes.len()
    {
        return Ok(CodecOutput {
            bytes: lossy_bytes,
            score: lossy_score,
            strategy: format!("webp-lossy (pure-Rust VP8 Q{q:.1})"),
            iterations,
        });
    }

    Ok(CodecOutput {
        bytes: lossless_bytes,
        score: PerceptualScore::IDENTICAL,
        strategy: "webp-lossless (pure-Rust VP8L, beat lossy or fallback)".to_string(),
        iterations,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_webp_lossy(
    encoder: &WebpEncoder<'_>,
    quality: f32,
    method: i32,
    has_alpha: bool,
) -> Result<Vec<u8>> {
    let mut cfg = WebPConfig::new().map_err(|_| anyhow::anyhow!("WebPConfig::new failed"))?;
    cfg.lossless = 0;
    cfg.quality = quality;
    cfg.method = method.clamp(0, 6);
    cfg.use_sharp_yuv = 1;
    cfg.autofilter = 1;
    cfg.sns_strength = 50;
    cfg.filter_strength = 40;
    if has_alpha {
        cfg.alpha_compression = 1;
        cfg.alpha_filtering = 1;
        cfg.alpha_quality = (quality + 12.0).clamp(80.0, 100.0).round() as i32;
    }
    let mem = encoder
        .encode_advanced(&cfg)
        .map_err(|e| anyhow::anyhow!("WebP lossy encode failed: {e:?}"))?;
    Ok(mem.to_vec())
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_webp_lossless(encoder: &WebpEncoder<'_>, method: i32) -> Result<Vec<u8>> {
    let mut cfg = WebPConfig::new().map_err(|_| anyhow::anyhow!("WebPConfig::new failed"))?;
    cfg.lossless = 1;
    cfg.quality = 100.0;
    cfg.method = method.clamp(0, 6);
    cfg.exact = 0; // Allow zeroing invisible RGB under alpha=0 for extra savings
    let mem = encoder
        .encode_advanced(&cfg)
        .map_err(|e| anyhow::anyhow!("WebP lossless encode failed: {e:?}"))?;
    Ok(mem.to_vec())
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_webp_rgba(bytes: &[u8]) -> Result<Vec<u8>> {
    let dec = WebpDecoder::new(bytes)
        .decode()
        .context("Failed to decode candidate WebP")?;
    Ok(dec.to_image().to_rgba8().into_raw())
}
