//! Format-specific perceptually-guided image compression engines.

pub mod jpeg;
pub mod png;
pub mod webp;

use std::io::Cursor;

use anyhow::{Context, Result};
use image::{
    DynamicImage, ImageDecoder, ImageFormat as ImgCrateFormat, ImageReader,
    codecs::webp::WebPDecoder, metadata::Orientation,
};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};
use serde::{Deserialize, Serialize};

/// Supported image formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
}

impl ImageFormat {
    /// Detect image format from magic header bytes.
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        match image::guess_format(bytes).ok()? {
            ImgCrateFormat::Png => Some(Self::Png),
            ImgCrateFormat::Jpeg => Some(Self::Jpeg),
            ImgCrateFormat::WebP => Some(Self::Webp),
            _ => None,
        }
    }

    /// Parse from a file extension or format name.
    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    /// Canonical file extension (without dot).
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    /// MIME content type.
    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}

/// Decoded sRGB RGBA8 image buffer.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub has_alpha: bool,
    /// True if pixels were color-managed from an embedded non-sRGB ICC profile (e.g. Display P3)
    /// into standard sRGB.
    pub icc_converted: bool,
    /// True if a non-identity EXIF orientation transform was baked into the pixel buffer.
    pub orientation_applied: bool,
}

/// Extract an embedded ICC profile and EXIF orientation from WebP bytes.
fn extract_webp_metadata(bytes: &[u8]) -> (Option<Vec<u8>>, Orientation) {
    let Ok(mut decoder) = WebPDecoder::new(Cursor::new(bytes)) else {
        return (None, Orientation::NoTransforms);
    };
    let icc = decoder.icc_profile().ok().flatten();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    (icc, orientation)
}

/// Convert packed RGBA8 pixels from an embedded RGB ICC profile (such as Display P3 or Adobe RGB)
/// into standard sRGB, preserving the alpha channel byte-for-byte.
///
/// Returns `true` if a non-identity color transform was applied.
fn convert_rgba_icc_to_srgb(rgba: &mut [u8], icc_bytes: &[u8]) -> bool {
    let Ok(src_profile) = ColorProfile::new_from_slice(icc_bytes) else {
        return false;
    };
    if src_profile.color_space != DataColorSpace::Rgb {
        return false;
    }
    let dst_profile = ColorProfile::new_srgb();
    let Ok(transform) = src_profile.create_transform_8bit(
        Layout::Rgba,
        &dst_profile,
        Layout::Rgba,
        TransformOptions::default(),
    ) else {
        return false;
    };

    let mut dst = vec![0u8; rgba.len()];
    if transform.transform(rgba, &mut dst).is_err() {
        return false;
    }

    // Preserve exact original alpha channel and detect whether RGB actually changed.
    let mut changed = false;
    for (s, d) in rgba.chunks_exact_mut(4).zip(dst.chunks_exact(4)) {
        if s[0] != d[0] || s[1] != d[1] || s[2] != d[2] {
            changed = true;
            s[0] = d[0];
            s[1] = d[1];
            s[2] = d[2];
        }
    }
    changed
}

/// Decode PNG, JPEG, or WebP bytes into sRGB RGBA8 pixels (automatically applying
/// EXIF orientation to match displayed geometry and ICC → sRGB color management when an
/// embedded non-sRGB ICC profile is present).
pub fn decode_to_rgba(bytes: &[u8], format: ImageFormat) -> Result<DecodedImage> {
    let (mut img, icc_profile, orientation) = match format {
        ImageFormat::Webp => {
            let (icc, orientation) = extract_webp_metadata(bytes);
            #[cfg(not(target_arch = "wasm32"))]
            let img = ::webp::Decoder::new(bytes)
                .decode()
                .context("Failed to decode WebP image")?
                .to_image();
            #[cfg(target_arch = "wasm32")]
            let img = {
                let dec = ::oxideav_webp::decode(bytes)
                    .map_err(|e| anyhow::anyhow!("Failed to decode WebP image: {e:?}"))?;
                let buf = image::RgbaImage::from_raw(dec.width(), dec.height(), dec.to_rgba8())
                    .context("Invalid decoded WebP dimensions")?;
                DynamicImage::ImageRgba8(buf)
            };
            (img, icc, orientation)
        }
        ImageFormat::Png | ImageFormat::Jpeg => {
            let fmt = if format == ImageFormat::Png {
                ImgCrateFormat::Png
            } else {
                ImgCrateFormat::Jpeg
            };
            let mut decoder = ImageReader::with_format(Cursor::new(bytes), fmt)
                .into_decoder()
                .with_context(|| format!("Failed to open {fmt:?} image"))?;
            // Retain ImageReader::decode's allocation limit while reading metadata first.
            let mut limits = image::Limits::default();
            limits.reserve(decoder.total_bytes())?;
            decoder.set_limits(limits)?;
            let icc = decoder.icc_profile().ok().flatten();
            let orientation = decoder
                .orientation()
                .context("Failed to read EXIF orientation")?;
            let img = DynamicImage::from_decoder(decoder)
                .with_context(|| format!("Failed to decode {fmt:?} image"))?;
            (img, icc, orientation)
        }
    };

    img.apply_orientation(orientation);
    let rgba_img = img.into_rgba8();
    let (width, height) = rgba_img.dimensions();
    let mut rgba = rgba_img.into_raw();

    let icc_converted = icc_profile
        .as_deref()
        .is_some_and(|icc| convert_rgba_icc_to_srgb(&mut rgba, icc));

    let has_alpha = rgba.chunks_exact(4).any(|px| px[3] < 255);

    Ok(DecodedImage {
        width,
        height,
        rgba,
        has_alpha,
        icc_converted,
        orientation_applied: orientation != Orientation::NoTransforms,
    })
}

/// Internal output of a codec optimization pass.
pub struct CodecOutput {
    pub bytes: Vec<u8>,
    pub score: crate::metrics::PerceptualScore,
    pub strategy: String,
    pub iterations: u32,
}
