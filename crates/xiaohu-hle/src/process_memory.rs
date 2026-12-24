/// Safely copies `out.len()` bytes from `addr` in our own process through the
/// kernel; returns `false` without faulting if any page is unmapped.
#[cfg(windows)]
pub(crate) fn copy(addr: usize, out: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if addr == 0 || out.is_empty() || addr.checked_add(out.len()).is_none() {
        return false;
    }
    // The kernel's read does not fault into the handler that commits it.
    xiaohu_gpu::ontouch::ensure(addr, out.len());
    let mut done = 0;
    // SAFETY: destination is valid slice `out`; kernel validates `addr`.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as _,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut done,
        )
    };
    ok != 0 && done == out.len()
}

#[cfg(not(windows))]
pub(crate) fn copy(_addr: usize, _out: &mut [u8]) -> bool {
    false
}
