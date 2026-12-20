use anyhow::{Result, bail};
use std::{ops::Range, ptr, slice};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualQuery,
};

/// Scans committed, readable memory regions in `range` for an IDA-style byte pattern.
pub fn scan(range: Range<usize>, signature: &str) -> Result<Option<usize>> {
    let pattern = parse_pattern(signature)?;
    Ok(scan_range(range, &pattern))
}

fn parse_pattern(pattern: &str) -> Result<Vec<Option<u8>>> {
    let parsed: Vec<Option<u8>> = pattern
        .split_ascii_whitespace()
        .map(|token| match token {
            "?" | "??" => Ok(None),
            _ if token.len() == 2 && token.bytes().all(|b| b.is_ascii_hexdigit()) => {
                u8::from_str_radix(token, 16).map(Some).map_err(Into::into)
            }
            _ => bail!("invalid signature token '{token}'"),
        })
        .collect::<Result<_>>()?;

    if parsed.is_empty() {
        bail!("empty signature pattern");
    }

    Ok(parsed)
}

fn find_pattern(haystack: &[u8], pattern: &[Option<u8>]) -> Option<usize> {
    if pattern.is_empty() || haystack.len() < pattern.len() {
        return None;
    }

    let Some((anchor_offset, anchor_byte)) = pattern
        .iter()
        .enumerate()
        .find_map(|(i, b)| b.map(|byte| (i, byte)))
    else {
        return Some(0);
    };

    let max_start = haystack.len() - pattern.len();
    let mut start = 0;

    while start <= max_start {
        let rel = haystack[start + anchor_offset..=max_start + anchor_offset]
            .iter()
            .position(|&b| b == anchor_byte)?;
        let candidate = start + rel;

        let matches = haystack[candidate..candidate + pattern.len()]
            .iter()
            .zip(pattern)
            .all(|(&byte, expected)| expected.is_none_or(|pat| byte == pat));

        if matches {
            return Some(candidate);
        }

        start = candidate + 1;
    }

    None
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

fn scan_range(range: Range<usize>, pattern: &[Option<u8>]) -> Option<usize> {
    if pattern.is_empty() || range.is_empty() {
        return None;
    }

    let scan_chunk = |chunk: Range<usize>| -> Option<usize> {
        if chunk.start == 0 || chunk.len() < pattern.len() {
            return None;
        }

        // SAFETY: `chunk` only spans committed, readable memory reported by `VirtualQuery`.
        let ptr = ptr::with_exposed_provenance::<u8>(chunk.start);
        let bytes = unsafe { slice::from_raw_parts(ptr, chunk.len()) };
        find_pattern(bytes, pattern).map(|offset| chunk.start + offset)
    };

    let mut cursor = range.start;
    let mut pending: Option<Range<usize>> = None;

    while cursor < range.end {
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

        let region_end = (mbi.BaseAddress as usize)
            .saturating_add(mbi.RegionSize)
            .min(range.end);

        if region_end <= cursor {
            break;
        }

        if is_readable_region(&mbi) {
            match &mut pending {
                Some(run) => run.end = region_end,
                None => pending = Some(cursor..region_end),
            }
        } else if let Some(addr) = pending.take().and_then(scan_chunk) {
            return Some(addr);
        }

        cursor = region_end;
    }

    pending.and_then(scan_chunk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::System::Memory::{
        MEM_RELEASE, MEM_RESERVE, PAGE_PROTECTION_FLAGS, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    struct TestPages {
        ptr: *mut u8,
        len: usize,
    }

    impl TestPages {
        fn new(page_count: usize) -> Self {
            const PAGE_SIZE: usize = 4096;
            let len = page_count * PAGE_SIZE;
            let ptr = unsafe {
                VirtualAlloc(None, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>()
            };
            assert!(!ptr.is_null(), "VirtualAlloc failed");
            Self { ptr, len }
        }

        fn protect_page(&self, index: usize, prot: PAGE_PROTECTION_FLAGS) {
            const PAGE_SIZE: usize = 4096;
            let mut old = PAGE_PROTECTION_FLAGS::default();
            unsafe {
                VirtualProtect(
                    self.ptr.add(index * PAGE_SIZE).cast::<c_void>(),
                    PAGE_SIZE,
                    prot,
                    &mut old,
                )
                .expect("VirtualProtect failed");
            }
        }

        fn range(&self) -> Range<usize> {
            let start = self.ptr.expose_provenance();
            start..(start + self.len)
        }
    }

    impl Drop for TestPages {
        fn drop(&mut self) {
            unsafe {
                let _ = VirtualFree(self.ptr.cast::<c_void>(), 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn parse_valid_patterns() {
        assert_eq!(
            parse_pattern("48 8b 05 ? ??  FF\t0a").unwrap(),
            vec![
                Some(0x48),
                Some(0x8B),
                Some(0x05),
                None,
                None,
                Some(0xFF),
                Some(0x0A),
            ]
        );
    }

    #[test]
    fn parse_invalid_patterns() {
        for bad in ["", "   ", "ZZ", "F", "123", "+1", "-1", "???", "48 GG"] {
            assert!(parse_pattern(bad).is_err(), "expected error for '{bad}'");
        }
    }

    #[test]
    fn find_pattern_cases() {
        let data = [0x00, 0x48, 0x8B, 0x00, 0x48, 0x8B, 0x05, 0xCC, 0x90];

        assert_eq!(
            find_pattern(&data, &parse_pattern("00 48").unwrap()),
            Some(0)
        );
        assert_eq!(
            find_pattern(&data, &parse_pattern("48 8B 05 ? 90").unwrap()),
            Some(4)
        );
        assert_eq!(
            find_pattern(&data, &parse_pattern("? 8B 05").unwrap()),
            Some(4)
        );
        assert_eq!(
            find_pattern(&data, &parse_pattern("CC 90").unwrap()),
            Some(7)
        );
        assert_eq!(
            find_pattern(&data, &parse_pattern("? ? ?").unwrap()),
            Some(0)
        );
        assert_eq!(
            find_pattern(&data, &parse_pattern("DE AD BE EF").unwrap()),
            None
        );
        assert_eq!(
            find_pattern(&data[..2], &parse_pattern("48 8B 05").unwrap()),
            None
        );
        assert_eq!(find_pattern(&data, &[]), None);
    }

    #[test]
    fn scan_range_skips_inaccessible_and_guard_pages() {
        let pages = TestPages::new(4);
        let target = [0xF3, 0x0F, 0x10, 0x05, 0xDE, 0xAD, 0xBE, 0xEF];
        let target_offset = 3 * 4096 + 16;

        unsafe {
            ptr::copy_nonoverlapping(target.as_ptr(), pages.ptr.add(target_offset), target.len());
        }

        pages.protect_page(1, PAGE_NOACCESS);
        pages.protect_page(2, PAGE_READWRITE | PAGE_GUARD);

        let pattern = parse_pattern("F3 0F 10 05 ? ? ? ?").unwrap();
        let found = scan_range(pages.range(), &pattern);
        assert_eq!(found, Some(pages.range().start + target_offset));
    }

    #[test]
    fn scan_range_matches_across_adjacent_readable_pages() {
        let pages = TestPages::new(2);
        let target = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x57];
        let target_offset = 4096 - 3;

        unsafe {
            ptr::copy_nonoverlapping(target.as_ptr(), pages.ptr.add(target_offset), target.len());
        }

        pages.protect_page(0, PAGE_READONLY);
        pages.protect_page(1, PAGE_READWRITE);

        let pattern = parse_pattern("48 89 5C ? 08 57").unwrap();
        let found = scan_range(pages.range(), &pattern);
        assert_eq!(found, Some(pages.range().start + target_offset));
    }

    #[test]
    fn scan_range_handles_empty_and_missing() {
        let data = [0x11u8, 0x22, 0x33, 0x44];
        let start = data.as_ptr().expose_provenance();
        let range = start..(start + data.len());
        let pattern = parse_pattern("AA BB").unwrap();

        assert_eq!(scan_range(range.clone(), &pattern), None);
        assert_eq!(scan_range(start..start, &pattern), None);
        assert_eq!(scan_range(range, &[]), None);
    }
}
