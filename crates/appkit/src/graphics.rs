#![allow(non_snake_case)]

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use foundation::geometry::NSSize;

#[repr(C)]
struct ColorSpace {
    isa: *const c_void,
    /// The `kCGColorSpace...` name it was made with, retained, or null for one
    /// made without a name.
    name: CFTypeRef,
    /// Colour components: 3 for RGB, 1 for gray, 0 for a pattern space.
    components: usize,
    /// For a pattern space, the base colour space's component count: `Some(0)`
    /// for a coloured pattern (`CGColorSpaceCreatePattern(NULL)`), `Some(n)`
    /// for an uncoloured pattern over an `n`-component base, and `None` when
    /// this is not a pattern space.
    pattern_base: Option<usize>,
    /// Retained base colour space for an uncoloured pattern, or null.
    base_space: CFTypeRef,
    /// The ICC profile it was made from, a retained CFData, or null.
    profile: CFTypeRef,
}

/// `CGDataProviderReleaseDataCallback`.
type ReleaseData = Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>;

#[repr(C)]
struct DataProvider {
    isa: *const c_void,
    info: *mut c_void,
    data: *const u8,
    size: usize,
    release: ReleaseData,
}

/// A `CGImage` over the bytes of a data provider, which it retains.
#[repr(C)]
struct Image {
    isa: *const c_void,
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    bitmap_info: u32,
    provider: CFTypeRef,
    space: CFTypeRef,
    /// Made by `CGImageMaskCreate`: its samples say where to paint, 0 being
    /// "paint" and full scale "do not".
    is_mask: bool,
    /// The decode array the caller gave, copied: two values per sample. Empty
    /// when it gave none, which is the default mapping a sample's full range
    /// onto itself.
    decode: Vec<f64>,
    /// `CGColorRenderingIntent`; nothing here converts, so this is only what
    /// the getter answers.
    intent: i32,
    /// `shouldInterpolate`, kept for the getter. `CGContextDrawImage` chooses
    /// its own filter quality from the context, as Quartz does.
    interpolate: bool,
}

/// A `CGDataConsumer` over a CFMutableData, which it retains. Nothing here
/// writes through one - there is no encoder or PDF writer - but a caller that
/// makes one and releases it gets a live object rather than a null.
#[repr(C)]
struct DataConsumer {
    isa: *const c_void,
    data: CFTypeRef,
}

/// An ImageIO source. The encoded data stays retained so decoding can be
/// deferred until `CGImageSourceCreateImageAtIndex`, as it is on Darwin.
/// `data` is null for a source made by `CGImageSourceCreateIncremental` until
/// `CGImageSourceUpdateData` gives it some.
#[repr(C)]
struct ImageSource {
    isa: *const c_void,
    data: CFTypeRef,
    is_final: bool,
}

pub fn install() {
    let space =
        corefoundation::base::register(c"__CGColorSpace", None, size_of::<ColorSpace>(), true);
    space.replace_method(
        objc::sel::get("dealloc"),
        color_space_dealloc as *const c_void,
        c"v16@0:8",
    );
    let provider =
        corefoundation::base::register(c"__CGDataProvider", None, size_of::<DataProvider>(), true);
    provider.replace_method(
        objc::sel::get("dealloc"),
        provider_dealloc as *const c_void,
        c"v16@0:8",
    );
    let image = corefoundation::base::register(c"__CGImage", None, size_of::<Image>(), true);
    image.replace_method(
        objc::sel::get("dealloc"),
        image_dealloc as *const c_void,
        c"v16@0:8",
    );
    let source =
        corefoundation::base::register(c"__CGImageSource", None, size_of::<ImageSource>(), true);
    source.replace_method(
        objc::sel::get("dealloc"),
        image_source_dealloc as *const c_void,
        c"v16@0:8",
    );
    let consumer =
        corefoundation::base::register(c"__CGDataConsumer", None, size_of::<DataConsumer>(), true);
    consumer.replace_method(
        objc::sel::get("dealloc"),
        consumer_dealloc as *const c_void,
        c"v16@0:8",
    );
}

/// Hands the bytes back to their owner, which is how Qt learns that the
/// `QImage` a `CGImage` was made over may be detached again.
unsafe extern "C" fn provider_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGDataProvider`, whose body is `DataProvider`.
    unsafe {
        let provider = &mut *(receiver as *mut DataProvider);
        if let Some(release) = provider.release.take() {
            release(provider.info, provider.data.cast(), provider.size);
        }
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn color_space_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGColorSpace`, whose body is `ColorSpace`.
    unsafe {
        let space = &mut *(receiver as *mut ColorSpace);
        for object in [&mut space.name, &mut space.profile, &mut space.base_space] {
            let object = std::mem::replace(object, std::ptr::null());
            if !object.is_null() {
                corefoundation::api::CFRelease(object);
            }
        }
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn image_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGImage`, whose body is `Image`.
    unsafe {
        let image = &mut *(receiver as *mut Image);
        for object in [image.provider, image.space] {
            if !object.is_null() {
                corefoundation::api::CFRelease(object);
            }
        }
        image.provider = std::ptr::null();
        image.space = std::ptr::null();
        // `decode` owns a heap allocation (`Vec<f64>`), which must be freed
        // explicitly because `finalize` only releases the object's storage.
        std::ptr::drop_in_place(&mut image.decode);
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn image_source_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGImageSource`, whose body is `ImageSource`.
    unsafe {
        let source = &mut *(receiver as *mut ImageSource);
        if !source.data.is_null() {
            corefoundation::api::CFRelease(source.data);
        }
        source.data = std::ptr::null();
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn consumer_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGDataConsumer`, whose body is `DataConsumer`.
    unsafe {
        let consumer = &mut *(receiver as *mut DataConsumer);
        if !consumer.data.is_null() {
            corefoundation::api::CFRelease(consumer.data);
        }
        consumer.data = std::ptr::null();
        objc::arc::finalize(receiver);
    }
}

/// Makes an ImageIO source over encoded image data.
pub unsafe extern "C" fn CGImageSourceCreateWithData(
    data: CFTypeRef,
    _options: CFTypeRef,
) -> CFTypeRef {
    // `CFDataGetBytePtr` rejects objects that are not this runtime's CFData.
    // An empty CFData has a non-null sentinel pointer, and is a valid source
    // even though it will not produce an image.
    if unsafe { corefoundation::api::CFDataGetBytePtr(data) }.is_null() {
        return std::ptr::null();
    }
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    // SAFETY: `ImageSource` is the registered class layout and `data` was
    // checked above to be a live CFData.
    let source = unsafe { corefoundation::base::allocate::<ImageSource>(class) };
    unsafe {
        (*source).data = corefoundation::api::CFRetain(data);
        (*source).is_final = true;
    }
    source as CFTypeRef
}

/// `CFArrayRef CGImageSourceCopyTypeIdentifiers(void)`: the formats
/// [`CGImageSourceCreateImageAtIndex`] can decode.
pub unsafe extern "C" fn CGImageSourceCopyTypeIdentifiers() -> CFTypeRef {
    let identifiers: Vec<CFTypeRef> = crate::raster::TYPE_IDENTIFIERS
        .iter()
        .map(|identifier| corefoundation::string::from_bytes(identifier.as_bytes(), false))
        .collect();
    let array = corefoundation::collections::new_array(
        &identifiers,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for identifier in identifiers {
        // SAFETY: each string was made above and is now held by the array.
        unsafe { corefoundation::api::CFRelease(identifier) };
    }
    array
}

/// `CFArrayRef CGImageDestinationCopyTypeIdentifiers(void)`: empty, because
/// there is no encoder here - see [`CGImageDestinationCreateWithData`].
pub unsafe extern "C" fn CGImageDestinationCopyTypeIdentifiers() -> CFTypeRef {
    corefoundation::collections::new_array(
        &[],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    )
}

/// `CGImageDestinationRef CGImageDestinationCreateWithData(CFMutableDataRef,
/// CFStringRef type, size_t count, CFDictionaryRef options)`, and its
/// data-consumer spelling: null, the documented failure, for every type, as
/// [`CGImageDestinationCopyTypeIdentifiers`] lists none.
pub unsafe extern "C" fn CGImageDestinationCreateWithData(
    _data: CFTypeRef,
    _type: CFTypeRef,
    _count: usize,
    _options: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// Decodes the sole image in a source. The formats supported here are the same
/// ones NSImage accepts through the shared raster decoder.
pub unsafe extern "C" fn CGImageSourceCreateImageAtIndex(
    source: CFTypeRef,
    index: usize,
    _options: CFTypeRef,
) -> CFTypeRef {
    if index != 0 {
        return std::ptr::null();
    }
    // A snapshot taken under the source's lock, so decoding never races an
    // update and never holds a pointer into replaced data.
    let Some(encoded) = source_bytes(source) else {
        return std::ptr::null();
    };
    crate::raster::decode(&encoded).map_or(std::ptr::null(), image_from_bitmap)
}

/// The bytes a data provider of this runtime's serves, or `None` for anything
/// else.
pub(crate) fn provider_bytes(provider: CFTypeRef) -> Option<&'static [u8]> {
    let class = objc::class::lookup(c"__CGDataProvider")?;
    // SAFETY: null or an object this runtime allocated; type-checked.
    if !unsafe { corefoundation::base::is_kind_of(provider, class) } {
        return None;
    }
    // SAFETY: a `__CGDataProvider`, whose body is `DataProvider` and whose
    // bytes live as long as it does - which the caller holds a reference for.
    unsafe {
        let provider = &*(provider as *const DataProvider);
        if provider.data.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(provider.data, provider.size))
    }
}

pub unsafe extern "C" fn CGDataProviderCreateWithData(
    info: *mut c_void,
    data: *const c_void,
    size: usize,
    release: ReleaseData,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGDataProvider").expect("installed during bootstrap");
    // SAFETY: `DataProvider` is the registered class layout.
    let provider = unsafe { corefoundation::base::allocate::<DataProvider>(class) };
    // SAFETY: a fresh allocation.
    unsafe {
        (*provider).info = info;
        (*provider).data = data.cast();
        (*provider).size = size;
        (*provider).release = release;
    }
    provider as CFTypeRef
}

/// A provider over the bytes of a CFData, which it retains until it goes.
pub unsafe extern "C" fn CGDataProviderCreateWithCFData(data: CFTypeRef) -> CFTypeRef {
    if data.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a CFData supplied by the guest.
    let Ok(size) = usize::try_from(unsafe { corefoundation::api::CFDataGetLength(data) }) else {
        return std::ptr::null();
    };
    // SAFETY: as above; the bytes live as long as the CFData, retained here.
    unsafe {
        let bytes = corefoundation::api::CFDataGetBytePtr(data);
        let data = corefoundation::api::CFRetain(data);
        CGDataProviderCreateWithData(
            data as *mut c_void,
            bytes.cast(),
            size,
            Some(release_cf_data),
        )
    }
}

/// The `release` of a provider over a CFData: the CFData is its `info`.
unsafe extern "C" fn release_cf_data(info: *mut c_void, _data: *const c_void, _size: usize) {
    // SAFETY: the CFData `CGDataProviderCreateWithCFData` retained.
    unsafe { corefoundation::api::CFRelease(info as CFTypeRef) };
}

pub unsafe extern "C" fn CGDataProviderRelease(provider: CFTypeRef) {
    if !provider.is_null() {
        unsafe { corefoundation::api::CFRelease(provider) };
    }
}

fn is_image(image: CFTypeRef) -> bool {
    let class = objc::class::lookup(c"__CGImage").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    !image.is_null() && unsafe { corefoundation::base::is_kind_of(image, class) }
}

fn image_of<'a>(image: CFTypeRef) -> Option<&'a Image> {
    // SAFETY: checked to be a `__CGImage`, whose body is `Image`.
    is_image(image).then(|| unsafe { &*(image as *const Image) })
}

/// Allocates an `__CGImage`, retaining `provider` and `space` for it. `decode`
/// is taken by value so a caller can hand over an already-sized array.
#[allow(clippy::too_many_arguments)]
unsafe fn new_image(
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    bitmap_info: u32,
    provider: CFTypeRef,
    space: CFTypeRef,
    is_mask: bool,
    decode: Vec<f64>,
    intent: i32,
    interpolate: bool,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGImage").expect("installed during bootstrap");
    // SAFETY: `Image` is the registered class layout.
    let image = unsafe { corefoundation::base::allocate::<Image>(class) };
    // SAFETY: a fresh allocation; the runtime wrote an isa, read before the
    // place is set by one `ptr::write` that does not drop the invalid all-zero
    // body it reads there.
    unsafe {
        let isa = (*image).isa;
        std::ptr::write(
            image,
            Image {
                isa,
                width,
                height,
                bits_per_component,
                bits_per_pixel,
                bytes_per_row,
                bitmap_info,
                provider: corefoundation::api::CFRetain(provider),
                space: if space.is_null() {
                    space
                } else {
                    corefoundation::api::CFRetain(space)
                },
                is_mask,
                decode,
                intent,
                interpolate,
            },
        );
    }
    image as CFTypeRef
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CGImageCreate(
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    space: CFTypeRef,
    bitmap_info: u32,
    provider: CFTypeRef,
    decode: *const f64,
    should_interpolate: u8,
    intent: i32,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGDataProvider").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    if provider.is_null() || !unsafe { corefoundation::base::is_kind_of(provider, class) } {
        return std::ptr::null();
    }
    if width == 0 || height == 0 || bits_per_pixel == 0 {
        return std::ptr::null();
    }
    // A decode array holds two bounds per sample. Size it by the colour
    // space's components plus any alpha channel - never from the packed bit
    // width, whose skip padding is not a sample - and refuse one this cannot
    // size rather than read past it.
    let decode = if decode.is_null() {
        Vec::new()
    } else {
        let Some(samples) = image_sample_count(space, bitmap_info) else {
            return std::ptr::null();
        };
        // SAFETY: the caller states `decode` holds two values per sample.
        unsafe { std::slice::from_raw_parts(decode, samples * 2) }.to_vec()
    };
    // SAFETY: fresh image over `provider`, which it retains.
    unsafe {
        new_image(
            width,
            height,
            bits_per_component,
            bits_per_pixel,
            bytes_per_row,
            bitmap_info,
            provider,
            space,
            false,
            decode,
            intent,
            should_interpolate != 0,
        )
    }
}

/// A `CGImage` that owns `pixels`, laid out as the arguments say.
pub(crate) fn image_from_pixels(
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    bytes_per_row: usize,
    bitmap_info: u32,
) -> CFTypeRef {
    unsafe extern "C" fn release(info: *mut c_void, _data: *const c_void, _size: usize) {
        // SAFETY: the box `image_from_pixels` leaked into `info`.
        drop(unsafe { Box::from_raw(info as *mut Vec<u8>) });
    }
    let pixels = Box::new(pixels);
    let (data, size) = (pixels.as_ptr(), pixels.len());
    // SAFETY: the provider owns the box until its release callback frees it,
    // and the vector's buffer does not move while boxed.
    unsafe {
        let provider = CGDataProviderCreateWithData(
            Box::into_raw(pixels).cast(),
            data.cast(),
            size,
            Some(release),
        );
        let space = CGColorSpaceCreateDeviceRGB();
        let image = CGImageCreate(
            width,
            height,
            8,
            32,
            bytes_per_row,
            space,
            bitmap_info,
            provider,
            std::ptr::null(),
            0,
            0,
        );
        CGColorSpaceRelease(space);
        CGDataProviderRelease(provider);
        image
    }
}

/// A `CGImage` over a decoded bitmap, which it takes ownership of.
///
/// Unpremultiplied RGBA with alpha last, big-endian component order - the
/// layout [`crate::raster::Bitmap`] already is, so nothing is converted.
pub(crate) fn image_from_bitmap(bitmap: crate::raster::Bitmap) -> CFTypeRef {
    unsafe extern "C" fn release(info: *mut c_void, _data: *const c_void, _size: usize) {
        // SAFETY: the box `image_from_bitmap` leaked into `info`.
        drop(unsafe { Box::from_raw(info as *mut Vec<u8>) });
    }
    const ALPHA_LAST: u32 = 3;
    let (width, height) = (bitmap.width as usize, bitmap.height as usize);
    let pixels = Box::new(bitmap.pixels);
    let (data, size) = (pixels.as_ptr(), pixels.len());
    // SAFETY: the provider owns the box until its release callback frees it,
    // and the vector's buffer does not move while boxed.
    unsafe {
        let provider = CGDataProviderCreateWithData(
            Box::into_raw(pixels).cast(),
            data.cast(),
            size,
            Some(release),
        );
        let space = CGColorSpaceCreateDeviceRGB();
        let image = CGImageCreate(
            width,
            height,
            8,
            32,
            width * 4,
            space,
            ALPHA_LAST,
            provider,
            std::ptr::null(),
            0,
            0,
        );
        CGColorSpaceRelease(space);
        CGDataProviderRelease(provider);
        image
    }
}

/// The pixels stay shared with the original: only the color space differs,
/// and nothing here color-manages.
pub unsafe extern "C" fn CGImageCreateCopyWithColorSpace(
    image: CFTypeRef,
    space: CFTypeRef,
) -> CFTypeRef {
    let Some(original) = image_of(image) else {
        return std::ptr::null();
    };
    unsafe {
        CGImageCreate(
            original.width,
            original.height,
            original.bits_per_component,
            original.bits_per_pixel,
            original.bytes_per_row,
            space,
            original.bitmap_info,
            original.provider,
            std::ptr::null(),
            0,
            0,
        )
    }
}

pub unsafe extern "C" fn CGImageRetain(image: CFTypeRef) -> CFTypeRef {
    if image.is_null() {
        return image;
    }
    unsafe { corefoundation::api::CFRetain(image) }
}

pub unsafe extern "C" fn CGImageRelease(image: CFTypeRef) {
    if !image.is_null() {
        unsafe { corefoundation::api::CFRelease(image) };
    }
}

pub unsafe extern "C" fn CGImageGetWidth(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.width)
}

pub unsafe extern "C" fn CGImageGetHeight(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.height)
}

