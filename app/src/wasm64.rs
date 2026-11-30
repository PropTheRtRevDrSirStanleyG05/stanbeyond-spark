//! Raw C-style ABI for wasm64 hosts. This is deliberately separate from
//! `web.rs`: it has no JavaScript bindings and passes all buffer addresses
//! and lengths through the 64-bit wasm64 ABI.

use crate::PlaySession;
use engine_core::Scene;
use std::ptr;

const MAX_ABI_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const MAX_ABI_TICKS: u64 = 1_000_000;
const _: [(); 8] = [(); std::mem::size_of::<usize>()];

/// ABI version for the raw wasm64 host interface.
#[unsafe(no_mangle)]
pub extern "C" fn stanbeyond_mem64_abi_version() -> u32 {
    1
}

/// Pointer and `usize` width used by this module. Returns 64 on this target.
#[unsafe(no_mangle)]
pub extern "C" fn stanbeyond_mem64_pointer_bits() -> u32 {
    usize::BITS
}

/// Allocate a zero-filled buffer in engine memory for a wasm64 host.
///
/// The host may write `len` bytes at the returned address and then pass that
/// address to an ABI function. The allocation is capped at 64 MiB. Returns
/// null for a zero or oversized request.
#[unsafe(no_mangle)]
pub extern "C" fn stanbeyond_mem64_alloc(len: usize) -> *mut u8 {
    if len == 0 || len > MAX_ABI_BUFFER_BYTES {
        return ptr::null_mut();
    }
    let bytes = vec![0u8; len].into_boxed_slice();
    Box::into_raw(bytes) as *mut u8
}

/// Free a buffer returned by `stanbeyond_mem64_alloc` or
/// `stanbeyond_mem64_step_scene_json`.
///
/// # Safety
/// `buffer` must be a non-null pointer returned by this module, and `len` must
/// be the exact length returned with that allocation. Do not free it twice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stanbeyond_mem64_free(buffer: *mut u8, len: usize) {
    if buffer.is_null() || len == 0 || len > MAX_ABI_BUFFER_BYTES {
        return;
    }
    let slice = ptr::slice_from_raw_parts_mut(buffer, len);
    // SAFETY: the caller guarantees this is the original pointer/length pair
    // for a Box<[u8]> allocated by this module.
    unsafe { drop(Box::from_raw(slice)) };
}

/// Deserialize one `engine_core::Scene`, advance fixed physics ticks, and
/// serialize the resulting scene into a newly allocated engine buffer.
///
/// The caller allocates and writes `input_ptr` with `stanbeyond_mem64_alloc`.
/// On success, `*output_ptr` and `*output_len` identify a buffer that must be
/// freed with `stanbeyond_mem64_free`. Returns 0 on success, 1 for invalid
/// pointers/lengths/tick count, 2 for invalid scene JSON, 3 for serialization
/// failure, and 4 if the serialized result exceeds the 64 MiB ABI buffer limit.
///
/// # Safety
/// `input_ptr` must point to `input_len` readable bytes; `output_ptr` and
/// `output_len` must point to writable values of their respective types. The
/// input length must be the exact length of a live allocation created by this
/// module. The caller must not alias these buffers with the output slots.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stanbeyond_mem64_step_scene_json(
    input_ptr: *const u8,
    input_len: usize,
    ticks: u64,
    output_ptr: *mut *mut u8,
    output_len: *mut usize,
) -> i32 {
    if output_ptr.is_null() || output_len.is_null() {
        return 1;
    }
    // SAFETY: both output slots were checked non-null; the caller guarantees
    // they are writable values of the declared types.
    unsafe {
        *output_ptr = ptr::null_mut();
        *output_len = 0;
    }
    if input_ptr.is_null()
        || input_len == 0
        || input_len > MAX_ABI_BUFFER_BYTES
        || ticks > MAX_ABI_TICKS
    {
        return 1;
    }

    // SAFETY: the caller promises a readable `input_len`-byte allocation.
    let input = unsafe { std::slice::from_raw_parts(input_ptr, input_len) };
    let scene: Scene = match serde_json::from_slice(input) {
        Ok(scene) => scene,
        Err(_) => return 2,
    };

    let mut session = PlaySession::new(scene);
    session.step_ticks(ticks);
    let output = match serde_json::to_vec(session.scene()) {
        Ok(output) => output,
        Err(_) => return 3,
    };
    if output.is_empty() || output.len() > MAX_ABI_BUFFER_BYTES {
        return 4;
    }

    let output = output.into_boxed_slice();
    let len = output.len();
    let buffer = Box::into_raw(output) as *mut u8;
    // SAFETY: both slots were validated non-null above; the caller guarantees
    // that they point to writable values of the declared types.
    unsafe {
        *output_ptr = buffer;
        *output_len = len;
    }
    0
}
