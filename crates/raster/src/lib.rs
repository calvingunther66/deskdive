//! Pixel loops worth compiling for speed in an otherwise size-optimized binary.
//!
//! Keep these functions concrete and out of line. A generic function would be
//! compiled at the caller's `opt-level`, and LTO inlining would do the same.

#[cfg(target_os = "macos")]
mod imageio;

use image::{
    ImageResult, RgbImage, RgbaImage,
    codecs::jpeg::JpegEncoder,
    imageops::{self, FilterType},
};

#[inline(never)]
pub fn resize_rgba(frame: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    imageops::resize(frame, width, height, FilterType::Triangle)
}

#[inline(never)]
pub fn resize_rgb(frame: &RgbImage, width: u32, height: u32) -> RgbImage {
    imageops::resize(frame, width, height, FilterType::Triangle)
}

/// Drop alpha without blending.
#[inline(never)]
pub fn rgba_to_rgb(frame: &RgbaImage) -> RgbImage {
    let mut rgb = Vec::with_capacity(frame.width() as usize * frame.height() as usize * 3);
    for px in frame.as_raw().as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    RgbImage::from_raw(frame.width(), frame.height(), rgb)
        .expect("rgb buffer length matches image dimensions")
}

/// Encode a screen capture as a JFIF JPEG, ignoring alpha.
pub fn encode_screen_jpeg(frame: &RgbaImage) -> ImageResult<Vec<u8>> {
    #[cfg(target_os = "macos")]
    if let Some(jpeg) = imageio::encode(frame) {
        return Ok(jpeg);
    }
    let mut jpeg = Vec::new();
    encode_jpeg(&rgba_to_rgb(frame), 75, &mut jpeg)?;
    Ok(jpeg)
}

/// Append a JPEG to `out`.
#[inline(never)]
pub fn encode_jpeg(frame: &RgbImage, quality: u8, out: &mut Vec<u8>) -> ImageResult<()> {
    JpegEncoder::new_with_quality(out, quality).encode_image(frame)
}
