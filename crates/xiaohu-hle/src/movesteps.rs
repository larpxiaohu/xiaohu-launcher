//! What still ran at the wrong pace once the game timer itself was right
//! (`crate::gameclock`), build 1.0.2.1 only.
//!
//! **The step in whole milliseconds** (`XIAOHU_TIMER_CARRY`, on). Each of the
//! title's timers keeps its total in milliseconds (`+0`), what a frame left
//! of a millisecond (`+0x18`, added to the next one), its last step in
//! seconds (`+0xC`) and that step in whole milliseconds (`+0x10`). The total
//! uses what was left over, the step's milliseconds do not: they are cut from
//! this frame's length alone. Whatever adds up or takes off `+0x10` therefore
//! runs slow by half a millisecond a frame on average: 1 % at 30 frames a
//! second, 3 % at 60, 5 % at 100. Both whole numbers are in registers where
//! `+0x10` is written; one byte writes the total's (`eax`) in place of the
//! cut one (`edx`), so the steps add up to the total exactly.
//!
//! **Least steps** (`XIAOHU_SHORT_STEPS`, off). Nine movements take the
//! frame's length but never less than a 30th, 60th, 100th or 120th of a
//! second of it (`clamp(step, least, most)`), so in shorter frames they go
//! too far: how people turn, change pace and follow the ground, up to 1.7
//! times too fast at 100 frames a second; people in water twice too fast at
//! 60. The 18 instructions that read those five constants are aimed at five
//! numbers of ours, which hold the title's own value, or this frame's real
//! length where that is shorter. The frame's length is the one of the title's
//! timer without slow motion, so slow motion keeps the least steps it has on
//! the console, and at 30 frames a second or fewer no value changes.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

/// The timers' step: `(timer, seconds, scale, bounded)`.
const TIMER_STEP: usize = 0x222_6040;
/// Its end, from the step in seconds on (`xmm0`) to its return.
const TIMER_END: usize = 0x222_60B3;
const TIMER_END_CODE: [u8; 115] = [
    0xC5, 0xFA, 0x10, 0x49, 0x18, 0xC5, 0xFA, 0x10, 0x15, 0x68, 0x3B, 0xF3, //
    0x03, 0xC4, 0xE2, 0x79, 0x99, 0x0D, 0xFB, 0x3D, 0xF3, 0x03, 0xC5, 0xF2, //
    0x59, 0xCA, 0xC4, 0xE3, 0x71, 0x0A, 0xD9, 0x0B, 0xC4, 0xE1, 0xFA, 0x2C, //
    0xC1, 0xC5, 0xF2, 0x5C, 0xCB, 0xC5, 0xFA, 0x11, 0x49, 0x18, 0xC5, 0xFA, //
    0x59, 0xCA, 0xC5, 0xFA, 0x11, 0x41, 0x0C, 0xC4, 0xE1, 0xFA, 0x2C, 0xD1, //
    0xC5, 0xFA, 0x10, 0x0D, 0xE1, 0x0D, 0xDA, 0x03, 0x89, 0x51, 0x10, 0xC5, //
    0xF2, 0x5E, 0xC0, 0xC4, 0xE2, 0x79, 0x58, 0x0D, 0x71, 0xD6, 0xD1, 0x03, //
    0xC4, 0xE3, 0x71, 0x22, 0xC8, 0x00, 0xC5, 0xFA, 0x11, 0x41, 0x14, 0x48, //
    0x8B, 0x11, 0xC4, 0xE1, 0xF9, 0x6E, 0xC2, 0x89, 0x51, 0x08, 0xC5, 0xF9, //
    0xFE, 0xC1, 0xC5, 0xF9, 0xD6, 0x01, 0xC3,
];
/// In [`TIMER_END_CODE`]: `mov [rcx+0x10], edx`.
const STEP_MS_AT: usize = 0x44;
const STEP_MS_CUT: [u8; 3] = [0x89, 0x51, 0x10];
/// `mov [rcx+0x10], eax`.
const STEP_MS_CARRIED: [u8; 3] = [0x89, 0x41, 0x10];

