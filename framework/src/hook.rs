use std::{
    ffi::c_void,
    mem, ptr, slice,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use iced_x86::{BlockEncoder, BlockEncoderOptions, Decoder, DecoderOptions, InstructionBlock};
use windows::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{
        MEM_COMMIT, MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
        VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
    },
    SystemInformation::{GetSystemInfo, SYSTEM_INFO},
    Threading::GetCurrentProcess,
};

use crate::{mem as fw_mem, utils::auto_prot::AutoProt};

#[cfg(target_arch = "x86_64")]
const BITNESS: u32 = 64;
#[cfg(target_arch = "x86")]
const BITNESS: u32 = 32;

const NEAR_JMP_SIZE: usize = 5;
#[cfg(target_arch = "x86_64")]
const FAR_JMP_SIZE: usize = 14;
const MAX_INSTRUCTION_LEN: usize = 15;
// Stay 64 KiB inside the signed 32-bit range so offsets within a page never overflow rel32.
#[cfg(target_arch = "x86_64")]
const MAX_REL32_SEARCH: usize = 0x7FFF_0000;
const TRAMPOLINE_ALLOC_SIZE: usize = 4096;

/// Owned executable memory page(s) allocated for a hook trampoline and optional relay stub.
struct TrampolineAlloc {
    addr: usize,
    size: usize,
}

impl TrampolineAlloc {
    #[cfg(target_arch = "x86_64")]
    fn alloc_near(target: usize, size: usize) -> Option<Self> {
        let granularity = allocation_granularity();
        let min_addr = target.saturating_sub(MAX_REL32_SEARCH);
        let max_addr = target.saturating_add(MAX_REL32_SEARCH);

        // Search outward from `target` so RIP-relative displacements stay as small as possible.
        if let Some(alloc) = Self::find_free_region(target, max_addr, size, granularity, true) {
            return Some(alloc);
        }
        Self::find_free_region(min_addr, target, size, granularity, false)
    }

