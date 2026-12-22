//! World-class perceptual image similarity evaluation.
//!
//! Combines the two highest-correlating full-reference HVS metrics on the CID22 benchmark:
//! 1. **SSIMULACRA2** (`fast-ssim2`, SIMD-accelerated): #1 overall rank correlation (SROCC 0.8820)
//!    with human Mean Opinion Scores across 6 scales in the XYB opponent color space.
//! 2. **Butteraugli** (`butteraugli`, libjxl port): #2 overall rank correlation (3-norm SROCC 0.8455)
//!    and the gold standard for catching *localized* worst-case artifacts via opsin retinal modeling,
//!    multi-band spatial frequency masking, and max-norm + 3-norm pooling.
//!
//! For images with transparency (alpha channel), evaluation composites both reference and candidate
//! over dark and light backgrounds (matching SSIMULACRA2's dual-background specification) and takes
//! the worst-case score so alpha-edge fringing or semi-transparent banding is never missed.

use anyhow::{Context, Result};
use butteraugli::{ButteraugliParams, ButteraugliReference};
use fast_ssim2::{PixelFormat, PixelView, Ssimulacra2Reference};
use serde::{Deserialize, Serialize};

/// Perceptual quality gate thresholds.
///
/// A compressed candidate is accepted ONLY if it satisfies ALL active thresholds:
/// - `ssimulacra2 >= min_ssimulacra2`
/// - `butteraugli_pnorm3 <= max_butteraugli_pnorm3`
/// - `butteraugli_max <= max_butteraugli_max`
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PerceptualGate {
    /// Minimum acceptable SSIMULACRA2 score (0..100, higher is better).
    /// 90+ = imperceptible in flicker test; 85+ = visually lossless; 80+ = high quality.
    pub min_ssimulacra2: f64,
    /// Maximum acceptable Butteraugli 3-norm distance (lower is better).
    /// <= 1.0 = imperceptible; <= 1.5 = virtually indistinguishable; <= 2.0 = subtle.
    pub max_butteraugli_pnorm3: f64,
    /// Maximum acceptable Butteraugli max-norm (worst localized pixel artifact).
    pub max_butteraugli_max: f64,
}

impl PerceptualGate {
    /// Visually lossless: indistinguishable to human eyes, even under close inspection.
    pub const VISUALLY_LOSSLESS: Self = Self {
        min_ssimulacra2: 88.0,
        max_butteraugli_pnorm3: 1.15,
        max_butteraugli_max: 2.8,
    };

    /// TinyPNG-equivalent sweet spot: massive file savings with no perceptible quality drop
    /// in normal viewing. Tolerates isolated sub-pixel dither peaks while strictly gating
    /// SSIMULACRA2 (>= 82.0) and Butteraugli 3-norm (<= 1.55).
    pub const BALANCED: Self = Self {
        min_ssimulacra2: 82.0,
        max_butteraugli_pnorm3: 1.55,
        max_butteraugli_max: 5.0,
    };

    /// Strict archival / flicker-test transparent quality.
    pub const STRICT: Self = Self {
        min_ssimulacra2: 91.0,
        max_butteraugli_pnorm3: 0.95,
        max_butteraugli_max: 2.0,
    };

    /// Check whether a measured [`PerceptualScore`] satisfies this quality gate.
    #[inline]
    pub fn passes(&self, score: &PerceptualScore) -> bool {
        score.ssimulacra2 >= self.min_ssimulacra2
            && score.butteraugli_pnorm3 <= self.max_butteraugli_pnorm3
            && score.butteraugli_max <= self.max_butteraugli_max
    }
}

/// Complete perceptual similarity report between an original and a compressed image.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PerceptualScore {
    /// SSIMULACRA2 score (-inf..100.0, 100.0 = identical, 90+ = visually lossless).
    pub ssimulacra2: f64,
    /// Butteraugli 3-norm distance (0.0 = identical, <1.0 = imperceptible, >2.0 = visible).
    pub butteraugli_pnorm3: f64,
    /// Butteraugli max-norm distance (worst localized artifact anywhere in the image).
    pub butteraugli_max: f64,
    /// Classic PSNR in dB (reported for informational reference only; not used for gating).
    pub psnr_db: f64,
}

