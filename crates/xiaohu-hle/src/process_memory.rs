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

/// The value of the title's at `at`. With `SAFE` it comes through [`copy`]:
/// what the title has let go of meanwhile gives `None` and no fault, for a call
/// into the kernel. That is for callers that run beside the title's own work.
/// Without it the memory is read as it is, and the answer is always there.
///
/// # Safety
/// `T` is a number or an array of them. Without `SAFE`, `at` can be read.
pub(crate) unsafe fn peek<const SAFE: bool, T: Copy>(at: u64) -> Option<T> {
    if !SAFE {
        // SAFETY: the caller's.
        return Some(unsafe { (at as *const T).read_unaligned() });
    }
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: the value's own bytes, all of them written (as zeros).
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(value.as_mut_ptr().cast::<u8>(), std::mem::size_of::<T>())
    };
    // SAFETY: every pattern of bits is a number.
    copy(at as usize, bytes).then(|| unsafe { value.assume_init() })
}

#[cfg(all(windows, test))]
mod tests {
    use super::peek;

    #[test]
    fn a_page_that_is_gone_gives_nothing_and_no_fault() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
            VirtualFree,
        };
        // SAFETY: a page of this test's, written while it is there and only
        // read through the kernel behind that. (Its place stays reserved until
        // the end, so that nobody else gets it meanwhile.)
        unsafe {
            let all = MEM_RESERVE | MEM_COMMIT;
            let page = VirtualAlloc(std::ptr::null(), 4096, all, PAGE_READWRITE);
            assert!(!page.is_null());
            page.cast::<[u32; 2]>().write([7, 9]);
            let at = page as u64;
            assert_eq!(peek::<true, u32>(at), Some(7));
            assert_eq!(peek::<true, [u32; 2]>(at), Some([7, 9]));
            assert_eq!(peek::<false, u32>(at + 4), Some(9));
            assert_ne!(VirtualFree(page, 4096, MEM_DECOMMIT), 0);
            assert_eq!(peek::<true, u32>(at), None);
            VirtualFree(page, 0, MEM_RELEASE);
        }
        // SAFETY: the kernel is asked, nothing is read here.
        assert_eq!(unsafe { peek::<true, u64>(0) }, None);
    }
}
