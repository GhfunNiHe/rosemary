//! Minimal SwiftUI compatibility provider for `FluentUI.framework`.
//!
//! `FluentUI.framework` builds its static `SwiftUI.Color` theme palette by
//! calling `Color.init(_ nsColor:)`, `Color.init(_ cgColor:)`,
//! `Color.init(_:red:green:blue:opacity:)` and `Color.opacity(_:)`, and reads
//! `ColorScheme`/`EnvironmentValues` metadata while initializing `Theme.shared`.
//! This crate answers those Swift ABI symbols with ARC-managed colour boxes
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
        "$s7SwiftUI5ColorV13RGBColorSpaceO10sRGBLinearyA2EmFWC" => &color::RGB_COLOR_SPACE_SRGB_LINEAR as *const u32 as usize as u64,
        "$s7SwiftUI5ColorV13RGBColorSpaceO9displayP3yA2EmFWC" => &color::RGB_COLOR_SPACE_DISPLAY_P3 as *const u32 as usize as u64,
        "$s7SwiftUI11ColorSchemeO5lightyA2CmFWC" => &color::COLOR_SCHEME_LIGHT as *const u32 as usize as u64,
        "$s7SwiftUI11ColorSchemeO4darkyA2CmFWC" => &color::COLOR_SCHEME_DARK as *const u32 as usize as u64,
        // Data descriptors imported by FluentUI.framework.
        "$s7SwiftUI5ColorVMn" => &color::COLOR_NOMINAL_TYPE_DESCRIPTOR as *const _ as usize as u64,
        "$s7SwiftUI5ColorV8ResolvedVMn" => &color::COLOR_RESOLVED_NOMINAL_TYPE_DESCRIPTOR as *const _ as usize as u64,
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
    fn exported_color_descriptors_identify_distinct_structs() {
        let color = symbol("$s7SwiftUI5ColorVMn").unwrap();
        let resolved = symbol("$s7SwiftUI5ColorV8ResolvedVMn").unwrap();
        assert_ne!(color, resolved);
        for address in [color, resolved] {
            // SAFETY: these data exports name static nominal descriptors.
            let descriptor = unsafe { &*(address as *const metadata::NominalDescriptor) };
            assert_eq!(descriptor.flags, metadata::CONTEXT_KIND_STRUCT);
        }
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
        // HeapMetadataHeader::destroy sits two words before the metadata address point.
        let destroy = unsafe { *(inner.metadata as *const usize).sub(2) };
        assert_ne!(destroy, 0);
        // PURE_SWIFT_DEALLOC (1) | INITIAL_UNOWNED (1 << 1) = 3 (not pinned immortal).
        assert_eq!(
            inner.refcounts.load(std::sync::atomic::Ordering::Relaxed),
            3
        );
    }

    #[test]
    fn color_from_ns_color_reads_components() {
        appkit::bootstrap();
        let ns_color = color::ns_color_from_components(0.25, 0.5, 0.75, 1.0);
        assert!(!ns_color.is_null());
        let boxed = unsafe { color::color_init_ns_color(ns_color) };
        assert!(!boxed.is_null());
        assert_eq!(color_components(boxed), (0.25, 0.5, 0.75, 1.0));
        // Release the reference `ns_color_from_components` handed back.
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
        // The box retains no CGColor; release the creation reference.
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
        let resp = color::rgb_color_space_metadata(std::ptr::null_mut());
        assert_eq!(resp.state, metadata::METADATA_STATE_COMPLETE);
        let meta = resp.metadata as *const u8;
        // SAFETY: metadata points at the `kind` field, 8 bytes after `vwt`.
        assert_eq!(
            unsafe { *(meta as *const usize) },
            metadata::METADATA_KIND_ENUM
        );
        let vwt = unsafe { *(meta.sub(8) as *const *const metadata::ValueWitnessTable) };
        assert!(!vwt.is_null());
        // SAFETY: VWT is a static `ValueWitnessTable`.
        assert_eq!(unsafe { (*vwt).size }, metadata::ENUM_SIZE);
        assert_eq!(unsafe { (*vwt).extra_inhabitant_count }, 0);
        assert_eq!(
            offset_of!(metadata::ValueWitnessTable, assign_with_copy),
            0x18
        );
        assert_eq!(
            offset_of!(metadata::ValueWitnessTable, initialize_with_take),
            0x20
        );
        assert_eq!(offset_of!(metadata::ValueWitnessTable, size), 0x40);
        assert_eq!(offset_of!(metadata::ValueWitnessTable, flags), 0x50);
        assert_eq!(
            offset_of!(metadata::ValueWitnessTable, extra_inhabitant_count),
            0x54
        );
        assert_eq!(
            offset_of!(metadata::ValueWitnessTable, destructive_inject_enum_tag),
            0x68
        );

        let mut buffer = [0xFFFF_FFFFu32; 2];
        // SAFETY: `destructive_inject_enum_tag` is the static enum tag injector;
        // `u32` words keep the buffer aligned for its `*mut u32` write.
        unsafe { ((*vwt).destructive_inject_enum_tag)(buffer.as_mut_ptr().cast(), 1, meta) };
        assert_eq!(buffer[0], 1);

        let src = 0x1234_5678u32.to_ne_bytes();
        let mut dst = [0u8; 4];
        unsafe {
            assert_eq!(
                ((*vwt).initialize_with_copy)(dst.as_mut_ptr(), src.as_ptr(), meta),
                dst.as_mut_ptr()
            );
            assert_eq!(dst, src);
            assert_eq!(
                ((*vwt).assign_with_copy)(dst.as_mut_ptr(), dst.as_ptr(), meta),
                dst.as_mut_ptr()
            );
            assert_eq!(dst, src);
            assert_eq!(
                ((*vwt).initialize_with_take)(dst.as_mut_ptr(), src.as_ptr(), meta),
                dst.as_mut_ptr()
            );
            assert_eq!(
                ((*vwt).assign_with_take)(dst.as_mut_ptr(), src.as_ptr(), meta),
                dst.as_mut_ptr()
            );
        }

        // Single-payload Optional round-trip for enum (some=0, none=1).
        let mut opt_enum = [0u8; metadata::ENUM_SIZE + 1];
        opt_enum[..metadata::ENUM_SIZE].copy_from_slice(&src);
        unsafe {
            ((*vwt).store_enum_tag_single_payload)(opt_enum.as_mut_ptr(), 0, 1, meta);
            assert_eq!(
                ((*vwt).get_enum_tag_single_payload)(opt_enum.as_ptr(), 1, meta),
                0
            );
            assert_eq!(&opt_enum[..metadata::ENUM_SIZE], &src);
            ((*vwt).store_enum_tag_single_payload)(opt_enum.as_mut_ptr(), 1, 1, meta);
            assert_eq!(
                ((*vwt).get_enum_tag_single_payload)(opt_enum.as_ptr(), 1, meta),
                1
            );
        }

        let env_resp = color::environment_values_metadata(std::ptr::null_mut());
        assert_eq!(env_resp.state, metadata::METADATA_STATE_COMPLETE);
        let env_meta = env_resp.metadata as *const u8;
        // SAFETY: metadata points 8 bytes after `vwt`.
        assert_eq!(
            unsafe { *(env_meta as *const usize) },
            metadata::METADATA_KIND_STRUCT
        );
        let env_vwt = unsafe { *(env_meta.sub(8) as *const *const metadata::ValueWitnessTable) };
        assert!(!env_vwt.is_null());
        // SAFETY: VWT is a static `ValueWitnessTable`.
        assert_eq!(
            unsafe { (*env_vwt).size },
            metadata::ENVIRONMENT_VALUES_SIZE
        );
        assert_eq!(unsafe { (*env_vwt).extra_inhabitant_count }, 0);

        // Single-payload Optional round-trip for struct (some=0, none=1).
        let mut opt_env = [0u8; metadata::ENVIRONMENT_VALUES_SIZE + 1];
        opt_env[..metadata::ENVIRONMENT_VALUES_SIZE].fill(0x5A);
        unsafe {
            ((*env_vwt).store_enum_tag_single_payload)(opt_env.as_mut_ptr(), 0, 1, env_meta);
            assert_eq!(
                ((*env_vwt).get_enum_tag_single_payload)(opt_env.as_ptr(), 1, env_meta),
                0
            );
            assert!(
                opt_env[..metadata::ENVIRONMENT_VALUES_SIZE]
                    .iter()
                    .all(|&b| b == 0x5A)
            );
            ((*env_vwt).store_enum_tag_single_payload)(opt_env.as_mut_ptr(), 1, 1, env_meta);
            assert_eq!(
                ((*env_vwt).get_enum_tag_single_payload)(opt_env.as_ptr(), 1, env_meta),
                1
            );
        }
    }

    #[test]
    fn color_scheme_and_environment_values_round_trip() {
        assert!(unsafe {
            color::color_scheme_eq(&color::COLOR_SCHEME_LIGHT, &color::COLOR_SCHEME_LIGHT)
        });
        assert!(!unsafe {
            color::color_scheme_eq(&color::COLOR_SCHEME_LIGHT, &color::COLOR_SCHEME_DARK)
        });

        const WORDS: usize = metadata::ENVIRONMENT_VALUES_SIZE / size_of::<u32>();
        let mut env = [u32::MAX; WORDS];
        unsafe { color::env_values_init_impl(env.as_mut_ptr().cast()) };
        assert_eq!(env, [0; WORDS]);
        unsafe {
            color::env_set_color_scheme_impl(env.as_mut_ptr().cast(), &color::COLOR_SCHEME_DARK)
        };
        let mut out = 0u32;
        unsafe { color::env_get_color_scheme_impl((&raw mut out).cast(), env.as_ptr().cast()) };
        assert_eq!(out, color::COLOR_SCHEME_DARK);
        assert!(!unsafe { color::env_is_presented_impl(env.as_ptr().cast()) });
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

    #[test]
    fn color_space_case_symbols_resolve_to_their_tags() {
        let srgb = symbol("$s7SwiftUI5ColorV13RGBColorSpaceO4sRGByA2EmFWC").unwrap();
        let linear = symbol("$s7SwiftUI5ColorV13RGBColorSpaceO10sRGBLinearyA2EmFWC").unwrap();
        let p3 = symbol("$s7SwiftUI5ColorV13RGBColorSpaceO9displayP3yA2EmFWC").unwrap();
        assert_eq!(
            srgb,
            &color::RGB_COLOR_SPACE_SRGB as *const u32 as usize as u64
        );
        assert_eq!(
            linear,
            &color::RGB_COLOR_SPACE_SRGB_LINEAR as *const u32 as usize as u64
        );
        assert_eq!(
            p3,
            &color::RGB_COLOR_SPACE_DISPLAY_P3 as *const u32 as usize as u64
        );
        // SAFETY: the symbols name 4-byte tag globals this crate defines.
        unsafe {
            assert_eq!(*(srgb as *const u32), color::SRGB);
            assert_eq!(*(linear as *const u32), color::SRGB_LINEAR);
            assert_eq!(*(p3 as *const u32), color::DISPLAY_P3);
        }
    }
}