impl PerceptualScore {
    /// Exact mathematically identical score.
    pub const IDENTICAL: Self = Self {
        ssimulacra2: 100.0,
        butteraugli_pnorm3: 0.0,
        butteraugli_max: 0.0,
        psnr_db: f64::INFINITY,
    };

    /// Human-readable perceptual verdict based on CID22 calibration.
    pub fn verdict(&self) -> &'static str {
        if self.ssimulacra2 >= 99.99 && self.butteraugli_max <= 0.001 {
            "Mathematically Lossless"
        } else if self.ssimulacra2 >= 90.0 && self.butteraugli_pnorm3 <= 1.0 {
            "Imperceptible (Flicker-Test Transparent)"
        } else if self.ssimulacra2 >= 85.0 && self.butteraugli_pnorm3 <= 1.35 {
            "Visually Lossless"
        } else if self.ssimulacra2 >= 78.0 && self.butteraugli_pnorm3 <= 1.85 {
            "High Quality (No Practical Drop)"
        } else if self.ssimulacra2 >= 65.0 {
            "Medium Quality (Subtle Artifacts)"
        } else {
            "Visible Degradation"
        }
    }
}

/// Precomputed reference state for fast repeated perceptual evaluation inside
/// binary search and palette optimization loops.
///
/// Precomputing the reference pyramids once saves ~40-50% of metric time per candidate!
pub struct PerceptualReference {
    width: u32,
    height: u32,
    has_alpha: bool,
    /// Original RGBA8 pixels (used for PSNR and diffmap generation).
    orig_rgba: Vec<u8>,
    /// Precomputed SSIMULACRA2 reference (handles both opaque and dual-background alpha natively).
    ssim2_ref: Ssimulacra2Reference,
    /// Precomputed Butteraugli reference on dark background (or opaque RGB if no alpha).
    butter_ref_dark: ButteraugliReference,
    /// Precomputed Butteraugli reference on light background (only when `has_alpha` is true).
    butter_ref_light: Option<ButteraugliReference>,
}

impl PerceptualReference {
    /// Build a reusable perceptual reference from RGBA8 pixels.
    pub fn from_rgba(rgba: &[u8], width: u32, height: u32) -> Result<Self> {
        let expected = width as usize * height as usize * 4;
        anyhow::ensure!(
            rgba.len() == expected,
            "RGBA buffer length mismatch: got {}, expected {}",
            rgba.len(),
            expected
        );

        let has_alpha = rgba.chunks_exact(4).any(|px| px[3] < 255);

        // Precompute SSIMULACRA2 reference (RGBA8_SRGB natively evaluates over 0.1 & 0.9 bgs if alpha)
        let ssim2_ref = if has_alpha {
            let view = PixelView::new(
                rgba,
                width,
                height,
                width as usize * 4,
                PixelFormat::RGBA8_SRGB,
            )
            .map_err(|e| anyhow::anyhow!("SSIMULACRA2 view error: {e:?}"))?;
            Ssimulacra2Reference::new(&view)
                .map_err(|e| anyhow::anyhow!("SSIMULACRA2 reference error: {e:?}"))?
        } else {
            let rgb = rgba_to_rgb(rgba);
            let view = PixelView::new(
                &rgb,
                width,
                height,
                width as usize * 3,
                PixelFormat::RGB8_SRGB,
            )
            .map_err(|e| anyhow::anyhow!("SSIMULACRA2 view error: {e:?}"))?;
            Ssimulacra2Reference::new(&view)
                .map_err(|e| anyhow::anyhow!("SSIMULACRA2 reference error: {e:?}"))?
        };

        // Precompute Butteraugli reference(s).
        // For tiny images (<8x8), reflect-pad to 8x8 for ButteraugliReference.
        let (bw, bh) = (width.max(8) as usize, height.max(8) as usize);
        let params = ButteraugliParams::default();

        let (butter_ref_dark, butter_ref_light) = if has_alpha {
            let dark = pad_rgb_if_needed(&composite_rgba_on_bg(rgba, 26), width, height);
            let light = pad_rgb_if_needed(&composite_rgba_on_bg(rgba, 230), width, height);
            let ref_dark = ButteraugliReference::new(&dark, bw, bh, params.clone())
                .context("Butteraugli dark reference init failed")?;
            let ref_light = ButteraugliReference::new(&light, bw, bh, params)
                .context("Butteraugli light reference init failed")?;
            (ref_dark, Some(ref_light))
        } else {
            let rgb = pad_rgb_if_needed(&rgba_to_rgb(rgba), width, height);
            let ref_rgb = ButteraugliReference::new(&rgb, bw, bh, params)
                .context("Butteraugli reference init failed")?;
            (ref_rgb, None)
        };

        Ok(Self {
            width,
            height,
            has_alpha,
            orig_rgba: rgba.to_vec(),
            ssim2_ref,
            butter_ref_dark,
            butter_ref_light,
        })
    }

