use anyhow::Result;
use std::ffi::c_void;

use windows::Win32::{
    Foundation::HANDLE,
    System::Memory::{PAGE_PROTECTION_FLAGS, VirtualProtect, VirtualProtectEx},
};

pub struct AutoProt {
    address: usize,
    size: usize,
    old_prot: PAGE_PROTECTION_FLAGS,
}

impl AutoProt {
    pub unsafe fn new(
        address: usize,
        size: usize,
        new_prot: PAGE_PROTECTION_FLAGS,
    ) -> Result<Self> {
        let mut old_prot = PAGE_PROTECTION_FLAGS::default();
        unsafe { VirtualProtect(address as *mut c_void, size, new_prot, &mut old_prot)? }

        Ok(Self {
            address,
            size,
            old_prot,
        })
    }
}

impl Drop for AutoProt {
    fn drop(&mut self) {
        let mut dummy = PAGE_PROTECTION_FLAGS::default();
        unsafe {
            let _ = VirtualProtect(
                self.address as *mut c_void,
                self.size,
                self.old_prot,
                &mut dummy,
            );
        }
    }
}
