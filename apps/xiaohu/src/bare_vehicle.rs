//! A guard in the title's choice of a vehicle for a script. The three natives
//! that give a script a vehicle near a place (the closest one is
//! 0xC9BAE7E4AD0BA2FC) ask one function whether a vehicle will do. It takes
//! the vehicle's seats, a part of its own that is not always there, and reads
//! through them unlooked: a vehicle without them ends the run (0xC0000005 at
//! +0x4AAD563, a read of 0x8).
//!
//! The call that takes the seats goes through [`take_seats`]. With seats the
//! function goes on as before. Without, it goes where its own test in front of
//! that call sends a vehicle that will not do: the script gets another one, or
//! none, as if this one were not there yet.
//!
//! Seats that go after that look are not noticed.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const SWITCH: &str = "XIAOHU_BARE_VEHICLE_GUARD";
const SWITCH_ALIAS: &str = "VICTORY_BARE_VEHICLE_GUARD";

/// Addresses of the title's `seats(vehicle's number)` and of the way out for a
/// vehicle that will not do. Written before the title's call is changed, which
/// a relaxed store is enough for: no title thread is there yet.
static SEATS: AtomicUsize = AtomicUsize::new(0);
static WAY_OUT: AtomicUsize = AtomicUsize::new(0);

/// In place of the title's `seats(number)`, which returns null for a vehicle
/// that has none. The way out finds the stack as the title's own jump to it
/// leaves it, and the registers a call keeps, the answer 0 in EBP among them.
#[unsafe(naked)]
extern "system" fn take_seats(_number: u32) -> usize {
    core::arch::naked_asm!(
        "sub rsp, 0x28",
        "call qword ptr [rip + {seats}]",
        "add rsp, 0x28",
        "test rax, rax",
        "je 2f",
        "ret",
        "2:",
        "sub rsp, 0x28",
        "call {said}",
        // The frame above and the return address, which nothing returns to.
        "add rsp, 0x30",
        "jmp [rip + {way_out}]",
        seats = sym SEATS,
        said = sym passed_over,
        way_out = sym WAY_OUT,
    )
}

/// A vehicle without seats was passed over; said the first time.
extern "system" fn passed_over() {
    static SAID: AtomicBool = AtomicBool::new(false);
    // Relaxed: only so that it is said once.
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            "bare vehicle: a script asked for a vehicle near a place while one there had no seats; it was passed over, as each further one will be (said once; {SWITCH})"
        );
    }
}

/// Places the guard in the image at `base`.
///
/// # Safety
/// The image is mapped at `base`, stays so, and no title thread runs yet.
pub(crate) unsafe fn install(hash: &str, base: usize) {
    const WITHOUT: &str = "a script that looks for a vehicle may end the title";
    if xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS) == Some(false) {
        tracing::info!("bare vehicle: the title's choice of a vehicle stays as it is ({SWITCH})");
        return;
    }
    let Some(site) = xiaohu_game::hooks::hooks(hash).and_then(|h| h.vehicle_seats) else {
        tracing::debug!("bare vehicle: no such place known in this build: {WITHOUT}");
        return;
    };
    for (rva, code) in [
        (site.rva, &site.code[..]),
        (site.seats, &site.seats_entry),
        (site.way_out, &site.way_out_code),
    ] {
        // SAFETY: by contract, code of the image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            tracing::warn!(
                "bare vehicle: the code at title+{rva:#x} is not the code the table names: {WITHOUT}"
            );
            return;
        }
    }
    SEATS.store(base + site.seats, Ordering::Relaxed);
    WAY_OUT.store(base + site.way_out, Ordering::Relaxed);
    let at = site.rva + site.call_at;
    let call = site.call().try_into().expect("five bytes");
    // SAFETY: a direct call, compared above; `take_seats` makes it, or goes on
    // where the title's own jump in front of it goes, with the same stack.
    match unsafe { xiaohu_loader::call_site(base + at, call, take_seats as *const () as usize) } {
        Ok(()) => tracing::debug!("hook: vehicles without seats are passed over at title+{at:#x}"),
        Err(e) => tracing::warn!("bare vehicle: title+{at:#x} not guarded: {e}: {WITHOUT}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The call names the function that finds the seats, and the title's own
    /// jump in front of it the way out, which gives EBP as the answer.
    #[test]
    fn the_table_is_what_the_titles_code_says() {
        let s = xiaohu_game::hooks::hooks(xiaohu_game::KNOWN_BUILDS[0].blake3)
            .unwrap()
            .vehicle_seats
            .unwrap();
        let to = |end: usize| {
            let by = i32::from_le_bytes(s.code[end - 4..end].try_into().unwrap());
            (s.rva + end).wrapping_add_signed(by as isize)
        };
        assert_eq!(s.call()[0], 0xE8);
        assert_eq!(to(s.call_at + 5), s.seats);
        // test al, al; je.
        assert_eq!(s.code[..4], [0x84, 0xC0, 0x0F, 0x84]);
        assert_eq!(to(8), s.way_out);
        // mov eax, ebp.
        assert_eq!(s.way_out_code[..2], [0x89, 0xE8]);
        // The first read through the seats stands behind the code compared.
        assert!(s.rva + s.code.len() < 0x4AA_D563 && 0x4AA_D563 < s.way_out);
    }

    /// The number is what it finds: 0 for a vehicle without seats.
    extern "system" fn seats(number: u32) -> usize {
        number as usize
    }

    /// The title's function around the call: the seats and what it keeps.
    #[unsafe(naked)]
    extern "system" fn will_do(_number: u32) -> usize {
        core::arch::naked_asm!(
            "push rbp",
            "push rbx",
            "sub rsp, 0x28",
            "xor ebp, ebp",
            "mov ebx, 1000",
            "call {take}",
            "add rax, rbx",
            "add rsp, 0x28",
            "pop rbx",
            "pop rbp",
            "ret",
            take = sym take_seats,
        )
    }

    /// Its way out, on the same stack: EBP, and 7 where RBX is not its own.
    #[unsafe(naked)]
    extern "system" fn way_out() {
        core::arch::naked_asm!(
            "mov eax, ebp",
            "cmp ebx, 1000",
            "je 2f",
            "mov eax, 7",
            "2:",
            "add rsp, 0x28",
            "pop rbx",
            "pop rbp",
            "ret",
        )
    }

    #[test]
    fn only_a_vehicle_without_seats_takes_the_way_out() {
        SEATS.store(seats as *const () as usize, Ordering::Relaxed);
        WAY_OUT.store(way_out as *const () as usize, Ordering::Relaxed);
        for (number, answer) in [(5, 1005), (0, 0), (0, 0), (0x123, 1291)] {
            assert_eq!(will_do(number), answer, "{number}");
        }
    }
}