pub unsafe extern "C" fn CGImageGetBitsPerComponent(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.bits_per_component)
}

pub unsafe extern "C" fn CGImageGetAlphaInfo(image: CFTypeRef) -> u32 {
    image_of(image).map_or(0, |image| image.bitmap_info & ALPHA_INFO_MASK)
}

pub unsafe extern "C" fn CGImageGetColorSpace(image: CFTypeRef) -> CFTypeRef {
    image_of(image).map_or(std::ptr::null(), |image| image.space)
}

const ALPHA_INFO_MASK: u32 = 0x1f;
/// `kCGImageAlphaNone`.
const ALPHA_NONE: u32 = 0;
/// `kCGImageAlphaNoneSkipLast` / `kCGImageAlphaNoneSkipFirst`: the pixel keeps
/// padding where an alpha would be, which is not a sample.
const ALPHA_NONE_SKIP_LAST: u32 = 5;
const ALPHA_NONE_SKIP_FIRST: u32 = 6;
/// `kCGImageAlphaOnly`.
const ALPHA_ONLY: u32 = 7;
const BYTE_ORDER_MASK: u32 = 0x7000;
const BYTE_ORDER_32_LITTLE: u32 = 0x2000;

/// Samples per pixel a decode array gives two bounds for: the colour space's
/// components plus an alpha channel when the bitmap carries one. `None` for a
/// space that cannot size an image's samples (null, or a pattern space), so a
/// caller's decode array is never read past its end.
fn image_sample_count(space: CFTypeRef, bitmap_info: u32) -> Option<usize> {
    let components = space_components(space)?;
    if components == 0 {
        return None;
    }
    Some(match bitmap_info & ALPHA_INFO_MASK {
        // Alpha-only is a single alpha sample and no colour.
        ALPHA_ONLY => 1,
        // No alpha sample: only the colour components, skip padding aside.
        ALPHA_NONE | ALPHA_NONE_SKIP_LAST | ALPHA_NONE_SKIP_FIRST => components,
        // A real alpha channel follows the colour components.
        _ => components + 1,
    })
}

/// The two ends a sample is decoded into: what the caller gave, or the default
/// that maps a sample's full range onto itself.
fn decode_pair(decode: &[f64]) -> [f64; 2] {
    match decode {
        [low, high, ..] => [*low, *high],
        _ => [0.0, 1.0],
    }
}

/// How much of each pixel an image lets through when it is used as a mask, top
/// row first: an image mask's inverted samples, an image's alpha, or an opaque
/// image's luminance.
pub(crate) fn image_coverage(image: CFTypeRef) -> Option<(usize, usize, Vec<u8>)> {
    let (width, height, bgra) = image_bgra(image)?;
    let image = image_of(image)?;
    let is_mask = image.is_mask;
    let [low, high] = decode_pair(&image.decode);
    let has_alpha = matches!(image.bitmap_info & ALPHA_INFO_MASK, 1..=4 | ALPHA_ONLY);
    let coverage = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| match (is_mask, has_alpha) {
            (true, _) => {
                let decoded = low + f64::from(p[2]) / 255.0 * (high - low);
                ((1.0 - decoded).clamp(0.0, 1.0) * 255.0).round() as u8
            }
            (false, true) => p[3],
            (false, false) => {
                ((u32::from(p[2]) * 299 + u32::from(p[1]) * 587 + u32::from(p[0]) * 114) / 1000)
                    as u8
            }
        })
        .collect();
    Some((width, height, coverage))
}

/// Whether an image is an image mask, which paints the fill colour where its
/// samples allow rather than drawing pixels of its own.
pub(crate) fn is_image_mask(image: CFTypeRef) -> bool {
    image_of(image).is_some_and(|image| image.is_mask)
}

/// `CGImageRef CGImageMaskCreate(size_t width, size_t height, size_t bpc,
/// size_t bpp, size_t bytesPerRow, CGDataProviderRef, const CGFloat *decode,
/// bool shouldInterpolate)`
///
/// Eight-bit masks only; a one-bit mask is refused rather than read wrongly.
pub unsafe extern "C" fn CGImageMaskCreate(
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    provider: CFTypeRef,
    decode: *const f64,
    interpolate: u8,
) -> CFTypeRef {
    if bits_per_component != 8 || bits_per_pixel != 8 {
        return std::ptr::null();
    }
    // SAFETY: the caller's provider; a gray image of the same samples.
    let image = unsafe {
        let space = CGColorSpaceCreateDeviceGray();
        let image = CGImageCreate(
            width,
            height,
            8,
            8,
            bytes_per_row,
            space,
            0,
            provider,
            decode,
            interpolate,
            0,
        );
        CGColorSpaceRelease(space);
        image
    };
    if !image.is_null() {
        // SAFETY: an `Image` this call just made. The decode array, when given,
        // was already copied by `CGImageCreate`, which only needs to be told
        // that this one is a mask.
        unsafe {
            (*(image as *mut Image)).is_mask = true;
        }
    }
    image
}

/// `CGImageRef CGImageCreateWithImageInRect(CGImageRef, CGRect)`: the pixels
/// under the rectangle, which is in pixels from the top left and is cut to
/// the image.
pub unsafe extern "C" fn CGImageCreateWithImageInRect(
    image: CFTypeRef,
    rect: foundation::geometry::NSRect,
) -> CFTypeRef {
    let Some(original) = image_of(image) else {
        return std::ptr::null();
    };
    let (width, height) = (original.width, original.height);
    let left = rect.origin.x.floor().max(0.0) as usize;
    let top = rect.origin.y.floor().max(0.0) as usize;
    let right = ((rect.origin.x + rect.size.width).ceil().max(0.0) as usize).min(width);
    let bottom = ((rect.origin.y + rect.size.height).ceil().max(0.0) as usize).min(height);
    if left >= right || top >= bottom {
        return std::ptr::null();
    }
    let (w, h) = (right - left, bottom - top);
    // A single-channel image mask keeps its one-sample-per-pixel layout: the
    // decode array is copied as the length-carrying `Vec<f64>` it is, never
    // re-derived from a target bit width (which would read past its end).
    if original.is_mask && original.bits_per_component == 8 && original.bits_per_pixel == 8 {
        // SAFETY: the image holds a retained `__CGDataProvider`.
        let provider = unsafe { &*(original.provider as *const DataProvider) };
        if provider.data.is_null() {
            return std::ptr::null();
        }
        let stride = original.bytes_per_row.max(width);
        let needed = match stride
            .checked_mul(height.saturating_sub(1))
            .and_then(|n| n.checked_add(width))
        {
            Some(n) => n,
            None => return std::ptr::null(),
        };
        if provider.size < needed {
            return std::ptr::null();
        }
        // SAFETY: the provider covers every row, checked above.
        let bytes = unsafe { std::slice::from_raw_parts(provider.data, needed) };
        let mut pixels = Vec::with_capacity(w * h);
        for row in top..bottom {
            pixels.extend_from_slice(&bytes[row * stride + left..row * stride + right]);
        }
        let provider = provider_over_owned_bytes(pixels);
        // SAFETY: a fresh provider and gray space, both released below after the
        // image has retained what it needs.
        let cropped = unsafe {
            let space = CGColorSpaceCreateDeviceGray();
            let cropped = CGImageCreate(
                w,
                h,
                8,
                8,
                w,
                space,
                0,
                provider,
                std::ptr::null(),
                u8::from(original.interpolate),
                original.intent,
            );
            CGColorSpaceRelease(space);
            CGDataProviderRelease(provider);
            cropped
        };
        if !cropped.is_null() {
            // SAFETY: a fresh image of this module's.
            unsafe {
                let copy = &mut *(cropped as *mut Image);
                copy.is_mask = true;
                copy.decode = original.decode.clone();
            }
        }
        return cropped;
    }
    let Some((width, _height, bgra)) = image_bgra(image) else {
        return std::ptr::null();
    };
    let mut pixels = Vec::with_capacity(w * h * 4);
    for row in top..bottom {
        pixels.extend_from_slice(&bgra[(row * width + left) * 4..(row * width + right) * 4]);
    }
    let mask = image_of(image)
        .filter(|i| i.is_mask)
        .map(|i| (i.decode.clone(), i.intent, i.interpolate));
    let image = image_from_pixels(pixels, w, h, w * 4, PREMULTIPLIED_BGRA);
    if let Some((decode, intent, interpolate)) = mask
        && !image.is_null()
    {
        // SAFETY: a fresh image of this module's.
        unsafe {
            let copy = &mut *(image as *mut Image);
            copy.is_mask = true;
            copy.decode = decode;
            copy.intent = intent;
            copy.interpolate = interpolate;
        }
    }
    image
}

/// `kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`, the layout
/// [`image_bgra`] answers in.
pub(crate) const PREMULTIPLIED_BGRA: u32 = 2 | BYTE_ORDER_32_LITTLE;

/// `CGImageRef CGImageCreateWithPNGDataProvider(CGDataProviderRef, const
/// CGFloat *decode, bool, CGColorRenderingIntent)`
pub unsafe extern "C" fn CGImageCreateWithPNGDataProvider(
    provider: CFTypeRef,
    _decode: *const f64,
    _interpolate: u8,
    _intent: i32,
) -> CFTypeRef {
    provider_bytes(provider)
        .and_then(crate::raster::decode)
        .map_or(std::ptr::null(), image_from_bitmap)
}

/// A `CGImage`'s pixels as premultiplied B, G, R, A rows, top row first -
/// the layout [`crate::backing`] composites in.
///
/// `None` for a pixel layout this does not decode, which is anything but
/// eight bits per component in three or four components.
pub(crate) fn image_bgra(image: CFTypeRef) -> Option<(usize, usize, Vec<u8>)> {
    let image = image_of(image)?;
    // SAFETY: a `__CGImage` holds a retained `__CGDataProvider`.
    let provider = unsafe { &*(image.provider as *const DataProvider) };
    if image.bits_per_component != 8 || provider.data.is_null() {
        return None;
    }
    let channels = match image.bits_per_pixel {
        32 => 4,
        24 => 3,
        8 => 1,
        _ => return None,
    };
    let stride = image.bytes_per_row.max(image.width * channels);
    let needed = stride
        .checked_mul(image.height - 1)?
        .checked_add(image.width * channels)?;
    if provider.size < needed {
        return None;
    }
    // SAFETY: the provider was created over `size` readable bytes, which the
    // check above shows cover every row.
    let bytes = unsafe { std::slice::from_raw_parts(provider.data, needed) };
    let alpha = image.bitmap_info & ALPHA_INFO_MASK;
    let little = image.bitmap_info & BYTE_ORDER_MASK == BYTE_ORDER_32_LITTLE;
    // `First` alphas (and `NoneSkipFirst`) lead the component order; the
    // component order is reversed in memory for a little-endian 32-bit image.
    let alpha_first = matches!(alpha, 2 | 4 | 6);
    let has_alpha = matches!(alpha, 1..=4);
    let premultiplied = matches!(alpha, 1 | 2);
    let mut out = vec![0u8; image.width * image.height * 4];
    for row in 0..image.height {
        let from = &bytes[row * stride..row * stride + image.width * channels];
        let to = &mut out[row * image.width * 4..(row + 1) * image.width * 4];
        for (source, target) in from
            .chunks_exact(channels)
            .zip(to.as_chunks_mut::<4>().0.iter_mut())
        {
            let mut ordered = [0u8; 4];
            ordered[..channels].copy_from_slice(source);
            if little && channels == 4 {
                ordered.reverse();
            }
            let (a, r, g, b) = match (channels, alpha_first) {
                (4, true) => (ordered[0], ordered[1], ordered[2], ordered[3]),
                (4, false) => (ordered[3], ordered[0], ordered[1], ordered[2]),
                // `kCGImageAlphaOnly`: coverage and no colour.
                (1, _) if alpha == ALPHA_ONLY => (ordered[0], 0, 0, 0),
                // Gray, or an image mask read as one.
                (1, _) => (255, ordered[0], ordered[0], ordered[0]),
                _ => (255, ordered[0], ordered[1], ordered[2]),
            };
            let a = if has_alpha || (channels == 1 && alpha == ALPHA_ONLY) {
                a
            } else {
                255
            };
            let scale = |c: u8| match premultiplied || a == 255 {
                true => c.min(a),
                false => ((u16::from(c) * u16::from(a) + 127) / 255) as u8,
            };
            target.copy_from_slice(&[scale(b), scale(g), scale(r), a]);
        }
    }
    Some((image.width, image.height, out))
}

