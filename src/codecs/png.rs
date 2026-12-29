//! World-class PNG minifier powered by BSD-licensed `libimgquant` + MIT `oxipng` / `zopfli`.
//!
//! Pipeline:
//! 1. **Exact Palette Fast-Path**: If the image already has <= 256 unique RGBA colors,
//!    convert losslessly to indexed PNG + OxiPNG (100% lossless, maximum savings).
//! 2. **Perceptually-Guided Palette Quantization (`libimgquant`, OKLab + Hartigan refinement)**:
//!    - Evaluates adaptive dithering levels (0.85 for gradients vs 0.40 for crisp flat UI)
//!      at 256 colors using our precomputed dual metric (`SSIMULACRA2` + `Butteraugli`).
//!    - If 256 colors passes the [`PerceptualGate`], runs a binary search over palette size
//!      `[16..256]` to find the *minimum* color count that still satisfies BOTH SSIMULACRA2
//!      and Butteraugli.
//!    - Compares DEFLATE size of the minimized palette vs the 256-color palette (fewer colors
//!      can occasionally add dithering entropy) and keeps whichever bitstream is smaller.
//!    - If 256 colors fails even at `speed = 1` highest-precision refinement, gracefully falls
//!      back to **lossless OxiPNG** so perceptual quality is NEVER compromised.
//! 3. **Lossless Structural & DEFLATE Optimization (`oxipng` + libdeflate-12 / Zopfli)**:
//!    - Automatic bit-depth reduction (1/2/4/8-bit), row filter optimization, alpha zeroing
//!      for invisible pixels, safe chunk stripping, and ultra-dense DEFLATE.

use std::collections::HashSet;

use anyhow::{Context, Result};
use oxipng::{BitDepth, ColorType, Deflater, Options, RawImage, StripChunks};

use crate::codecs::{CodecOutput, DecodedImage};
use crate::metrics::{PerceptualGate, PerceptualReference, PerceptualScore};

/// Options controlling PNG minification.
#[derive(Debug, Clone, Copy)]
pub struct PngOptions {
    /// If `None`, performs strictly lossless optimization.
    pub gate: Option<PerceptualGate>,
    /// Use Zopfli brute-force DEFLATE for an extra 3-8% reduction (slower).
    pub zopfli: bool,
    /// OxiPNG optimization preset (2 = fast & strong, 4 = thorough, 6 = max).
    pub oxipng_level: u8,
}

