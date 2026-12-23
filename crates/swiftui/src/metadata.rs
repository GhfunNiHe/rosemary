//! Minimal Swift metadata and value-witness tables for the SwiftUI symbols
//! `FluentUI.framework` reads during static initialization.
//!
//! Swift allocates a resilient value by reading `size` at offset `0x40` of the
//! value witness table (`[metadata - 8]`), injects enum tags through
//! `destructiveInjectEnumTag` at offset `0x68`, and destroys values through
//! `destroy` at offset `0x08`. The tables below provide those entries with a
//! small, fixed layout this crate owns.

use std::ffi::c_void;

/// Size of the opaque `EnvironmentValues` value this crate hands out.
pub const ENVIRONMENT_VALUES_SIZE: usize = 16;

/// Size of the `Color.RGBColorSpace` and `ColorScheme` enum values.
pub const ENUM_SIZE: usize = 4;

/// Swift `MetadataKind` value for a struct.
pub const METADATA_KIND_STRUCT: usize = 0x200;

/// Swift `MetadataKind` value for an enum.
pub const METADATA_KIND_ENUM: usize = 0x201;

/// Swift `ContextDescriptorKind` for a struct, in the low bits of a
/// `ContextDescriptorFlags` word.
pub const CONTEXT_KIND_STRUCT: u32 = 0x11;

/// Swift `ContextDescriptorKind` for an enum.
pub const CONTEXT_KIND_ENUM: u32 = 0x12;

/// Swift ABI `MetadataState::Complete`.
pub const METADATA_STATE_COMPLETE: usize = 0;

/// `ValueWitnessFlags::HasEnumWitnesses`: an enum's value witness table carries
/// the `get`/`store enum tag` entries this crate fills in.
pub const VWT_FLAG_HAS_ENUM_WITNESSES: u32 = 1 << 21;

/// A nominal type's context descriptor, reached through `metadata + 8`.
///
/// Only the kind flags are meaningful: this shim never exposes the type's name,
/// generic context or field metadata, so those fields stay zero.
// FIXME (ACCURACY): a full reflection descriptor (name, parent, fields) is not
// built; consumers that introspect it would see empty metadata.
#[repr(C, align(8))]
pub struct NominalDescriptor {
    pub flags: u32,
    _rest: [usize; 7],
}

impl NominalDescriptor {
    pub const fn new(kind: u32) -> Self {
        Self {
            flags: kind & 0x1F,
            _rest: [0; 7],
        }
    }
}

/// Swift ABI `MetadataResponse` returned in `(x0, x1)` / `(rax, rdx)` by
/// metadata accessors.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataResponse {
    pub metadata: *mut c_void,
    pub state: usize,
}

type CopyBufferFn = unsafe extern "C" fn(*mut u8, *const u8, *const u8) -> *mut u8;
type DestroyFn = unsafe extern "C" fn(*mut u8, *const u8);
type CopyFn = unsafe extern "C" fn(*mut u8, *const u8, *const u8) -> *mut u8;
type GetEnumTagSinglePayloadFn = unsafe extern "C" fn(*const u8, u32, *const u8) -> u32;
type StoreEnumTagSinglePayloadFn = unsafe extern "C" fn(*mut u8, u32, u32, *const u8);
type GetEnumTagFn = unsafe extern "C" fn(*const u8, *const u8) -> u32;
type ProjectFn = unsafe extern "C" fn(*mut u8, *const u8);
type InjectEnumTagFn = unsafe extern "C" fn(*mut u8, u32, *const u8);