pub unsafe extern "C" fn CGColorSpaceCreateWithName(name: CFTypeRef) -> CFTypeRef {
    let gray = !name.is_null() && {
        // SAFETY: a string, as the parameter is declared.
        let text = unsafe { foundation::string::bytes(name as _) };
        text.windows(4).any(|w| w == b"Gray")
    };
    make_space(name, if gray { 1 } else { 3 })
}

fn make_space(name: CFTypeRef, components: usize) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGColorSpace").expect("installed during bootstrap");
    // SAFETY: `ColorSpace` is the registered class layout.
    let space = unsafe { corefoundation::base::allocate::<ColorSpace>(class) };
    // SAFETY: a fresh allocation, and null or the caller's string.
    unsafe {
        (*space).name = match name.is_null() {
            true => name,
            false => corefoundation::api::CFRetain(name),
        };
        (*space).components = components;
        (*space).pattern_base = None;
        (*space).base_space = std::ptr::null();
        (*space).profile = std::ptr::null();
    }
    space as CFTypeRef
}

/// ICC.1 header and tag directory. Only device profiles with a supported
/// colour model and a device-to-PCS transform can describe these spaces.
fn icc_components(bytes: &[u8]) -> Option<usize> {
    const HEADER: usize = 128;
    const DIRECTORY: usize = HEADER + size_of::<u32>();
    const ENTRY: usize = 12;
    const TAG_HEADER: usize = 8;
    const XYZ_SIZE: usize = 20;
    const CURVE_HEADER: usize = 12;
    const CURVE_PARAMETERS: [usize; 5] = [1, 3, 4, 5, 7];
    let word = |offset: usize| {
        let raw = bytes.get(offset..offset + size_of::<u32>())?;
        Some(u32::from_be_bytes(raw.try_into().ok()?) as usize)
    };
    if word(0)? != bytes.len()
        || bytes.len() < DIRECTORY
        || !matches!(bytes[8], 2 | 4)
        || !matches!(&bytes[12..16], b"mntr" | b"prtr" | b"scnr" | b"spac")
        || !matches!(&bytes[20..24], b"XYZ " | b"Lab ")
        || &bytes[36..40] != b"acsp"
        || word(64)? > 3
    {
        return None;
    }
    let components = match &bytes[16..20] {
        b"GRAY" => 1,
        b"RGB " => 3,
        b"CMYK" => 4,
        _ => return None,
    };
    let end = DIRECTORY.checked_add(word(HEADER)?.checked_mul(ENTRY)?)?;
    let table = bytes.get(DIRECTORY..end)?;
    for pos in (DIRECTORY..end).step_by(ENTRY) {
        let start = word(pos + 4)?;
        let size = word(pos + 8)?;
        if start < end
            || !start.is_multiple_of(4)
            || size < TAG_HEADER
            || start.checked_add(size)? > bytes.len()
            || word(start + 4)? != 0
        {
            return None;
        }
    }
    let tag = |signature: &[u8; 4]| {
        let entry = table
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .find(|entry| &entry[..4] == signature)?;
        let start = u32::from_be_bytes(entry[4..8].try_into().ok()?) as usize;
        let size = u32::from_be_bytes(entry[8..12].try_into().ok()?) as usize;
        bytes.get(start..start.checked_add(size)?)
    };
    let xyz = |data: &[u8]| data.len() >= XYZ_SIZE && &data[..4] == b"XYZ ";
    let curve = |data: &[u8]| {
        if data.len() < CURVE_HEADER {
            return false;
        }
        match &data[..4] {
            b"curv" => {
                let count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                (count as usize)
                    .checked_mul(size_of::<u16>())
                    .and_then(|size| CURVE_HEADER.checked_add(size))
                    .is_some_and(|size| size <= data.len())
            }
            b"para" => {
                let function = usize::from(u16::from_be_bytes([data[8], data[9]]));
                data[10..12] == [0, 0]
                    && CURVE_PARAMETERS.get(function).is_some_and(|params| {
                        data.len() >= CURVE_HEADER + params * size_of::<u32>()
                    })
            }
            _ => false,
        }
    };
    let lut = |data: &[u8]| {
        let be32 = |at: usize| -> Option<usize> {
            usize::try_from(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?)).ok()
        };
        let be16 = |at: usize| -> Option<usize> {
            Some(usize::from(u16::from_be_bytes(
                data.get(at..at + 2)?.try_into().ok()?,
            )))
        };
        match data.get(..4) {
            Some(b"mft1") if data.len() >= 48 => {
                let (inputs, outputs, grid) = (
                    usize::from(data[8]),
                    usize::from(data[9]),
                    usize::from(data[10]),
                );
                if inputs != components || outputs == 0 || grid == 0 {
                    return false;
                }
                let input_table = inputs.checked_mul(256);
                let clut = grid
                    .checked_pow(inputs as u32)
                    .and_then(|n| n.checked_mul(outputs));
                let output_table = outputs.checked_mul(256);
                48usize
                    .checked_add(input_table.unwrap_or(usize::MAX))
                    .and_then(|s| s.checked_add(clut?))
                    .and_then(|s| s.checked_add(output_table?))
                    .is_some_and(|need| need <= data.len())
            }
            Some(b"mft2") if data.len() >= 52 => {
                let (inputs, outputs, grid) = (
                    usize::from(data[8]),
                    usize::from(data[9]),
                    usize::from(data[10]),
                );
                let (Some(in_entries), Some(out_entries)) = (be16(48), be16(50)) else {
                    return false;
                };
                if inputs != components
                    || outputs == 0
                    || grid == 0
                    || !(2..=4096).contains(&in_entries)
                    || !(2..=4096).contains(&out_entries)
                {
                    return false;
                }
                let input_table = inputs
                    .checked_mul(in_entries)
                    .and_then(|n| n.checked_mul(size_of::<u16>()));
                let clut = grid
                    .checked_pow(inputs as u32)
                    .and_then(|n| n.checked_mul(outputs))
                    .and_then(|n| n.checked_mul(size_of::<u16>()));
                let output_table = outputs
                    .checked_mul(out_entries)
                    .and_then(|n| n.checked_mul(size_of::<u16>()));
                52usize
                    .checked_add(input_table.unwrap_or(usize::MAX))
                    .and_then(|s| s.checked_add(clut?))
                    .and_then(|s| s.checked_add(output_table?))
                    .is_some_and(|need| need <= data.len())
            }
            Some(b"mAB " | b"mBA ") if data.len() >= 32 => {
                let (inputs, outputs) = (usize::from(data[8]), usize::from(data[9]));
                if inputs != components || outputs == 0 {
                    return false;
                }
                let Some(b_off) = be32(12) else {
                    return false;
                };
                // B-curves are required in lutAToBType / lutBToAType (one curve per output channel).
                if b_off < 32
                    || outputs
                        .checked_mul(CURVE_HEADER)
                        .and_then(|need| b_off.checked_add(need))
                        .is_none_or(|end| end > data.len())
                {
                    return false;
                }
                [16, 20, 24, 28].into_iter().all(|at| {
                    be32(at).is_some_and(|off| off == 0 || (off >= 32 && off < data.len()))
                })
            }
            Some(b"mpet") if data.len() >= 16 => {
                let (Some(inputs), Some(outputs), Some(elements)) = (be16(8), be16(10), be32(12))
                else {
                    return false;
                };
                if inputs != components || outputs == 0 || elements == 0 {
                    return false;
                }
                let Some(table_end) = elements
                    .checked_mul(8)
                    .and_then(|bytes| 16usize.checked_add(bytes))
                else {
                    return false;
                };
                if table_end > data.len() {
                    return false;
                }
                (0..elements).all(|index| {
                    let pos = 16 + index * 8;
                    let (Some(off), Some(size)) = (be32(pos), be32(pos + 4)) else {
                        return false;
                    };
                    off >= table_end
                        && size > 0
                        && off.checked_add(size).is_some_and(|end| end <= data.len())
                })
            }
            _ => false,
        }
    };
    let white = tag(b"wtpt")?;
    if !xyz(white) || i32::from_be_bytes(white[12..16].try_into().ok()?) <= 0 {
        return None;
    }
    let transform = tag(b"A2B0").is_some_and(lut)
        || tag(b"D2B0").is_some_and(lut)
        || match components {
            1 => tag(b"kTRC").is_some_and(curve),
            3 => {
                [b"rXYZ", b"gXYZ", b"bXYZ"]
                    .into_iter()
                    .all(|signature| tag(signature).is_some_and(xyz))
                    && [b"rTRC", b"gTRC", b"bTRC"]
                        .into_iter()
                        .all(|signature| tag(signature).is_some_and(curve))
            }
            _ => false,
        };
    transform.then_some(components)
}

/// `CGColorSpaceRef CGColorSpaceCreateICCBased(size_t components, const CGFloat
/// *range, CGDataProviderRef profile, CGColorSpaceRef alternate)`
pub unsafe extern "C" fn CGColorSpaceCreateICCBased(
    components: usize,
    range: *const f64,
    profile: CFTypeRef,
    alternate: CFTypeRef,
) -> CFTypeRef {
    let Some(bytes) = provider_bytes(profile) else {
        return std::ptr::null();
    };
    if icc_components(bytes) != Some(components)
        || (!alternate.is_null() && space_components(alternate) != Some(components))
    {
        return std::ptr::null();
    }
    if !range.is_null() {
        // SAFETY: one min/max pair per validated component. Only unit ranges
        // can be represented by this colour space.
        let ranges = unsafe { std::slice::from_raw_parts(range, components * 2) };
        if ranges
            .as_chunks::<2>()
            .0
            .iter()
            .any(|pair| *pair != [0.0, 1.0])
        {
            return std::ptr::null();
        }
    }
    let space = make_space(std::ptr::null(), components);
    // SAFETY: a fresh `ColorSpace`, which takes over the new data's reference.
    unsafe {
        (*(space as *mut ColorSpace)).profile =
            corefoundation::collections::new_data(bytes.to_vec());
    }
    space
}

/// `CFDataRef CGColorSpaceCopyICCData(CGColorSpaceRef)`: the profile a space
/// was made from, or sRGB's for that and the device's RGB space. NULL for any
/// other name, as Darwin gives for a space with no profile.
pub unsafe extern "C" fn CGColorSpaceCopyICCData(space: CFTypeRef) -> CFTypeRef {
    let Some(space) = color_space_of(space) else {
        return std::ptr::null();
    };
    if !space.profile.is_null() {
        // SAFETY: the data the space holds.
        return unsafe { corefoundation::api::CFRetain(space.profile) };
    }
    let is_srgb = match space.name.is_null() {
        true => space.components == 3,
        false => {
            // SAFETY: the string the space holds.
            let name = unsafe { foundation::string::bytes(space.name as _) };
            name == b"kCGColorSpaceSRGB"
        }
    };
    match is_srgb {
        true => corefoundation::collections::new_data(crate::icc::srgb_profile()),
        false => std::ptr::null(),
    }
}

/// `CGColorSpaceRef CGDisplayCopyColorSpace(CGDirectDisplayID)`
///
/// FIXME (ACCURACY): sRGB for every display, whatever the host's profile is.
pub extern "C" fn CGDisplayCopyColorSpace(_display: u32) -> CFTypeRef {
    make_space(
        corefoundation::base::interned_name("kCGColorSpaceSRGB") as CFTypeRef,
        3,
    )
}

/// Device RGB and gray use AppKit's native component encoding. A profile
/// requiring a different transform must not be silently treated as sRGB.
fn native_space(space: &ColorSpace) -> bool {
    if !space.profile.is_null() {
        let srgb = crate::icc::srgb_profile();
        // SAFETY: the space owns this immutable CFData.
        return unsafe {
            corefoundation::api::CFDataGetLength(space.profile) as usize == srgb.len()
                && std::slice::from_raw_parts(
                    corefoundation::api::CFDataGetBytePtr(space.profile),
                    srgb.len(),
                ) == srgb
        };
    }
    if space.name.is_null() {
        return matches!(space.components, 1 | 3);
    }
    // SAFETY: the space owns this string.
    let name = unsafe { foundation::string::bytes(space.name as _) };
    matches!(
        name.as_slice(),
        b"kCGColorSpaceSRGB" | b"kCGColorSpaceGenericRGB" | b"kCGColorSpaceGenericGray"
    )
}

/// `CGColorRef CGColorCreateCopyByMatchingToColorSpace(CGColorSpaceRef,
/// CGColorRenderingIntent, CGColorRef, CFDictionaryRef)`.
pub unsafe extern "C" fn CGColorCreateCopyByMatchingToColorSpace(
    space: CFTypeRef,
    intent: i32,
    color: CFTypeRef,
    options: CFTypeRef,
) -> CFTypeRef {
    use crate::cgcontext as cg;
    // kCGRenderingIntentDefault through kCGRenderingIntentSaturation.
    if !(0..=4).contains(&intent) || !options.is_null() || color.is_null() {
        return std::ptr::null();
    }
    // SAFETY: the colour getters check the object's type. Its space and
    // native component storage stay live throughout this call.
    let (source, components, count, pattern) = unsafe {
        (
            cg::CGColorGetColorSpace(color),
            cg::CGColorGetComponents(color),
            cg::CGColorGetNumberOfComponents(color),
            cg::CGColorGetPattern(color),
        )
    };
    let (Some(from), Some(to)) = (color_space_of(source), color_space_of(space)) else {
        return std::ptr::null();
    };
    if components.is_null()
        || !pattern.is_null()
        || count != from.components + 1
        || from.pattern_base.is_some()
        || to.pattern_base.is_some()
    {
        return std::ptr::null();
    }
    // SAFETY: checked the native count against the source space above.
    let values = unsafe { std::slice::from_raw_parts(components, count) };
    if !values.iter().all(|v| v.is_finite()) {
        return std::ptr::null();
    }
    if source == space {
        // SAFETY: an immutable colour already in the requested space.
        return unsafe { cg::CGColorRetain(color) };
    }
    if !native_space(from) || !native_space(to) {
        return std::ptr::null();
    }
    let output = match (values, to.components) {
        ([gray, alpha], 1) => [*gray, *alpha, 0.0, 0.0],
        ([gray, alpha], 3) => [*gray, *gray, *gray, *alpha],
        ([r, g, b, alpha], 3) => [*r, *g, *b, *alpha],
        // Rec. 601 luma, as in NSColor's -whiteComponent.
        ([r, g, b, alpha], 1) => [0.299 * r + 0.587 * g + 0.114 * b, *alpha, 0.0, 0.0],
        _ => return std::ptr::null(),
    };
    // SAFETY: one or three native components followed by alpha.
    unsafe { cg::CGColorCreate(space, output.as_ptr()) }
}