/// Optimize a PNG image (from original bytes and decoded sRGB RGBA pixels).
pub fn optimize_png(
    orig_bytes: Option<&[u8]>,
    decoded: &DecodedImage,
    reference: &PerceptualReference,
    opts: PngOptions,
    on_progress: crate::ProgressCallback<'_>,
) -> Result<CodecOutput> {
    // Use fast libdeflate during candidate selection; only run expensive Zopfli ONCE on the winner!
    let fast_oxi_opts = build_oxipng_options(opts.oxipng_level.min(4), false);
    let final_oxi_opts = build_oxipng_options(opts.oxipng_level, opts.zopfli);

    // 1. Check unique color count (early-exit at 257).
    let unique_colors = count_unique_colors_capped(&decoded.rgba, 257);

    // Fast path: strictly lossless requested OR already <= 256 unique colors (lossless indexed!).
    if opts.gate.is_none() || unique_colors <= 256 {
        on_progress(55, "Optimizing lossless PNG");
        let lossless_bytes = encode_lossless_png(orig_bytes, decoded, &final_oxi_opts)?;
        let strategy = if unique_colors <= 256 {
            format!(
                "lossless-indexed ({unique_colors} exact colors + oxipng{})",
                if opts.zopfli { "+zopfli" } else { "" }
            )
        } else {
            format!(
                "lossless-oxipng{}",
                if opts.zopfli { "+zopfli" } else { "" }
            )
        };
        return Ok(CodecOutput {
            bytes: lossless_bytes,
            score: PerceptualScore::IDENTICAL,
            strategy,
            iterations: 1,
        });
    }

    // Fast lossless baseline for size comparison (never wastes Zopfli time on rejected lossless PNG)
    on_progress(24, "Measuring lossless baseline");
    let fast_lossless_bytes = encode_lossless_png(orig_bytes, decoded, &fast_oxi_opts)?;

    let gate = opts.gate.unwrap();

    // 2. Prepare pixel buffer for BSD-licensed pure-Rust `libimgquant`.
    let liq_pixels: Vec<libimgquant::RGBA> = decoded
        .rgba
        .chunks_exact(4)
        .map(|px| libimgquant::RGBA::new(px[0], px[1], px[2], px[3]))
        .collect();

    let mut iterations = 0u32;

    // 3. Test two complementary dithering levels at 256 colors:
    //    - 0.85: ideal for photographic gradients and smooth shadows
    //    - 0.40: ideal for crisp UI, text, and flat vector graphics (avoids flat-area speckle)
    let mut best_256: Option<(Vec<libimgquant::RGBA>, Vec<u8>, PerceptualScore, f32)> = None;

    for (di, &dither) in [0.85f32, 0.40f32].iter().enumerate() {
        on_progress(34 + (di as u8) * 12, "Quantizing palette");
        iterations += 1;
        if let Some((pal, idx, score)) = quantize_and_score(
            &liq_pixels,
            decoded.width as usize,
            decoded.height as usize,
            256,
            3,
            dither,
            reference,
        )? {
            let is_better = match &best_256 {
                None => true,
                Some((_, _, prev_score, _)) => {
                    let cur_pass = gate.passes(&score);
                    let prev_pass = gate.passes(prev_score);
                    if cur_pass != prev_pass {
                        cur_pass
                    } else {
                        score.ssimulacra2 > prev_score.ssimulacra2
                    }
                }
            };
            if is_better {
                best_256 = Some((pal, idx, score, dither));
            }
        }
    }

    // If neither passed at speed=3, try highest-precision speed=1 with full adaptive dithering=1.0
    if best_256
        .as_ref()
        .is_none_or(|(_, _, s, _)| !gate.passes(s))
    {
        iterations += 1;
        if let Some((pal, idx, score)) = quantize_and_score(
            &liq_pixels,
            decoded.width as usize,
            decoded.height as usize,
            256,
            1,
            1.0,
            reference,
        )? && gate.passes(&score)
        {
            best_256 = Some((pal, idx, score, 1.0));
        }
    }

    // If even 256-color highest-precision quantization cannot meet the perceptual gate,
    // NEVER degrade perceptual quality — fall back to lossless OxiPNG!
    let Some((pal_256, idx_256, score_256, best_dither)) = best_256 else {
        let lossless_bytes = if opts.zopfli {
            encode_lossless_png(orig_bytes, decoded, &final_oxi_opts)?
        } else {
            fast_lossless_bytes
        };
        return Ok(CodecOutput {
            bytes: lossless_bytes,
            score: PerceptualScore::IDENTICAL,
            strategy: "lossless-fallback (quantization unavailable)".to_string(),
            iterations,
        });
    };

    if !gate.passes(&score_256) {
        let lossless_bytes = if opts.zopfli {
            encode_lossless_png(orig_bytes, decoded, &final_oxi_opts)?
        } else {
            fast_lossless_bytes
        };
        return Ok(CodecOutput {
            bytes: lossless_bytes,
            score: PerceptualScore::IDENTICAL,
            strategy: format!(
                "lossless-fallback (256-color SSIM2={:.1} B3={:.2} Bmax={:.2} missed gate)",
                score_256.ssimulacra2, score_256.butteraugli_pnorm3, score_256.butteraugli_max
            ),
            iterations,
        });
    }

    let mut best_pal = pal_256.clone();
    let mut best_idx = idx_256.clone();
    let mut best_score = score_256;
    let mut best_colors = best_pal.len().min(256) as u32;

    // 4. Perceptually-guided palette size minimization!
    //    Binary search over max_colors in [16..best_colors] to shrink palette as much as possible
    //    while strictly staying above the perceptual gate.
    if best_colors > 16 {
        let mut lo: u32 = 16;
        let mut hi: u32 = best_colors;
        for step in 0..4u8 {
            if hi.saturating_sub(lo) <= 12 {
                break;
            }
            on_progress(55 + step * 7, "Shrinking palette");
            let mid = (lo + hi) / 2;
            iterations += 1;
            if let Some((pal, idx, score)) = quantize_and_score(
                &liq_pixels,
                decoded.width as usize,
                decoded.height as usize,
                mid,
                3,
                best_dither,
                reference,
            )? {
                if gate.passes(&score) {
                    best_colors = pal.len() as u32;
                    best_pal = pal;
                    best_idx = idx;
                    best_score = score;
                    hi = mid;
                } else {
                    lo = mid;
                }
            } else {
                lo = mid;
            }
        }
    }

    // 5. Compare DEFLATE size of reduced palette vs 256-color palette (fewer colors can occasionally
    //    increase dithering entropy; always pick the strictly smaller bitstream!).
    on_progress(86, "Optimizing PNG compression");
    let reduced_fast = encode_indexed_png(
        decoded.width,
        decoded.height,
        &best_pal,
        &best_idx,
        &fast_oxi_opts,
    )?;
    let (win_pal, win_idx, win_score, win_colors, win_fast_bytes) =
        if best_colors < pal_256.len() as u32 {
            let full_fast = encode_indexed_png(
                decoded.width,
                decoded.height,
                &pal_256,
                &idx_256,
                &fast_oxi_opts,
            )?;
            if full_fast.len() < reduced_fast.len() {
                let c = pal_256.len() as u32;
                (pal_256, idx_256, score_256, c, full_fast)
            } else {
                (best_pal, best_idx, best_score, best_colors, reduced_fast)
            }
        } else {
            (best_pal, best_idx, best_score, best_colors, reduced_fast)
        };

    // Guarantee quantized output is strictly smaller than lossless OxiPNG!
    if win_fast_bytes.len() < fast_lossless_bytes.len() {
        let final_bytes = if opts.zopfli {
            encode_indexed_png(
                decoded.width,
                decoded.height,
                &win_pal,
                &win_idx,
                &final_oxi_opts,
            )?
        } else {
            win_fast_bytes
        };
        Ok(CodecOutput {
            bytes: final_bytes,
            score: win_score,
            strategy: format!(
                "perceptual-palette ({win_colors} colors, dither={best_dither:.2} + oxipng{})",
                if opts.zopfli { "+zopfli" } else { "" }
            ),
            iterations,
        })
    } else {
        let final_lossless = if opts.zopfli {
            encode_lossless_png(orig_bytes, decoded, &final_oxi_opts)?
        } else {
            fast_lossless_bytes
        };
        Ok(CodecOutput {
            bytes: final_lossless,
            score: PerceptualScore::IDENTICAL,
            strategy: format!(
                "lossless-oxipng{} (smaller than quantized)",
                if opts.zopfli { "+zopfli" } else { "" }
            ),
            iterations,
        })
    }
}