/// The update's last timer step of a frame: the timer without slow motion.
const LAST_STEP: usize = 0x222_68F2;
const LAST_STEP_CALL: [u8; 5] = [0xE8, 0x49, 0xF7, 0xFF, 0xFF];
/// In a timer: the last step in seconds, and in whole milliseconds.
const STEP_SECONDS: usize = 0xC;
const STEP_MS: usize = 0x10;

/// The shortest frame followed. Some of the movements divide by their step.
const SHORTEST: f32 = 1.0 / 1000.0;

/// One of the title's least steps: a time, and what the code multiplies it by.
struct Least {
    seconds: f32,
    times: f32,
}

impl Least {
    /// The value to use in a frame of `step` seconds: the title's own unless
    /// the frame is shorter (or its length is no length).
    fn within(&self, step: f32) -> f32 {
        let seconds = if step > 0.0 { self.seconds.min(step.max(SHORTEST)) } else { self.seconds };
        seconds * self.times
    }
}

const LEASTS: [Least; 5] = [
    Least { seconds: 1.0 / 30.0, times: 1.0 },
    Least { seconds: 1.0 / 60.0, times: 1.0 },
    Least { seconds: 1.0 / 100.0, times: 1.0 },
    Least { seconds: 1.0 / 120.0, times: 1.0 },
    // The same 120th, already multiplied: compared with it, then ten of it used.
    Least { seconds: 1.0 / 120.0, times: 10.0 },
];

/// An instruction that reads one of the constants, and which one.
struct Read {
    rva: usize,
    code: &'static [u8],
    least: usize,
}

const fn read(rva: usize, code: &'static [u8], least: usize) -> Read {
    Read { rva, code, least }
}

const READS: [Read; 18] = [
    // People in water.
    read(0x088_EA1B, &[0xC5, 0x3A, 0xC2, 0x05, 0x90, 0xCC, 0x8C, 0x05, 0x01], 0),
    read(0x088_EA24, &[0xC4, 0x62, 0x79, 0x18, 0x25, 0x87, 0xCC, 0x8C, 0x05], 0),
    // An entity's own step, else the game's.
    read(0x0B7_4DF6, &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0x11, 0x50, 0x5E, 0x05], 1),
    read(0x0B7_4E03, &[0xC5, 0xFA, 0xC2, 0x05, 0x04, 0x50, 0x5E, 0x05, 0x01], 1),
    read(0x124_21E0, &[0xC5, 0xB2, 0xC2, 0x0D, 0x27, 0x7C, 0xF1, 0x04, 0x01], 1),
    read(0x124_21E9, &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0x1E, 0x7C, 0xF1, 0x04], 1),
    read(0x31E_5C7F, &[0xC5, 0xCA, 0xC2, 0x0D, 0x88, 0x41, 0xF7, 0x02, 0x01], 1),
    read(0x31E_5C88, &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0x7F, 0x41, 0xF7, 0x02], 1),
    read(0x31E_69C7, &[0xC5, 0x82, 0xC2, 0x0D, 0x40, 0x34, 0xF7, 0x02, 0x01], 1),
    read(0x31E_69D0, &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0x37, 0x34, 0xF7, 0x02], 1),
    read(0x199_03F9, &[0xC5, 0x72, 0x5F, 0x05, 0xF3, 0x9A, 0x7C, 0x04], 2),
    read(0x199_16EC, &[0xC5, 0xE2, 0x5F, 0x1D, 0x00, 0x88, 0x7C, 0x04], 2),
    read(0x083_3BA4, &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0x3F, 0x60, 0x92, 0x05], 3),
    read(0x083_3BB9, &[0xC5, 0xFA, 0xC2, 0x05, 0x2A, 0x60, 0x92, 0x05, 0x01], 3),
    read(0x0F0_A7AD, &[0xC5, 0x42, 0xC2, 0x05, 0x36, 0xF4, 0x24, 0x05, 0x01], 3),
    read(0x0F0_A7B6, &[0xC4, 0x62, 0x79, 0x18, 0x25, 0x2D, 0xF4, 0x24, 0x05], 3),
    read(0x09E_5DAA, &[0xC5, 0xBA, 0xC2, 0x05, 0x39, 0x3E, 0x77, 0x05, 0x01], 3),
    read(0x09E_5DB3, &[0xC4, 0xE2, 0x79, 0x18, 0x0D, 0x78, 0x44, 0x77, 0x05], 4),
];