/// Layout of Swift's `ValueWitnessTable` through the enum-tag entries.
#[repr(C)]
pub struct ValueWitnessTable {
    pub initialize_buffer_with_copy_of_buffer: CopyBufferFn, // 0x00
    pub destroy: DestroyFn,                                  // 0x08
    pub initialize_with_copy: CopyFn,                        // 0x10
    pub assign_with_copy: CopyFn,                            // 0x18
    pub initialize_with_take: CopyFn,                        // 0x20
    pub assign_with_take: CopyFn,                            // 0x28
    pub get_enum_tag_single_payload: GetEnumTagSinglePayloadFn, // 0x30
    pub store_enum_tag_single_payload: StoreEnumTagSinglePayloadFn, // 0x38
    pub size: usize,                                         // 0x40
    pub stride: usize,                                       // 0x48
    pub flags: u32,                                          // 0x50
    pub extra_inhabitant_count: u32,                         // 0x54
    pub get_enum_tag: GetEnumTagFn,                          // 0x58
    pub destructive_project_enum_data: ProjectFn,            // 0x60
    pub destructive_inject_enum_tag: InjectEnumTagFn,        // 0x68
}

/// Swift metadata allocation header: `[metadata - 8]` holds the value witness
/// table pointer, and `metadata` itself starts at `kind`.
#[repr(C, align(16))]
pub struct MetadataBlock {
    _pad: usize,
    pub vwt: *const ValueWitnessTable,
    pub kind: usize,
    /// `metadata + 8`: the nominal type's context descriptor pointer.
    pub descriptor: *const NominalDescriptor,
    _extra: [usize; 11],
}

// SAFETY: every `MetadataBlock` is an immutable static whose pointer is only
// read by Swift.
unsafe impl Sync for MetadataBlock {}

impl MetadataBlock {
    pub const fn new(
        vwt: *const ValueWitnessTable,
        kind: usize,
        descriptor: *const NominalDescriptor,
    ) -> Self {
        Self {
            _pad: 0,
            vwt,
            kind,
            descriptor,
            _extra: [0; 11],
        }
    }

    /// The metadata pointer, positioned 8 bytes after `vwt` so that Swift's
    /// `[metadata - 8]` load finds the witness table.
    pub fn ptr(&'static self) -> *mut c_void {
        &self.kind as *const usize as *mut c_void
    }

    /// Complete `MetadataResponse` pointing at this metadata block.
    pub fn response(&'static self) -> MetadataResponse {
        MetadataResponse {
            metadata: self.ptr(),
            state: METADATA_STATE_COMPLETE,
        }
    }
}

unsafe fn copy_value(dest: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    if !dest.is_null() && !src.is_null() && !std::ptr::eq(dest, src) {
        // SAFETY: both point to at least `len` readable/writable bytes; using
        // `copy` avoids UB if `dest` and `src` overlap.
        unsafe { std::ptr::copy(src, dest, len) };
    }
    dest
}

/// Bytes needed to hold the largest empty-case index in a payload of
/// `payload_size` bytes, but never fewer tag bytes than the one flag byte that
/// distinguishes "payload present" from "an empty case".
///
/// Swift stores the empty-case index in the payload's spare bytes when they are
/// wide enough, so the width of the appended tag area depends on the payload's
/// capacity rather than on `empty_cases` alone. A 4- or 16-byte payload holds
/// any `u32` index, so one flag byte covers every count.
fn extra_tag_bytes(payload_size: usize, empty_cases: u32) -> usize {
    if empty_cases == 0 {
        return 0;
    }
    // Case indices run 0..=empty_cases-1; round their bit width up to bytes.
    let max_index_bits = (u32::BITS - (empty_cases - 1).leading_zeros()) as usize;
    let index_bytes = max_index_bits.div_ceil(u8::BITS as usize);
    if payload_size >= index_bytes {
        1
    } else {
        1 + (index_bytes - payload_size)
    }
}