fn encode_indexed_png(
    width: u32,
    height: u32,
    palette: &[libimgquant::RGBA],
    indices: &[u8],
    oxi_opts: &Options,
) -> Result<Vec<u8>> {
    let oxipng_palette: Vec<oxipng::RGBA8> = palette
        .iter()
        .map(|c| oxipng::RGBA8::new(c.r, c.g, c.b, c.a))
        .collect();
    let raw_indexed = RawImage::new(
        width,
        height,
        ColorType::Indexed {
            palette: oxipng_palette,
        },
        BitDepth::Eight,
        indices.to_vec(),
    )
    .context("Failed to construct indexed RawImage for OxiPNG")?;
    raw_indexed
        .create_optimized_png(oxi_opts)
        .context("OxiPNG optimization of quantized PNG failed")
}

/// Run `libimgquant` at a given `(max_colors, speed, dithering)` and evaluate its dual perceptual score.
fn quantize_and_score(
    liq_pixels: &[libimgquant::RGBA],
    width: usize,
    height: usize,
    max_colors: u32,
    speed: i32,
    dithering: f32,
    reference: &PerceptualReference,
) -> Result<Option<(Vec<libimgquant::RGBA>, Vec<u8>, PerceptualScore)>> {
    let mut attr = libimgquant::new();
    attr.set_speed(speed)
        .map_err(|e| anyhow::anyhow!("libimgquant speed error: {e:?}"))?;
    attr.set_max_colors(max_colors)
        .map_err(|e| anyhow::anyhow!("libimgquant max_colors error: {e:?}"))?;
    attr.set_quality(0, 100)
        .map_err(|e| anyhow::anyhow!("libimgquant quality error: {e:?}"))?;

    let mut liq_img = attr
        .new_image_borrowed(liq_pixels, width, height, 0.0)
        .map_err(|e| anyhow::anyhow!("libimgquant new_image error: {e:?}"))?;

    let mut res = match attr.quantize(&mut liq_img) {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    res.set_dithering_level(dithering)
        .map_err(|e| anyhow::anyhow!("libimgquant dithering error: {e:?}"))?;

    let (palette, indices) = res
        .remapped(&mut liq_img)
        .map_err(|e| anyhow::anyhow!("libimgquant remap failed: {e:?}"))?;

    // Reconstruct RGBA8 pixels from palette + indices for exact perceptual evaluation.
    let mut cand_rgba = Vec::with_capacity(indices.len() * 4);
    for &idx in &indices {
        let c = palette[idx as usize];
        cand_rgba.push(c.r);
        cand_rgba.push(c.g);
        cand_rgba.push(c.b);
        cand_rgba.push(c.a);
    }

    let score = reference.evaluate_rgba(&cand_rgba)?;
    Ok(Some((palette, indices, score)))
}

/// Build an aggressive yet color-accurate OxiPNG `Options` configuration.
fn build_oxipng_options(level: u8, zopfli: bool) -> Options {
    let mut opts = Options::from_preset(level.min(6));
    opts.strip = StripChunks::Safe;
    opts.optimize_alpha = true;
    opts.interlace = Some(false);
    opts.bit_depth_reduction = true;
    opts.color_type_reduction = true;
    opts.palette_reduction = true;
    opts.grayscale_reduction = true;
    if zopfli {
        opts.deflater = Deflater::Zopfli(oxipng::ZopfliOptions::default());
    }
    opts
}

/// Produce an optimized lossless PNG from either original PNG bytes or decoded sRGB RGBA.
fn encode_lossless_png(
    orig_bytes: Option<&[u8]>,
    decoded: &DecodedImage,
    oxi_opts: &Options,
) -> Result<Vec<u8>> {
    // Only optimize raw original PNG bytes directly if neither ICC→sRGB pixel conversion nor
    // EXIF orientation normalization occurred; otherwise re-encode from the normalized sRGB
    // pixels so stripping metadata chunks never alters rendered color or geometry.
    if !decoded.icc_converted
        && !decoded.orientation_applied
        && let Some(bytes) = orig_bytes
        && let Ok(optimized) = oxipng::optimize_from_memory(bytes, oxi_opts)
    {
        return Ok(optimized);
    }

    let raw = if decoded.has_alpha {
        RawImage::new(
            decoded.width,
            decoded.height,
            ColorType::RGBA,
            BitDepth::Eight,
            decoded.rgba.clone(),
        )?
    } else {
        RawImage::new(
            decoded.width,
            decoded.height,
            ColorType::RGB {
                transparent_color: None,
            },
            BitDepth::Eight,
            crate::metrics::rgba_to_rgb(&decoded.rgba),
        )?
    };
    raw.create_optimized_png(oxi_opts)
        .context("OxiPNG lossless encoding failed")
}

/// Count unique RGBA colors up to `cap`, normalizing fully transparent pixels to `(0,0,0,0)`.
fn count_unique_colors_capped(rgba: &[u8], cap: usize) -> usize {
    let mut set: HashSet<u32> = HashSet::with_capacity(cap.min(512));
    for px in rgba.chunks_exact(4) {
        let key = if px[3] == 0 {
            0u32
        } else {
            u32::from_le_bytes([px[0], px[1], px[2], px[3]])
        };
        set.insert(key);
        if set.len() >= cap {
            return cap;
        }
    }
    set.len()
}
