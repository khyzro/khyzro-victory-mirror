//! Version-checked writes used by the title's rendering settings.

pub(crate) struct Site {
    pub(crate) at: usize,
    pub(crate) what: &'static str,
    pub(crate) bytes: &'static [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Patched {
    Done,
    Differs,
    Failed(&'static str),
}

/// The caller keeps a mapped image of `size` bytes at `base`.
#[cfg(windows)]
pub(crate) unsafe fn matches(
    base: usize,
    size: usize,
    offset: usize,
    expected: &[u8],
) -> Result<bool, &'static str> {
    if offset
        .checked_add(expected.len())
        .is_none_or(|end| end > size)
    {
        return Err("outside the image");
    }
    // SAFETY: the slice lies inside the mapped image.
    Ok(
        unsafe { std::slice::from_raw_parts((base + offset) as *const u8, expected.len()) }
            == expected,
    )
}

/// The caller owns a mapped instruction range which has not started running.
#[cfg(windows)]
pub(crate) unsafe fn write_code(at: usize, code: &[u8]) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut protection = 0;
    // SAFETY: the caller guarantees the instruction range is mapped and idle.
    unsafe {
        if VirtualProtect(
            at as *const _,
            code.len(),
            PAGE_EXECUTE_READWRITE,
            &mut protection,
        ) == 0
        {
            return Err("cannot make the rendering settings writable");
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
        let mut writable = 0;
        if VirtualProtect(at as *const _, code.len(), protection, &mut writable) == 0 {
            return Err("cannot restore the rendering settings page protection");
        }
        if FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len()) == 0 {
            return Err("cannot flush the rendering settings instructions");
        }
    }
    Ok(())
}

/// The caller keeps the image mapped and its instructions idle.
#[cfg(windows)]
pub(crate) unsafe fn write(base: usize, size: usize, site: &Site, code: &[u8]) -> Patched {
    if code.len() != site.bytes.len() {
        return Patched::Failed("replacement does not cover the verified instructions");
    }
    // SAFETY: the caller's mapped image contract covers this checked range.
    match unsafe { matches(base, size, site.at, site.bytes) } {
        Ok(true) => match unsafe { write_code(base + site.at, code) } {
            Ok(()) => Patched::Done,
            Err(error) => Patched::Failed(error),
        },
        Ok(false) => Patched::Differs,
        Err(error) => Patched::Failed(error),
    }
}