    #[cfg(target_arch = "x86_64")]
    fn find_free_region(
        range_start: usize,
        range_end: usize,
        size: usize,
        granularity: usize,
        forward: bool,
    ) -> Option<Self> {
        if range_start >= range_end {
            return None;
        }

        let mut cursor = if forward { range_start } else { range_end - 1 };

        while cursor >= range_start && cursor < range_end {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let queried = unsafe {
                VirtualQuery(
                    Some(ptr::with_exposed_provenance(cursor)),
                    &mut mbi,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if queried == 0 {
                break;
            }

            let region_start = mbi.BaseAddress as usize;
            let region_end = region_start.saturating_add(mbi.RegionSize);
            if region_end <= region_start {
                break;
            }

            if mbi.State == MEM_FREE {
                let candidate = if forward {
                    let start = align_up(region_start.max(range_start), granularity)?;
                    let end = start.checked_add(size)?;
                    (end <= region_end.min(range_end)).then_some(start)
                } else {
                    let upper = region_end.min(range_end).checked_sub(size)?;
                    let start = align_down(upper, granularity);
                    (start >= region_start.max(range_start)).then_some(start)
                };

                if let Some(addr) = candidate {
                    let ptr = unsafe {
                        VirtualAlloc(
                            Some(ptr::with_exposed_provenance(addr)),
                            size,
                            MEM_COMMIT | MEM_RESERVE,
                            PAGE_READWRITE,
                        )
                    };
                    if !ptr.is_null() {
                        return Some(Self {
                            addr: ptr.expose_provenance(),
                            size,
                        });
                    }
                }
            }

            if forward {
                if region_end <= cursor {
                    break;
                }
                cursor = region_end;
            } else {
                if region_start <= range_start || region_start == 0 {
                    break;
                }
                cursor = region_start - 1;
            }
        }

        None
    }

    fn alloc_any(size: usize) -> Result<Self> {
        let ptr = unsafe { VirtualAlloc(None, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        ensure!(!ptr.is_null(), "VirtualAlloc failed for hook trampoline");

        Ok(Self {
            addr: ptr.expose_provenance(),
            size,
        })
    }

    fn finalize_executable(&self, code: &[u8]) -> Result<()> {
        ensure!(
            code.len() <= self.size,
            "trampoline code ({} bytes) exceeds allocation ({} bytes)",
            code.len(),
            self.size
        );

        unsafe {
            fw_mem::write_bytes(self.addr, code);

            let mut old_prot = PAGE_PROTECTION_FLAGS::default();
            VirtualProtect(
                ptr::with_exposed_provenance_mut::<c_void>(self.addr),
                self.size,
                PAGE_EXECUTE_READ,
                &mut old_prot,
            )
            .context("failed to mark trampoline executable")?;

            FlushInstructionCache(
                GetCurrentProcess(),
                Some(ptr::with_exposed_provenance(self.addr)),
                code.len(),
            )
            .context("failed to flush trampoline instruction cache")?;
        }

        Ok(())
    }
}

impl Drop for TrampolineAlloc {
    fn drop(&mut self) {
        if self.addr != 0 {
            unsafe {
                let _ = VirtualFree(
                    ptr::with_exposed_provenance_mut::<c_void>(self.addr),
                    0,
                    MEM_RELEASE,
                );
            }
        }
    }
}

/// Inline function hook backed by `iced-x86` decoding and `BlockEncoder` relocation.
///
/// The trampoline is prepared before the target function is patched, so callers can
/// store `trampoline()` (e.g. in a `OnceLock`) before calling `enable()` to avoid any
/// race window between patching and initializing the original function pointer.
pub struct InlineHook {
    target: usize,
    original_bytes: Vec<u8>,
    patch_bytes: Vec<u8>,
    trampoline: TrampolineAlloc,
    enabled: bool,
}

impl InlineHook {
    /// Prepares a hook from `target` to `detour` without modifying `target` yet.
    ///
    /// # Safety
    /// `target` must point to valid, executable code at a function entry boundary, and
    /// `detour` must be a valid callable function matching `target`'s ABI and signature.
    pub unsafe fn new(target: usize, detour: usize) -> Result<Self> {
        ensure!(target != 0, "hook target address is null");
        ensure!(detour != 0, "hook detour address is null");
        ensure!(target != detour, "hook target and detour must differ");

        #[cfg(target_arch = "x86_64")]
        let (trampoline, min_patch_size, use_far_patch) =
            if let Some(alloc) = TrampolineAlloc::alloc_near(target, TRAMPOLINE_ALLOC_SIZE) {
                (alloc, NEAR_JMP_SIZE, false)
            } else {
                let alloc = TrampolineAlloc::alloc_any(TRAMPOLINE_ALLOC_SIZE)?;
                let needs_far = !is_rel32_reachable(target.wrapping_add(NEAR_JMP_SIZE), detour);
                (
                    alloc,
                    if needs_far {
                        FAR_JMP_SIZE
                    } else {
                        NEAR_JMP_SIZE
                    },
                    needs_far,
                )
            };

        #[cfg(target_arch = "x86")]
        let (trampoline, min_patch_size, use_far_patch) = {
            let alloc = TrampolineAlloc::alloc_any(TRAMPOLINE_ALLOC_SIZE)?;
            (alloc, NEAR_JMP_SIZE, false)
        };

        let max_decode_len = min_patch_size + MAX_INSTRUCTION_LEN;
        let code_bytes = read_readable_bytes(target, max_decode_len)?;
        let (stolen, stolen_len) = decode_prologue(target, &code_bytes, min_patch_size)?;
        let original_bytes = code_bytes[..stolen_len].to_vec();

        // Relocate stolen prologue instructions to execute from the trampoline address.
        let block = InstructionBlock::new(&stolen, trampoline.addr as u64);
        let mut tramp_code = BlockEncoder::encode(BITNESS, block, BlockEncoderOptions::NONE)
            .context("failed to relocate stolen prologue instructions")?
            .code_buffer;

        // Append jump back to the remainder of the original function.
        let resume_addr = target
            .checked_add(stolen_len)
            .context("resume address overflow")?;
        let jump_back_addr = trampoline.addr + tramp_code.len();
        append_jump(&mut tramp_code, jump_back_addr, resume_addr);

        // On x86_64, route out-of-range detours through a relay stub in the near trampoline.
        let patch_bytes = {
            #[cfg(target_arch = "x86_64")]
            {
                if use_far_patch {
                    let mut patch = vec![0x90u8; stolen_len];
                    let jmp = encode_jmp_far(detour);
                    patch[..jmp.len()].copy_from_slice(&jmp);
                    patch
                } else if is_rel32_reachable(target + NEAR_JMP_SIZE, detour) {
                    let mut patch = vec![0x90u8; stolen_len];
                    let jmp = encode_jmp_near(target, detour)?;
                    patch[..jmp.len()].copy_from_slice(&jmp);
                    patch
                } else {
                    let relay_addr = trampoline.addr + tramp_code.len();
                    tramp_code.extend_from_slice(&encode_jmp_far(detour));

                    let mut patch = vec![0x90u8; stolen_len];
                    let jmp = encode_jmp_near(target, relay_addr)?;
                    patch[..jmp.len()].copy_from_slice(&jmp);
                    patch
                }
            }

            #[cfg(target_arch = "x86")]
            {
                let _ = use_far_patch;
                let mut patch = vec![0x90u8; stolen_len];
                let jmp = encode_jmp_near(target, detour)?;
                patch[..jmp.len()].copy_from_slice(&jmp);
                patch
            }
        };

        trampoline.finalize_executable(&tramp_code)?;

        Ok(Self {
            target,
            original_bytes,
            patch_bytes,
            trampoline,
            enabled: false,
        })
    }

    /// Prepares and immediately enables a hook from `target` to `detour`.
    ///
    /// Prefer `new()` followed by `trampoline()` and `enable()` when the detour reads
    /// the original function pointer from shared state.
    ///
    /// # Safety
    /// Same requirements as `InlineHook::new`.
    pub unsafe fn install(target: usize, detour: usize) -> Result<Self> {
        let mut hook = unsafe { Self::new(target, detour)? };
        unsafe { hook.enable()? };
        Ok(hook)
    }

    /// Returns the raw address of the relocated trampoline callable.
    pub fn trampoline_addr(&self) -> usize {
        self.trampoline.addr
    }

    /// Casts the trampoline address to a callable function pointer type `T`.
    ///
    /// # Safety
    /// `T` must be a function pointer matching the exact ABI and signature of `target`,
    /// and the caller must not invoke it after this `InlineHook` is dropped.
    pub unsafe fn trampoline<T>(&self) -> T {
        assert_eq!(
            size_of::<T>(),
            size_of::<usize>(),
            "trampoline type must be pointer-sized"
        );
        unsafe { mem::transmute_copy(&self.trampoline.addr) }
    }

    pub fn target(&self) -> usize {
        self.target
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Patches the target function to jump to the detour. Idempotent.
    ///
    /// # Safety
    /// The caller must ensure the target address is still valid code and no thread is
    /// concurrently executing bytes being overwritten non-atomically.
    pub unsafe fn enable(&mut self) -> Result<()> {
        if self.enabled {
            return Ok(());
        }

        unsafe { write_code_bytes(self.target, &self.patch_bytes)? };
        self.enabled = true;
        Ok(())
    }

    /// Restores the original prologue bytes without freeing the trampoline. Idempotent.
    ///
    /// Keeping the trampoline alive allows re-enabling later and avoids use-after-free
    /// if another thread is currently returning through the original function pointer.
    ///
    /// # Safety
    /// The caller must ensure the target address is still valid code.
    pub unsafe fn disable(&mut self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }

        unsafe { write_code_bytes(self.target, &self.original_bytes)? };
        self.enabled = false;
        Ok(())
    }
}

impl Drop for InlineHook {
    fn drop(&mut self) {
        if self.enabled {
            let _ = unsafe { self.disable() };
        }
    }
}

fn decode_prologue(
    target: usize,
    bytes: &[u8],
    min_patch_size: usize,
) -> Result<(Vec<iced_x86::Instruction>, usize)> {
    let mut decoder = Decoder::with_ip(BITNESS, bytes, target as u64, DecoderOptions::NONE);
    let mut instructions = Vec::new();
    let mut total_len = 0;

    while total_len < min_patch_size {
        if !decoder.can_decode() {
            bail!(
                "insufficient bytes at {:#x} (decoded {total_len}, need at least {min_patch_size})",
                target
            );
        }

        let inst = decoder.decode();
        if inst.is_invalid() {
            bail!(
                "invalid instruction at {:#x} while decoding hook prologue",
                inst.ip()
            );
        }

        total_len += inst.len();
        instructions.push(inst);
    }

    Ok((instructions, total_len))
}

fn append_jump(buf: &mut Vec<u8>, from: usize, to: usize) {
    if let Ok(jmp) = encode_jmp_near(from, to) {
        buf.extend_from_slice(&jmp);
    } else {
        #[cfg(target_arch = "x86_64")]
        buf.extend_from_slice(&encode_jmp_far(to));
        #[cfg(target_arch = "x86")]
        unreachable!("32-bit addresses are always rel32-reachable");
    }
}

#[cfg(target_arch = "x86_64")]
fn is_rel32_reachable(from_next_ip: usize, to: usize) -> bool {
    let delta = (to as i128) - (from_next_ip as i128);
    i32::try_from(delta).is_ok()
}

fn encode_jmp_near(from: usize, to: usize) -> Result<[u8; NEAR_JMP_SIZE]> {
    let next_ip = from.wrapping_add(NEAR_JMP_SIZE);
    let delta = (to as i128) - (next_ip as i128);
    let rel32 = i32::try_from(delta).context("target is out of rel32 jump range")?;

    let mut patch = [0u8; NEAR_JMP_SIZE];
    patch[0] = 0xE9;
    patch[1..5].copy_from_slice(&rel32.to_le_bytes());
    Ok(patch)
}

#[cfg(target_arch = "x86_64")]
fn encode_jmp_far(dest: usize) -> [u8; FAR_JMP_SIZE] {
    let mut patch = [0u8; FAR_JMP_SIZE];
    patch[0..6].copy_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]);
    patch[6..14].copy_from_slice(&(dest as u64).to_le_bytes());
    patch
}

fn is_readable_region(mbi: &MEMORY_BASIC_INFORMATION) -> bool {
    const READABLE_FLAGS: u32 = PAGE_READONLY.0
        | PAGE_READWRITE.0
        | PAGE_WRITECOPY.0
        | PAGE_EXECUTE_READ.0
        | PAGE_EXECUTE_READWRITE.0
        | PAGE_EXECUTE_WRITECOPY.0;

    mbi.State == MEM_COMMIT
        && (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)).0 == 0
        && (mbi.Protect.0 & READABLE_FLAGS) != 0
}

fn read_readable_bytes(addr: usize, max_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(max_len);
    let mut cursor = addr;

    while out.len() < max_len {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = unsafe {
            VirtualQuery(
                Some(ptr::with_exposed_provenance(cursor)),
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 || !is_readable_region(&mbi) {
            break;
        }

        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cursor {
            break;
        }

        let take = (region_end - cursor).min(max_len - out.len());
        let src =
            unsafe { slice::from_raw_parts(ptr::with_exposed_provenance::<u8>(cursor), take) };
        out.extend_from_slice(src);
        cursor += take;
    }

    ensure!(!out.is_empty(), "memory at {:#x} is not readable", addr);
    Ok(out)
}

unsafe fn write_code_bytes(addr: usize, bytes: &[u8]) -> Result<()> {
    let size = bytes.len();
    if size == 0 {
        return Ok(());
    }

    unsafe {
        let _guard = AutoProt::new(addr, size, PAGE_EXECUTE_READWRITE)?;

        // Update 8-byte aligned patches up to 8 bytes atomically so live readers never see a torn jmp.
        #[cfg(target_has_atomic = "64")]
        if size <= size_of::<u64>() && addr.is_multiple_of(align_of::<u64>()) {
            let slot = &*ptr::with_exposed_provenance::<AtomicU64>(addr);
            let mut current = slot.load(Ordering::Relaxed);
            loop {
                let mut next = current.to_ne_bytes();
                next[..size].copy_from_slice(bytes);
                match slot.compare_exchange_weak(
                    current,
                    u64::from_ne_bytes(next),
                    Ordering::Release,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(observed) => current = observed,
                }
            }
        } else {
            fw_mem::write_bytes(addr, bytes);
        }

        #[cfg(not(target_has_atomic = "64"))]
        fw_mem::write_bytes(addr, bytes);

        FlushInstructionCache(
            GetCurrentProcess(),
            Some(ptr::with_exposed_provenance(addr)),
            size,
        )
        .context("failed to flush instruction cache")?;
    }

    Ok(())
}

#[cfg(target_arch = "x86_64")]
fn allocation_granularity() -> usize {
    static GRANULARITY: OnceLock<usize> = OnceLock::new();
    *GRANULARITY.get_or_init(|| {
        let mut info = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut info) };
        (info.dwAllocationGranularity as usize).max(4096)
    })
}

#[cfg(target_arch = "x86_64")]
fn align_up(value: usize, align: usize) -> Option<usize> {
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

#[cfg(target_arch = "x86_64")]
fn align_down(value: usize, align: usize) -> usize {
    value - (value % align)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI32;

    struct CodePage {
        ptr: *mut u8,
    }

    impl CodePage {
        fn new(code: &[u8]) -> Self {
            const PAGE_SIZE: usize = 4096;
            let len = code.len().max(1).div_ceil(PAGE_SIZE) * PAGE_SIZE;
            let ptr = unsafe {
                VirtualAlloc(None, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>()
            };
            assert!(!ptr.is_null(), "VirtualAlloc failed");

            unsafe {
                ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
                let mut old = PAGE_PROTECTION_FLAGS::default();
                VirtualProtect(ptr.cast::<c_void>(), len, PAGE_EXECUTE_READ, &mut old)
                    .expect("VirtualProtect failed");
                FlushInstructionCache(GetCurrentProcess(), Some(ptr.cast::<c_void>()), code.len())
                    .expect("FlushInstructionCache failed");
            }

            Self { ptr }
        }

        fn addr(&self) -> usize {
            self.ptr.expose_provenance()
        }
    }

    impl Drop for CodePage {
        fn drop(&mut self) {
            unsafe {
                let _ = VirtualFree(self.ptr.cast::<c_void>(), 0, MEM_RELEASE);
            }
        }
    }

    #[inline(never)]
    extern "C" fn add_two(a: i32, b: i32) -> i32 {
        a + b
    }

    static ORIG_ADD: OnceLock<extern "C" fn(i32, i32) -> i32> = OnceLock::new();
    static CALL_COUNT: AtomicI32 = AtomicI32::new(0);

    extern "C" fn hk_add(a: i32, b: i32) -> i32 {
        CALL_COUNT.fetch_add(1, Ordering::Relaxed);
        ORIG_ADD.get().unwrap()(a, b) + 100
    }

    #[test]
    fn hook_enable_disable_reenable_and_drop() {
        CALL_COUNT.store(0, Ordering::Relaxed);
        let target = add_two as *const () as usize;
        let detour = hk_add as *const () as usize;

        assert_eq!(add_two(3, 4), 7);

        let mut hook = unsafe { InlineHook::new(target, detour) }.expect("InlineHook::new failed");
        let _ = ORIG_ADD.set(unsafe { hook.trampoline::<extern "C" fn(i32, i32) -> i32>() });

        unsafe { hook.enable() }.expect("enable failed");
        assert!(hook.is_enabled());
        assert_eq!(add_two(3, 4), 107);
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), 1);

        // Idempotent enable.
        unsafe { hook.enable() }.expect("second enable failed");
        assert_eq!(add_two(10, 5), 115);

        unsafe { hook.disable() }.expect("disable failed");
        assert!(!hook.is_enabled());
        assert_eq!(add_two(3, 4), 7);
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), 2);

