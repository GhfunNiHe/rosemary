//! Minimal SwiftUI compatibility provider for `FluentUI.framework`.
//!
//! `FluentUI.framework` builds its static `SwiftUI.Color` theme palette by
//! calling `Color.init(_ nsColor:)`, `Color.init(_ cgColor:)`,
//! `Color.init(_:red:green:blue:opacity:)` and `Color.opacity(_:)`, and reads
//! `ColorScheme`/`EnvironmentValues` metadata while initializing `Theme.shared`.
//! This crate answers those Swift ABI symbols with opaque pinned colour boxes
//! and minimal Swift value-witness metadata so those initializers complete.

pub mod color;
pub mod metadata;

exports::exports! {
    functions {
        // SwiftUI.Color
        "$s7SwiftUI5ColorVyACSo7NSColorCcfC" => color::color_init_ns_color,
        "$s7SwiftUI5ColorV02nsC0ACSo7NSColorC_tcfC" => color::color_init_ns_color,
        "$s7SwiftUI5ColorVyACSo10CGColorRefacfC" => color::color_init_cg_color,
        "$s7SwiftUI5ColorV5blackACvgZ" => color::color_black,
        "$s7SwiftUI5ColorV5clearACvgZ" => color::color_clear,
        "$s7SwiftUI5ColorV7opacityyACSdF" => color::color_opacity,
        "$s7SwiftUI5ColorV_3red5green4blue7opacityA2C13RGBColorSpaceO_S4dtcfC" => color::color_init_rgb,
        "$s7SwiftUI5ColorV13RGBColorSpaceOMa" => color::rgb_color_space_metadata,
        "$s7SwiftUI5ColorV2eeoiySbAC_ACtFZ" => color::color_eq,
        "$s7SwiftUI5ColorV4hash4intoys6HasherVz_tF" => color::color_hash,
        "$s7SwiftUI5ColorV7resolve2inAC8ResolvedVAA17EnvironmentValuesV_tF" => color::color_resolve,
        "$s7SwiftUI5ColorVyA2C8ResolvedVcfC" => color::color_init_resolved,
        "$s7SwiftUI5ColorVyACxcSHRzAA10ShapeStyleRzAC8ResolvedVAeaDPRtzlufC" => color::color_init_shape_style,
        "$sSo7NSColorC7SwiftUIEyAbC5ColorVcfC" => color::ns_color_init_with_color,
        // SwiftUI.ColorScheme and SwiftUI.EnvironmentValues
        "$s7SwiftUI11ColorSchemeOMa" => color::color_scheme_metadata,
        "$s7SwiftUI11ColorSchemeO2eeoiySbAC_ACtFZ" => color::color_scheme_eq,
        "$s7SwiftUI17EnvironmentValuesVMa" => color::environment_values_metadata,
        "$s7SwiftUI17EnvironmentValuesVACycfC" => color::env_values_init,
        "$s7SwiftUI17EnvironmentValuesV11colorSchemeAA05ColorF0Ovg" => color::env_get_color_scheme,
        "$s7SwiftUI17EnvironmentValuesV11colorSchemeAA05ColorF0Ovs" => color::env_set_color_scheme,
        "$s7SwiftUI17EnvironmentValuesV9isPresentedSbvg" => color::env_is_presented,
    }
    constants {
        // 4-byte Swift resilient enum tag globals.
        "$s7SwiftUI5ColorV13RGBColorSpaceO4sRGByA2EmFWC" => &color::RGB_COLOR_SPACE_SRGB as *const u32 as usize as u64,
        "$s7SwiftUI11ColorSchemeO5lightyA2CmFWC" => &color::COLOR_SCHEME_LIGHT as *const u32 as usize as u64,
        "$s7SwiftUI11ColorSchemeO4darkyA2CmFWC" => &color::COLOR_SCHEME_DARK as *const u32 as usize as u64,
        // Data descriptors imported by FluentUI.framework.
        "$s7SwiftUI5ColorVMn" => &color::COLOR_NOMINAL_TYPE_DESCRIPTOR as *const _ as usize as u64,
        "$s7SwiftUI5ColorV8ResolvedVMn" => &color::COLOR_RESOLVED_NOMINAL_TYPE_DESCRIPTOR as *const _ as usize as u64,
        "$s7SwiftUI5ColorV8ResolvedVAA10ShapeStyleAAWP" => &color::COLOR_RESOLVED_SHAPE_STYLE_WITNESS_TABLE as *const _ as usize as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::mem::offset_of;

    fn color_components(color: *mut color::ColorBox) -> (f64, f64, f64, f64) {
        assert!(!color.is_null());
        // SAFETY: the colour boxes these tests create are live and pinned.
        let boxed = unsafe { &*color };
        (boxed.red, boxed.green, boxed.blue, boxed.opacity)
    }

    #[test]
    fn color_box_matches_swift_heap_object_layout() {
        assert_eq!(offset_of!(color::ColorBox, metadata), 0);
        assert_eq!(offset_of!(color::ColorBox, refcounts), 8);
        let boxed = color::color_black();
        assert!(!boxed.is_null());
        // SAFETY: freshly returned live box.
        let inner = unsafe { &*boxed };
        assert!(!inner.metadata.is_null());
        assert_eq!(
            inner.refcounts.load(std::sync::atomic::Ordering::Relaxed),
            0x2_0000_0003
        );
    }

    #[test]
    fn color_from_ns_color_retains_and_reads_components() {
        appkit::bootstrap();
        let ns_color = color::ns_color_from_components(0.25, 0.5, 0.75, 1.0);
        assert!(!ns_color.is_null());
        let boxed = unsafe { color::color_init_ns_color(ns_color) };
        assert!(!boxed.is_null());
        assert_eq!(color_components(boxed), (0.25, 0.5, 0.75, 1.0));
        // SAFETY: live box from `color_init_ns_color`.
        assert!(!unsafe { (*boxed).ns_color }.is_null());
        // The constructor returned +0 (autoreleased); the Color owns +1.
        objc::arc::release(ns_color);
    }

    #[test]
    fn color_from_cg_color_reads_components() {
        appkit::bootstrap();
        let cg_color = unsafe { appkit::cgcontext::CGColorCreateGenericRGB(0.1, 0.2, 0.3, 0.4) };
        assert!(!cg_color.is_null());
        let boxed = unsafe { color::color_init_cg_color(cg_color as *mut c_void) };
        assert!(!boxed.is_null());
        assert_eq!(color_components(boxed), (0.1, 0.2, 0.3, 0.4));
        // SAFETY: live box from `color_init_cg_color`.
        assert!(!unsafe { (*boxed).cg_color }.is_null());
        // The box holds a retained CGColor; release the creation reference.
        unsafe { appkit::cgcontext::CGColorRelease(cg_color) };
    }

    #[test]
    fn black_clear_and_opacity_carry_components() {
        let black = color::color_black();
        let clear = color::color_clear();
        assert_eq!(color_components(black), (0.0, 0.0, 0.0, 1.0));
        assert_eq!(color_components(clear), (0.0, 0.0, 0.0, 0.0));

        let faded = unsafe { color::color_opacity(black, 0.25) };
        assert_eq!(color_components(faded), (0.0, 0.0, 0.0, 0.25));
        assert_ne!(faded, black);
        assert!(unsafe { color::color_eq(black, black) });
        assert!(!unsafe { color::color_eq(black, clear) });
    }

    #[test]
    fn rgb_init_reads_resilient_color_space_buffer() {
        let space = color::RGB_COLOR_SPACE_SRGB;
        let boxed = unsafe { color::color_init_rgb(&space, 0.2, 0.4, 0.6, 0.8) };
        assert_eq!(color_components(boxed), (0.2, 0.4, 0.6, 0.8));
        // SAFETY: live box from `color_init_rgb`.
        assert_eq!(unsafe { (*boxed).color_space }, color::RGB_COLOR_SPACE_SRGB);
    }

    #[test]
    fn resolved_round_trips_through_color_init() {
        let resolved = color::ColorResolved {
            red: 0.5,
            green: 0.25,
            blue: 0.75,
            opacity: 1.0,
        };
        let boxed = color::color_init_resolved(resolved);
        let got = unsafe { color::color_resolve(std::ptr::null(), boxed) };
        assert_eq!(got, resolved);
        assert!(unsafe { color::color_eq(boxed, boxed) });
    }

    #[test]
    fn ns_color_init_from_color_round_trips_components() {
        appkit::bootstrap();
        let space = color::RGB_COLOR_SPACE_SRGB;
        let boxed = unsafe { color::color_init_rgb(&space, 0.3, 0.6, 0.9, 0.5) };
        let ns_color = unsafe { color::ns_color_init_with_color(boxed) };
        assert!(!ns_color.is_null());
        let (r, g, b, a) = unsafe { appkit::color::components(ns_color) };
        assert!((r - 0.3).abs() < 1e-9);
        assert!((g - 0.6).abs() < 1e-9);
        assert!((b - 0.9).abs() < 1e-9);
        assert!((a - 0.5).abs() < 1e-9);
        objc::arc::release(ns_color);
    }

    #[test]
    fn metadata_blocks_expose_vwt_size_and_enum_tag_injection() {
        let meta = color::rgb_color_space_metadata(std::ptr::null_mut()) as *const u8;
        // SAFETY: metadata points at the `kind` field, 8 bytes after `vwt`.
        let vwt = unsafe { *(meta.sub(8) as *const *const metadata::ValueWitnessTable) };
        assert!(!vwt.is_null());
        // SAFETY: VWT is a static `ValueWitnessTable`.
        assert_eq!(unsafe { (*vwt).size }, metadata::ENUM_SIZE);

        let mut buffer = [0xFFu8; 8];
        // SAFETY: `destructive_inject_enum_tag` is the static enum tag injector.
        unsafe { ((*vwt).destructive_inject_enum_tag)(buffer.as_mut_ptr(), 1, meta) };
        assert_eq!(u32::from_ne_bytes(buffer[..4].try_into().unwrap()), 1);

        let env_meta = color::environment_values_metadata(std::ptr::null_mut()) as *const u8;
        // SAFETY: metadata points 8 bytes after `vwt`.
        let env_vwt = unsafe { *(env_meta.sub(8) as *const *const metadata::ValueWitnessTable) };
        assert!(!env_vwt.is_null());
        // SAFETY: VWT is a static `ValueWitnessTable`.
        assert_eq!(
            unsafe { (*env_vwt).size },
            metadata::ENVIRONMENT_VALUES_SIZE
        );
    }

    #[test]
    fn color_scheme_and_environment_values_round_trip() {
        assert!(unsafe {
            color::color_scheme_eq(&color::COLOR_SCHEME_LIGHT, &color::COLOR_SCHEME_LIGHT)
        });
        assert!(!unsafe {
            color::color_scheme_eq(&color::COLOR_SCHEME_LIGHT, &color::COLOR_SCHEME_DARK)
        });

        let mut env = [0xAAu8; metadata::ENVIRONMENT_VALUES_SIZE];
        unsafe { color::env_values_init_impl(env.as_mut_ptr()) };
        assert_eq!(env, [0u8; metadata::ENVIRONMENT_VALUES_SIZE]);
        unsafe { color::env_set_color_scheme_impl(env.as_mut_ptr(), &color::COLOR_SCHEME_DARK) };
        let mut out = [0u32; 1];
        unsafe { color::env_get_color_scheme_impl(out.as_mut_ptr() as *mut u8, env.as_ptr()) };
        assert_eq!(out[0], color::COLOR_SCHEME_DARK);
        assert!(!unsafe { color::env_is_presented_impl(env.as_ptr()) });
    }

    #[test]
    fn exports_resolve_all_published_symbols() {
        let mut recording = exports::Recording::default();
        provide(&mut recording);
        assert!(!recording.functions.is_empty());
        assert!(!recording.data.is_empty());
        for (mach_o, address) in recording.functions.iter().chain(&recording.data) {
            assert_ne!(*address, 0, "{mach_o}");
            let bare = mach_o.strip_prefix('_').expect("Mach-O underscore");
            assert_eq!(symbol(bare), Some(*address), "{mach_o}");
        }
        for (mach_o, _) in &recording.functions {
            assert!(mach_o.starts_with("_$"), "{mach_o}");
        }
        for (mach_o, _) in &recording.data {
            assert!(mach_o.starts_with("_$"), "{mach_o}");
        }
        assert_eq!(color::RGB_COLOR_SPACE_SRGB, 0);
        assert_eq!(color::COLOR_SCHEME_LIGHT, 0);
        assert_eq!(color::COLOR_SCHEME_DARK, 1);
    }
}
