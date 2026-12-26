//! A copy of a thing of the world that finds no room in the title's pool for them, build 1.0.2.1
//! only: off with `XIAOHU_FULL_POOL_GUARD=0` (alias `VICTORY_FULL_POOL_GUARD=0`).
//!
//! **What goes wrong.** `+0xC32580` makes such a copy in a slot it takes from a pool
//! (`[+0xA9EC960]`). Where no slot is free, or the pool never got its memory, it comes to a
//! breakpoint (`+0xC32642`), and the run ends with 0x80000003. How many copies are wanted hangs on
//! what is loaded, and a PC can load more and further than the console the pool was measured for.
//!
//! **What this does.** The same function has a way out for "there is no such thing" (`+0xC3263B`):
//! it returns null, and all four places that call it look for that before they touch the result
//! (`+0x66541D`, `+0x6655F9`, `+0x549D22D`, and `+0x1BD8CCD` through `+0x1BD8C2F`). The breakpoint
//! becomes a jump to that way out: one copy is missing, and the game goes on. The jump stands where
//! the run would have ended, so without a full pool nothing is any different.
//!
//! The empty answers are counted and said in the log, with how full the pool is.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "XIAOHU_FULL_POOL_GUARD";
const SWITCH_ALIAS: &str = "VICTORY_FULL_POOL_GUARD";

/// `make(kind, of what, its name, flag, more) -> the copy, or null`.
const MAKE: usize = 0xC3_2580;
#[rustfmt::skip]
const MAKE_HEAD: [u8; 8] = [
    0x41, 0x57, 0x41, 0x56, // push r15; push r14
    0x56, 0x57, 0x55, 0x53, // push rsi; push rdi; push rbp; push rbx
];

/// The pool's load, and the test of its first free slot that leads to the breakpoint.
const TAKE: usize = 0xC3_25C2;
#[rustfmt::skip]
const TAKE_CODE: [u8; 35] = [
    0x48, 0x8B, 0x0D, 0x97, 0xA3, 0xDB, 0x09,                   // mov rcx, [the pool]
    0x8B, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,                   // mov ebp, [rsp+80h]
    0x49, 0xB8, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, // mov r8, 0xFFFFFFFF00000000
    0x48, 0x8B, 0x41, 0x20,                                     // mov rax, [rcx+20h]
    0x3D, 0xFE, 0xFF, 0x01, 0x00,                               // cmp eax, 1FFFEh
    0x74, 0x5D,                                                 // je to the breakpoint
];

/// The way out with null, the breakpoint, and what would come after it.
const WAY_OUT: usize = 0xC3_263B;
#[rustfmt::skip]
const WAY_OUT_CODE: [u8; 13] = [
    0x31, 0xFF,                   // xor edi, edi
    0xE9, 0xA6, 0x00, 0x00, 0x00, // jmp to the end, which returns rdi
    0xCC,                         // int3
    0x31, 0xFF,                   // xor edi, edi
    0x48, 0x89, 0xF9,             // mov rcx, rdi (the copy is made from here on)
];
/// Where the breakpoint is in it, and what stands there instead: `jmp` to the way out.
const BREAKS_AT: usize = 7;
const GOES_OUT: [u8; 3] = [0xEB, 0xF7, 0xCC];

/// The title's pointer to the pool; in the pool: its memory, how many slots, how many taken, the
/// first free one (its low half; [`NONE_FREE`]: none).
const POOL: usize = 0xA9E_C960;
const MEMORY: usize = 0x0;
const SLOTS: usize = 0xC;
const TAKEN: usize = 0x10;
const FIRST_FREE: usize = 0x20;
const NONE_FREE: u32 = 0x1_FFFE;

type Make = extern "system" fn(u32, usize, *const usize, usize, u32) -> usize;

static MADE_BY: AtomicUsize = AtomicUsize::new(0);
static POOL_AT: OnceLock<usize> = OnceLock::new();
static WITHOUT_ROOM: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pool {
    memory: usize,
    slots: u32,
    taken: u32,
    first_free: u32,
}

impl Pool {
    /// # Safety
    /// `at` holds null or the address of a pool.
    unsafe fn read(at: usize) -> Option<Self> {
        // SAFETY: by contract; the pool stays where it is for the run.
        unsafe {
            let pool = (at as *const usize).read_volatile();
            (pool != 0).then(|| {
                let number = |offset: usize| ((pool + offset) as *const u32).read_volatile();
                Self {
                    memory: ((pool + MEMORY) as *const usize).read_volatile(),
                    slots: number(SLOTS),
                    taken: number(TAKEN),
                    first_free: number(FIRST_FREE),
                }
            })
        }
    }

    fn has_no_room(&self) -> bool {
        self.first_free == NONE_FREE || self.memory == 0
    }
}

extern "system" fn make(kind: u32, of: usize, name: *const usize, flag: usize, more: u32) -> usize {
    // SAFETY: stored by the detour before the first call can come here, never changed.
    let made_by = unsafe { std::mem::transmute::<usize, Make>(MADE_BY.load(Ordering::Acquire)) };
    let made = made_by(kind, of, name, flag, more);
    if made == 0 {
        say_no_room();
    }
    made
}