unsafe fn get_enum_tag_single_payload_with_size(
    value: *const u8,
    payload_size: usize,
    empty_cases: u32,
) -> u32 {
    if value.is_null() || empty_cases == 0 {
        return 0;
    }
    let tag_bytes = extra_tag_bytes(payload_size, empty_cases);
    // SAFETY: with `extraInhabitantCount == 0`, Swift places `tag_bytes`
    // immediately after the `payload_size` payload bytes.
    let extra = unsafe {
        let tag_ptr = value.add(payload_size);
        match tag_bytes {
            1 => u32::from(*tag_ptr),
            2 => u32::from(u16::from_ne_bytes([*tag_ptr, *tag_ptr.add(1)])),
            4 => u32::from_ne_bytes([*tag_ptr, *tag_ptr.add(1), *tag_ptr.add(2), *tag_ptr.add(3)]),
            _ => 0,
        }
    };
    if extra == 0 {
        return 0;
    }
    let case_index = if empty_cases <= 1 {
        0
    } else {
        // SAFETY: for >1 empty cases, the case index is stored in the payload.
        unsafe {
            let mut buf = [0u8; 4];
            let n = payload_size.min(4);
            std::ptr::copy_nonoverlapping(value, buf.as_mut_ptr(), n);
            u32::from_ne_bytes(buf)
        }
    };
    1 + case_index
}

unsafe fn store_enum_tag_single_payload_with_size(
    value: *mut u8,
    which_case: u32,
    payload_size: usize,
    empty_cases: u32,
) {
    if value.is_null() || empty_cases == 0 {
        return;
    }
    let tag_bytes = extra_tag_bytes(payload_size, empty_cases);
    let extra_tag: u32 = if which_case == 0 { 0 } else { 1 };
    if which_case > 0 && empty_cases > 1 {
        let case_index = (which_case - 1).to_ne_bytes();
        let n = payload_size.min(4);
        // SAFETY: write the empty-case index into the payload bytes.
        unsafe {
            std::ptr::write_bytes(value, 0, payload_size);
            std::ptr::copy_nonoverlapping(case_index.as_ptr(), value, n);
        }
    }
    // SAFETY: with `extraInhabitantCount == 0`, Swift places `tag_bytes`
    // immediately after the `payload_size` payload bytes.
    unsafe {
        let tag_ptr = value.add(payload_size);
        match tag_bytes {
            1 => *tag_ptr = extra_tag as u8,
            2 => {
                let bytes = (extra_tag as u16).to_ne_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), tag_ptr, 2);
            }
            4 => {
                let bytes = extra_tag.to_ne_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), tag_ptr, 4);
            }
            _ => {}
        }
    }
}

unsafe extern "C" fn enum_initialize_buffer_with_copy_of_buffer(
    dest: *mut u8,
    src: *const u8,
    _metadata: *const u8,
) -> *mut u8 {
    // SAFETY: both point to at least ENUM_SIZE readable/writable bytes.
    unsafe { copy_value(dest, src, ENUM_SIZE) }
}

unsafe extern "C" fn enum_destroy(_value: *mut u8, _metadata: *const u8) {}

unsafe extern "C" fn enum_copy(dest: *mut u8, src: *const u8, _metadata: *const u8) -> *mut u8 {
    // SAFETY: both point to at least ENUM_SIZE readable/writable bytes.
    unsafe { copy_value(dest, src, ENUM_SIZE) }
}

unsafe extern "C" fn enum_get_enum_tag_single_payload(
    value: *const u8,
    empty_cases: u32,
    _metadata: *const u8,
) -> u32 {
    // SAFETY: caller provides a buffer of ENUM_SIZE plus extra tag bytes.
    unsafe { get_enum_tag_single_payload_with_size(value, ENUM_SIZE, empty_cases) }
}

unsafe extern "C" fn enum_store_enum_tag_single_payload(
    value: *mut u8,
    which_case: u32,
    empty_cases: u32,
    _metadata: *const u8,
) {
    // SAFETY: caller provides a buffer of ENUM_SIZE plus extra tag bytes.
    unsafe { store_enum_tag_single_payload_with_size(value, which_case, ENUM_SIZE, empty_cases) };
}