    /// Fast SSIMULACRA2-only evaluation for coarse binary search iterations.
    pub fn score_ssim2_rgba(&self, candidate_rgba: &[u8]) -> Result<f64> {
        if self.has_alpha {
            let view = PixelView::new(
                candidate_rgba,
                self.width,
                self.height,
                self.width as usize * 4,
                PixelFormat::RGBA8_SRGB,
            )
            .map_err(|e| anyhow::anyhow!("SSIMULACRA2 candidate view error: {e:?}"))?;
            self.ssim2_ref
                .compare(&view)
                .map_err(|e| anyhow::anyhow!("SSIMULACRA2 compare error: {e:?}"))
        } else {
            let rgb = rgba_to_rgb(candidate_rgba);
            self.score_ssim2_rgb(&rgb)
        }
    }

    /// Fast SSIMULACRA2-only evaluation from opaque RGB8 bytes (avoids RGBA expansion for JPEG).
    pub fn score_ssim2_rgb(&self, candidate_rgb: &[u8]) -> Result<f64> {
        let view = PixelView::new(
            candidate_rgb,
            self.width,
            self.height,
            self.width as usize * 3,
            PixelFormat::RGB8_SRGB,
        )
        .map_err(|e| anyhow::anyhow!("SSIMULACRA2 RGB view error: {e:?}"))?;
        self.ssim2_ref
            .compare(&view)
            .map_err(|e| anyhow::anyhow!("SSIMULACRA2 compare error: {e:?}"))
    }

    /// Full dual-metric evaluation (SSIMULACRA2 + Butteraugli max & 3-norm + PSNR) on RGBA8.
    pub fn evaluate_rgba(&self, candidate_rgba: &[u8]) -> Result<PerceptualScore> {
        let ssimulacra2 = self.score_ssim2_rgba(candidate_rgba)?;

        let (butteraugli_max, butteraugli_pnorm3) = if self.has_alpha {
            let dark = pad_rgb_if_needed(
                &composite_rgba_on_bg(candidate_rgba, 26),
                self.width,
                self.height,
            );
            let light = pad_rgb_if_needed(
                &composite_rgba_on_bg(candidate_rgba, 230),
                self.width,
                self.height,
            );
            let r_dark = self
                .butter_ref_dark
                .compare(&dark)
                .context("Butteraugli dark compare failed")?;
            let r_light = self
                .butter_ref_light
                .as_ref()
                .expect("light ref present when has_alpha")
                .compare(&light)
                .context("Butteraugli light compare failed")?;
            (
                r_dark.score.max(r_light.score),
                r_dark.pnorm_3.max(r_light.pnorm_3),
            )
        } else {
            let rgb = pad_rgb_if_needed(&rgba_to_rgb(candidate_rgba), self.width, self.height);
            let r = self
                .butter_ref_dark
                .compare(&rgb)
                .context("Butteraugli compare failed")?;
            (r.score, r.pnorm_3)
        };

        let psnr_db = compute_psnr_rgba(&self.orig_rgba, candidate_rgba);

        Ok(PerceptualScore {
            ssimulacra2,
            butteraugli_pnorm3,
            butteraugli_max,
            psnr_db,
        })
    }

    /// Full dual-metric evaluation directly on opaque RGB8 bytes (fast path for JPEG/opaque WebP).
    pub fn evaluate_rgb(&self, candidate_rgb: &[u8]) -> Result<PerceptualScore> {
        if self.has_alpha {
            let rgba = rgb_to_rgba(candidate_rgb);
            return self.evaluate_rgba(&rgba);
        }
        let ssimulacra2 = self.score_ssim2_rgb(candidate_rgb)?;
        let padded = pad_rgb_if_needed(candidate_rgb, self.width, self.height);
        let r = self
            .butter_ref_dark
            .compare(&padded)
            .context("Butteraugli RGB compare failed")?;
        let psnr_db = compute_psnr_rgb_vs_rgba(&self.orig_rgba, candidate_rgb);

        Ok(PerceptualScore {
            ssimulacra2,
            butteraugli_pnorm3: r.pnorm_3,
            butteraugli_max: r.score,
            psnr_db,
        })
    }

