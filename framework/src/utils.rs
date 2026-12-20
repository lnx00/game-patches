pub mod auto_handle;
pub mod auto_prot;
pub mod byte_patch;
pub mod lazy;
pub mod pattern;
pub mod platform;

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use iced_x86::{Decoder, DecoderOptions, OpKind};
use windows::Win32::System::Memory::PAGE_EXECUTE_READWRITE;

use crate::mem;

/// Replaces the given bytes.
/// Uses VirtualProtectEx on an new unrestricted handle to bypass some anti-tamper checks.
// pub fn patch_bytes_ex(address: usize, bytes: &[u8]) -> Result<()> {
//     unsafe {
//         let me = platform::current_process_ex()?;

//         // Unprotect
//         let old_protect =
//             platform::prot_memory_ex(&me, address, bytes.len(), PAGE_EXECUTE_READWRITE)?;

//         // Write
//         mem::write_memory(address, bytes);

//         // Restore
//         platform::prot_memory_ex(&me, address, bytes.len(), old_protect)?;
//     }

//     Ok(())
// }

pub unsafe fn disassemble(address: usize) -> Option<iced_x86::Instruction> {
    const MAX_INSTRUCTION_LEN: usize = 15;

    let buffer: [u8; MAX_INSTRUCTION_LEN] = unsafe { mem::read_memory(address) };

    let mut decoder = Decoder::with_ip(64, &buffer, address as u64, DecoderOptions::NONE);
    let instruction = decoder.decode();

    if instruction.is_invalid() {
        None
    } else {
        Some(instruction)
    }
}

/// Resolves the relative target and returns the absolute address
/*pub fn resolve_relative_target(inst: &iced_x86::Instruction) -> Option<usize> {
    if inst.is_ip_rel_memory_operand() {
        return Some(inst.ip_rel_memory_address() as usize);
    }

    match inst.op0_kind() {
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64 => {
            Some(inst.near_branch_target() as usize)
        }
        _ => None,
    }
}*/

pub fn resolve_jmp_target(inst: &iced_x86::Instruction) -> Option<usize> {
    match inst.op0_kind() {
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64 => {
            Some(inst.near_branch_target() as usize)
        }
        _ => None,
    }
}

/// Returns the rel32 target for jmp
//#[cfg(target_arch = "x86")]
pub fn get_jump_rel32(source_addr: usize, dest_addr: usize) -> i32 {
    (dest_addr as isize - (source_addr as isize + 0x5)) as i32
}

/// Creates jmp istruction and fills the rest with NOPs
pub fn create_jmp_patch_near<const N: usize>(source_addr: usize, dest_addr: usize) -> [u8; N] {
    const { assert!(N >= 5, "buffer too small for jmp patch") };

    let mut patch = [0x90; N];
    patch[0] = 0xE9; // jmp

    // Relative jump target
    let rel32 = get_jump_rel32(source_addr, dest_addr).to_le_bytes();
    patch[1..5].copy_from_slice(&rel32);

    patch
}

// TODO: Merge this into one function
pub fn create_jmp_patch_far<const N: usize>(dest_addr: usize) -> [u8; N] {
    const { assert!(N >= 14, "buffer too small for jmp patch") };

    let mut patch = [0x90; N];
    patch[0..6].copy_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]); // jmp qword ptr [rip + 0]

    // Relative jump target
    let dest64 = (dest_addr as u64).to_le_bytes();
    patch[6..14].copy_from_slice(&dest64);

    patch
}

/// Verbose version comparison
pub fn check_game_version(expected: &[u32]) -> Result<u32> {
    if let Some(current_timestamp) = platform::get_time_date_stamp() {
        if !expected.contains(&current_timestamp) {
            bail!(
                "timestamp mismatch (got {:#X}, expected one of {:x?})",
                current_timestamp,
                expected
            );
        }

        return Ok(current_timestamp);
    }

    bail!("failed to retrieve timestamp")
}

/// Wait for a boolean to become true
pub fn wait_until_true<F>(timeout: Duration, interval: Duration, mut cond: F) -> Result<()>
where
    F: FnMut() -> bool,
{
    let start = Instant::now();

    while start.elapsed() < timeout {
        if cond() {
            return Ok(());
        }

        thread::sleep(interval);
    }

    bail!("timeout")
}