pub unsafe extern "C" fn CGColorSpaceCreateDeviceGray() -> CFTypeRef {
    make_space(std::ptr::null(), 1)
}

/// `CGColorSpaceCreateWithPlatformColorSpace(const void *profile)`: a
/// ColorSync profile, which is RGB for every display.
pub unsafe extern "C" fn CGColorSpaceCreateWithPlatformColorSpace(
    _profile: *const c_void,
) -> CFTypeRef {
    make_space(std::ptr::null(), 3)
}

/// `CGColorSpaceCreatePattern(CGColorSpaceRef base)`: a space whose colours
/// are patterns. A null base makes a coloured pattern (its own colours); a
/// base makes an uncoloured one drawn in that base space's colour. The base
/// is retained for `CGColorCreateWithPattern` and equality.
pub unsafe extern "C" fn CGColorSpaceCreatePattern(base: CFTypeRef) -> CFTypeRef {
    let space = make_space(std::ptr::null(), 0);
    let base_components = color_space_of(base).map_or(0, |base| base.components);
    // SAFETY: a fresh space of this module's.
    unsafe {
        let space = &mut *(space as *mut ColorSpace);
        space.pattern_base = Some(base_components);
        space.base_space = match base.is_null() {
            true => base,
            false => corefoundation::api::CFRetain(base),
        };
    }
    space
}

pub unsafe extern "C" fn CGColorSpaceGetNumberOfComponents(space: CFTypeRef) -> usize {
    color_space_of(space).map_or(0, |space| space.components)
}

/// A pattern's base width applies to pattern setters, not ordinary colour setters.
#[derive(Clone, Copy)]
pub(crate) enum PaintSpace {
    Color(usize),
    Pattern(usize),
}

impl PaintSpace {
    pub(crate) fn from_space(space: CFTypeRef) -> Option<Self> {
        let space = color_space_of(space)?;
        Some(match space.pattern_base {
            Some(base) => Self::Pattern(base),
            None => Self::Color(space.components),
        })
    }
}

/// The components of a space, or `None` for something that is not one.
pub(crate) fn space_components(space: CFTypeRef) -> Option<usize> {
    color_space_of(space).map(|space| space.components)
}

/// For a pattern space, the base colour space's component count: `Some(0)` for
/// a coloured pattern, `Some(n)` for an uncoloured one over an `n`-component
/// base, and `None` for anything that is not a pattern space.
pub(crate) fn pattern_base(space: CFTypeRef) -> Option<usize> {
    color_space_of(space).and_then(|space| space.pattern_base)
}

/// The borrowed base space of an uncoloured pattern, or null.
pub(crate) fn pattern_base_space(space: CFTypeRef) -> CFTypeRef {
    color_space_of(space).map_or(std::ptr::null(), |space| space.base_space)
}

fn color_space_of<'a>(space: CFTypeRef) -> Option<&'a ColorSpace> {
    let class = objc::class::lookup(c"__CGColorSpace").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    let is_space = !space.is_null() && unsafe { corefoundation::base::is_kind_of(space, class) };
    // SAFETY: checked to be a `__CGColorSpace`, whose body is `ColorSpace`.
    is_space.then(|| unsafe { &*(space as *const ColorSpace) })
}

/// `CFStringRef CGColorSpaceGetName(CGColorSpaceRef)`, not retained.
pub unsafe extern "C" fn CGColorSpaceGetName(space: CFTypeRef) -> CFTypeRef {
    color_space_of(space).map_or(std::ptr::null(), |space| space.name)
}

/// `CFStringRef CGColorSpaceCopyName(CGColorSpaceRef)`, retained.
pub unsafe extern "C" fn CGColorSpaceCopyName(space: CFTypeRef) -> CFTypeRef {
    // SAFETY: as `CGColorSpaceGetName`.
    let name = unsafe { CGColorSpaceGetName(space) };
    match name.is_null() {
        true => name,
        // SAFETY: a live string the space holds.
        false => unsafe { corefoundation::api::CFRetain(name) },
    }
}

/// `CFPropertyListRef CGColorSpaceCopyPropertyList(CGColorSpaceRef)`: a named
/// space is represented by its name. One made without a name - the device
/// space - has no representation to give, and gets NULL.
pub unsafe extern "C" fn CGColorSpaceCopyPropertyList(space: CFTypeRef) -> CFTypeRef {
    // SAFETY: as `CGColorSpaceCopyName`.
    unsafe { CGColorSpaceCopyName(space) }
}

pub unsafe extern "C" fn CGColorSpaceCreateDeviceRGB() -> CFTypeRef {
    make_space(std::ptr::null(), 3)
}

pub unsafe extern "C" fn CGColorSpaceRelease(space: CFTypeRef) {
    if !space.is_null() {
        unsafe { corefoundation::api::CFRelease(space) };
    }
}

//
// The rest of an image's properties
//

pub unsafe extern "C" fn CGImageGetBitmapInfo(image: CFTypeRef) -> u32 {
    image_of(image).map_or(0, |image| image.bitmap_info)
}

pub unsafe extern "C" fn CGImageGetBitsPerPixel(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.bits_per_pixel)
}

pub unsafe extern "C" fn CGImageGetBytesPerRow(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.bytes_per_row)
}

/// `CGDataProviderRef CGImageGetDataProvider(CGImageRef)`: the provider the
/// image reads through, not retained - the image holds that reference.
pub unsafe extern "C" fn CGImageGetDataProvider(image: CFTypeRef) -> CFTypeRef {
    image_of(image).map_or(std::ptr::null(), |image| image.provider)
}

/// `const CGFloat *CGImageGetDecode(CGImageRef)`: the array the image was made
/// with, or NULL for the default. The image owns its copy, so the pointer lives
/// as long as the image.
pub unsafe extern "C" fn CGImageGetDecode(image: CFTypeRef) -> *const f64 {
    match image_of(image) {
        Some(image) if !image.decode.is_empty() => image.decode.as_ptr(),
        _ => std::ptr::null(),
    }
}

pub unsafe extern "C" fn CGImageGetRenderingIntent(image: CFTypeRef) -> i32 {
    image_of(image).map_or(0, |image| image.intent)
}

pub unsafe extern "C" fn CGImageGetShouldInterpolate(image: CFTypeRef) -> u8 {
    u8::from(image_of(image).is_some_and(|image| image.interpolate))
}

/// `CGImageRef CGImageCreateCopy(CGImageRef)`: the same pixels in a new object,
/// which takes its own retain of the provider and the colour space.
pub unsafe extern "C" fn CGImageCreateCopy(image: CFTypeRef) -> CFTypeRef {
    let Some(original) = image_of(image) else {
        return std::ptr::null();
    };
    // SAFETY: every field read belongs to `original`. The decode array is
    // cloned rather than re-derived from a bit width, so its exact length is
    // kept.
    unsafe {
        new_image(
            original.width,
            original.height,
            original.bits_per_component,
            original.bits_per_pixel,
            original.bytes_per_row,
            original.bitmap_info,
            original.provider,
            original.space,
            original.is_mask,
            original.decode.clone(),
            original.intent,
            original.interpolate,
        )
    }
}

/// `CGImageRef CGImageCreateWithJPEGDataProvider(...)`: NULL. `crate::raster`
/// decodes BMP, TIFF, PNG, ICNS and PDF artwork, and has no JPEG decoder - so
/// the documented failure is the answer rather than an image decoded wrongly.
pub unsafe extern "C" fn CGImageCreateWithJPEGDataProvider(
    _provider: CFTypeRef,
    _decode: *const f64,
    _interpolate: u8,
    _intent: i32,
) -> CFTypeRef {
    std::ptr::null()
}

/// `CGImageRef CGImageCreateWithMask(CGImageRef image, CGImageRef mask)`.
///
/// The mask scales the image's alpha: an image mask's samples, where zero
/// means paint, or a gray image's luminance. The result is premultiplied BGRA,
/// the layout this runtime draws in.
pub unsafe extern "C" fn CGImageCreateWithMask(image: CFTypeRef, mask: CFTypeRef) -> CFTypeRef {
    let Some((width, height, mut bgra)) = image_bgra(image) else {
        return std::ptr::null();
    };
    let Some((mask_width, mask_height, coverage)) = image_coverage(mask) else {
        return std::ptr::null();
    };
    // A mask is the image's size; one that is not is a caller error, which
    // answers NULL here as it does on Apple's side.
    if (mask_width, mask_height) != (width, height) {
        return std::ptr::null();
    }
    for (pixel, cover) in bgra.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
        // `pixel` is already premultiplied, so scaling it by the mask's
        // coverage once gives `C * A * coverage`; multiplying the colours by
        // the new alpha again would attenuate them twice.
        let cover = u32::from(cover);
        let alpha = (u32::from(pixel[3]) * cover + 127) / 255;
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * cover + 127) / 255) as u8;
        }
        pixel[3] = alpha as u8;
    }
    image_from_pixels(bgra, width, height, width * 4, PREMULTIPLIED_BGRA)
}

/// `CGImageRef CGImageCreateWithMaskingColors(CGImageRef image, const CGFloat
/// *components)`.
///
/// `components` is a low and a high for each sample; a pixel whose samples all
/// fall inside their range becomes transparent.
pub unsafe extern "C" fn CGImageCreateWithMaskingColors(
    image: CFTypeRef,
    components: *const f64,
) -> CFTypeRef {
    let Some(original) = image_of(image) else {
        return std::ptr::null();
    };
    if components.is_null() {
        return std::ptr::null();
    }
    let samples = original
        .bits_per_pixel
        .checked_div(original.bits_per_component)
        .unwrap_or(0);
    // One sample for gray, three for RGB; anything else has no documented
    // masking range.
    if !matches!(samples, 1 | 3) {
        return std::ptr::null();
    }
    let Some((width, height, mut bgra)) = image_bgra(image) else {
        return std::ptr::null();
    };
    let mut ranges = [(0.0f64, 0.0f64); 3];
    for (range, at) in ranges.iter_mut().zip(0..samples) {
        // SAFETY: the caller states `components` holds two values per sample.
        *range = unsafe { (*components.add(at * 2), *components.add(at * 2 + 1)) };
    }
    let inside = |value: u8, (low, high): (f64, f64)| {
        let value = f64::from(value) / 255.0;
        value >= low && value <= high
    };
    for pixel in bgra.as_chunks_mut::<4>().0 {
        let (red, green, blue) = (pixel[2], pixel[1], pixel[0]);
        // A gray image's three channels are its one sample, so one range covers
        // all of them.
        let keyed = match samples {
            1 => inside(red, ranges[0]),
            _ => inside(red, ranges[0]) && inside(green, ranges[1]) && inside(blue, ranges[2]),
        };
        if keyed {
            pixel.fill(0);
        }
    }
    image_from_pixels(bgra, width, height, width * 4, PREMULTIPLIED_BGRA)
}

pub unsafe extern "C" fn CGDataProviderRetain(provider: CFTypeRef) -> CFTypeRef {
    if provider.is_null() {
        return provider;
    }
    unsafe { corefoundation::api::CFRetain(provider) }
}

/// `CFDataRef CGDataProviderCopyData(CGDataProviderRef)`, which the caller
/// releases.
pub unsafe extern "C" fn CGDataProviderCopyData(provider: CFTypeRef) -> CFTypeRef {
    let Some(bytes) = provider_bytes(provider) else {
        return std::ptr::null();
    };
    // SAFETY: the provider owns the bytes it was made over.
    unsafe {
        corefoundation::api::CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize)
    }
}

/// A provider that owns `bytes` and frees them when it goes.
fn provider_over_owned_bytes(bytes: Vec<u8>) -> CFTypeRef {
    unsafe extern "C" fn release(info: *mut c_void, _data: *const c_void, _size: usize) {
        // SAFETY: the box `provider_over_owned_bytes` leaked into `info`.
        drop(unsafe { Box::from_raw(info as *mut Vec<u8>) });
    }
    let owned = Box::new(bytes);
    let (data, size) = (owned.as_ptr(), owned.len());
    // SAFETY: the provider owns the box until its release callback frees it,
    // and the vector's buffer does not move while boxed.
    unsafe {
        CGDataProviderCreateWithData(
            Box::into_raw(owned).cast(),
            data.cast(),
            size,
            Some(release),
        )
    }
}

/// `kCFURLPOSIXPathStyle`.
const POSIX_PATH_STYLE: isize = 0;

/// The bytes at a file URL, or `None` for a URL that names no readable file.
fn bytes_at_url(url: CFTypeRef) -> Option<Vec<u8>> {
    if url.is_null() {
        return None;
    }
    // SAFETY: a URL the caller owns; the path is a string this call makes.
    let path = unsafe { corefoundation::api::CFURLCopyFileSystemPath(url, POSIX_PATH_STYLE) };
    if path.is_null() {
        return None;
    }
    // SAFETY: a CFString, by that call's prototype.
    let bytes = unsafe { foundation::string::bytes(path as _) };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    // SAFETY: the string this call made, released once its bytes are copied.
    unsafe { corefoundation::api::CFRelease(path) };
    std::fs::read(text).ok()
}

/// `CGDataProviderRef CGDataProviderCreateWithURL(CFURLRef)`.
pub unsafe extern "C" fn CGDataProviderCreateWithURL(url: CFTypeRef) -> CFTypeRef {
    match bytes_at_url(url) {
        Some(bytes) => provider_over_owned_bytes(bytes),
        None => std::ptr::null(),
    }
}

/// `CGDataProviderRef CGDataProviderCreateWithFilename(const char *)`.
pub unsafe extern "C" fn CGDataProviderCreateWithFilename(
    filename: *const std::ffi::c_char,
) -> CFTypeRef {
    if filename.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a NUL-terminated path, by the parameter's type.
    let Ok(path) = unsafe { std::ffi::CStr::from_ptr(filename) }.to_str() else {
        return std::ptr::null();
    };
    match std::fs::read(path) {
        Ok(bytes) => provider_over_owned_bytes(bytes),
        Err(_) => std::ptr::null(),
    }
}

/// `CGDataProviderRef CGDataProviderCreateDirect(void *info,
/// off_t size, const CGDataProviderDirectCallbacks *callbacks)`: NULL.
///
/// The callbacks are the guest's own code, and the bytes it would serve do not
/// exist until they are called; refusing by null is the failure a caller
/// already handles, rather than a provider that faults on first read.
pub unsafe extern "C" fn CGDataProviderCreateDirect(
    _info: *mut c_void,
    _size: i64,
    _callbacks: *const c_void,
) -> CFTypeRef {
    std::ptr::null()
}

/// `CGDataProviderRef CGDataProviderCreateSequential(void *info, const
/// CGDataProviderSequentialCallbacks *callbacks)`: NULL, for the reason
/// [`CGDataProviderCreateDirect`] gives.
pub unsafe extern "C" fn CGDataProviderCreateSequential(
    _info: *mut c_void,
    _callbacks: *const c_void,
) -> CFTypeRef {
    std::ptr::null()
}

