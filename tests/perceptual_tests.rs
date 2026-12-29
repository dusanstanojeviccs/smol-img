//! End-to-end tests validating perceptual quality guarantees, alpha safety,
//! ICC->sRGB color management, format conversion, and Butteraugli heatmap generation.

mod common;

use common::{encode_q100_444_jpeg, make_exif_orientation, make_issue2_synthetic_rgb};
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
            let noise =
                (((x.wrapping_mul(1103515245) ^ y.wrapping_mul(12345)) >> 16) & 15) as f32 - 7.5;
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

const CUSTOM_GATE: PerceptualGate = PerceptualGate {
    min_ssimulacra2: 99.9,
    max_butteraugli_pnorm3: 0.01,
    max_butteraugli_max: 2.0,
};

#[test]
fn lossless_jpeg_preserves_the_original_bitstream_and_orientation() {
    let rgb = make_issue2_synthetic_rgb(320, 200);
    let input = encode_q100_444_jpeg(&rgb, 320, 200, Some(make_exif_orientation(6)));
    let res = minify_bytes(
        &input,
        MinifyConfig {
            preset: Preset::Lossless,
            never_inflate: false,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(res.kept_original);
    assert!(res.bytes == input);
    assert_eq!((res.width, res.height), (200, 320));
    assert_eq!(res.iterations, 0);
    assert_eq!(res.score.ssimulacra2, 100.0);
    assert_eq!(res.score.butteraugli_pnorm3, 0.0);
    assert_eq!(res.score.butteraugli_max, 0.0);
}

#[test]
fn jpeg_never_returns_a_candidate_failing_the_requested_gate() {
    let rgb = make_issue2_synthetic_rgb(640, 400);
    let input = encode_q100_444_jpeg(&rgb, 640, 400, None);
    let res = minify_bytes(
        &input,
        MinifyConfig {
            custom_gate: Some(CUSTOM_GATE),
            ..Default::default()
        },
    )
    .unwrap();

    assert!(res.kept_original, "unexpected strategy: {}", res.strategy);
    assert!(res.bytes == input);
    assert!(CUSTOM_GATE.passes(&res.score));
    let (verified, _) = compare_image_bytes(&input, &res.bytes, false).unwrap();
    assert!(CUSTOM_GATE.passes(&verified));
}

#[test]
fn each_quality_limit_applies_even_when_size_is_unrestricted() {
    let rgb = make_issue2_synthetic_rgb(96, 64);
    let input = encode_q100_444_jpeg(&rgb, 96, 64, None);
    for gate in [
        PerceptualGate {
            min_ssimulacra2: 100.0,
            ..PerceptualGate::BALANCED
        },
        PerceptualGate {
            max_butteraugli_pnorm3: 0.0,
            ..PerceptualGate::BALANCED
        },
        PerceptualGate {
            max_butteraugli_max: 0.0,
            ..PerceptualGate::BALANCED
        },
    ] {
        let res = minify_bytes(
            &input,
            MinifyConfig {
                custom_gate: Some(gate),
                never_inflate: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(res.kept_original && res.bytes == input, "{gate:?}");
    }
}

#[test]
fn lossless_cannot_be_weakened_by_custom_thresholds() {
    let input = encode_jpeg(&make_photo_rgba(64, 64), 64, 64, 95);
    let err = minify_bytes(
        &input,
        MinifyConfig {
            preset: Preset::Lossless,
            custom_gate: Some(PerceptualGate::BALANCED),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("lossless"));
}

#[test]
fn png_to_jpeg_rejects_lossless_and_unattainable_quality_instead_of_returning_png() {
    let rgb = make_issue2_synthetic_rgb(160, 100);
    let input = encode_png(&smol_img::metrics::rgb_to_rgba(&rgb), 160, 100, false);
    for (preset, custom_gate, message) in [
        (Preset::Lossless, None, "lossless"),
        (
            Preset::VisuallyLossless,
            Some(CUSTOM_GATE),
            "perceptual gate",
        ),
    ] {
        let err = minify_bytes(
            &input,
            MinifyConfig {
                preset,
                custom_gate,
                output_format: Some(ImageFormat::Jpeg),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().to_lowercase().contains(message), "{err}");
    }
}

#[test]
fn jpeg_orientation_6_is_baked_into_encoded_pixels_and_verified() {
    use image::ImageDecoder as _;
    use image::metadata::Orientation;

    let rgb = make_issue2_synthetic_rgb(640, 400);
    let input = encode_q100_444_jpeg(&rgb, 640, 400, Some(make_exif_orientation(6)));
    let res = minify_bytes(&input, MinifyConfig::default()).unwrap();
    assert_eq!((res.width, res.height), (400, 640));
    assert!(res.minified_bytes < res.original_bytes);

    // Check stored geometry and pixels independently of the library's EXIF handling.
    let mut decoder =
        image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&res.bytes)).unwrap();
    assert_eq!(decoder.orientation().unwrap(), Orientation::NoTransforms);
    assert_eq!(decoder.dimensions(), (400, 640));
    let out = image::DynamicImage::from_decoder(decoder)
        .unwrap()
        .to_rgb8();
    assert!(out.get_pixel(320, 100)[2] > 200); // cyan stripe
    assert!(out.get_pixel(320, 102)[0] > 200); // red background

    let (score, _) = compare_image_bytes(&input, &res.bytes, false).unwrap();
    assert!(
        PerceptualGate::VISUALLY_LOSSLESS.passes(&score),
        "{score:?}"
    );
    assert!((res.score.ssimulacra2 - score.ssimulacra2).abs() < 1e-6);
    assert!((res.score.butteraugli_pnorm3 - score.butteraugli_pnorm3).abs() < 1e-6);
    assert!((res.score.butteraugli_max - score.butteraugli_max).abs() < 1e-6);
}

#[test]
fn all_exif_orientations_map_the_four_corners_correctly() {
    let (w, h) = (64, 32);
    let rgb = make_issue2_synthetic_rgb(w, h);
    let input = encode_q100_444_jpeg(&rgb, w, h, None);
    let stored = image::load_from_memory(&input).unwrap().to_rgba8();
    let corners =
        [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].map(|(x, y)| stored.get_pixel(x, y).0);

    // Expected top-left, top-right, bottom-left and bottom-right source corner indices.
    for (tag, order) in [
        (1, [0, 1, 2, 3]),
        (2, [1, 0, 3, 2]),
        (3, [3, 2, 1, 0]),
        (4, [2, 3, 0, 1]),
        (5, [0, 2, 1, 3]),
        (6, [2, 0, 3, 1]),
        (7, [3, 1, 2, 0]),
        (8, [1, 3, 0, 2]),
    ] {
        let jpeg = encode_q100_444_jpeg(&rgb, w, h, Some(make_exif_orientation(tag)));
        let decoded = smol_img::codecs::decode_to_rgba(&jpeg, ImageFormat::Jpeg).unwrap();
        let (dw, dh) = if tag <= 4 { (w, h) } else { (h, w) };
        assert_eq!((decoded.width, decoded.height), (dw, dh));
        let out = image::RgbaImage::from_raw(dw, dh, decoded.rgba).unwrap();
        let actual = [(0, 0), (dw - 1, 0), (0, dh - 1), (dw - 1, dh - 1)]
            .map(|(x, y)| out.get_pixel(x, y).0);
        assert_eq!(actual, order.map(|idx| corners[idx]), "EXIF {tag}");
    }
}

#[test]
fn png_exif_orientation_is_applied_even_in_lossless_mode() {
    let (w, h) = (128, 64);
    let rgb = make_issue2_synthetic_rgb(w, h);
    let mut input = Vec::new();
    let mut info = png::Info::with_size(w, h);
    info.color_type = png::ColorType::Rgb;
    info.bit_depth = png::BitDepth::Eight;
    info.exif_metadata = Some(make_exif_orientation(6).into());
    let enc = png::Encoder::with_info(&mut input, info).unwrap();
    enc.write_header().unwrap().write_image_data(&rgb).unwrap();

    let res = minify_bytes(
        &input,
        MinifyConfig {
            preset: Preset::Lossless,
            never_inflate: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((res.width, res.height), (64, 128));
    assert!(!res.kept_original);
    let expected = image::load_from_memory(&input)
        .unwrap()
        .rotate90()
        .to_rgb8();
    assert!(image::load_from_memory(&res.bytes).unwrap().to_rgb8() == expected);
}