impl Read {
    /// Where the 32-bit displacement stands: after a two- or three-byte VEX
    /// prefix, the opcode and its operand byte.
    fn field(&self) -> usize {
        if self.code[0] == 0xC4 { 5 } else { 4 }
    }

    /// The constant's place in the image.
    fn constant(&self) -> usize {
        let f = self.field();
        let away = i32::from_le_bytes([self.code[f], self.code[f + 1], self.code[f + 2], self.code[f + 3]]);
        (self.rva + self.code.len()).wrapping_add_signed(away as isize)
    }

    /// The same instruction, in an image at `base`, reading `data`.
    fn aimed(&self, base: usize, data: usize) -> Option<Vec<u8>> {
        let away = i32::try_from(data as i64 - (base + self.rva + self.code.len()) as i64).ok()?;
        let mut code = self.code.to_vec();
        let f = self.field();
        code[f..f + 4].copy_from_slice(&away.to_le_bytes());
        Some(code)
    }
}

/// Whether `code` stands at `rva` of the image.
///
/// # Safety
/// `base..base + size` must be readable (the mapped title image).
unsafe fn stands(base: usize, size: usize, rva: usize, code: &[u8]) -> bool {
    rva.checked_add(code.len()).is_some_and(|end| end <= size)
        // SAFETY: inside the caller's image.
        && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } == code
}

/// Makes the step in whole milliseconds the one the total took.
///
/// # Safety
/// `base..base + size` must be the mapped title image before any title thread executes.
pub(crate) unsafe fn carry_milliseconds(base: usize, size: usize) -> Result<(), String> {
    // SAFETY: the caller's image.
    if !unsafe { stands(base, size, TIMER_END, &TIMER_END_CODE) } {
        return Err(format!("other code at title+{TIMER_END:#x}"));
    }
    // SAFETY: checked above; the same instruction from another register, which
    // holds the total's whole milliseconds there; no title thread runs yet.
    unsafe { xiaohu_loader::patch(base + TIMER_END + STEP_MS_AT, &STEP_MS_CUT, &STEP_MS_CARRIED) }
        .map_err(|e| e.to_string())
}

/// The title's timer step, for [`last_step`].
static OWN_STEP: AtomicUsize = AtomicUsize::new(0);
/// The five numbers the reads are aimed at (0: they are not).
static LEASTS_AT: AtomicUsize = AtomicUsize::new(0);
/// Milliseconds the timer without slow motion went on, and the sum of its
/// steps in whole milliseconds (both wrap).
static TOTAL_MS: AtomicU32 = AtomicU32::new(0);
static STEPS_MS: AtomicU32 = AtomicU32::new(0);

/// `(milliseconds of the total, milliseconds of the steps)` so far.
pub(crate) fn counted() -> (u32, u32) {
    (TOTAL_MS.load(Relaxed), STEPS_MS.load(Relaxed))
}

/// Writes the least steps for a frame of `step` seconds.
///
/// # Safety
/// `at` is a block of [`LEASTS`]`.len()` aligned `f32` of ours.
unsafe fn hold(at: usize, step: f32) {
    for (n, least) in LEASTS.iter().enumerate() {
        // SAFETY: the caller's block; title threads read it meanwhile, one aligned number at a time.
        unsafe { AtomicU32::from_ptr((at as *mut u32).add(n)) }.store(least.within(step).to_bits(), Relaxed);
    }
}