unsafe extern "C" fn enum_get_enum_tag(value: *const u8, _metadata: *const u8) -> u32 {
    if value.is_null() {
        0
    } else {
        // SAFETY: the buffer holds an ENUM_SIZE enum value.
        unsafe { *(value as *const u32) }
    }
}

unsafe extern "C" fn enum_destructive_project_enum_data(_value: *mut u8, _metadata: *const u8) {}

unsafe extern "C" fn enum_destructive_inject_enum_tag(
    value: *mut u8,
    tag: u32,
    _metadata: *const u8,
) {
    if !value.is_null() {
        // SAFETY: the buffer holds an ENUM_SIZE enum value.
        unsafe { *(value as *mut u32) = tag };
    }
}

pub static ENUM_VWT: ValueWitnessTable = ValueWitnessTable {
    initialize_buffer_with_copy_of_buffer: enum_initialize_buffer_with_copy_of_buffer,
    destroy: enum_destroy,
    initialize_with_copy: enum_copy,
    assign_with_copy: enum_copy,
    initialize_with_take: enum_copy,
    assign_with_take: enum_copy,
    get_enum_tag_single_payload: enum_get_enum_tag_single_payload,
    store_enum_tag_single_payload: enum_store_enum_tag_single_payload,
    size: ENUM_SIZE,
    stride: ENUM_SIZE,
    flags: 3 | VWT_FLAG_HAS_ENUM_WITNESSES,
    extra_inhabitant_count: 0,
    get_enum_tag: enum_get_enum_tag,
    destructive_project_enum_data: enum_destructive_project_enum_data,
    destructive_inject_enum_tag: enum_destructive_inject_enum_tag,
};

unsafe extern "C" fn struct_initialize_buffer_with_copy_of_buffer(
    dest: *mut u8,
    src: *const u8,
    _metadata: *const u8,
) -> *mut u8 {
    // SAFETY: both point to at least ENVIRONMENT_VALUES_SIZE bytes.
    unsafe { copy_value(dest, src, ENVIRONMENT_VALUES_SIZE) }
}

unsafe extern "C" fn struct_destroy(_value: *mut u8, _metadata: *const u8) {}

unsafe extern "C" fn struct_copy(dest: *mut u8, src: *const u8, _metadata: *const u8) -> *mut u8 {
    // SAFETY: both point to at least ENVIRONMENT_VALUES_SIZE bytes.
    unsafe { copy_value(dest, src, ENVIRONMENT_VALUES_SIZE) }
}

unsafe extern "C" fn struct_get_enum_tag_single_payload(
    value: *const u8,
    empty_cases: u32,
    _metadata: *const u8,
) -> u32 {
    // SAFETY: caller provides a buffer of ENVIRONMENT_VALUES_SIZE plus extra tag bytes.
    unsafe { get_enum_tag_single_payload_with_size(value, ENVIRONMENT_VALUES_SIZE, empty_cases) }
}

unsafe extern "C" fn struct_store_enum_tag(
    value: *mut u8,
    which_case: u32,
    empty_cases: u32,
    _metadata: *const u8,
) {
    // SAFETY: caller provides a buffer of ENVIRONMENT_VALUES_SIZE plus extra tag bytes.
    unsafe {
        store_enum_tag_single_payload_with_size(
            value,
            which_case,
            ENVIRONMENT_VALUES_SIZE,
            empty_cases,
        );
    };
}

unsafe extern "C" fn struct_get_enum_tag(_value: *const u8, _metadata: *const u8) -> u32 {
    0
}

unsafe extern "C" fn struct_project(_value: *mut u8, _metadata: *const u8) {}

unsafe extern "C" fn struct_inject(_value: *mut u8, _tag: u32, _metadata: *const u8) {}

