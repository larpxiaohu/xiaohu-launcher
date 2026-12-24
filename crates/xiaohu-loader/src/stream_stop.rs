//! The title's stop over a streaming pool it takes for deadlocked, caught
//! where the layer can still give the pool room.
//!
//! `xmem_stream_pressure_frame_update_q` ends in an `int3` (`0x80000003`,
//! fatal without a debugger) when it found the pool full three times at its
//! highest pressure level with nothing left to give back, while the title
//! holds the game for its streaming. The title's own code goes on after it:
//! the instruction behind the `int3` jumps to the function's end, and the next
//! frame looks again. The stop is a developer's check, not a state the title
//! cannot leave.
//!
//! On a console the pool is large enough and nothing gets there. On a small
//! card the layer lowers the pool's budget, and two 6 GB cards were reported
//! with this stop. The handler here catches that one breakpoint and asks the
//! layer for more budget (`xiaohu_gpu::pager` `rescue_at_stop`). Given some,
//! the title goes on behind the `int3`; given none (the switch is off, the
//! card is larger, the budget is at the title's own already), the breakpoint
//! goes on as it did.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{EXCEPTION_BREAKPOINT, GetLastError, NTSTATUS, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    EXCEPTION_POINTERS, PVECTORED_EXCEPTION_HANDLER,
};

/// Where the title stops, and who may give its pool room.
#[derive(Debug, Clone, Copy)]
pub struct Stop {
    /// The address of the `int3` in the mapped image. The byte behind it
    /// begins the title's own way on.
    pub breaks: usize,
    /// Raises the pool's budget; false where there is nothing to give.
    pub give_room: fn() -> bool,
}

/// The stop the handler acts for, set before the handler is registered.
static STOP: OnceLock<Stop> = OnceLock::new();

unsafe extern "system" fn on_break(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: passed on as the system gave it.
    unsafe { on_break_for(info, STOP.get()) }
}

/// [`on_break`] for `stop`.
///
/// # Safety
/// `info` is an exception being dispatched, as a handler is given it.
unsafe fn on_break_for(info: *mut EXCEPTION_POINTERS, stop: Option<&Stop>) -> i32 {
    // SAFETY: the system passes the exception being dispatched. The record
    // comes first: an exception that is not a breakpoint reads nothing else.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_BREAKPOINT as NTSTATUS {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let Some(stop) = stop else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let at = record.ExceptionAddress as usize;
    // Reported at the int3 or just past it.
    if at != stop.breaks && at != stop.breaks + 1 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // The title's last error is its own: what `give_room` calls may set it.
    // SAFETY: plain read and write of the calling thread's own value.
    let last_error = unsafe { GetLastError() };
    let given = (stop.give_room)();
    // SAFETY: as above.
    unsafe { SetLastError(last_error) };
    if !given {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the system gives the context of the thread that raised the
    // exception being dispatched.
    let context = unsafe { &mut *(*info).ContextRecord };
    context.Rip = (stop.breaks + 1) as u64;
    EXCEPTION_CONTINUE_EXECUTION
}

/// What [`install`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Install {
    /// The handler is registered.
    Done,
    /// A stop was given before; nothing changed.
    AlreadyInstalled,
    /// The system did not register the handler: the title stops as before.
    RegistrationFailed,
}

/// Puts the handler in, once.
///
/// # Safety
/// `stop.breaks` is the `int3` of the mapped image, with the title's own code
/// behind it, which goes on from there with the registers as they are.
pub unsafe fn install(stop: Stop) -> Install {
    if STOP.set(stop).is_err() {
        return Install::AlreadyInstalled;
    }
    let handler: PVECTORED_EXCEPTION_HANDLER = Some(on_break);
    // Ahead of the crash report's handler, which reports this breakpoint as a
    // first-chance exception.
    // SAFETY: the handler changes the context of the one breakpoint it knows.
    let cookie: *mut c_void = unsafe { AddVectoredExceptionHandler(1, handler) };
    if cookie.is_null() { Install::RegistrationFailed } else { Install::Done }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD};

    const AT: usize = 0x1_4227_9DAA;
    const SEEDED_LAST_ERROR: u32 = 0x1234;

    thread_local! {
        static ASKED: Cell<u32> = const { Cell::new(0) };
        static LEFT: Cell<u32> = const { Cell::new(0) };
    }

    /// Room for as many stops as the test left, and a last error of its own.
    fn some_room() -> bool {
        ASKED.set(ASKED.get() + 1);
        // SAFETY: this thread's own value.
        unsafe { SetLastError(5) };
        let left = LEFT.get();
        LEFT.set(left.saturating_sub(1));
        left != 0
    }

    /// The handler's answer to `code` at `at`, where the thread goes on, and
    /// its last error then.
    fn dispatch(code: NTSTATUS, at: usize, stop: Option<&Stop>) -> (i32, u64, u32) {
        // SAFETY: plain data; zero is a valid value for every field used.
        let (mut record, mut context): (EXCEPTION_RECORD, CONTEXT) =
            unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        record.ExceptionCode = code;
        record.ExceptionAddress = at as *mut c_void;
        context.Rip = at as u64;
        let mut info = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context };
        // SAFETY: the record and context live across the call; the last error
        // is this thread's own.
        unsafe {
            SetLastError(SEEDED_LAST_ERROR);
            let answer = on_break_for(&mut info, stop);
            (answer, context.Rip, GetLastError())
        }
    }

    #[test]
    fn the_title_goes_on_behind_its_stop_while_there_is_room_to_give() {
        let stop = Stop { breaks: AT, give_room: some_room };
        let bp = EXCEPTION_BREAKPOINT as NTSTATUS;
        LEFT.set(2);
        let on = (EXCEPTION_CONTINUE_EXECUTION, AT as u64 + 1, SEEDED_LAST_ERROR);
        assert_eq!(dispatch(bp, AT, Some(&stop)), on);
        assert_eq!(dispatch(bp, AT + 1, Some(&stop)), on, "reported just past the int3");
        // Nothing left: the stop is the title's, and the report names it.
        assert_eq!(dispatch(bp, AT, Some(&stop)), (EXCEPTION_CONTINUE_SEARCH, AT as u64, SEEDED_LAST_ERROR));
        assert_eq!(ASKED.get(), 3);
    }

    #[test]
    fn every_other_exception_goes_on_unasked() {
        let stop = Stop { breaks: AT, give_room: some_room };
        let bp = EXCEPTION_BREAKPOINT as NTSTATUS;
        LEFT.set(9);
        for (code, at, stop) in [
            (bp, AT - 1, Some(&stop)),
            (bp, AT + 2, Some(&stop)),
            (EXCEPTION_ACCESS_VIOLATION as NTSTATUS, AT, Some(&stop)),
            (bp, AT, None),
        ] {
            assert_eq!(dispatch(code, at, stop), (EXCEPTION_CONTINUE_SEARCH, at as u64, SEEDED_LAST_ERROR));
        }
        assert_eq!(ASKED.get(), 0);
    }
}