/// In place of the update's last timer step: the step, then what it tells.
///
/// # Safety
/// Called by the title there: `timer` is its timer, [`OWN_STEP`] its function.
unsafe extern "system" fn last_step(timer: *mut u8, seconds: f32, scale: f32, bounded: u8) {
    // SAFETY: the timer's fields (see the module) are aligned `u32` / `f32`,
    // written by this thread alone; the function is the title's own.
    unsafe {
        let own: unsafe extern "system" fn(*mut u8, f32, f32, u8) = std::mem::transmute(OWN_STEP.load(Relaxed));
        let before = timer.cast::<u32>().read_volatile();
        own(timer, seconds, scale, bounded);
        let total = timer.cast::<u32>().read_volatile().wrapping_sub(before);
        TOTAL_MS.fetch_add(total, Relaxed);
        STEPS_MS.fetch_add(timer.add(STEP_MS).cast::<u32>().read_volatile(), Relaxed);
        let at = LEASTS_AT.load(Relaxed);
        if at != 0 {
            hold(at, timer.add(STEP_SECONDS).cast::<f32>().read_volatile());
        }
    }
}

/// Aims `reads` at numbers of ours, which hold the title's own values until
/// [`last_step`] tells of a shorter frame. All or none.
///
/// # Safety
/// `base..base + size` must be the mapped title image before any title thread executes.
unsafe fn aim(base: usize, size: usize, reads: &[Read]) -> Result<usize, String> {
    for r in reads {
        // SAFETY: the caller's image.
        if !unsafe { stands(base, size, r.rva, r.code) } {
            return Err(format!("other code at title+{:#x}", r.rva));
        }
        let own = LEASTS[r.least].within(f32::MAX);
        // SAFETY: as above.
        if !unsafe { stands(base, size, r.constant(), &own.to_le_bytes()) } {
            return Err(format!("title+{:#x} does not read {own}", r.rva));
        }
    }
    let first = reads.first().ok_or("nothing to aim")?;
    let at = xiaohu_loader::near_data(base + first.rva, LEASTS.len() * size_of::<f32>()).map_err(|e| e.to_string())?;
    // SAFETY: the block just made, page aligned.
    unsafe { hold(at, f32::MAX) };
    let aimed: Option<Vec<Vec<u8>>> = reads.iter().map(|r| r.aimed(base, at + r.least * size_of::<f32>())).collect();
    let aimed = aimed.ok_or("out of a 32-bit displacement's reach")?;
    for (n, (r, new)) in reads.iter().zip(&aimed).enumerate() {
        // SAFETY: checked above; the same instruction with another address; no title thread runs yet.
        if let Err(e) = unsafe { xiaohu_loader::patch(base + r.rva, r.code, new) } {
            for (r, new) in reads.iter().zip(&aimed).take(n) {
                // SAFETY: as above, back to the title's own.
                let _ = unsafe { xiaohu_loader::patch(base + r.rva, new, r.code) };
            }
            return Err(e.to_string());
        }
    }
    Ok(at)
}

