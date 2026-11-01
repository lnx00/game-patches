use std::{
    ffi::OsString,
    fmt,
    ops::Range,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        Foundation::HMODULE,
        System::{
            LibraryLoader::{GetModuleFileNameW, GetModuleHandleW},
            ProcessStatus::{GetModuleInformation, MODULEINFO},
            Threading::GetCurrentProcess,
        },
    },
    core::{HSTRING, PCWSTR},
};

#[derive(Debug)]
pub struct Module {
    pub range: Range<usize>,
    path: PathBuf,
    handle: HMODULE,
}

unsafe impl Send for Module {}
unsafe impl Sync for Module {}

impl TryFrom<HMODULE> for Module {
    type Error = ();

    fn try_from(handle: HMODULE) -> Result<Self, Self::Error> {
        let mut path_buffer = vec![0u16; 4096];
        let copied_chars = unsafe { GetModuleFileNameW(Some(handle), &mut path_buffer) };

        if copied_chars == 0 {
            return Err(());
        }

        let path = PathBuf::from(OsString::from_wide(&path_buffer[..copied_chars as usize]));

        // Module info
        let mut mod_info = MODULEINFO::default();
        let status = unsafe {
            GetModuleInformation(
                GetCurrentProcess(),
                handle,
                &mut mod_info,
                size_of::<MODULEINFO>() as u32,
            )
        };

        if status.is_err() {
            return Err(());
        }

        let base = mod_info.lpBaseOfDll as usize;
        let size = mod_info.SizeOfImage as usize;
        let range = base..(base + size);

        Ok(Self {
            range,
            path,
            handle,
        })
    }
}

impl TryFrom<&str> for Module {
    type Error = ();

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        let name_w = HSTRING::from(name);
        let handle = unsafe { GetModuleHandleW(PCWSTR(name_w.as_ptr())) }.map_err(|_| ())?;
        Module::try_from(handle)
    }
}

impl Module {
    pub fn find(name: &str) -> Result<Module, ()> {
        Self::try_from(name)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub unsafe fn handle(&self) -> HMODULE {
        self.handle
    }
}

impl fmt::Display for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Module {{ base: {:#x}, end: {:#x}, size: {:#x}, path: {:?} }}",
            self.range.start,
            self.range.end,
            self.range.len(),
            self.path
        )
    }
}