//
// Data consumers
//

/// `CGDataConsumerRef CGDataConsumerCreate(void *info, const
/// CGDataConsumerCallbacks *callbacks)`: NULL, because the only thing a
/// consumer ever does is call the guest's `putBytes`.
pub unsafe extern "C" fn CGDataConsumerCreate(
    _info: *mut c_void,
    _callbacks: *const c_void,
) -> CFTypeRef {
    std::ptr::null()
}

/// `CGDataConsumerRef CGDataConsumerCreateWithCFData(CFMutableDataRef data)`.
///
/// A consumer over a data object: there is no encoder and no PDF writer here,
/// so nothing appends to it, but a caller that makes one and releases it gets a
/// live object holding its own reference to the data.
pub unsafe extern "C" fn CGDataConsumerCreateWithCFData(data: CFTypeRef) -> CFTypeRef {
    if data.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a CFData or something else the caller owns.
    let is_data = unsafe { corefoundation::api::CFGetTypeID(data) }
        == unsafe { corefoundation::api::CFDataGetTypeID() };
    if !is_data {
        return std::ptr::null();
    }
    let class = objc::class::lookup(c"__CGDataConsumer").expect("installed during bootstrap");
    // SAFETY: `DataConsumer` is the registered class layout.
    let consumer = unsafe { corefoundation::base::allocate::<DataConsumer>(class) };
    // SAFETY: a fresh allocation, and a data object kept alive by the retain.
    unsafe { (*consumer).data = corefoundation::api::CFRetain(data) };
    consumer as CFTypeRef
}

pub unsafe extern "C" fn CGDataConsumerRetain(consumer: CFTypeRef) -> CFTypeRef {
    if consumer.is_null() {
        return consumer;
    }
    unsafe { corefoundation::api::CFRetain(consumer) }
}

pub unsafe extern "C" fn CGDataConsumerRelease(consumer: CFTypeRef) {
    if !consumer.is_null() {
        unsafe { corefoundation::api::CFRelease(consumer) };
    }
}

//
// Image sources and destinations
//

/// `kCGImageStatusComplete`.
const STATUS_COMPLETE: i32 = 0;
/// `kCGImageStatusIncomplete`.
const STATUS_INCOMPLETE: i32 = -1;
/// `kCGImageStatusReadingHeader`.
const STATUS_READING_HEADER: i32 = -2;
/// `kCGImageStatusInvalidData`.
const STATUS_INVALID_DATA: i32 = -4;
/// `kCGImageStatusUnexpectedEOF`.
const STATUS_UNEXPECTED_EOF: i32 = -5;

/// `kCFNumberDoubleType`.
const NUMBER_DOUBLE: isize = 13;

/// The uniform type identifier of each container
/// [`crate::image::recognise`] names.
const TYPE_IDENTIFIERS: &[(&str, &str)] = &[
    ("PNG", "public.png"),
    ("TIFF", "public.tiff"),
    ("BMP", "com.microsoft.bmp"),
    ("ICNS", "com.apple.icns"),
    ("GIF", "com.compuserve.gif"),
    ("JPEG", "public.jpeg"),
    ("PDF", "com.adobe.pdf"),
];

/// Serialises reads of a source's data against `CGImageSourceUpdateData`, so a
/// getter never observes a half-replaced CFData or a dangling byte pointer.
static SOURCE_DATA_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn source_bytes(source: CFTypeRef) -> Option<Vec<u8>> {
    source_snapshot(source).map(|(bytes, _)| bytes)
}

/// The bytes and final flag must come from the same update.
fn source_snapshot(source: CFTypeRef) -> Option<(Vec<u8>, bool)> {
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    if source.is_null() || !unsafe { corefoundation::base::is_kind_of(source, class) } {
        return None;
    }
    let _guard = SOURCE_DATA_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let source = source.cast::<ImageSource>();
    // SAFETY: the source was checked above and both fields are locked.
    let (data, is_final) = unsafe { ((*source).data, (*source).is_final) };
    if data.is_null() {
        return Some((Vec::new(), is_final));
    }
    // SAFETY: the source retains the data until the snapshot is complete.
    let bytes = unsafe { corefoundation::collections::data_ref(data) }?;
    Some((bytes.to_vec(), is_final))
}

/// A source over a file URL's bytes.
pub unsafe extern "C" fn CGImageSourceCreateWithURL(
    url: CFTypeRef,
    options: CFTypeRef,
) -> CFTypeRef {
    let Some(bytes) = bytes_at_url(url) else {
        return std::ptr::null();
    };
    // SAFETY: a new CFData over bytes this call copied, released below.
    unsafe {
        let data = corefoundation::api::CFDataCreate(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
        );
        if data.is_null() {
            return std::ptr::null();
        }
        let source = CGImageSourceCreateWithData(data, options);
        corefoundation::api::CFRelease(data);
        source
    }
}

/// A source over the bytes of a data provider, which are copied.
pub unsafe extern "C" fn CGImageSourceCreateWithDataProvider(
    provider: CFTypeRef,
    options: CFTypeRef,
) -> CFTypeRef {
    let Some(bytes) = provider_bytes(provider) else {
        return std::ptr::null();
    };
    // SAFETY: a new CFData over bytes this call copied, released below.
    unsafe {
        let data = corefoundation::api::CFDataCreate(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
        );
        if data.is_null() {
            return std::ptr::null();
        }
        let source = CGImageSourceCreateWithData(data, options);
        corefoundation::api::CFRelease(data);
        source
    }
}

/// `CGImageSourceRef CGImageSourceCreateIncremental(CFDictionaryRef options)`:
/// a source with no data yet, which `CGImageSourceUpdateData` fills in.
pub unsafe extern "C" fn CGImageSourceCreateIncremental(_options: CFTypeRef) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    // SAFETY: `ImageSource` is the registered class layout.
    let source = unsafe { corefoundation::base::allocate::<ImageSource>(class) };
    // SAFETY: a fresh allocation; `data` is null until it is updated.
    unsafe {
        (*source).data = std::ptr::null();
        (*source).is_final = false;
    }
    source as CFTypeRef
}

/// `void CGImageSourceUpdateData(CGImageSourceRef, CFDataRef data, bool final)`.
/// Each update supplies the entire prefix, not just the newest bytes.
pub unsafe extern "C" fn CGImageSourceUpdateData(source: CFTypeRef, data: CFTypeRef, is_final: u8) {
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    if source.is_null() || !unsafe { corefoundation::base::is_kind_of(source, class) } {
        return;
    }
    if data.is_null() {
        return;
    }
    // SAFETY: a CFData or something else the caller owns.
    let is_data = unsafe { corefoundation::api::CFGetTypeID(data) }
        == unsafe { corefoundation::api::CFDataGetTypeID() };
    if !is_data {
        return;
    }
    // SAFETY: the caller owns the validated data through this call.
    let data = unsafe { corefoundation::api::CFRetain(data) };
    let old = {
        let _guard = SOURCE_DATA_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let source = source.cast_mut().cast::<ImageSource>();
        // SAFETY: only these fields are locked; isa can be read concurrently.
        unsafe {
            (&raw mut (*source).is_final).write(is_final != 0);
            (&raw mut (*source).data).replace(data)
        }
    };
    if !old.is_null() {
        // Deallocating associated objects can reenter the source getters.
        unsafe { corefoundation::api::CFRelease(old) };
    }
}

