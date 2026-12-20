use anyhow::{Context, Result, bail};
use std::ffi::c_void;
use std::ops::{Deref, Range};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::LazyLock,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::core::w;
use windows::{
    Win32::{
        Foundation::HANDLE,
        System::{
            Console::{AllocConsole, FreeConsole, SetConsoleTitleW},
            Diagnostics::{
                Debug::{IMAGE_FILE_HEADER, IMAGE_NT_HEADERS64, IMAGE_SECTION_HEADER},
                ToolHelp::{
                    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                    Thread32Next,
                },
            },
            LibraryLoader::{GetModuleHandleA, GetModuleHandleW, GetProcAddress},
            Memory::{
                PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, VirtualProtect, VirtualProtectEx,
            },
            SystemServices::{IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_NT_SIGNATURE},
            Threading::{GetCurrentProcessId, OpenProcess, PROCESS_VM_OPERATION},
        },
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, s},
};

use crate::utils::auto_handle::AutoHandle;

pub mod module;

#[allow(dead_code)]
pub enum MsgBoxType {
    Info,
    Warning,
    Error,
}

pub fn msg_box(msg: &str, title: &str, box_type: MsgBoxType) {
    let icon = match box_type {
        MsgBoxType::Info => MB_ICONINFORMATION,
        MsgBoxType::Warning => MB_ICONWARNING,
        MsgBoxType::Error => MB_ICONERROR,
    };

    let msg_w = HSTRING::from(msg);
    let title_w = HSTRING::from(title);

    unsafe {
        MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | icon,
        );
    }
}

pub fn attach_console(title: &str) {
    let title_w = HSTRING::from(title);

    unsafe {
        let _ = AllocConsole();
        let _ = SetConsoleTitleW(PCWSTR(title_w.as_ptr()));
    }
}

pub fn detach_console() {
    let _ = unsafe { FreeConsole() };
}

pub fn is_button_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
}

pub fn get_time_date_stamp() -> Option<u32> {
    unsafe {
        let module_handle = GetModuleHandleW(PCWSTR::null()).ok()?;

        let base_address = module_handle.0 as *const u8;
        if base_address.is_null() {
            return None;
        }

        let dos_header_ptr = base_address as *const IMAGE_DOS_HEADER;
        let dos_header = std::ptr::read_unaligned(dos_header_ptr);

        if dos_header.e_magic != IMAGE_DOS_SIGNATURE {
            return None;
        }

        let nt_headers_ptr =
            base_address.offset(dos_header.e_lfanew as isize) as *const IMAGE_NT_HEADERS64;
        let nt_headers = std::ptr::read_unaligned(nt_headers_ptr);

        if nt_headers.Signature != IMAGE_NT_SIGNATURE {
            return None;
        }

        Some(nt_headers.FileHeader.TimeDateStamp)
    }
}

pub fn find_section_address_range(section_name: &str) -> Option<Range<usize>> {
    let mut target_name_bytes = [0u8; 8];
    let bytes = section_name.as_bytes();
    let len = bytes.len().min(8);
    target_name_bytes[..len].copy_from_slice(&bytes[..len]);

    unsafe {
        // Base address
        let h_module = GetModuleHandleW(PCWSTR::null()).ok()?;
        if h_module.is_invalid() {
            return None;
        }
        let base_addr = h_module.0 as *const u8;

        // DOS Header
        let dos_header = &*(base_addr as *const IMAGE_DOS_HEADER);
        if dos_header.e_magic != IMAGE_DOS_SIGNATURE {
            return None;
        }

        // NT Headers
        let nt_headers_ptr =
            base_addr.add(dos_header.e_lfanew as usize) as *const IMAGE_NT_HEADERS64;
        let nt_headers = &*nt_headers_ptr;

        if nt_headers.Signature != IMAGE_NT_SIGNATURE {
            return None;
        }

        // Section headers start
        let optional_header_offset = 4 + std::mem::size_of::<IMAGE_FILE_HEADER>();
        let section_headers_ptr = (nt_headers_ptr as *const u8)
            .add(optional_header_offset)
            .add(nt_headers.FileHeader.SizeOfOptionalHeader as usize)
            as *const IMAGE_SECTION_HEADER;

        // Convert section headers
        let num_sections = nt_headers.FileHeader.NumberOfSections as usize;
        let sections = std::slice::from_raw_parts(section_headers_ptr, num_sections);

        // Find section
        for section in sections {
            if section.Name == target_name_bytes {
                let virtual_size = section.Misc.VirtualSize as usize;

                let start_address = (base_addr as usize) + section.VirtualAddress as usize;
                let end_address = start_address + virtual_size;

                return Some(start_address..end_address);
            }
        }
    }

    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadInfo {
    pub tid: u32,
    pub owner_pid: u32,
}

/// Returns the ID of the current process.
pub fn current_process_id() -> u32 {
    unsafe { GetCurrentProcessId() }
}

/// Enumerates all threads on the system via a Toolhelp snapshot.
pub fn enum_threads() -> Result<Vec<ThreadInfo>> {
    let no_more_files = ERROR_NO_MORE_FILES.to_hresult();

    unsafe {
        let snapshot = AutoHandle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?);

        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };

        let mut threads = Vec::new();
        match Thread32First(*snapshot, &mut entry) {
            Ok(()) => loop {
                threads.push(ThreadInfo {
                    tid: entry.th32ThreadID,
                    owner_pid: entry.th32OwnerProcessID,
                });

                match Thread32Next(*snapshot, &mut entry) {
                    Ok(()) => {}
                    Err(e) if e.code() == no_more_files => break,
                    Err(e) => return Err(e.into()),
                }
            },
            Err(e) if e.code() == no_more_files => {}
            Err(e) => return Err(e.into()),
        }

        Ok(threads)
    }
}

