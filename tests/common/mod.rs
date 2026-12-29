/// Deterministic high-entropy + sharp-chroma synthetic fixture matching issue #2.
pub fn make_issue2_synthetic_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    let mut state: u64 = 0x5EED_CAFE_0000_002A;
    for byte in &mut rgb {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *byte = (state >> 56) as u8;
    }
    for y in 0..(h * 2 / 5) {
        for x in 0..(w / 2) {
            let idx = ((y * w + x) * 3) as usize;
            if x % 4 == 0 {
                rgb[idx..idx + 3].copy_from_slice(&[0x00, 0xcc, 0xff]);
            } else {
                rgb[idx..idx + 3].copy_from_slice(&[0xff, 0x18, 0x33]);
            }
        }
    }
    rgb
}

pub fn make_exif_orientation(orientation: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff
}

pub fn encode_q100_444_jpeg(rgb: &[u8], w: u32, h: u32, exif: Option<Vec<u8>>) -> Vec<u8> {
    let mut enc = mozjpeg_rs::Encoder::new(mozjpeg_rs::Preset::BaselineFastest)
        .quality(100)
        .subsampling(mozjpeg_rs::Subsampling::S444);
    if let Some(exif_bytes) = exif {
        enc = enc.exif_data(exif_bytes);
    }
    enc.encode_rgb(rgb, w, h).unwrap()
}