        // Idempotent disable.
        unsafe { hook.disable() }.expect("second disable failed");

        unsafe { hook.enable() }.expect("re-enable failed");
        assert_eq!(add_two(2, 3), 105);

        drop(hook);
        assert_eq!(add_two(3, 4), 7);
    }

    #[test]
    fn hook_rejects_invalid_addresses() {
        assert!(unsafe { InlineHook::new(0, 0x1000) }.is_err());
        assert!(unsafe { InlineHook::new(0x1000, 0) }.is_err());
        assert!(unsafe { InlineHook::new(0x1000, 0x1000) }.is_err());
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn hook_relocates_rip_relative_prologue() {
        // Code layout:
        //   0x00: 8B 05 <rel32 to 0x10>   mov eax, [rip + disp32]
        //   0x06: 83 C0 01                add eax, 1
        //   0x09: C3                      ret
        //   0x10: 2A 00 00 00             dd 42
        let mut code = vec![0x90u8; 0x20];
        code[0..6].copy_from_slice(&[0x8B, 0x05, 0x0A, 0x00, 0x00, 0x00]);
        code[6..9].copy_from_slice(&[0x83, 0xC0, 0x01]);
        code[9] = 0xC3;
        code[0x10..0x14].copy_from_slice(&42i32.to_le_bytes());

        let page = CodePage::new(&code);
        let target_fn: extern "C" fn() -> i32 = unsafe { mem::transmute(page.addr()) };
        assert_eq!(target_fn(), 43);

        static ORIG_RIP_FN: OnceLock<extern "C" fn() -> i32> = OnceLock::new();
        extern "C" fn hk_rip_fn() -> i32 {
            ORIG_RIP_FN.get().unwrap()() * 2
        }

        let mut hook =
            unsafe { InlineHook::new(page.addr(), hk_rip_fn as *const () as usize) }.unwrap();
        let _ = ORIG_RIP_FN.set(unsafe { hook.trampoline::<extern "C" fn() -> i32>() });
        unsafe { hook.enable() }.unwrap();

        assert_eq!(target_fn(), 86);

        drop(hook);
        assert_eq!(target_fn(), 43);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn hook_relocates_iat_style_jmp_thunk() {
        // Simulates a Windows API thunk: jmp qword ptr [rip + 0x0A]; ptr at offset 0x10.
        extern "C" fn real_target() -> i32 {
            77
        }

        let mut code = vec![0x90u8; 0x20];
        code[0..6].copy_from_slice(&[0xFF, 0x25, 0x0A, 0x00, 0x00, 0x00]);
        code[0x10..0x18].copy_from_slice(&(real_target as *const () as u64).to_le_bytes());

        let page = CodePage::new(&code);
        let thunk_fn: extern "C" fn() -> i32 = unsafe { mem::transmute(page.addr()) };
        assert_eq!(thunk_fn(), 77);

        static ORIG_THUNK: OnceLock<extern "C" fn() -> i32> = OnceLock::new();
        extern "C" fn hk_thunk() -> i32 {
            ORIG_THUNK.get().unwrap()() + 10
        }

        let mut hook =
            unsafe { InlineHook::new(page.addr(), hk_thunk as *const () as usize) }.unwrap();
        let _ = ORIG_THUNK.set(unsafe { hook.trampoline::<extern "C" fn() -> i32>() });
        unsafe { hook.enable() }.unwrap();

        assert_eq!(thunk_fn(), 87);

        drop(hook);
        assert_eq!(thunk_fn(), 77);
    }

    #[test]
    fn hook_relocates_relative_call() {
        // Helper at 0x20: mov eax, 10; ret
        // Target at 0x00:
        //   0x00: E8 1B 00 00 00   call +0x1B (0x20)
        //   0x05: 85 C0            test eax, eax
        //   0x07: 74 03            jz +3 (0x0C)
        //   0x09: 83 C0 05         add eax, 5
        //   0x0C: C3               ret
        let mut code = vec![0x90u8; 0x40];
        code[0..5].copy_from_slice(&[0xE8, 0x1B, 0x00, 0x00, 0x00]);
        code[5..7].copy_from_slice(&[0x85, 0xC0]);
        code[7..9].copy_from_slice(&[0x74, 0x03]);
        code[9..12].copy_from_slice(&[0x83, 0xC0, 0x05]);
        code[12] = 0xC3;
        code[0x20..0x26].copy_from_slice(&[0xB8, 0x0A, 0x00, 0x00, 0x00, 0xC3]);

        let page = CodePage::new(&code);
        let target_fn: extern "C" fn() -> i32 = unsafe { mem::transmute(page.addr()) };
        assert_eq!(target_fn(), 15);

        static ORIG_CALL_FN: OnceLock<extern "C" fn() -> i32> = OnceLock::new();
        extern "C" fn hk_call_fn() -> i32 {
            ORIG_CALL_FN.get().unwrap()() + 1
        }

        let mut hook =
            unsafe { InlineHook::new(page.addr(), hk_call_fn as *const () as usize) }.unwrap();
        let _ = ORIG_CALL_FN.set(unsafe { hook.trampoline::<extern "C" fn() -> i32>() });
        unsafe { hook.enable() }.unwrap();

        assert_eq!(target_fn(), 16);

        drop(hook);
        assert_eq!(target_fn(), 15);
    }

    #[test]
    fn hook_relocates_short_branch_across_boundary() {
        // Target at 0x00:
        //   0x00: 31 C0            xor eax, eax
        //   0x02: 85 C0            test eax, eax
        //   0x04: 74 05            jz +5 (0x0B)    <- crosses 5-byte cutoff, must be widened/relocated
        //   0x06: B8 01 00 00 00   mov eax, 1
        //   0x0B: B8 2A 00 00 00   mov eax, 42
        //   0x10: C3               ret
        let mut code = vec![0x90u8; 0x20];
        code[0..2].copy_from_slice(&[0x31, 0xC0]);
        code[2..4].copy_from_slice(&[0x85, 0xC0]);
        code[4..6].copy_from_slice(&[0x74, 0x05]);
        code[6..11].copy_from_slice(&[0xB8, 0x01, 0x00, 0x00, 0x00]);
        code[11..16].copy_from_slice(&[0xB8, 0x2A, 0x00, 0x00, 0x00]);
        code[16] = 0xC3;

        let page = CodePage::new(&code);
        let target_fn: extern "C" fn() -> i32 = unsafe { mem::transmute(page.addr()) };
        assert_eq!(target_fn(), 42);

        static ORIG_BRANCH_FN: OnceLock<extern "C" fn() -> i32> = OnceLock::new();
        extern "C" fn hk_branch_fn() -> i32 {
            ORIG_BRANCH_FN.get().unwrap()() + 8
        }

        let mut hook =
            unsafe { InlineHook::new(page.addr(), hk_branch_fn as *const () as usize) }.unwrap();
        let _ = ORIG_BRANCH_FN.set(unsafe { hook.trampoline::<extern "C" fn() -> i32>() });
        unsafe { hook.enable() }.unwrap();

        assert_eq!(target_fn(), 50);

        drop(hook);
        assert_eq!(target_fn(), 42);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn hook_rejects_invalid_opcode() {
        // 0x06 is invalid in 64-bit mode (PUSH ES).
        let code = [0x06u8, 0x06, 0x06, 0x06, 0x06, 0x06, 0xC3];
        let page = CodePage::new(&code);
        assert!(unsafe { InlineHook::new(page.addr(), hk_add as *const () as usize) }.is_err());
    }
}
