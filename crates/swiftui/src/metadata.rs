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

type CopyBufferFn = unsafe extern "C" fn(*mut u8, *const u8, *const u8) -> *mut u8;
type DestroyFn = unsafe extern "C" fn(*mut u8, *const u8);
type CopyFn = unsafe extern "C" fn(*mut u8, *const u8, *const u8);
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
    pub initialize_with_take: CopyFn,                        // 0x18
    pub assign_with_copy: CopyFn,                            // 0x20
    pub assign_with_take: CopyFn,                            // 0x28
    pub get_enum_tag_single_payload: GetEnumTagSinglePayloadFn, // 0x30
    pub store_enum_tag_single_payload: StoreEnumTagSinglePayloadFn, // 0x38
    pub size: usize,                                         // 0x40
    pub stride: usize,                                       // 0x48
    pub flags: usize,                                        // 0x50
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
    _extra: [usize; 12],
}

// SAFETY: every `MetadataBlock` is an immutable static whose pointer is only
// read by Swift.
unsafe impl Sync for MetadataBlock {}

impl MetadataBlock {
    pub const fn new(vwt: *const ValueWitnessTable) -> Self {
        Self {
            _pad: 0,
            vwt,
            kind: 0,
            _extra: [0; 12],
        }
    }

    /// The metadata pointer, positioned 8 bytes after `vwt` so that Swift's
    /// `[metadata - 8]` load finds the witness table.
    pub fn ptr(&'static self) -> *mut c_void {
        &self.kind as *const usize as *mut c_void
    }
}

unsafe extern "C" fn enum_initialize_buffer_with_copy_of_buffer(
    dest: *mut u8,
    src: *const u8,
    _metadata: *const u8,
) -> *mut u8 {
    if !dest.is_null() && !src.is_null() {
        // SAFETY: both point to at least ENUM_SIZE readable/writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(src, dest, ENUM_SIZE) };
    }
    dest
}

unsafe extern "C" fn enum_destroy(_value: *mut u8, _metadata: *const u8) {}

unsafe extern "C" fn enum_copy(dest: *mut u8, src: *const u8, _metadata: *const u8) {
    if !dest.is_null() && !src.is_null() {
        // SAFETY: both point to at least ENUM_SIZE readable/writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(src, dest, ENUM_SIZE) };
    }
}

unsafe extern "C" fn enum_get_enum_tag_single_payload(
    value: *const u8,
    _empty_cases: u32,
    _metadata: *const u8,
) -> u32 {
    if value.is_null() {
        0
    } else {
        // SAFETY: the buffer holds an ENUM_SIZE enum value.
        unsafe { *(value as *const u32) }
    }
}

unsafe extern "C" fn enum_store_enum_tag_single_payload(
    value: *mut u8,
    which_case: u32,
    _empty_cases: u32,
    _metadata: *const u8,
) {
    if !value.is_null() {
        // SAFETY: the buffer holds an ENUM_SIZE enum value.
        unsafe { *(value as *mut u32) = which_case };
    }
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
    initialize_with_take: enum_copy,
    assign_with_copy: enum_copy,
    assign_with_take: enum_copy,
    get_enum_tag_single_payload: enum_get_enum_tag_single_payload,
    store_enum_tag_single_payload: enum_store_enum_tag_single_payload,
    size: ENUM_SIZE,
    stride: ENUM_SIZE,
    flags: 3,
    get_enum_tag: enum_get_enum_tag,
    destructive_project_enum_data: enum_destructive_project_enum_data,
    destructive_inject_enum_tag: enum_destructive_inject_enum_tag,
};

unsafe extern "C" fn struct_initialize_buffer_with_copy_of_buffer(
    dest: *mut u8,
    src: *const u8,
    _metadata: *const u8,
) -> *mut u8 {
    if !dest.is_null() && !src.is_null() {
        // SAFETY: both point to at least ENVIRONMENT_VALUES_SIZE bytes.
        unsafe { std::ptr::copy_nonoverlapping(src, dest, ENVIRONMENT_VALUES_SIZE) };
    }
    dest
}

unsafe extern "C" fn struct_destroy(_value: *mut u8, _metadata: *const u8) {}

unsafe extern "C" fn struct_copy(dest: *mut u8, src: *const u8, _metadata: *const u8) {
    if !dest.is_null() && !src.is_null() {
        // SAFETY: both point to at least ENVIRONMENT_VALUES_SIZE bytes.
        unsafe { std::ptr::copy_nonoverlapping(src, dest, ENVIRONMENT_VALUES_SIZE) };
    }
}

unsafe extern "C" fn struct_get_enum_tag_single_payload(
    _value: *const u8,
    _empty_cases: u32,
    _metadata: *const u8,
) -> u32 {
    0
}

unsafe extern "C" fn struct_store_enum_tag(
    _value: *mut u8,
    _which_case: u32,
    _empty_cases: u32,
    _metadata: *const u8,
) {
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
    initialize_with_take: struct_copy,
    assign_with_copy: struct_copy,
    assign_with_take: struct_copy,
    get_enum_tag_single_payload: struct_get_enum_tag_single_payload,
    store_enum_tag_single_payload: struct_store_enum_tag,
    size: ENVIRONMENT_VALUES_SIZE,
    stride: ENVIRONMENT_VALUES_SIZE,
    flags: 7,
    get_enum_tag: struct_get_enum_tag,
    destructive_project_enum_data: struct_project,
    destructive_inject_enum_tag: struct_inject,
};