/// `size_t CGImageSourceGetCount(CGImageSourceRef)`: one, for a container this
/// runtime recognises. The decoders here read a container's first image only.
pub unsafe extern "C" fn CGImageSourceGetCount(source: CFTypeRef) -> usize {
    match source_bytes(source).and_then(|bytes| crate::image::recognise(&bytes)) {
        Some(_) => 1,
        None => 0,
    }
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

// The raster decoder can recover pixels before the final IEND and its CRC.
fn final_png_status(bytes: &[u8]) -> i32 {
    const CHUNK_CRC: usize = size_of::<u32>();
    const IHDR_SIZE: usize = 13;
    let mut chunks = &bytes[PNG_SIGNATURE.len()..];
    let mut first = true;
    let mut has_data = false;
    loop {
        let Some((length, rest)) = chunks.split_first_chunk::<4>() else {
            return STATUS_UNEXPECTED_EOF;
        };
        let Some((kind, rest)) = rest.split_first_chunk::<4>() else {
            return STATUS_UNEXPECTED_EOF;
        };
        let length = u32::from_be_bytes(*length) as usize;
        let Some(next) = rest.get(length..).and_then(|tail| tail.get(CHUNK_CRC..)) else {
            return STATUS_UNEXPECTED_EOF;
        };
        match kind {
            b"IHDR" if first && length == IHDR_SIZE => {}
            b"IHDR" => return STATUS_INVALID_DATA,
            _ if first => return STATUS_INVALID_DATA,
            b"IDAT" => has_data |= length != 0,
            b"IEND" if length == 0 && has_data => return STATUS_COMPLETE,
            b"IEND" => return STATUS_INVALID_DATA,
            _ => {}
        }
        first = false;
        chunks = next;
    }
}

const JPEG_BASELINE: u8 = 0xc0;
const JPEG_PROGRESSIVE: u8 = 0xc2;
const JPEG_LOSSLESS: u8 = 0xc3;
const JPEG_ARITHMETIC_EXTENDED: u8 = 0xc9;
const JPEG_ARITHMETIC_PROGRESSIVE: u8 = 0xca;
const JPEG_ARITHMETIC_LOSSLESS: u8 = 0xcb;
const JPEG_SOS: u8 = 0xda;
const JPEG_EOI: u8 = 0xd9;

struct JpegFrame {
    kind: u8,
    precision: u8,
    components: [bool; 256],
    scanned: [bool; 256],
}

impl JpegFrame {
    fn parse(kind: u8, segment: &[u8]) -> Option<Self> {
        let (&[precision, yh, yl, xh, xl, count], entries) = segment.split_first_chunk::<6>()?;
        let valid_precision = match kind {
            JPEG_BASELINE => precision == 8,
            JPEG_LOSSLESS | JPEG_ARITHMETIC_LOSSLESS => (2..=16).contains(&precision),
            _ => matches!(precision, 8 | 12),
        };
        if !valid_precision
            || [yh, yl] == [0, 0]
            || [xh, xl] == [0, 0]
            || count == 0
            || entries.len() != usize::from(count) * 3
        {
            return None;
        }
        let mut components = [false; 256];
        for &[id, sampling, table] in entries.as_chunks::<3>().0 {
            if components[id as usize]
                || !(1..=4).contains(&(sampling >> 4))
                || !(1..=4).contains(&(sampling & 15))
                || table > 3
            {
                return None;
            }
            components[id as usize] = true;
        }
        Some(Self {
            kind,
            precision,
            components,
            scanned: [false; 256],
        })
    }

    fn scan(&mut self, segment: &[u8]) -> bool {
        let Some((&count, rest)) = segment.split_first() else {
            return false;
        };
        let Some((entries, &[start, end, approx])) = rest.split_last_chunk::<3>() else {
            return false;
        };
        if !(1..=4).contains(&count) || entries.len() != usize::from(count) * 2 {
            return false;
        }
        for (index, &[id, tables]) in entries.as_chunks::<2>().0.iter().enumerate() {
            if !self.components[id as usize]
                || tables >> 4 > 3
                || tables & 15 > 3
                || entries[..index * 2]
                    .iter()
                    .step_by(2)
                    .any(|&prev| prev == id)
            {
                return false;
            }
            self.scanned[id as usize] = true;
        }
        match self.kind {
            JPEG_LOSSLESS | JPEG_ARITHMETIC_LOSSLESS => {
                (1..=7).contains(&start) && end == 0 && approx < self.precision
            }
            JPEG_PROGRESSIVE | JPEG_ARITHMETIC_PROGRESSIVE => {
                let (high, low) = (approx >> 4, approx & 15);
                start <= end
                    && end <= 63
                    && (if start == 0 { end == 0 } else { count == 1 })
                    && high <= 13
                    && low <= 13
                    && (high == 0 || high == low + 1)
            }
            _ => [start, end, approx] == [0, 63, 0],
        }
    }
}

fn final_jpeg_status(bytes: &[u8]) -> i32 {
    let Some(mut rest) = bytes.strip_prefix(b"\xff\xd8") else {
        return STATUS_INVALID_DATA;
    };
    let mut frame: Option<JpegFrame> = None;
    let mut in_scan = false;
    let mut has_data = false;
    loop {
        if in_scan {
            let Some(next) = rest.iter().position(|&byte| byte == 0xff) else {
                return STATUS_UNEXPECTED_EOF;
            };
            has_data |= next != 0;
            rest = &rest[next..];
        }
        if rest.is_empty() {
            return STATUS_UNEXPECTED_EOF;
        }
        if rest[0] != 0xff {
            return STATUS_INVALID_DATA;
        }
        while let Some(tail) = rest.strip_prefix(&[0xff]) {
            rest = tail;
        }
        let Some((&marker, tail)) = rest.split_first() else {
            return STATUS_UNEXPECTED_EOF;
        };
        rest = tail;
        if in_scan {
            match marker {
                // Byte stuffing and restart markers do not end the scan.
                0 => {
                    has_data = true;
                    continue;
                }
                0xd0..=0xd7 if has_data => {
                    has_data = false;
                    continue;
                }
                _ if !has_data => return STATUS_INVALID_DATA,
                _ => in_scan = false,
            }
        }
        match marker {
            JPEG_EOI => {
                return if frame.is_some_and(|f| f.scanned == f.components) {
                    STATUS_COMPLETE
                } else {
                    STATUS_INVALID_DATA
                };
            }
            JPEG_SOS if frame.is_none() => return STATUS_INVALID_DATA,
            0..=0xbf | 0xd0..=0xd8 => return STATUS_INVALID_DATA,
            _ => {}
        }
        // Segment lengths include the length word, not the marker.
        let Some((length, tail)) = rest.split_first_chunk::<2>() else {
            return STATUS_UNEXPECTED_EOF;
        };
        let Some(length) = usize::from(u16::from_be_bytes(*length)).checked_sub(2) else {
            return STATUS_INVALID_DATA;
        };
        let Some((segment, tail)) = tail.split_at_checked(length) else {
            return STATUS_UNEXPECTED_EOF;
        };
        rest = tail;
        match marker {
            JPEG_BASELINE..=JPEG_LOSSLESS | JPEG_ARITHMETIC_EXTENDED..=JPEG_ARITHMETIC_LOSSLESS => {
                if frame.is_some() {
                    return STATUS_INVALID_DATA;
                }
                frame = JpegFrame::parse(marker, segment);
                if frame.is_none() {
                    return STATUS_INVALID_DATA;
                }
            }
            JPEG_SOS => {
                if !frame.as_mut().is_some_and(|frame| frame.scan(segment)) {
                    return STATUS_INVALID_DATA;
                }
                in_scan = true;
                has_data = false;
            }
            // Huffman, arithmetic, quantization, restart interval, APP and COM.
            0xc4 | 0xcc | 0xdb | 0xdd | 0xe0..=0xef | 0xfe => {}
            _ => return STATUS_INVALID_DATA,
        }
    }
}

fn source_status(bytes: &[u8], is_final: bool) -> i32 {
    let Some(header) = crate::image::recognise(bytes) else {
        if !is_final {
            return STATUS_READING_HEADER;
        }
        let signatures: &[&[u8]] = &[
            PNG_SIGNATURE,
            b"BM",
            b"GIF8",
            b"icns",
            b"\xff\xd8\xff",
            b"%PDF-",
        ];
        return if signatures
            .iter()
            .any(|sig| sig.starts_with(bytes) || bytes.starts_with(sig))
        {
            STATUS_UNEXPECTED_EOF
        } else {
            STATUS_INVALID_DATA
        };
    };
    if !is_final {
        return STATUS_INCOMPLETE;
    }
    // FIXME (ACCURACY): validate framing, not compressed pixel data or CRCs.
    // A status query must not allocate a bitmap from untrusted dimensions.
    let complete = match header.format {
        "PNG" => return final_png_status(bytes),
        "BMP" => {
            let Some((length, _)) = bytes[b"BM".len()..].split_first_chunk::<4>() else {
                return STATUS_UNEXPECTED_EOF;
            };
            let length = u32::from_le_bytes(*length) as usize;
            const BMP_FILE_HEADER: usize = 14;
            const BITMAP_INFO_HEADER: usize = 40;
            length > BMP_FILE_HEADER + BITMAP_INFO_HEADER && length <= bytes.len()
        }
        "ICNS" => {
            let Some((length, _)) = bytes[b"icns".len()..].split_first_chunk::<4>() else {
                return STATUS_UNEXPECTED_EOF;
            };
            let length = u32::from_be_bytes(*length) as usize;
            let header_size = b"icns".len() + size_of::<u32>();
            length > header_size && length <= bytes.len()
        }
        "GIF" => {
            const GIF_HEADER_AND_SCREEN: usize = 13;
            const IMAGE_SEPARATOR: u8 = 0x2c;
            const TRAILER: u8 = 0x3b;
            bytes.last() == Some(&TRAILER)
                && bytes
                    .get(GIF_HEADER_AND_SCREEN..)
                    .is_some_and(|body| body.contains(&IMAGE_SEPARATOR))
        }
        "JPEG" => return final_jpeg_status(bytes),
        "PDF" => bytes.trim_ascii_end().ends_with(b"%%EOF"),
        _ => return STATUS_INVALID_DATA,
    };
    if complete {
        STATUS_COMPLETE
    } else {
        STATUS_UNEXPECTED_EOF
    }
}

/// `CGImageSourceStatus CGImageSourceGetStatusAtIndex(CGImageSourceRef, size_t)`.
pub unsafe extern "C" fn CGImageSourceGetStatusAtIndex(source: CFTypeRef, index: usize) -> i32 {
    if index != 0 {
        return STATUS_INVALID_DATA;
    }
    match source_snapshot(source) {
        Some((bytes, is_final)) => source_status(&bytes, is_final),
        None => STATUS_INVALID_DATA,
    }
}

/// `CFStringRef CGImageSourceGetType(CGImageSourceRef)`: the container's
/// uniform type identifier, not retained.
pub unsafe extern "C" fn CGImageSourceGetType(source: CFTypeRef) -> CFTypeRef {
    let Some(recognised) = source_bytes(source).and_then(|bytes| crate::image::recognise(&bytes))
    else {
        return std::ptr::null();
    };
    for (format, identifier) in TYPE_IDENTIFIERS {
        if *format == recognised.format {
            return foundation::notification::name_object(identifier) as usize as CFTypeRef;
        }
    }
    std::ptr::null()
}

/// A property dictionary with what a header states: the pixel size and the
/// orientation that applies. Apple reports more - the colour model, the depth,
/// the format's own dictionary - which a decoder here only knows once it has
/// decoded the image.
fn properties(size: NSSize) -> CFTypeRef {
    let mut held: Vec<CFTypeRef> = Vec::new();
    let mut pairs: Vec<(CFTypeRef, CFTypeRef)> = Vec::new();
    for (key, value) in [
        ("PixelWidth", size.width),
        ("PixelHeight", size.height),
        ("Orientation", 1.0),
    ] {
        let key = foundation::string::from_str(key) as CFTypeRef;
        // SAFETY: a number this call makes of the one double it reads.
        let value = unsafe {
            corefoundation::api::CFNumberCreate(
                std::ptr::null(),
                NUMBER_DOUBLE,
                &value as *const f64 as *const c_void,
            )
        };
        held.push(key);
        held.push(value);
        pairs.push((key, value));
    }
    let dictionary = corefoundation::collections::new_dictionary(
        &pairs,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for object in held {
        // SAFETY: each was made above and is now held by the dictionary.
        unsafe { corefoundation::api::CFRelease(object) };
    }
    dictionary
}

/// `CFDictionaryRef CGImageSourceCopyProperties(CGImageSourceRef,
/// CFDictionaryRef)`: the first image's, which is the only one a source here
/// has.
pub unsafe extern "C" fn CGImageSourceCopyProperties(
    source: CFTypeRef,
    _options: CFTypeRef,
) -> CFTypeRef {
    // SAFETY: as `CGImageSourceCopyPropertiesAtIndex`.
    unsafe { CGImageSourceCopyPropertiesAtIndex(source, 0, std::ptr::null()) }
}

/// `CFDictionaryRef CGImageSourceCopyPropertiesAtIndex(CGImageSourceRef,
/// size_t, CFDictionaryRef)`.
pub unsafe extern "C" fn CGImageSourceCopyPropertiesAtIndex(
    source: CFTypeRef,
    index: usize,
    _options: CFTypeRef,
) -> CFTypeRef {
    if index != 0 {
        return std::ptr::null();
    }
    match source_bytes(source).and_then(|bytes| crate::image::recognise(&bytes)) {
        Some(recognised) => properties(recognised.size),
        None => std::ptr::null(),
    }
}

/// `void CGImageSourceRemoveCacheAtIndex(CGImageSourceRef, size_t)`: nothing is
/// cached, so nothing is removed.
pub unsafe extern "C" fn CGImageSourceRemoveCacheAtIndex(_source: CFTypeRef, _index: usize) {}

/// `kCGImageSourceThumbnailMaxPixelSize`, the one option a thumbnail reads.
/// The other two ask for a thumbnail when none could be cached, and there is no
/// cache to consult.
fn max_pixel_size(options: CFTypeRef) -> Option<usize> {
    if options.is_null() {
        return None;
    }
    let key = foundation::notification::name_object("kCGImageSourceThumbnailMaxPixelSize") as usize
        as CFTypeRef;
    // SAFETY: the caller's options dictionary and the key it was published as.
    let value = unsafe { corefoundation::api::CFDictionaryGetValue(options, key) };
    if value.is_null() {
        return None;
    }
    let mut number = 0.0f64;
    // SAFETY: `number` is the double this call writes it as.
    let converted = unsafe {
        corefoundation::api::CFNumberGetValue(
            value,
            NUMBER_DOUBLE,
            &mut number as *mut f64 as *mut c_void,
        )
    };
    (converted != 0 && number >= 1.0).then_some(number as usize)
}

/// `bitmap` scaled to fit a `max`-pixel box, with bilinear sampling. Only an
/// image larger than the box is touched; Apple's thumbnail filter is sharper,
/// and this is the same image at the same size.
fn scale_to_fit(bitmap: crate::raster::Bitmap, max: usize) -> crate::raster::Bitmap {
    let (width, height) = (f64::from(bitmap.width), f64::from(bitmap.height));
    if width <= 0.0 || height <= 0.0 {
        return bitmap;
    }
    let scale = (max as f64 / width).min(max as f64 / height).min(1.0);
    if scale >= 1.0 {
        return bitmap;
    }
    let out_width = ((width * scale).round() as u32).max(1);
    let out_height = ((height * scale).round() as u32).max(1);
    let mut out = crate::raster::Bitmap::new(out_width, out_height);
    let pixel = |x: u32, y: u32| -> [u8; 4] {
        let at = (y as usize * bitmap.width as usize + x as usize) * 4;
        [
            bitmap.pixels[at],
            bitmap.pixels[at + 1],
            bitmap.pixels[at + 2],
            bitmap.pixels[at + 3],
        ]
    };
    for y in 0..out_height {
        let source_y = ((f64::from(y) + 0.5) / scale - 0.5).clamp(0.0, height - 1.0);
        let y0 = source_y.floor() as u32;
        let y1 = (y0 + 1).min(bitmap.height - 1);
        let fy = source_y - f64::from(y0);
        for x in 0..out_width {
            let source_x = ((f64::from(x) + 0.5) / scale - 0.5).clamp(0.0, width - 1.0);
            let x0 = source_x.floor() as u32;
            let x1 = (x0 + 1).min(bitmap.width - 1);
            let fx = source_x - f64::from(x0);
            let (p00, p10, p01, p11) = (pixel(x0, y0), pixel(x1, y0), pixel(x0, y1), pixel(x1, y1));
            let mut value = [0u8; 4];
            for channel in 0..4 {
                let top = f64::from(p00[channel]) * (1.0 - fx) + f64::from(p10[channel]) * fx;
                let bottom = f64::from(p01[channel]) * (1.0 - fx) + f64::from(p11[channel]) * fx;
                value[channel] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
            }
            let at = (y as usize * out_width as usize + x as usize) * 4;
            out.pixels[at..at + 4].copy_from_slice(&value);
        }
    }
    out
}

/// `CGImageRef CGImageSourceCreateThumbnailAtIndex(CGImageSourceRef, size_t,
/// CFDictionaryRef)`.
///
/// A thumbnail is the decoded image, scaled down to `ThumbnailMaxPixelSize`
/// when the caller asks for one.
pub unsafe extern "C" fn CGImageSourceCreateThumbnailAtIndex(
    source: CFTypeRef,
    index: usize,
    options: CFTypeRef,
) -> CFTypeRef {
    if index != 0 {
        return std::ptr::null();
    }
    let Some(bytes) = source_bytes(source) else {
        return std::ptr::null();
    };
    let Some(bitmap) = crate::raster::decode(&bytes) else {
        return std::ptr::null();
    };
    let bitmap = match max_pixel_size(options) {
        Some(max) => scale_to_fit(bitmap, max),
        None => bitmap,
    };
    image_from_bitmap(bitmap)
}

/// `CGImageDestinationRef CGImageDestinationCreateWithURL(CFURLRef, CFStringRef,
/// size_t, CFDictionaryRef)`: NULL, because there is no encoder - the same
/// answer [`CGImageDestinationCreateWithData`] gives for every type.
pub unsafe extern "C" fn CGImageDestinationCreateWithURL(
    _url: CFTypeRef,
    _type: CFTypeRef,
    _count: usize,
    _options: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// `void CGImageDestinationAddImage(CGImageDestinationRef, CGImageRef,
/// CFDictionaryRef)`: a destination is only ever NULL here, so there is nothing
/// to add to.
pub unsafe extern "C" fn CGImageDestinationAddImage(
    _destination: CFTypeRef,
    _image: CFTypeRef,
    _properties: CFTypeRef,
) {
}

/// `void CGImageDestinationSetProperties(CGImageDestinationRef, CFDictionaryRef)`,
/// with the same reasoning as [`CGImageDestinationAddImage`].
pub unsafe extern "C" fn CGImageDestinationSetProperties(
    _destination: CFTypeRef,
    _properties: CFTypeRef,
) {
}

/// `bool CGImageDestinationFinalize(CGImageDestinationRef)`: false, since no
/// file or data was written.
pub unsafe extern "C" fn CGImageDestinationFinalize(_destination: CFTypeRef) -> u8 {
    0
}

/// `CGColorSpaceRef CGColorSpaceCreateIndexed(CGColorSpaceRef base,
/// size_t last_index, const uint8_t *palette)`.
///
/// An indexed image holds one sample per pixel - its index - so the space has
/// one component. FIXME (ACCURACY): the palette itself is not kept, so an image
/// over this space reads as gray rather than through its table.
pub unsafe extern "C" fn CGColorSpaceCreateIndexed(
    _base: CFTypeRef,
    _last_index: usize,
    _palette: *const u8,
) -> CFTypeRef {
    make_space(std::ptr::null(), 1)
}

pub unsafe extern "C" fn CGColorSpaceRetain(space: CFTypeRef) -> CFTypeRef {
    if space.is_null() {
        return space;
    }
    unsafe { corefoundation::api::CFRetain(space) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICC_HEADER_SIZE: usize = 128;
    const ICC_DIRECTORY: usize = ICC_HEADER_SIZE + size_of::<u32>();
    const ICC_TAG_ENTRY: usize = 12;

    fn make_icc_space(bytes: &[u8], components: usize) -> CFTypeRef {
        // SAFETY: the provider borrows bytes only until the space copies them.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                bytes.as_ptr().cast(),
                bytes.len(),
                None,
            );
            let space = CGColorSpaceCreateICCBased(
                components,
                std::ptr::null(),
                provider,
                std::ptr::null(),
            );
            corefoundation::api::CFRelease(provider);
            space
        }
    }

    fn icc_profile_with_tags(model: &[u8; 4], tags: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut profile = crate::icc::srgb_profile()[..ICC_DIRECTORY].to_vec();
        profile.resize(ICC_DIRECTORY + tags.len() * ICC_TAG_ENTRY, 0);
        profile[16..20].copy_from_slice(model);
        profile[ICC_HEADER_SIZE..ICC_DIRECTORY].copy_from_slice(&(tags.len() as u32).to_be_bytes());
        for (index, (signature, data)) in tags.iter().enumerate() {
            profile.resize(profile.len().next_multiple_of(4), 0);
            let offset = profile.len() as u32;
            let entry = ICC_DIRECTORY + index * ICC_TAG_ENTRY;
            profile[entry..entry + 4].copy_from_slice(*signature);
            profile[entry + 4..entry + 8].copy_from_slice(&offset.to_be_bytes());
            profile[entry + 8..entry + ICC_TAG_ENTRY]
                .copy_from_slice(&(data.len() as u32).to_be_bytes());
            profile.extend_from_slice(data);
        }
        let size = profile.len() as u32;
        profile[..4].copy_from_slice(&size.to_be_bytes());
        profile
    }

    fn icc_white_point() -> [u8; 20] {
        let mut white = [0; 20];
        white[..4].copy_from_slice(b"XYZ ");
        white[12..16].copy_from_slice(&(1_i32 << 16).to_be_bytes());
        white
    }

    #[test]
    fn icc_space_checks_header_model_and_tag_extent_before_copying() {
        crate::bootstrap();
        let profile = crate::icc::srgb_profile();
        assert!(make_icc_space(&[], 3).is_null());
        assert!(make_icc_space(&profile[..128], 3).is_null());
        assert!(make_icc_space(&profile, 1).is_null());
        for offset in [0, 8, 16, 20, 36, 128, 136] {
            let mut corrupt = profile.clone();
            corrupt[offset] = 0xff;
            assert!(
                make_icc_space(&corrupt, 3).is_null(),
                "accepted damaged byte {offset}"
            );
        }
        let space = make_icc_space(&profile, 3);
        assert!(!space.is_null());
        // SAFETY: the copy owns the profile even after the space is gone.
        unsafe {
            let data = CGColorSpaceCopyICCData(space);
            CGColorSpaceRelease(space);
            assert_eq!(
                corefoundation::api::CFDataGetLength(data) as usize,
                profile.len()
            );
            assert_eq!(
                std::slice::from_raw_parts(
                    corefoundation::api::CFDataGetBytePtr(data),
                    profile.len()
                ),
                profile
            );
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn icc_space_rejects_zeroed_required_tags_and_accepts_gray_and_rgb() {
        crate::bootstrap();
        let white = icc_white_point();
        let curve = b"curv\0\0\0\0\0\0\0\0";
        let gray = icc_profile_with_tags(b"GRAY", &[(b"wtpt", &white), (b"kTRC", curve)]);
        let rgb = crate::icc::srgb_profile();
        for (profile, components) in [(&gray, 1), (&rgb, 3)] {
            let space = make_icc_space(profile, components);
            assert!(!space.is_null());
            // SAFETY: a space created above.
            unsafe { CGColorSpaceRelease(space) };
        }
        let mut malformed =
            icc_profile_with_tags(b"GRAY", &[(b"wtpt", &[0; 8]), (b"kTRC", &[0; 8])]);
        let first_offset = ICC_DIRECTORY + size_of::<u32>();
        malformed.copy_within(
            first_offset..first_offset + size_of::<u32>(),
            first_offset + ICC_TAG_ENTRY,
        );
        assert!(make_icc_space(&malformed, 1).is_null());
    }

    #[test]
    fn icc_profiles_require_xyz_white_points_and_matrix_primaries() {
        let white = icc_white_point();
        let curve = b"curv\0\0\0\0\0\0\0\0";
        let tags: [(&[u8; 4], &[u8]); 7] = [
            (b"wtpt", &white),
            (b"rXYZ", &white),
            (b"gXYZ", &white),
            (b"bXYZ", &white),
            (b"rTRC", curve),
            (b"gTRC", curve),
            (b"bTRC", curve),
        ];
        let mut wrong_type = white;
        wrong_type[..4].copy_from_slice(b"curv");
        assert_eq!(
            icc_components(&icc_profile_with_tags(b"RGB ", &tags)),
            Some(3)
        );
        for signature in [b"wtpt", b"rXYZ", b"gXYZ", b"bXYZ"] {
            for invalid in [&wrong_type[..], &white[..19]] {
                let malformed =
                    tags.map(|(tag, data)| (tag, if tag == signature { invalid } else { data }));
                assert_eq!(
                    icc_components(&icc_profile_with_tags(b"RGB ", &malformed)),
                    None
                );
            }
        }
        for y in [0_i32, -1] {
            let mut invalid_white = white;
            invalid_white[12..16].copy_from_slice(&y.to_be_bytes());
            let profile =
                icc_profile_with_tags(b"GRAY", &[(b"wtpt", &invalid_white), (b"kTRC", curve)]);
            assert_eq!(icc_components(&profile), None);
        }
    }

    #[test]
    fn icc_profiles_check_curve_lengths_and_function_parameters() {
        let white = icc_white_point();
        let profile =
            |curve: &[u8]| icc_profile_with_tags(b"GRAY", &[(b"wtpt", &white), (b"kTRC", curve)]);
        assert_eq!(icc_components(&profile(&[0; 12])), None);
        let mut curve = [0; 14];
        curve[..4].copy_from_slice(b"curv");
        for count in [0_u32, 1, 2, u32::MAX] {
            curve[8..12].copy_from_slice(&count.to_be_bytes());
            assert_eq!(
                icc_components(&profile(&curve)),
                (count <= 1).then_some(1),
                "curve count {count}"
            );
        }
        assert_eq!(icc_components(&profile(&curve[..11])), None);
        for (function, params) in [1, 3, 4, 5, 7].into_iter().enumerate() {
            let mut curve = vec![0; 12 + params * 4];
            curve[..4].copy_from_slice(b"para");
            curve[8..10].copy_from_slice(&(function as u16).to_be_bytes());
            assert_eq!(icc_components(&profile(&curve)), Some(1));
            curve[10] = 1;
            assert_eq!(icc_components(&profile(&curve)), None);
            curve[10] = 0;
            curve.truncate(curve.len() - 1);
            assert_eq!(icc_components(&profile(&curve)), None);
        }
        let mut curve = [0; 40];
        curve[..4].copy_from_slice(b"para");
        curve[8..10].copy_from_slice(&5_u16.to_be_bytes());
        assert_eq!(icc_components(&profile(&curve)), None);
    }

    #[test]
    fn icc_profiles_check_lut_types_sizes_and_input_channels() {
        let white = icc_white_point();
        let make_valid_lut = |signature: &[u8; 4]| -> Vec<u8> {
            match signature {
                // 3 inputs, 3 outputs, grid 2 -> 48 + 3*256 + 2^3*3 + 3*256 = 1608 bytes.
                b"mft1" => {
                    let mut lut = vec![0; 48 + 3 * 256 + 8 * 3 + 3 * 256];
                    lut[..4].copy_from_slice(signature);
                    lut[8] = 3;
                    lut[9] = 3;
                    lut[10] = 2;
                    lut
                }
                // 3 inputs, 3 outputs, grid 2, 2 entries each -> 52 + 3*4 + 8*3*2 + 3*4 = 124 bytes.
                b"mft2" => {
                    let mut lut = vec![0; 52 + 3 * 2 * 2 + 8 * 3 * 2 + 3 * 2 * 2];
                    lut[..4].copy_from_slice(signature);
                    lut[8] = 3;
                    lut[9] = 3;
                    lut[10] = 2;
                    lut[48..50].copy_from_slice(&2_u16.to_be_bytes());
                    lut[50..52].copy_from_slice(&2_u16.to_be_bytes());
                    lut
                }
                // 3 inputs, 3 outputs, B-curve headers at offset 32 (3 * 12 bytes).
                b"mAB " | b"mBA " => {
                    let mut lut = vec![0; 32 + 3 * 12];
                    lut[..4].copy_from_slice(signature);
                    lut[8] = 3;
                    lut[9] = 3;
                    lut[12..16].copy_from_slice(&32_u32.to_be_bytes());
                    lut
                }
                // 3 inputs, 3 outputs, 1 element at offset 24 of size 12.
                b"mpet" => {
                    let mut lut = vec![0; 36];
                    lut[..4].copy_from_slice(signature);
                    lut[8..10].copy_from_slice(&3_u16.to_be_bytes());
                    lut[10..12].copy_from_slice(&3_u16.to_be_bytes());
                    lut[12..16].copy_from_slice(&1_u32.to_be_bytes());
                    lut[16..20].copy_from_slice(&24_u32.to_be_bytes());
                    lut[20..24].copy_from_slice(&12_u32.to_be_bytes());
                    lut
                }
                _ => unreachable!(),
            }
        };
        for tag in [b"A2B0", b"D2B0"] {
            for signature in [b"mft1", b"mft2", b"mAB ", b"mBA ", b"mpet"] {
                let profile =
                    |lut: &[u8]| icc_profile_with_tags(b"RGB ", &[(b"wtpt", &white), (tag, lut)]);
                let mut lut = make_valid_lut(signature);
                let channel = if signature == b"mpet" { 9 } else { 8 };
                let out_channel = if signature == b"mpet" { 11 } else { 9 };
                assert_eq!(icc_components(&profile(&lut)), Some(3));
                lut[..4].copy_from_slice(b"none");
                assert_eq!(icc_components(&profile(&lut)), None);
                lut[..4].copy_from_slice(signature);
                lut[channel] = 2;
                assert_eq!(icc_components(&profile(&lut)), None);
                lut[channel] = 3;
                lut[out_channel] = 0;
                assert_eq!(icc_components(&profile(&lut)), None);
                lut[out_channel] = 3;
                if signature == b"mpet" {
                    lut[8] = 1;
                    assert_eq!(icc_components(&profile(&lut)), None);
                    lut[8] = 0;
                }
                // Truncating even a single byte of required LUT payload is rejected.
                lut.truncate(lut.len() - 1);
                assert_eq!(icc_components(&profile(&lut)), None);
            }
        }
        // Header-only 48-byte mft1 without LUT data is explicitly rejected.
        let mut header_only = vec![0; 48];
        header_only[..4].copy_from_slice(b"mft1");
        header_only[8] = 3;
        header_only[9] = 3;
        header_only[10] = 2;
        assert_eq!(
            icc_components(&icc_profile_with_tags(
                b"RGB ",
                &[(b"wtpt", &white), (b"A2B0", &header_only)],
            )),
            None
        );
    }

    #[test]
    fn pattern_space_retains_and_releases_its_base() {
        crate::bootstrap();
        // SAFETY: both spaces stay live until their owned references are released.
        unsafe {
            let base = CGColorSpaceCreateDeviceRGB();
            let before = corefoundation::api::CFGetRetainCount(base);
            let pattern = CGColorSpaceCreatePattern(base);
            assert_eq!(pattern_base_space(pattern), base);
            assert_eq!(corefoundation::api::CFGetRetainCount(base), before + 1);
            CGColorSpaceRelease(pattern);
            assert_eq!(corefoundation::api::CFGetRetainCount(base), before);
            CGColorSpaceRelease(base);
        }
    }

    #[test]
    fn matching_converts_native_components_and_keeps_target_space_and_alpha() {
        use crate::cgcontext as cg;
        crate::bootstrap();
        let null = std::ptr::null();
        // SAFETY: all inputs and the borrowed components live through their uses.
        unsafe {
            let rgb = CGColorSpaceCreateDeviceRGB();
            let gray = CGColorSpaceCreateDeviceGray();
            let pattern = CGColorSpaceCreatePattern(rgb);
            let red = cg::CGColorCreateGenericRGB(1.0, 0.0, 0.0, 0.5);
            let convert =
                |target, color| CGColorCreateCopyByMatchingToColorSpace(target, 0, color, null);
            assert!(convert(null, red).is_null());
            assert!(convert(gray, null).is_null());
            assert!(convert(pattern, red).is_null());
            assert!(convert(rgb, gray).is_null());
            let mono = convert(gray, red);
            assert_eq!(cg::CGColorGetColorSpace(mono), gray);
            assert_eq!(cg::CGColorGetNumberOfComponents(mono), 2);
            assert_eq!(
                std::slice::from_raw_parts(cg::CGColorGetComponents(mono), 2),
                &[0.299, 0.5]
            );
            let back = convert(rgb, mono);
            assert_eq!(cg::CGColorGetColorSpace(back), rgb);
            assert_eq!(cg::CGColorGetNumberOfComponents(back), 4);
            assert_eq!(
                std::slice::from_raw_parts(cg::CGColorGetComponents(back), 4),
                &[0.299, 0.299, 0.299, 0.5]
            );
            for object in [red, mono, back, pattern, gray, rgb] {
                corefoundation::api::CFRelease(object);
            }
        }
    }

    #[test]
    fn a_provider_copies_its_bytes_and_releases_its_retained_source() {
        crate::bootstrap();
        static RELEASED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "C" fn release(_info: *mut c_void, _data: *const c_void, size: usize) {
            RELEASED.store(size, std::sync::atomic::Ordering::SeqCst);
        }
        let bytes = [4u8, 3, 2, 1];
        // SAFETY: the provider borrows `bytes` until released below.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                bytes.as_ptr().cast(),
                bytes.len(),
                Some(release),
            );
            let copy = CGDataProviderCopyData(provider);
            assert_eq!(corefoundation::api::CFDataGetLength(copy), 4);
            assert_eq!(
                std::slice::from_raw_parts(corefoundation::api::CFDataGetBytePtr(copy), 4),
                &bytes,
            );
            let retained = CGDataProviderRetain(provider);
            CGDataProviderRelease(provider);
            assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 0);
            CGDataProviderRelease(retained);
            assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 4);
            corefoundation::api::CFRelease(copy);
        }
    }

    #[test]
    fn an_image_reports_its_row_layout_and_keeps_the_decode_array() {
        crate::bootstrap();
        let pixels = [255u8, 0, 0, 255, 0, 255, 0, 255];
        // Two bounds per sample, four samples for a 32bpp RGBA image.
        let decode = [0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0];
        // SAFETY: provider and image references are released after their
        // getters; the input arrays outlive the creation call.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_ptr().cast(),
                pixels.len(),
                None,
            );
            let space = CGColorSpaceCreateDeviceRGB();
            let image = CGImageCreate(2, 1, 8, 32, 8, space, 1, provider, decode.as_ptr(), 1, 2);
            CGColorSpaceRelease(space);
            assert_eq!(CGImageGetBytesPerRow(image), 8);
            assert_eq!(CGImageGetBitsPerPixel(image), 32);
            assert_eq!(CGImageGetBitmapInfo(image), 1);
            assert_eq!(CGImageGetRenderingIntent(image), 2);
            assert_eq!(CGImageGetShouldInterpolate(image), 1);
            assert_eq!(
                std::slice::from_raw_parts(CGImageGetDecode(image), decode.len()),
                &decode[..],
            );
            let copy = CGImageCreateCopy(image);
            assert_eq!(CGImageGetBytesPerRow(copy), 8);
            assert_eq!(CGImageGetDataProvider(copy), CGImageGetDataProvider(image));
            assert_eq!(
                std::slice::from_raw_parts(CGImageGetDecode(copy), decode.len()),
                &decode[..],
            );
            CGImageRelease(copy);
            CGImageRelease(image);
            CGDataProviderRelease(provider);
        }
    }

    #[test]
    fn decode_length_follows_colour_components_without_padding() {
        crate::bootstrap();
        let pixels = [0u8; 8];
        // 32bpp with `kCGImageAlphaNoneSkipLast`: three colour samples plus
        // one padding byte that must not be read as a fourth sample.
        let decode = [0.0, 1.0, 0.0, 1.0, 0.0, 1.0];
        // SAFETY: every object remains live until its matching release.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_ptr().cast(),
                pixels.len(),
                None,
            );
            let space = CGColorSpaceCreateDeviceRGB();
            let image = CGImageCreate(2, 1, 8, 32, 8, space, 5, provider, decode.as_ptr(), 0, 0);
            CGColorSpaceRelease(space);
            assert!(!image.is_null());
            assert_eq!((*(image as *const Image)).decode, decode.to_vec());
            CGImageRelease(image);
            CGDataProviderRelease(provider);
        }
    }

    #[test]
    fn decode_array_is_refused_without_a_sizable_colour_space() {
        crate::bootstrap();
        let pixels = [0u8; 8];
        let decode = [0.0, 1.0];
        // SAFETY: the provider is released; the image is refused, not used.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_ptr().cast(),
                pixels.len(),
                None,
            );
            // A null colour space cannot say how many samples a decode array
            // holds, so a non-null one is refused rather than read past its end.
            let image = CGImageCreate(
                2,
                1,
                8,
                32,
                8,
                std::ptr::null(),
                5,
                provider,
                decode.as_ptr(),
                0,
                0,
            );
            assert!(image.is_null());
            CGDataProviderRelease(provider);
        }
    }

    #[test]
    fn a_single_channel_mask_survives_a_crop_and_a_copy() {
        crate::bootstrap();
        let pixels = [0u8, 64, 128, 255];
        let decode = [0.0, 1.0];
        // SAFETY: the provider borrows `pixels`; every object is released.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_ptr().cast(),
                pixels.len(),
                None,
            );
            let mask = CGImageMaskCreate(2, 2, 8, 8, 2, provider, decode.as_ptr(), 0);
            assert!(!mask.is_null());
            assert!(is_image_mask(mask));
            assert_eq!(CGImageGetBitsPerPixel(mask), 8);
            let rect = foundation::geometry::NSRect {
                origin: foundation::geometry::NSPoint { x: 0.0, y: 0.0 },
                size: NSSize {
                    width: 1.0,
                    height: 2.0,
                },
            };
            let crop = CGImageCreateWithImageInRect(mask, rect);
            assert!(!crop.is_null());
            assert_eq!((CGImageGetWidth(crop), CGImageGetHeight(crop)), (1, 2));
            // The single-channel layout and its decode array are preserved.
            assert!(is_image_mask(crop));
            assert_eq!(CGImageGetBitsPerPixel(crop), 8);
            assert_eq!(CGImageGetBitsPerComponent(crop), 8);
            assert_eq!((*(crop as *const Image)).decode, vec![0.0, 1.0]);
            // A copy of the cropped mask reads its decode array by the pinned
            // length rather than re-deriving it from the bit width.
            let copy = CGImageCreateCopy(crop);
            assert!(!copy.is_null());
            assert!(is_image_mask(copy));
            assert_eq!(CGImageGetBitsPerPixel(copy), 8);
            assert_eq!((*(copy as *const Image)).decode, vec![0.0, 1.0]);
            CGImageRelease(copy);
            CGImageRelease(crop);
            CGImageRelease(mask);
            CGDataProviderRelease(provider);
        }
    }

    #[test]
    fn a_consumer_holds_mutable_data_until_it_is_released() {
        crate::bootstrap();
        // SAFETY: data and consumer references are released after checking the
        // consumer's retained reference.
        unsafe {
            let data = corefoundation::api::CFDataCreateMutable(std::ptr::null(), 0);
            let before = corefoundation::api::CFGetRetainCount(data);
            let consumer = CGDataConsumerCreateWithCFData(data);
            assert!(!consumer.is_null());
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before + 1);
            let retained = CGDataConsumerRetain(consumer);
            CGDataConsumerRelease(consumer);
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before + 1);
            CGDataConsumerRelease(retained);
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before);
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn releasing_replaced_data_can_query_the_updated_source() {
        struct Observer {
            source: CFTypeRef,
            status: Option<i32>,
        }
        unsafe extern "C" fn release(info: *mut c_void, _: *const c_void, _: usize) {
            // SAFETY: the test owns the observer and source throughout the update.
            let observer = unsafe { &mut *info.cast::<Observer>() };
            observer.status = Some(unsafe { CGImageSourceGetStatusAtIndex(observer.source, 0) });
        }
        crate::bootstrap();
        // SAFETY: the association owns the provider until the old data deallocates.
        unsafe {
            let source = CGImageSourceCreateIncremental(std::ptr::null());
            let mut observer = Observer {
                source,
                status: None,
            };
            let old = corefoundation::collections::new_data(PNG_SIGNATURE.to_vec());
            let provider = CGDataProviderCreateWithData(
                (&raw mut observer).cast(),
                PNG_SIGNATURE.as_ptr().cast(),
                PNG_SIGNATURE.len(),
                Some(release),
            );
            objc::arc::set_associated_with_policy(
                old.cast_mut(),
                source,
                provider.cast_mut(),
                objc::arc::OBJC_ASSOCIATION_RETAIN,
            );
            CGDataProviderRelease(provider);
            CGImageSourceUpdateData(source, old, 0);
            corefoundation::api::CFRelease(old);
            assert!(observer.status.is_none());
            let new = corefoundation::collections::new_data(b"not an image".to_vec());
            CGImageSourceUpdateData(source, new, 1);
            assert_eq!(observer.status, Some(STATUS_INVALID_DATA));
            corefoundation::api::CFRelease(new);
            corefoundation::api::CFRelease(source);
        }
    }

    #[test]
    fn jpeg_status_requires_a_frame_scan_and_end_marker() {
        const SOI: &[u8] = b"\xff\xd8";
        const SOF: &[u8] = b"\xff\xc0\0\x0b\x08\0\x01\0\x01\x01\x01\x11\0";
        const SOS: &[u8] = b"\xff\xda\0\x08\x01\x01\0\0\x3f\0";
        const DATA: &[u8] = b"\x12\xff\0\x34";
        const EOI: &[u8] = b"\xff\xd9";
        let complete = [SOI, SOF, SOS, DATA, EOI].concat();
        assert_eq!(source_status(&complete, true), STATUS_COMPLETE);
        assert_eq!(source_status(&complete, false), STATUS_INCOMPLETE);
        for end in 0..complete.len() {
            assert_ne!(
                source_status(&complete[..end], true),
                STATUS_COMPLETE,
                "{end}"
            );
        }
        for invalid in [
            b"\xff\xd8\xff\xda\xff\xd9".to_vec(),
            [SOI, SOS, DATA, EOI].concat(),
            [SOI, SOF, EOI].concat(),
            [SOI, SOF, SOS, EOI].concat(),
            [SOI, SOF, b"\xff\xda\0\x02", DATA, EOI].concat(),
            [SOI, SOF, b"\xff\xda\0\x08\x01\x02\0\0\x3f\0", DATA, EOI].concat(),
            [SOI, b"\xff\xc0\0\x01", SOS, DATA, EOI].concat(),
            [
                SOI,
                b"\xff\xc0\0\x0b\x08\0\0\0\x01\x01\x01\x11\0",
                SOS,
                DATA,
                EOI,
            ]
            .concat(),
            // The APP segment contains an entire fake frame and scan.
            [SOI, b"\xff\xe0\0\x19", SOF, SOS, EOI].concat(),
        ] {
            assert_ne!(source_status(&invalid, true), STATUS_COMPLETE);
        }
    }

    #[test]
    fn progressive_jpeg_status_skips_restart_markers_and_walks_each_scan() {
        let jpeg = b"\xff\xd8\xff\xc2\0\x0b\x08\0\x08\0\x10\x01\x01\x11\0\
            \xff\xdd\0\x04\0\x01\
            \xff\xda\0\x08\x01\x01\0\0\0\0\x12\xff\xd0\x34\
            \xff\xda\0\x08\x01\x01\0\x01\x3f\0\x56\xff\xd0\x78\xff\xd9";
        assert_eq!(source_status(jpeg, true), STATUS_COMPLETE);
    }

    #[test]
    fn incremental_png_status_distinguishes_header_pixels_and_final_data() {
        crate::bootstrap();
        // One grayscale pixel with alpha.
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\
            \x08\x04\0\0\0\xb5\x1c\x0c\x02\0\0\0\x0bIDAT\x78\xda\x63\x64\xf8\x0f\
            \0\x01\x05\x01\x01\x27\x18\xe3\x66\0\0\0\0IEND\xae\x42\x60\x82";
        const DIMENSIONS_END: usize = 24;
        // SAFETY: every update retains the supplied CFData until replacement.
        unsafe {
            let update = |source, length: usize, is_final| {
                let bytes = &PNG[..length];
                let data = corefoundation::api::CFDataCreate(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                );
                CGImageSourceUpdateData(source, data, is_final);
                corefoundation::api::CFRelease(data);
                CGImageSourceGetStatusAtIndex(source, 0)
            };
            let source = CGImageSourceCreateIncremental(std::ptr::null());
            assert_eq!(
                CGImageSourceGetStatusAtIndex(source, 0),
                STATUS_READING_HEADER
            );
            assert_eq!(
                update(source, PNG_SIGNATURE.len(), 0),
                STATUS_READING_HEADER
            );
            assert_eq!(update(source, DIMENSIONS_END, 0), STATUS_INCOMPLETE);
            assert_eq!(CGImageSourceGetCount(source), 1);
            assert_eq!(update(source, PNG.len(), 0), STATUS_INCOMPLETE);
            assert_eq!(update(source, PNG.len(), 1), STATUS_COMPLETE);
            assert_eq!(
                CGImageSourceGetStatusAtIndex(source, 1),
                STATUS_INVALID_DATA
            );
            corefoundation::api::CFRelease(source);
            for length in [PNG_SIGNATURE.len(), DIMENSIONS_END, PNG.len() - 1] {
                let truncated = CGImageSourceCreateIncremental(std::ptr::null());
                assert_eq!(update(truncated, length, 1), STATUS_UNEXPECTED_EOF);
                corefoundation::api::CFRelease(truncated);
            }
        }
    }

    #[test]
    fn image_source_incremental_update_decodes_after_data_arrives() {
        crate::bootstrap();
        let mut bmp = [0u8; 58];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1u32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[54..58].copy_from_slice(&[0, 0, 255, 0]);
        // SAFETY: the source copies its data; all returned objects are released.
        unsafe {
            let source = CGImageSourceCreateIncremental(std::ptr::null());
            assert_eq!(CGImageSourceGetCount(source), 0);
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                bmp.as_ptr(),
                bmp.len() as isize,
            );
            CGImageSourceUpdateData(source, data, 1);
            corefoundation::api::CFRelease(data);
            assert_eq!(CGImageSourceGetCount(source), 1);
            assert_eq!(CGImageSourceGetStatusAtIndex(source, 0), STATUS_COMPLETE);
            let image = CGImageSourceCreateThumbnailAtIndex(source, 0, std::ptr::null());
            assert_eq!((CGImageGetWidth(image), CGImageGetHeight(image)), (1, 1));
            CGImageRelease(image);
            corefoundation::api::CFRelease(source);
        }
    }

    #[test]
    fn image_source_properties_have_dictionary_spelling_and_values() {
        crate::bootstrap();
        let mut bmp = [0u8; 58];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1u32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[54..58].copy_from_slice(&[0, 0, 255, 0]);
        // SAFETY: the source and objects returned from it are released below.
        unsafe {
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                bmp.as_ptr(),
                bmp.len() as isize,
            );
            let source = CGImageSourceCreateWithData(data, std::ptr::null());
            let type_id = CGImageSourceGetType(source);
            assert_eq!(
                foundation::string::bytes(type_id as _),
                b"com.microsoft.bmp"
            );
            let properties = CGImageSourceCopyProperties(source, std::ptr::null());
            let key = foundation::string::from_str("PixelWidth");
            let number = corefoundation::api::CFDictionaryGetValue(properties, key as CFTypeRef);
            let mut width = 0.0f64;
            assert_eq!(
                corefoundation::api::CFNumberGetValue(
                    number,
                    NUMBER_DOUBLE,
                    &mut width as *mut f64 as *mut c_void,
                ),
                1
            );
            assert_eq!(width, 1.0);
            objc::arc::release(key);
            corefoundation::api::CFRelease(properties);
            corefoundation::api::CFRelease(source);
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn image_source_url_and_destination_refuse_unreadable_inputs() {
        crate::bootstrap();
        // SAFETY: null paths and destinations are documented failure inputs.
        unsafe {
            assert!(CGImageSourceCreateWithURL(std::ptr::null(), std::ptr::null()).is_null());
            assert!(
                CGImageDestinationCreateWithURL(
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    std::ptr::null(),
                )
                .is_null()
            );
            assert_eq!(CGImageDestinationFinalize(std::ptr::null()), 0);
            assert!(CGDataProviderCreateWithFilename(std::ptr::null()).is_null());
            assert!(CGDataProviderCreateWithURL(std::ptr::null()).is_null());
        }
    }

    #[test]
    fn image_source_decodes_its_first_image() {
        crate::bootstrap();
        // A one-pixel, 24-bit BMP. Its stored BGR pixel is red and the row is
        // padded to four bytes.
        let mut bmp = [0u8; 58];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1u32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[54..58].copy_from_slice(&[0, 0, 255, 0]);
        // SAFETY: every object remains live until its matching release.
        unsafe {
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                bmp.as_ptr(),
                bmp.len() as isize,
            );
            let source = CGImageSourceCreateWithData(data, std::ptr::null());
            corefoundation::api::CFRelease(data);
            assert!(!source.is_null());
            assert!(CGImageSourceCreateImageAtIndex(source, 1, std::ptr::null()).is_null());
            let image = CGImageSourceCreateImageAtIndex(source, 0, std::ptr::null());
            assert_eq!((CGImageGetWidth(image), CGImageGetHeight(image)), (1, 1));
            assert!(!CGImageGetColorSpace(image).is_null());
            CGImageRelease(image);
            corefoundation::api::CFRelease(source);
        }
    }

    #[test]
    fn a_provider_over_cfdata_serves_its_bytes_and_holds_them_until_it_goes() {
        crate::bootstrap();
        let bytes = [1u8, 2, 3, 4];
        // SAFETY: every object remains live until its matching release.
        unsafe {
            assert!(CGDataProviderCreateWithCFData(std::ptr::null()).is_null());
            let data = corefoundation::api::CFDataCreate(std::ptr::null(), bytes.as_ptr(), 4);
            let before = corefoundation::api::CFGetRetainCount(data);
            let provider = CGDataProviderCreateWithCFData(data);
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before + 1);
            assert_eq!(provider_bytes(provider), Some(&bytes[..]));
            CGDataProviderRelease(provider);
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before);
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn image_over_little_endian_premultiplied_first_reads_as_bgra() {
        crate::bootstrap();
        static RELEASED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "C" fn release(_info: *mut c_void, _data: *const c_void, size: usize) {
            RELEASED.store(size, std::sync::atomic::Ordering::SeqCst);
        }
        // 0xAARRGGBB in host (little) order: two pixels, opaque red and
        // half-transparent green.
        let pixels: [u32; 2] = [0xffff_0000, 0x8000_8000];
        // SAFETY: the provider is released before `pixels` goes out of scope.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_ptr().cast(),
                8,
                Some(release),
            );
            let image = CGImageCreate(
                2,
                1,
                8,
                32,
                8,
                std::ptr::null(),
                0x2002,
                provider,
                std::ptr::null(),
                0,
                0,
            );
            CGDataProviderRelease(provider);
            assert_eq!(CGImageGetWidth(image), 2);
            let copy = CGImageCreateCopyWithColorSpace(image, std::ptr::null());
            CGImageRelease(image);
            let (width, height, bgra) = image_bgra(copy).expect("decodable");
            assert_eq!((width, height), (2, 1));
            assert_eq!(bgra, [0, 0, 0xff, 0xff, 0, 0x80, 0, 0x80]);
            assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 0);
            CGImageRelease(copy);
            assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 8);
        }
    }
}