    /// Whether the reference image contains any non-opaque pixels.
    #[inline]
    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    /// Width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Original RGBA buffer.
    #[inline]
    pub fn orig_rgba(&self) -> &[u8] {
        &self.orig_rgba
    }
}

/// Generate a colorized Butteraugli perceptual difference heatmap as RGB8 bytes.
///
/// Colors map human-visible psychovisual distance:
/// - Deep indigo/black (`0.0`): identical
/// - Teal/blue (`0.5`): well below human detection threshold
/// - Green (`1.0`): Butteraugli "good" threshold (just barely imperceptible)
/// - Yellow/orange (`2.0`): subtle to visible difference
/// - Bright red/white (`4.0+`): clearly visible artifact
pub fn generate_butteraugli_heatmap(
    orig_rgba: &[u8],
    cand_rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(Vec<u8>, PerceptualScore)> {
    let reference = PerceptualReference::from_rgba(orig_rgba, width, height)?;
    let score = reference.evaluate_rgba(cand_rgba)?;

    let has_alpha = reference.has_alpha();
    let orig_rgb = if has_alpha {
        composite_rgba_on_bg(orig_rgba, 128)
    } else {
        rgba_to_rgb(orig_rgba)
    };
    let cand_rgb = if has_alpha {
        composite_rgba_on_bg(cand_rgba, 128)
    } else {
        rgba_to_rgb(cand_rgba)
    };

    let w = width as usize;
    let h = height as usize;
    let orig_img = butteraugli::Img::new(
        orig_rgb
            .chunks_exact(3)
            .map(|c| butteraugli::RGB8::new(c[0], c[1], c[2]))
            .collect::<Vec<_>>(),
        w,
        h,
    );
    let cand_img = butteraugli::Img::new(
        cand_rgb
            .chunks_exact(3)
            .map(|c| butteraugli::RGB8::new(c[0], c[1], c[2]))
            .collect::<Vec<_>>(),
        w,
        h,
    );
    let params = ButteraugliParams::default().with_compute_diffmap(true);
    let res = butteraugli::butteraugli(orig_img.as_ref(), cand_img.as_ref(), &params)
        .context("Butteraugli heatmap computation failed")?;

    let mut heatmap = vec![0u8; w * h * 3];
    if let Some(diffmap) = res.diffmap {
        for (i, &val) in diffmap.buf().iter().enumerate().take(w * h) {
            // Subtle dimmed grayscale underlay of the original image so the user always sees
            // where on the image differences occur (and lossless 0.0 regions don't look like a
            // broken black box).
            let or = orig_rgb[i * 3] as f32;
            let og = orig_rgb[i * 3 + 1] as f32;
            let ob = orig_rgb[i * 3 + 2] as f32;
            let luma = (0.299 * or + 0.587 * og + 0.114 * ob) * 0.30 + 12.0;

            let (hr, hg, hb) = butteraugli_color_ramp(val);
            // Smooth blend: 0.0 -> pure dimmed underlay; >= 1.0 -> strong perceptual heat overlay
            let alpha = (val / 1.15).clamp(0.0, 0.92);
            heatmap[i * 3] = (luma * (1.0 - alpha) + hr as f32 * alpha).round().clamp(0.0, 255.0) as u8;
            heatmap[i * 3 + 1] = (luma * (1.0 - alpha) + hg as f32 * alpha).round().clamp(0.0, 255.0) as u8;
            heatmap[i * 3 + 2] = (luma * (1.0 - alpha) + hb as f32 * alpha).round().clamp(0.0, 255.0) as u8;
        }
    }
    Ok((heatmap, score))
}

/// Map a Butteraugli distance value into an intuitive perceptual heatmap color.
fn butteraugli_color_ramp(d: f32) -> (u8, u8, u8) {
    // Stops: 0.0 -> #0b0f1a, 0.5 -> #1d4ed8, 1.0 -> #10b981, 2.0 -> #f59e0b, 4.0 -> #ef4444, 8.0 -> #ffffff
    let stops: &[(f32, [f32; 3])] = &[
        (0.0, [11.0, 15.0, 26.0]),
        (0.5, [29.0, 78.0, 216.0]),
        (1.0, [16.0, 185.0, 129.0]),
        (2.0, [245.0, 158.0, 11.0]),
        (4.0, [239.0, 68.0, 68.0]),
        (8.0, [255.0, 255.0, 255.0]),
    ];
    let v = d.clamp(0.0, 8.0);
    for win in stops.windows(2) {
        let (x0, c0) = win[0];
        let (x1, c1) = win[1];
        if v <= x1 {
            let t = (v - x0) / (x1 - x0);
            return (
                (c0[0] + (c1[0] - c0[0]) * t).round() as u8,
                (c0[1] + (c1[1] - c0[1]) * t).round() as u8,
                (c0[2] + (c1[2] - c0[2]) * t).round() as u8,
            );
        }
    }
    (255, 255, 255)
}

/// Convert packed RGBA8 to RGB8 (dropping alpha).
pub fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    rgb
}

