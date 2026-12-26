//! The one place where the title's scripts call its natives, for those of ours that need to know
//! which script asks what: [`crate::load_tip`], [`crate::saved_place`] and the trace
//! [`crate::load_tip_trace`]. And for [`fresh_autosave`], which calls natives of the title's and has
//! to do so from its scripts' thread.
//!
//! No script and no file is touched, and no native: in the running image, the six bytes with which
//! the script interpreter calls a native lead through [`dispatch`], which calls the same native.
//! Only in the one build whose bytes are known.

use std::sync::OnceLock;

use xiaohu_hle::fresh_autosave;

/// `vzeroupper; call r15` in the script interpreter: `rcx` = the call's context, `r15` = the
/// native, `rbp` = the script thread, whose frame already holds the address of this instruction,
/// `[rsp + 0x50]` = the script whose code runs.
const DISPATCH: usize = 0x3DE_750B;
const DISPATCH_BYTES: [u8; 6] = [0xC5, 0xF8, 0x77, 0x41, 0xFF, 0xD7];

#[repr(C)]
struct Context {
    args: *const u64,
    ret: *mut u64,
    arg_count: u32,
    ret_count: u32,
}

type Native = unsafe extern "system" fn(*mut Context);

/// A place in a script: the script's hash, the offset of the call in its code, the native.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub(crate) struct Place {
    pub script: u32,
    pub at: u32,
    pub native: u32,
}

static BASE: OnceLock<usize> = OnceLock::new();

/// Runs in place of `call r15` in the script interpreter.
unsafe extern "system" fn dispatch(context: *mut Context, native: usize, thread: usize, script: usize) {
    let native_at = native.wrapping_sub(BASE.get().copied().unwrap_or(0));
    let (tip, trace) = (crate::load_tip::wants(native_at), crate::load_tip_trace::looking());
    if native_at == fresh_autosave::SCRIPT_REQUEST {
        // SAFETY: the context the interpreter made for this call; its arguments are `arg_count` words.
        let script = unsafe { ((*context).arg_count > 0).then(|| *(*context).args as u32) };
        if let Some(script) = script {
            fresh_autosave::script_asked_for(script);
        }
    }
    if native_at == fresh_autosave::CLOCK && fresh_autosave::due() {
        // SAFETY: a script calls a native here, on the thread that runs them all.
        unsafe { fresh_autosave::look() };
    }
    let ours = crate::saved_place::wants(native_at);
    // SAFETY: the native the script asked for, with the context the interpreter made for it.
    let call = || unsafe { std::mem::transmute::<usize, Native>(native)(context) };
    if !tip && !trace && !ours {
        return call();
    }
    // SAFETY: the interpreter has just stored the instruction's address in the thread's frame
    // (+0x48) and read the script's code (+0xE8) for this call; the arguments are `arg_count`
    // words. Read before the call, as the answer may take their place.
    let (place, args, answers, ret) = unsafe {
        let frame = *((thread + 0x48) as *const usize);
        let at = *(frame as *const usize);
        let code = *((script + 0xE8) as *const usize);
        let mut args = [0u64; 5];
        for (i, arg) in args.iter_mut().enumerate().take((*context).arg_count as usize) {
            *arg = *(*context).args.add(i);
        }
        let place = Place {
            script: *((script + 0x10) as *const u32),
            at: at.wrapping_sub(code) as u32,
            native: native_at as u32,
        };
        (place, args, (*context).ret_count > 0, (*context).ret)
    };
    call();
    // SAFETY: a native with an answer has written it there.
    let answer = answers.then(|| unsafe { *ret });
    let mut seen = answer;
    if tip && let Some(other) = crate::load_tip::answered(place, thread, answer) {
        // SAFETY: as above; the script reads its answer after this call returns.
        unsafe { *ret = other };
        seen = Some(other);
    }
    if trace {
        let [a, b, c, d, _] = args;
        crate::load_tip_trace::note(place, [a, b, c, d], seen);
    }
    // Last: the script has its answer, and ours may ask the title for more.
    if ours {
        crate::saved_place::called(place, args, answer);
    }
}

/// `vzeroupper; mov rdx, r15; mov r8, rbp; mov r9, [rsp + 0x58]; jmp [rip]; <hook>`: the call to
/// this stub moved `rsp` by 8; the hook returns to the title.
fn stub(hook: usize) -> Vec<u8> {
    let mut stub = vec![0xC5, 0xF8, 0x77, 0x4C, 0x89, 0xFA, 0x49, 0x89, 0xE8];
    stub.extend_from_slice(&[0x4C, 0x8B, 0x4C, 0x24, 0x58, 0xFF, 0x25, 0, 0, 0, 0]);
    stub.extend_from_slice(&(hook as u64).to_le_bytes());
    stub
}

/// Puts the hook in if a user of it is asked for, and for the known build always: the menu may
/// ask for an autosave at any time. `load_tip` is the setting in `settings.ini`. Call before the
/// title runs.
pub fn install(hash: &str, base: usize, load_tip: Option<&str>) {
    let known = hash.eq_ignore_ascii_case(crate::hooks::RETAIL_BUILD);
    let tip = crate::load_tip::asked(load_tip, known);
    let trace = crate::load_tip_trace::asked(base, known);
    // SAFETY: the mapped title image.
    let saved_place = unsafe { crate::saved_place::asked(base, known) };
    if !known {
        return;
    }
    let _ = BASE.set(base);
    // SAFETY: whole instructions of this exact image, checked by their bytes, that no branch
    // enters in the middle; no title code runs yet. The stub does what they did.
    match unsafe {
        xiaohu_loader::call_stub(base + DISPATCH, &DISPATCH_BYTES, &stub(dispatch as *const () as usize))
    } {
        Ok(()) => {
            tracing::info!(load_tip = tip, trace, saved_place, "scripts' native calls: watched");
            if saved_place {
                crate::saved_place::ready();
            }
            // SAFETY: the mapped image of the known build; no title code runs yet.
            unsafe { fresh_autosave::install(base) };
        }
        Err(e) => tracing::warn!("scripts' native calls: title+{DISPATCH:#x} left as it is: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_ends_in_the_hooks_address() {
        let stub = stub(0x1122_3344_5566_7788);
        assert_eq!(stub[..3], DISPATCH_BYTES[..3]);
        assert_eq!(stub[stub.len() - 8..], 0x1122_3344_5566_7788u64.to_le_bytes());
        // `jmp [rip + 0]` stands right before the address.
        assert_eq!(stub[stub.len() - 14..stub.len() - 8], [0xFF, 0x25, 0, 0, 0, 0]);
    }
}