/// Opens a new handle to the current process.
pub fn current_process_ex() -> Result<OwnedHandle> {
    unsafe {
        let process_id = GetCurrentProcessId();
        let process_handle = OpenProcess(PROCESS_VM_OPERATION, false, process_id)?;
        Ok(OwnedHandle::from_raw_handle(process_handle.0))
    }
}

/// Wrapper for VirtualProtectEx.
pub fn prot_memory_ex(
    handle: &OwnedHandle,
    address: usize,
    size: usize,
    prot: PAGE_PROTECTION_FLAGS,
) -> Result<PAGE_PROTECTION_FLAGS> {
    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    unsafe {
        VirtualProtectEx(
            HANDLE(handle.as_raw_handle() as _),
            address as *const c_void,
            size,
            prot,
            &mut old_protect,
        )?;
    }

    Ok(old_protect)
}

/// Unhooks NtProtectVirtualMemory.
/// Credits: https://github.com/yubie-re/vmp-virtualprotect-bypass
#[cfg(target_arch = "x86_64")]
pub fn unhook_prot_memory() -> Result<()> {
    unsafe {
        let ntdll = GetModuleHandleA(s!("ntdll.dll"))?;
        let nt_query_section_addr =
            GetProcAddress(ntdll, s!("NtQuerySection")).context("failed to find NtQuerySection")?;
        let nt_vp_addr = GetProcAddress(ntdll, s!("NtProtectVirtualMemory"))
            .context("failed to find NtProtectVirtualMemory")?;

        // NtProtectVirtualMemory = NtQuerySection - 1
        let syscall_id = (nt_query_section_addr as *const u8)
            .add(4)
            .read()
            .wrapping_sub(1);
        log::debug!("NtProtectVirtualMemory syscall id: {:#x}", syscall_id);

        // ntdll syscall stub layout:
        //   0: 4C 8B D1        mov r10, rcx
        //   3: B8 XX 00 00 00  mov eax, <syscall_number>
        let restore: [u8; 5] = [0x4C, 0x8B, 0xD1, 0xB8, syscall_id];
        let target = nt_vp_addr as *mut u8;

        let mut old_protect = PAGE_PROTECTION_FLAGS(0);

        VirtualProtect(
            target.cast(),
            restore.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old_protect,
        )?;

        std::ptr::copy_nonoverlapping(restore.as_ptr(), target, restore.len());

        VirtualProtect(target.cast(), restore.len(), old_protect, &mut old_protect)?;

        Ok(())
    }
}

/// Enables ANSI code support on Windows.
///
/// https://github.com/sunshowers-code/enable-ansi-support
pub fn enable_ansi_support() -> Result<(), std::io::Error> {
    use windows::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::Console::{
            CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
        },
    };

    unsafe {
        let raw_handle = CreateFileW(
            w!("CONOUT$"),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;

        let console_handle = AutoHandle(raw_handle);

        let mut console_mode = CONSOLE_MODE::default();
        GetConsoleMode(*console_handle, &mut console_mode)
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;

        // Check if VT processing is not already enabled
        if (console_mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING).0 == 0 {
            SetConsoleMode(
                *console_handle,
                console_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            )
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::GetCurrentThreadId;

    #[test]
    fn enum_threads_contains_current_thread() {
        let pid = current_process_id();
        let tid = unsafe { GetCurrentThreadId() };
        assert_ne!(pid, 0);

        let threads = enum_threads().expect("enum_threads failed");
        assert!(
            threads.iter().any(|t| t.tid == tid && t.owner_pid == pid),
            "expected current thread ({tid}) in process ({pid})"
        );
    }
}