/// Convert packed RGB8 to opaque RGBA8.
pub fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((rgb.len() / 3) * 4);
    for px in rgb.chunks_exact(3) {
        rgba.push(px[0]);
        rgba.push(px[1]);
        rgba.push(px[2]);
        rgba.push(255);
    }
    rgba
}

/// Alpha-composite RGBA8 over a solid gray background `bg` (0..=255) in sRGB space.
pub fn composite_rgba_on_bg(rgba: &[u8], bg: u8) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    let bg_u = bg as u32;
    for px in rgba.chunks_exact(4) {
        let a = px[3] as u32;
        if a == 255 {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        } else if a == 0 {
            rgb.push(bg);
            rgb.push(bg);
            rgb.push(bg);
        } else {
            let inv_a = 255 - a;
            rgb.push(((px[0] as u32 * a + bg_u * inv_a + 127) / 255) as u8);
            rgb.push(((px[1] as u32 * a + bg_u * inv_a + 127) / 255) as u8);
            rgb.push(((px[2] as u32 * a + bg_u * inv_a + 127) / 255) as u8);
        }
    }
    rgb
}

/// Reflect-pad an RGB8 buffer to at least 8x8 for `ButteraugliReference`.
fn pad_rgb_if_needed(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w >= 8 && h >= 8 {
        return rgb.to_vec();
    }
    let pw = w.max(8);
    let ph = h.max(8);
    let reflect = |i: usize, n: usize| -> usize {
        if n <= 1 {
            return 0;
        }
        let period = 2 * (n - 1);
        let k = i % period;
        if k >= n { period - k } else { k }
    };
    let mut out = Vec::with_capacity(pw * ph * 3);
    for y in 0..ph {
        let sy = reflect(y, h);
        for x in 0..pw {
            let sx = reflect(x, w);
            let idx = (sy * w + sx) * 3;
            out.push(rgb[idx]);
            out.push(rgb[idx + 1]);
            out.push(rgb[idx + 2]);
        }
    }
    out
}

fn compute_psnr_rgba(a: &[u8], b: &[u8]) -> f64 {
    let mut sse = 0.0_f64;
    let n = a.len().min(b.len());
    for (&x, &y) in a.iter().zip(b.iter()) {
        let d = x as f64 - y as f64;
        sse += d * d;
    }
    if sse == 0.0 {
        return f64::INFINITY;
    }
    let mse = sse / (n as f64);
    10.0 * ((255.0 * 255.0) / mse).log10()
}

fn compute_psnr_rgb_vs_rgba(orig_rgba: &[u8], cand_rgb: &[u8]) -> f64 {
    let mut sse = 0.0_f64;
    let mut count = 0usize;
    for (a, b) in orig_rgba.chunks_exact(4).zip(cand_rgb.chunks_exact(3)) {
        for c in 0..3 {
            let d = a[c] as f64 - b[c] as f64;
            sse += d * d;
        }
        count += 3;
    }
    if sse == 0.0 {
        return f64::INFINITY;
    }
    let mse = sse / (count as f64);
    10.0 * ((255.0 * 255.0) / mse).log10()
}
