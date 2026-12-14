#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(clippy::unreadable_literal)]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::upper_case_acronyms)]
#![allow(clippy::uninlined_format_args)]
#![no_std]

use ::core::ptr;

/// Common error message for converting between C `size_t` and Rust `usize`;
pub const SIZE_T_ERROR: &str =
    "conversion between C type 'size_t' and Rust type 'usize' overflowed.";

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[cfg(not(feature = "bindgen"))]
include!(concat!("bindings/", bindings_env!("TARGET"), ".rs"));

#[cfg(target_pointer_width = "64")]
include!("inlines/ptr_64.rs");

#[cfg(target_pointer_width = "32")]
include!("inlines/ptr_32_nan_boxing.rs");

include!("inlines/common.rs");

#[cfg(feature = "turbo")]
pub mod turbo {
    use super::{c_char, c_int, JSRuntime};

    pub const QJS_TURBO_API_VERSION: u32 = 1;

    pub const QJS_TURBO_BACKEND_C_FALLBACK: c_int = 0;
    pub const QJS_TURBO_BACKEND_LINUX_X86_64: c_int = 1;
    pub const QJS_TURBO_BACKEND_LINUX_AARCH64: c_int = 2;
    pub const QJS_TURBO_BACKEND_MACOS_X86_64: c_int = 3;
    pub const QJS_TURBO_BACKEND_WIN_X86_64: c_int = 4;
    pub const QJS_TURBO_BACKEND_MACOS_ARM64: c_int = 5;
    pub const QJS_TURBO_BACKEND_ANDROID_ARM64: c_int = 6;
    pub const QJS_TURBO_BACKEND_WASM32_TURBO: c_int = 7;

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct QJSTurboInfo {
        pub struct_size: u32,
        pub api_version: u32,
        pub backend: c_int,
        pub backend_name: *const c_char,
        pub native_vm_compiled: u8,
        pub native_vm_active: u8,
        pub own_bytecode_tail_on: u8,
        pub property_ic_compiled: u8,
        pub property_ic_enabled: u8,
        pub hybrid_gc_compiled: u8,
        pub pregenerated_asm: u8,
        pub reserved_flags: u8,
        pub property_ic_warmup: u32,
        pub property_ic_slab_count: u32,
        pub reserved_u32: u32,
        pub property_ic_bytes: usize,
    }

    extern "C" {
        pub fn QJS_GetTurboInfo(rt: *mut JSRuntime, info: *mut QJSTurboInfo) -> c_int;
    }
}
