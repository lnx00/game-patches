use anyhow::Result;
use std::{mem::MaybeUninit, ptr};

use windows::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS},
    Threading::GetCurrentProcess,
};

use crate::utils::auto_prot::AutoProt;

pub unsafe fn read_memory<T: Copy>(addr: usize) -> T {
    unsafe { ptr::with_exposed_provenance::<T>(addr).read_unaligned() }
}

pub unsafe fn write_memory<T: Copy>(addr: usize, val: T) {
    unsafe {
        ptr::with_exposed_provenance_mut::<T>(addr).write_unaligned(val);
    }
}

pub unsafe fn write_bytes(addr: usize, bytes: &[u8]) {
    let size = bytes.len();
    if size == 0 {
        return;
    }

    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            ptr::with_exposed_provenance_mut::<u8>(addr),
            size,
        );
    }
}

pub unsafe fn borrow_memory<'a, T>(addr: usize) -> Option<&'a T> {
    let ptr = ptr::with_exposed_provenance::<T>(addr);

    if !ptr.is_aligned() {
        return None;
    }

    unsafe { ptr.as_ref() }
}

pub unsafe fn borrow_memory_mut<'a, T>(addr: usize) -> Option<&'a mut T> {
    let ptr = ptr::with_exposed_provenance_mut::<T>(addr);

    if !ptr.is_aligned() {
        return None;
    }

    unsafe { ptr.as_mut() }
}

pub unsafe fn patch_bytes(addr: usize, bytes: &[u8]) -> Result<usize> {
    let size = bytes.len();
    if size == 0 {
        return Ok(0);
    }

    unsafe {
        let _guard = AutoProt::new(addr, size, PAGE_EXECUTE_READWRITE)?;
        write_bytes(addr, bytes);
        FlushInstructionCache(
            GetCurrentProcess(),
            Some(ptr::with_exposed_provenance(addr)),
            size,
        )?;
    }

    Ok(size)
}