pub static STRUCT_VWT: ValueWitnessTable = ValueWitnessTable {
    initialize_buffer_with_copy_of_buffer: struct_initialize_buffer_with_copy_of_buffer,
    destroy: struct_destroy,
    initialize_with_copy: struct_copy,
    assign_with_copy: struct_copy,
    initialize_with_take: struct_copy,
    assign_with_take: struct_copy,
    get_enum_tag_single_payload: struct_get_enum_tag_single_payload,
    store_enum_tag_single_payload: struct_store_enum_tag,
    size: ENVIRONMENT_VALUES_SIZE,
    stride: ENVIRONMENT_VALUES_SIZE,
    flags: 7,
    extra_inhabitant_count: 0,
    get_enum_tag: struct_get_enum_tag,
    destructive_project_enum_data: struct_project,
    destructive_inject_enum_tag: struct_inject,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The tag area Swift appends to a single-payload enum is sized by the
    /// payload's capacity, not by the empty-case count: a 4- or 16-byte payload
    /// holds any u32 case index, so exactly one flag byte follows it.
    #[test]
    fn tag_width_follows_payload_capacity() {
        for payload in [ENUM_SIZE, ENVIRONMENT_VALUES_SIZE] {
            for empty in [1u32, 255, 256, 65_535, 65_536, u32::MAX] {
                assert_eq!(
                    extra_tag_bytes(payload, empty),
                    1,
                    "payload {payload} empty {empty}"
                );
            }
            assert_eq!(extra_tag_bytes(payload, 0), 0);
        }
        // A payload narrower than the index needs bytes on top of the flag.
        assert_eq!(extra_tag_bytes(1, 255), 1);
        assert_eq!(extra_tag_bytes(1, 65_536), 2);
        assert_eq!(extra_tag_bytes(0, 256), 2);
    }

    /// Storing the highest empty case must touch exactly `payload + 1` bytes,
    /// never the sentinel byte Swift allocated beyond it.
    #[test]
    fn single_payload_tag_stays_inside_the_swift_allocation() {
        for payload in [ENUM_SIZE, ENVIRONMENT_VALUES_SIZE] {
            for empty in [255u32, 256, 65_536] {
                let alloc = payload + extra_tag_bytes(payload, empty);
                let mut buf = vec![0xA5u8; alloc + 1];
                buf[..payload].fill(0x11);
                // SAFETY: the function may only write `alloc` bytes of `buf`.
                unsafe {
                    store_enum_tag_single_payload_with_size(
                        buf.as_mut_ptr(),
                        empty,
                        payload,
                        empty,
                    );
                }
                assert_eq!(
                    buf[alloc], 0xA5,
                    "store wrote past payload {payload} empty {empty}"
                );
                // The highest empty case round-trips through the payload index.
                // SAFETY: the same buffer bounds as the store above.
                let tag =
                    unsafe { get_enum_tag_single_payload_with_size(buf.as_ptr(), payload, empty) };
                assert_eq!(tag, empty, "payload {payload} empty {empty}");
                assert_eq!(
                    buf[alloc], 0xA5,
                    "get read past payload {payload} empty {empty}"
                );
            }
        }
    }

    /// One concrete vector: index 0 sits in the payload, the single flag byte
    /// follows, and the sentinel beyond the allocation is untouched.
    #[test]
    fn single_payload_layout_is_index_in_payload_and_flag_after() {
        let payload = ENUM_SIZE;
        let mut buf = vec![0xA5u8; payload + 2];
        // SAFETY: `buf` holds `payload + 1` writable bytes plus a sentinel.
        unsafe { store_enum_tag_single_payload_with_size(buf.as_mut_ptr(), 1, payload, 256) };
        assert_eq!(
            &buf[..payload],
            &[0u8; 4],
            "case index lives in the payload"
        );
        assert_eq!(buf[payload], 1, "the flag byte marks an empty case");
        assert_eq!(buf[payload + 1], 0xA5, "the sentinel is untouched");
    }
}
