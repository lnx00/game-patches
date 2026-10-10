use anyhow::Result;
use std::{mem::MaybeUninit, ptr};

use windows::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS},
    Threading::GetCurrentProcess,
};

use crate::utils::auto_prot::AutoProt;

pub unsafe fn read_bytes<const N: usize>(addr: usize) -> [u8; N] {
    let ptr = addr as *const [u8; N];
    unsafe { ptr.read() }
}

pub unsafe fn read_data<T: Copy>(addr: usize) -> T {
    let ptr = addr as *const T;
    unsafe { ptr.read() }
}

pub unsafe fn borrow_bytes<'a>(addr: usize, len: usize) -> &'a [u8] {
    unsafe { std::slice::from_raw_parts(addr as *const u8, len) }
}

pub unsafe fn borrow_data<'a, T>(addr: usize) -> &'a T {
    unsafe { &*(addr as *const T) }
}

pub unsafe fn write_data<T: Copy>(addr: usize, data: &T) -> Result<usize> {
    let size = size_of::<T>();
    if size == 0 {
        return Ok(0);
    }

    unsafe {
        let _guard = AutoProt::new(addr, size, PAGE_EXECUTE_READWRITE)?;
        ptr::copy_nonoverlapping(ptr::from_ref(data).cast::<u8>(), addr as *mut u8, size);
        FlushInstructionCache(GetCurrentProcess(), Some(addr as *const _), size)?;
    }

    Ok(size)
}
