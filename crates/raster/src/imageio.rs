//! The system JPEG encoder. On a 3274x2048 desktop it takes about 17 ms, against
//! 60 ms or more for the portable one.

use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
};

use image::RgbaImage;

type Ref = *const c_void;

/// Matches the size of the portable encoder's quality 75 with less error, even
/// though ImageIO subsamples chroma.
static QUALITY: f64 = 0.6;

const UTF8: u32 = 0x0800_0100;
const CF_NUMBER_DOUBLE: isize = 13;
const ALPHA_NONE_SKIP_LAST: u32 = 5;
const BYTE_ORDER_32_BIG: u32 = 4 << 12;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(value: Ref);
    fn CFDataCreateMutable(allocator: Ref, capacity: isize) -> Ref;
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn CFDataGetLength(data: Ref) -> isize;
    fn CFNumberCreate(allocator: Ref, kind: isize, value: *const c_void) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, bytes: *const c_char, encoding: u32) -> Ref;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> Ref;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: Ref;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>,
    ) -> Ref;
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: Ref,
        bitmap_info: u32,
        provider: Ref,
        decode: *const f64,
        interpolate: bool,
        intent: i32,
    ) -> Ref;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImageDestinationLossyCompressionQuality: Ref;
    fn CGImageDestinationCreateWithData(data: Ref, kind: Ref, count: usize, options: Ref) -> Ref;
    fn CGImageDestinationAddImage(destination: Ref, image: Ref, properties: Ref);
    fn CGImageDestinationFinalize(destination: Ref) -> bool;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// ImageIO autoreleases internally, and worker threads have no pool of their own.
struct Pool(*mut c_void);
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

struct Owned(Ref);
impl Owned {
    fn new(value: Ref) -> Option<Self> {
        (!value.is_null()).then_some(Self(value))
    }

    fn string(text: &CStr) -> Option<Self> {
        Self::new(unsafe { CFStringCreateWithCString(null(), text.as_ptr(), UTF8) })
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

/// `None` sends the caller to the portable encoder.
pub(crate) fn encode(frame: &RgbaImage) -> Option<Vec<u8>> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let raw = frame.as_raw();
    if width == 0 || height == 0 || raw.len() < width * height * 4 {
        return None;
    }
    unsafe {
        let _pool = Pool(objc_autoreleasePoolPush());
        let space = Owned::new(CGColorSpaceCreateWithName(kCGColorSpaceSRGB))?;
        // The provider borrows `frame`. Everything that can read it is dropped here.
        let provider = Owned::new(CGDataProviderCreateWithData(
            null_mut(),
            raw.as_ptr().cast(),
            width * height * 4,
            None,
        ))?;
        let image = Owned::new(CGImageCreate(
            width,
            height,
            8,
            32,
            width * 4,
            space.0,
            ALPHA_NONE_SKIP_LAST | BYTE_ORDER_32_BIG,
            provider.0,
            null(),
            false,
            0,
        ))?;
        let quality = Owned::new(CFNumberCreate(
            null(),
            CF_NUMBER_DOUBLE,
            (&raw const QUALITY).cast(),
        ))?;
        let options = Owned::new(CFDictionaryCreate(
            null(),
            &kCGImageDestinationLossyCompressionQuality,
            &quality.0,
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        ))?;
        let data = Owned::new(CFDataCreateMutable(null(), 0))?;
        let kind = Owned::string(c"public.jpeg")?;
        let output = Owned::new(CGImageDestinationCreateWithData(data.0, kind.0, 1, null()))?;
        CGImageDestinationAddImage(output.0, image.0, options.0);
        if !CGImageDestinationFinalize(output.0) {
            return None;
        }
        let length = usize::try_from(CFDataGetLength(data.0)).ok()?;
        let jpeg = std::slice::from_raw_parts(CFDataGetBytePtr(data.0), length);
        // Observation tokens are spliced in after the JFIF segment.
        jpeg.starts_with(&[0xff, 0xd8, 0xff, 0xe0])
            .then(|| jpeg.to_vec())
    }
}
