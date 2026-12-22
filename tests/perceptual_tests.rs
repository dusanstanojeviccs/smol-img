//! End-to-end tests validating perceptual quality guarantees, alpha safety,
//! ICC->sRGB color management, format conversion, and Butteraugli heatmap generation.

use smol_img::codecs::ImageFormat;
use smol_img::metrics::PerceptualGate;
use smol_img::{MinifyConfig, Preset, compare_image_bytes, minify_bytes};

fn encode_png(rgba: &[u8], w: u32, h: u32, alpha: bool) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, w, h);
    enc.set_depth(png::BitDepth::Eight);
    if alpha {
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(rgba).unwrap();
    } else {
        enc.set_color(png::ColorType::Rgb);
        let rgb = smol_img::metrics::rgba_to_rgb(rgba);
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
    }
    buf
}

fn encode_jpeg(rgba: &[u8], w: u32, h: u32, q: u8) -> Vec<u8> {
    let rgb = smol_img::metrics::rgba_to_rgb(rgba);
    let img = image::RgbImage::from_raw(w, h, rgb).unwrap();
    let mut buf = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q);
    enc.encode_image(&img).unwrap();
    buf
}

fn make_gradient_alpha_png(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let dx = x as f32 - w as f32 * 0.5;
            let dy = y as f32 - h as f32 * 0.5;
            let r = dx.hypot(dy);
            if r < w as f32 * 0.35 {
                rgba[i] = ((x * 255) / w) as u8;
                rgba[i + 1] = ((y * 255) / h) as u8;
                rgba[i + 2] = 180;
                rgba[i + 3] = 255;
            } else if r < w as f32 * 0.48 {
                let a = ((1.0 - (r - w as f32 * 0.35) / (w as f32 * 0.13)).clamp(0.0, 1.0) * 200.0)
                    as u8;
                rgba[i] = 20;
                rgba[i + 1] = 160;
                rgba[i + 2] = 180;
                rgba[i + 3] = a;
            }
        }
    }
    encode_png(&rgba, w, h, true)
}

fn make_photo_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let i = ((y * w + x) * 4) as usize;
            let wave = ((fx * 30.0).sin() * (fy * 22.0).cos()) * 25.0;
            let noise = (((x.wrapping_mul(1103515245) ^ y.wrapping_mul(12345)) >> 16) & 15) as f32
                - 7.5;
            rgba[i] = (40.0 + 180.0 * fx + wave + noise).clamp(0.0, 255.0) as u8;
            rgba[i + 1] = (60.0 + 140.0 * fy - wave * 0.5 + noise).clamp(0.0, 255.0) as u8;
            rgba[i + 2] = (140.0 - 80.0 * fx + 70.0 * fy + noise).clamp(0.0, 255.0) as u8;
            rgba[i + 3] = 255;
        }
    }
    rgba
}

#[test]
fn png_alpha_minifies_significantly_without_perceptual_drop() {
    let input = make_gradient_alpha_png(256, 256);
    let res = minify_bytes(&input, MinifyConfig::default()).unwrap();
    assert_eq!(res.output_format, ImageFormat::Png);
    assert!(res.minified_bytes < res.original_bytes);
    assert!(PerceptualGate::VISUALLY_LOSSLESS.passes(&res.score));
}

#[test]
fn jpeg_minifies_q95_photo_with_perceptual_guarantee() {
    let rgba = make_photo_rgba(320, 240);
    let input = encode_jpeg(&rgba, 320, 240, 95);
    let res = minify_bytes(&input, MinifyConfig::default()).unwrap();
    assert_eq!(res.output_format, ImageFormat::Jpeg);
    assert!(res.saved_percent > 20.0);
    assert!(PerceptualGate::VISUALLY_LOSSLESS.passes(&res.score));
}

#[test]
fn webp_conversion_from_png_passes_dual_gate() {
    let rgba = make_photo_rgba(256, 256);
    let input = encode_png(&rgba, 256, 256, false);
    let cfg = MinifyConfig {
        preset: Preset::VisuallyLossless,
        output_format: Some(ImageFormat::Webp),
        ..Default::default()
    };
    let res = minify_bytes(&input, cfg).unwrap();
    assert_eq!(res.output_format, ImageFormat::Webp);
    assert!(res.minified_bytes < res.original_bytes);
    assert!(PerceptualGate::VISUALLY_LOSSLESS.passes(&res.score));
}

#[test]
fn lossless_preset_is_mathematically_identical() {
    let input = make_gradient_alpha_png(128, 128);
    let cfg = MinifyConfig {
        preset: Preset::Lossless,
        ..Default::default()
    };
    let res = minify_bytes(&input, cfg).unwrap();
    assert!((res.score.ssimulacra2 - 100.0).abs() < 1e-6);
    assert!(res.score.butteraugli_max <= 1e-6);
}

#[test]
fn compare_and_heatmap_generation_works() {
    let rgba = make_photo_rgba(128, 128);
    let orig = encode_jpeg(&rgba, 128, 128, 95);
    let res = minify_bytes(
        &orig,
        MinifyConfig {
            preset: Preset::Balanced,
            ..Default::default()
        },
    )
    .unwrap();
    let (score, heatmap) = compare_image_bytes(&orig, &res.bytes, true).unwrap();
    assert!(score.ssimulacra2 >= 80.0);
    let hm = heatmap.expect("heatmap PNG expected");
    assert_eq!(ImageFormat::detect(&hm), Some(ImageFormat::Png));
}

#[test]
fn icc_display_p3_png_is_converted_to_srgb_accurately() {
    let (w, h) = (128u32, 128u32);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = if x < w / 2 { 235 } else { 30 };
            let g = if y < h / 2 { 110 } else { 200 };
            let b = 45;
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    let icc_bytes = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let mut png_bytes = Vec::new();
    {
        let mut info = png::Info::with_size(w, h);
        info.color_type = png::ColorType::Rgb;
        info.bit_depth = png::BitDepth::Eight;
        info.icc_profile = Some(std::borrow::Cow::Owned(icc_bytes));
        let enc = png::Encoder::with_info(&mut png_bytes, info).unwrap();
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
    }

    let decoded = smol_img::codecs::decode_to_rgba(&png_bytes, ImageFormat::Png).unwrap();
    assert!(decoded.icc_converted);

    let res = minify_bytes(&png_bytes, MinifyConfig::default()).unwrap();
    assert!(res.minified_bytes < res.original_bytes);
    let (score, _) = compare_image_bytes(&png_bytes, &res.bytes, false).unwrap();
    assert!(PerceptualGate::VISUALLY_LOSSLESS.passes(&score));
}