/// Null means "no such thing" too, so the pool is asked. (A slot given back in between hides one
/// from the count, no more.)
#[cold]
fn say_no_room() {
    let Some(&at) = POOL_AT.get() else { return };
    // SAFETY: the title's own pointer, by the code compared at the start.
    let Some(pool) = (unsafe { Pool::read(at) }).filter(Pool::has_no_room) else { return };
    let times = WITHOUT_ROOM.fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::warn!(
            times,
            slots = pool.slots,
            taken = pool.taken,
            memory = pool.memory != 0,
            "full pool: no room for a copy of a thing of the world; it is left out, where the title would have ended the game"
        );
    }
}

/// Puts the jump in, and the count around it, when the image (BLAKE3 `blake3_hex` at `base`) is the
/// retail build and the code is the one expected. One line in the log either way.
///
/// # Safety
/// `base` is the mapped title image, never unmapped; no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS) == Some(false) {
        tracing::info!("full pool: off ({SWITCH}=0), a full pool ends the game");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("full pool: not for this build (1.0.2.1 only), nothing changed");
        return;
    }
    let is = |rva: usize, code: &[u8]| {
        // SAFETY: inside the code of the retail image, by its hash.
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) == code }
    };
    if let Some(at) = other_code(is) {
        tracing::warn!("full pool: title+{at:#x} is not the code expected, nothing changed");
        return;
    }
    let old = &WAY_OUT_CODE[BREAKS_AT..BREAKS_AT + GOES_OUT.len()];
    // SAFETY: whole instructions for whole instructions, just compared; the breakpoint is the first
    // of them, and nothing jumps to the one behind it.
    if let Err(e) = unsafe { xiaohu_loader::patch(base + WAY_OUT + BREAKS_AT, old, &GOES_OUT) } {
        tracing::warn!("full pool: left as the title has it: {e}");
        return;
    }
    let _ = POOL_AT.set(base + POOL);
    // SAFETY: a function's first bytes, pushes alone, just compared; `make` has its signature.
    match unsafe { xiaohu_loader::detour(base + MAKE, &MAKE_HEAD, &[], make as *const () as usize, &MADE_BY) } {
        Ok(()) => tracing::info!("full pool: a copy without room is left out and counted, the game goes on"),
        Err(e) => tracing::warn!("full pool: a copy without room is left out, but not counted: {e}"),
    }
}

/// The first place that is not the title's code as we know it.
fn other_code(is: impl Fn(usize, &[u8]) -> bool) -> Option<usize> {
    [(MAKE, &MAKE_HEAD[..]), (TAKE, &TAKE_CODE[..]), (WAY_OUT, &WAY_OUT_CODE[..])]
        .into_iter()
        .find_map(|(rva, code)| (!is(rva, code)).then_some(rva))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_breakpoint_becomes_a_jump_to_the_titles_own_way_out() {
        let breaks = WAY_OUT + BREAKS_AT;
        assert_eq!(WAY_OUT_CODE[BREAKS_AT], 0xCC);
        assert_eq!(GOES_OUT[0], 0xEB);
        assert_eq!((breaks + 2).wrapping_add_signed(GOES_OUT[1] as i8 as isize), WAY_OUT);
        // The way out ends in the function's end, `mov rax, rdi` and the pops.
        let far = i32::from_le_bytes(WAY_OUT_CODE[3..7].try_into().unwrap());
        assert_eq!(WAY_OUT + 7 + far as usize, 0xC3_26E8);
        // The test of the first free slot leads to that breakpoint, and looks where we look.
        let after = TAKE + TAKE_CODE.len();
        assert_eq!(after + TAKE_CODE[34] as usize, breaks);
        assert_eq!(TAKE_CODE[27] as usize, FIRST_FREE);
        assert_eq!(u32::from_le_bytes(TAKE_CODE[29..33].try_into().unwrap()), NONE_FREE);
        let pool = i32::from_le_bytes(TAKE_CODE[3..7].try_into().unwrap());
        assert_eq!(TAKE + 7 + pool as usize, POOL);
    }

    #[test]
    fn other_code_anywhere_is_left_alone() {
        assert_eq!(other_code(|_, _| true), None);
        for at in [MAKE, TAKE, WAY_OUT] {
            assert_eq!(other_code(|rva, _| rva != at), Some(at));
        }
    }

    #[test]
    fn a_pool_has_no_room_when_nothing_is_free_or_it_has_no_memory() {
        let mut pool = [0u64; 6];
        pool[0] = 0x5000;
        pool[1] = 64 << 32; // 64 slots
        pool[2] = 64; // all taken
        // The upper half: how often the first free slot changed.
        pool[4] = 7 << 32 | u64::from(NONE_FREE);
        let read = |pool: &[u64; 6]| {
            let at = pool.as_ptr() as usize;
            // SAFETY: a pointer to the test's own pool.
            unsafe { Pool::read(&raw const at as usize) }.expect("a pool")
        };
        let full = read(&pool);
        assert_eq!(full, Pool { memory: 0x5000, slots: 64, taken: 64, first_free: NONE_FREE });
        assert!(full.has_no_room());
        pool[4] = 3;
        assert!(!read(&pool).has_no_room());
        pool[0] = 0;
        assert!(read(&pool).has_no_room());
        let none = 0usize;
        // SAFETY: null in the test's own pointer.
        assert_eq!(unsafe { Pool::read(&raw const none as usize) }, None);
    }
}
