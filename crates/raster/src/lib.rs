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

pub const GRID_WIDTH: usize = 256;
pub const GRID_HEIGHT: usize = 160;

/// The pixels that cell `i` of `count` covers along an axis of `size` pixels.
pub fn bin(i: usize, count: usize, size: u32) -> std::ops::Range<u32> {
    let edge = |n: usize| (n as u64 * u64::from(size) / count as u64) as u32;
    let start = edge(i);
    start..edge(i + 1).max(start + 1)
}

/// Row-major mean luminance, one byte per cell. Tiny captures repeat pixels.
#[inline(never)]
pub fn luma_grid(frame: &RgbaImage) -> Box<[u8; GRID_WIDTH * GRID_HEIGHT]> {
    let mut luma = Box::new([0; GRID_WIDTH * GRID_HEIGHT]);
    let (width, height) = frame.dimensions();
    if width == 0 || height == 0 {
        return luma;
    }
    let raw = frame.as_raw();
    let stride = width as usize * 4;
    let x_bins: [(usize, usize); GRID_WIDTH] = std::array::from_fn(|gx| {
        let xs = bin(gx, GRID_WIDTH, width);
        (xs.start as usize, xs.end as usize)
    });
    for gy in 0..GRID_HEIGHT {
        let ys = bin(gy, GRID_HEIGHT, height);
        let y_count = ys.len() as u64;
        let mut row_sums = [0u64; GRID_WIDTH];
        for y in ys {
            let row_start = y as usize * stride;
            let row = &raw[row_start..row_start + stride];
            for (sum, &(x0, x1)) in row_sums.iter_mut().zip(&x_bins) {
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    r += u32::from(px[0]);
                    g += u32::from(px[1]);
                    b += u32::from(px[2]);
                }
                *sum += 77 * u64::from(r) + 150 * u64::from(g) + 29 * u64::from(b);
            }
        }
        let luma_row = &mut luma[gy * GRID_WIDTH..(gy + 1) * GRID_WIDTH];
        for ((cell, &sum), &(x0, x1)) in luma_row.iter_mut().zip(&row_sums).zip(&x_bins) {
            let count = (x1 - x0) as u64 * y_count;
            *cell = ((sum + 128 * count) / (256 * count)) as u8;
        }
    }
    luma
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