/// Follows the title's last timer step of each frame, for [`counted`] and,
/// with `short_steps`, for the least steps.
///
/// # Safety
/// `base..base + size` must be the mapped title image before any title thread executes.
pub(crate) unsafe fn follow(base: usize, size: usize, short_steps: bool) -> Result<(), String> {
    // SAFETY: the caller's image.
    if !unsafe { stands(base, size, LAST_STEP, &LAST_STEP_CALL) } {
        return Err(format!("other code at title+{LAST_STEP:#x}"));
    }
    OWN_STEP.store(base + TIMER_STEP, Relaxed);
    // SAFETY: a direct call of the timers' step, whose signature `last_step` has; no title thread runs yet.
    unsafe { xiaohu_loader::call_site(base + LAST_STEP, &LAST_STEP_CALL, last_step as *const () as usize) }
        .map_err(|e| e.to_string())?;
    if short_steps {
        // SAFETY: the caller's image.
        LEASTS_AT.store(unsafe { aim(base, size, &READS) }?, Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    /// A page that runs `code`, with `data` at 0x100. Freed by the caller.
    unsafe fn page(code: &[u8], data: &[u32]) -> usize {
        // SAFETY: a fresh private page, written before it runs.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null() && code.len() <= 0x100);
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
            std::ptr::copy_nonoverlapping(data.as_ptr(), page.cast::<u8>().add(0x100).cast(), data.len());
            page as usize
        }
    }

    unsafe fn free(page: usize) {
        // SAFETY: a page of `page`.
        assert_ne!(unsafe { VirtualFree(page as *mut _, 0, MEM_RELEASE) }, 0);
    }

    /// The title's own end of a timer step, run with and without the byte:
    /// the total is the same, and only with it do the steps add up to it.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_steps_in_milliseconds_add_up_to_the_total() {
        if !std::arch::is_x86_feature_detected!("avx2") || !std::arch::is_x86_feature_detected!("fma") {
            return;
        }
        assert_eq!(TIMER_END_CODE[STEP_MS_AT..STEP_MS_AT + 3], STEP_MS_CUT);
        let run = |carried: bool, rate: f32| {
            // `fn(timer: rcx, step: xmm1)`: the step goes to xmm0 first.
            let mut code = vec![0xC5, 0xF8, 0x28, 0xC1];
            code.extend_from_slice(&TIMER_END_CODE);
            // Its four constants (1000, 0.001, 1.0 and the integer 1) at 0x100.
            for (n, field) in [0x9, 0x12, 0x40, 0x50].into_iter().enumerate() {
                let field = field + 4;
                let away = (0x100 + 4 * n - (field + 4)) as i32;
                code[field..field + 4].copy_from_slice(&away.to_le_bytes());
            }
            if carried {
                code[4 + STEP_MS_AT..][..3].copy_from_slice(&STEP_MS_CARRIED);
            }
            // SAFETY: our page of whole instructions that write 0x1C bytes at their first argument.
            unsafe {
                let page = page(&code, &[1000f32.to_bits(), 0.001f32.to_bits(), 1f32.to_bits(), 1]);
                let step: extern "system" fn(*mut u32, f32) = std::mem::transmute(page);
                let mut timer = [0u32; 8];
                let (mut steps, mut real) = (0u64, 0f64);
                for n in 0..5000u32 {
                    let seconds = (1.0 + 0.2 * ((n * 7919 % 1000) as f32 / 1000.0 - 0.5)) / rate;
                    step(timer.as_mut_ptr(), seconds);
                    steps += u64::from(timer[4]);
                    real += f64::from(seconds) * 1000.0;
                    assert_eq!((timer[1], timer[3]), (n + 1, seconds.to_bits()));
                }
                free(page);
                assert!((f64::from(timer[0]) - real).abs() < 30.0, "{} ms of {real}", timer[0]);
                (u64::from(timer[0]), steps)
            }
        };
        for rate in [30.0, 60.0, 100.0, 144.0] {
            let (total, steps) = run(false, rate);
            assert!(total - steps > 1500, "at {rate}: the title loses {} ms of {total}", total - steps);
            let (same, steps) = run(true, rate);
            assert_eq!((same, steps), (total, total), "at {rate}");
        }
    }

    #[test]
    fn a_least_step_is_the_titles_own_until_a_frame_is_shorter() {
        for least in &LEASTS {
            let own = least.seconds * least.times;
            for step in [f32::MAX, 1.0, 1.0 / 15.0, 1.0 / 30.0, least.seconds, 0.0, -1.0, f32::NAN] {
                assert_eq!(least.within(step).to_bits(), own.to_bits(), "{step}");
            }
            for step in [least.seconds * 0.99, 1.0 / 144.0, 1.0 / 240.0] {
                assert_eq!(least.within(step), step * least.times);
            }
            assert_eq!(least.within(1.0e-6), SHORTEST * least.times);
        }
    }

    /// The displacements of the build reach the constants found there, each
    /// one's own, and no two instructions overlap.
    #[test]
    fn the_reads_name_five_constants() {
        let at = [0x615_B6B4, 0x615_9E10, 0x615_9EF4, 0x615_9BEC, 0x615_A234];
        for r in &READS {
            assert_eq!(r.constant(), at[r.least], "title+{:#x}", r.rva);
            let new = r.aimed(0, 0x900_0000).unwrap();
            let f = r.field();
            assert_eq!((&new[..f], &new[f + 4..]), (&r.code[..f], &r.code[f + 4..]), "only the address");
            let placed = Read { rva: r.rva, code: Box::leak(new.into_boxed_slice()), least: r.least };
            assert_eq!(placed.constant(), 0x900_0000);
            assert!(READS.iter().all(|o| o.rva == r.rva || o.rva + o.code.len() <= r.rva || r.rva + r.code.len() <= o.rva));
        }
        assert!(READS[0].aimed(0, 1 << 40).is_none());
        let end = LAST_STEP + LAST_STEP_CALL.len();
        let away = i32::from_le_bytes(LAST_STEP_CALL[1..].try_into().unwrap());
        assert_eq!(end.wrapping_add_signed(away as isize), TIMER_STEP);
    }

    /// The title's clamp to a 60th and a tenth of a second (title+0xb74dee),
    /// run before and after, and the hook that tells it the frame's length.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn an_aimed_clamp_follows_short_frames_and_keeps_long_ones() {
        if !std::arch::is_x86_feature_detected!("avx") {
            return;
        }
        const CLAMP: [u8; 37] = [
            0xC5, 0xFA, 0x10, 0x0D, 0xF8, 0, 0, 0, // vmovss xmm1, [0x100]
            0xC4, 0xE2, 0x79, 0x18, 0x15, 0xF3, 0, 0, 0, // vbroadcastss xmm2, [0x104]
            0xC5, 0xF2, 0x5D, 0xC8, // vminss xmm1, xmm1, xmm0
            0xC5, 0xFA, 0xC2, 0x05, 0xE6, 0, 0, 0, 0x01, // vcmpltss xmm0, xmm0, [0x104]
            0xC4, 0xE3, 0x71, 0x4A, 0xC2, 0x00, // vblendvps xmm0, xmm1, xmm2, xmm0
            0xC3,
        ];
        const HERE: [Read; 2] = [
            read(0x08, &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0xF3, 0, 0, 0], 1),
            read(0x15, &[0xC5, 0xFA, 0xC2, 0x05, 0xE6, 0, 0, 0, 0x01], 1),
        ];
        // A timer step that does what the hook reads: the total and both steps.
        unsafe extern "system" fn own(timer: *mut u8, seconds: f32, scale: f32, _: u8) {
            // SAFETY: the test's eight words.
            unsafe {
                *timer.cast::<u32>() += 7;
                timer.add(STEP_SECONDS).cast::<f32>().write(seconds * scale);
                timer.add(STEP_MS).cast::<u32>().write(6);
            }
        }
        let least = 1f32 / 60.0;
        // SAFETY: our own page and words; the statics are used by this test alone.
        unsafe {
            let page = page(&CLAMP, &[0.1f32.to_bits(), least.to_bits()]);
            let clamp: extern "system" fn(f32) -> f32 = std::mem::transmute(page);
            assert_eq!([0.01, 1.0 / 30.0, 0.5].map(|v| clamp(v)), [least, 1.0 / 30.0, 0.1]);

            let wrong = [read(0x08, HERE[0].code, 1), read(0x15, &[0x90; 9], 1)];
            assert!(aim(page, 4096, &wrong).is_err());
            assert!(aim(page, 4096, &[read(0x08, HERE[0].code, 2)]).is_err(), "another constant");
            assert!(aim(page, 0x10, &HERE).is_err(), "outside the image");
            assert!(stands(page, 4096, 0, &CLAMP), "a refusal writes nothing");

            let at = aim(page, 4096, &HERE).unwrap();
            assert_eq!([0.01, 1.0 / 30.0, 0.5].map(|v| clamp(v)), [least, 1.0 / 30.0, 0.1], "the title's own at first");
            OWN_STEP.store(own as *const () as usize, Relaxed);
            LEASTS_AT.store(at, Relaxed);
            let (total, steps) = counted();
            let mut timer = [0u32; 8];
            for rate in [100.0f32, 240.0] {
                last_step(timer.as_mut_ptr().cast(), 1.0 / rate, 1.0, 1);
                assert_eq!([1.0 / rate, 1.0 / 30.0, 0.5].map(|v| clamp(v)), [1.0 / rate, 1.0 / 30.0, 0.1]);
            }
            last_step(timer.as_mut_ptr().cast(), 1.0 / 30.0, 1.0, 1);
            assert_eq!(clamp(0.01), least, "a long frame has the title's own least step");
            assert_eq!(counted(), (total + 21, steps + 18));
            LEASTS_AT.store(0, Relaxed);
            free(page);
        }
    }
}
