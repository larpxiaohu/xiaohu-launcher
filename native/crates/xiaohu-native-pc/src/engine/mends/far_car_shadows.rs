//! Moving cars past ~12 m keep their sun shadows in cascades 2 and 3 (`XIAOHU_NATIVE_FAR_CAR_SHADOWS=1`; off by itself).
//!
//! **What goes wrong.** `AddEntitiesToCascadeShadows` (`+0x25FADE0`) filters every visible entity
//! into the four sun-shadow cascade render lists (`C0`..`C3`, reaching ~3, 11, 40 and 160 m). Two
//! CPU gates inside it drop vehicles from the far cascades:
//! 1. **Projected sun-shadow area cull (`+0x25FAF83..+0x25FB158`):** entities whose
//!    `thing+0x14 >= 0` (`PARTS_WORD` sign bit clear) and `thing+0x138` is `0x06` or `0x1B` have
//!    their Cascade 2 (`bit 2`) and Cascade 3 (`bit 3`) mask bits cleared in `[rsp+0x70]` unless
//!    their sun-projected AABB area exceeds `[0x1484DD140][cascade]`.
//! 2. **RT-split far-cascade gate (`+0x25FB481..+0x25FB4A5`):** when `0x14082F600() >> 8` marks a
//!    cascade as split/excluded (`bit 3` = Cascade 3 in the 3-cascade Series X profile, or
//!    `bits 2..3` in a 2-cascade profile), every entity that lacks the static/SLOD3 flags is
//!    skipped (`jmp +0x25FBD2C`), leaving Cascade 3 with zero vehicle draws.
//!
//! **What this does.** Two minimal `call_stub` guards inside `AddEntitiesToCascadeShadows` check
//! `entity+0x30 & 0x1F == 2` (`VEHICLE`, as in `bare_vehicle.rs` and `fast_sim/entity_rates.rs`):
//! - At [`AREA_GATE`] (`+0x25FAF83`), vehicles return `SF = 1` so the following `js +0x25FB184`
//!   skips the Cascade 2/3 projected-area cull and preserves their `[rsp+0x70]` cascade mask.
//! - At [`CASCADE_GATE`] (`+0x25FB486`), vehicles return `ZF = 1` so the following `je +0x25FB4AA`
//!   enters the normal cascade drawlist path (`+0x25FB776`) instead of dropping out on gated far
//!   cascades.
//!
//! Every non-vehicle entity runs the exact original instructions with unchanged flags and registers.

use xiaohu_native_loader::DetourError;

use super::{Mend, Site};

pub(super) const MEND: Mend = Mend {
    switch: "XIAOHU_NATIVE_FAR_CAR_SHADOWS",
    by_itself: false,
    does: "moving vehicles stay in the far sun-shadow cascades",
    sites: &SITES,
    place,
};

/// `AddEntitiesToCascadeShadows` entry (`push r15..rbx`).
const ENTRY: usize = 0x25F_ADE0;
#[rustfmt::skip]
const ENTRY_CODE: [u8; 12] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
];

/// Gate 1 context (`+0x25FAF73..+0x25FAF95`): zero-threshold skip, `cmp word [rcx+0x14], 0`,
/// `js +0x25FB184`, and `mov r9b, [rcx+0x138]`.
const AREA_CONTEXT: usize = 0x25F_AF73;
#[rustfmt::skip]
const AREA_CONTEXT_CODE: [u8; 34] = [
    0xC5, 0xF8, 0xC2, 0xCE, 0x04,             // vcmpneqps xmm1, xmm0, xmm6
    0xC4, 0xE2, 0x79, 0x0E, 0xC9,             // vtestps xmm1, xmm1
    0x0F, 0x84, 0x01, 0x02, 0x00, 0x00,       // je +0x25FB184
    0x66, 0x83, 0x79, 0x14, 0x00,             // cmp word [rcx+0x14], 0  <-- AREA_GATE
    0x0F, 0x88, 0xF6, 0x01, 0x00, 0x00,       // js +0x25FB184
    0x44, 0x8A, 0x89, 0x38, 0x01, 0x00, 0x00, // mov r9b, [rcx+0x138]
];

/// `cmp word [rcx+0x14], 0` right before `js +0x25FB184`. `r15` is the entity (`[r15+0x30] & 0x1F`
/// is its kind; `2` is a vehicle) and `r8` is dead on both paths out of the branch.
const AREA_GATE: usize = 0x25F_AF83;
const AREA_GATE_CODE: [u8; 5] = [0x66, 0x83, 0x79, 0x14, 0x00];

/// `mov [rsp+0x70], r9d`: where the projected-area cull writes back the reduced cascade mask.
const AREA_STORE: usize = 0x25F_B158;
const AREA_STORE_CODE: [u8; 5] = [0x44, 0x89, 0x4C, 0x24, 0x70];

/// Gate 2 context (`+0x25FB474..+0x25FB494`): per-cascade bit test, `mov eax, 1`,
/// `shlx eax, eax, esi; test eax, r9d`, `je +0x25FB4AA`, and `test r8b, 0x10`.
const CASCADE_CONTEXT: usize = 0x25F_B474;
#[rustfmt::skip]
const CASCADE_CONTEXT_CODE: [u8; 32] = [
    0x8B, 0x44, 0x24, 0x70,                   // mov eax, [rsp+0x70]
    0x0F, 0xA3, 0xF0,                         // bt eax, esi
    0x0F, 0x83, 0xAB, 0x08, 0x00, 0x00,       // jae +0x25FBD2C
    0xB8, 0x01, 0x00, 0x00, 0x00,             // mov eax, 1
    0xC4, 0xE2, 0x49, 0xF7, 0xC0,             // shlx eax, eax, esi      <-- CASCADE_GATE
    0x44, 0x85, 0xC8,                         // test eax, r9d
    0x74, 0x1A,                               // je +0x25FB4AA
    0x41, 0xF6, 0xC0, 0x10,                   // test r8b, 0x10
];

/// `shlx eax, eax, esi; test eax, r9d` right before `je +0x25FB4AA`. `eax` is already overwritten
/// here and dead on every exit path; `r8`, `r9`, `rsi`, `r15` are preserved.
const CASCADE_GATE: usize = 0x25F_B486;
const CASCADE_GATE_CODE: [u8; 8] = [0xC4, 0xE2, 0x49, 0xF7, 0xC0, 0x44, 0x85, 0xC8];

static SITES: [Site; 4] = [
    (ENTRY, &ENTRY_CODE),
    (AREA_CONTEXT, &AREA_CONTEXT_CODE),
    (AREA_STORE, &AREA_STORE_CODE),
    (CASCADE_CONTEXT, &CASCADE_CONTEXT_CODE),
];

/// Stands in for [`AREA_GATE_CODE`]. Vehicles (`([r15+0x30] & 0x1F) == 2`) return `SF = 1`
/// (`2 - 3 = 0xFF`) so `js +0x25FB184` skips the Cascade 2/3 area cull; all other entities run
/// the original `cmp word [rcx+0x14], 0`. Touches only `r8d` (dead on both exits) and flags.
#[rustfmt::skip]
const AREA_STUB: [u8; 26] = [
    0x45, 0x0F, 0xB6, 0x47, 0x30,             // 00 movzx r8d, byte [r15+0x30]
    0x41, 0x80, 0xE0, 0x1F,                   // 05 and r8b, 0x1f
    0x41, 0x80, 0xF8, 0x02,                   // 09 cmp r8b, 2
    0x75, 0x05,                               // 0d jne original
    0x41, 0x80, 0xF8, 0x03,                   // 0f cmp r8b, 3 (SF = 1)
    0xC3,                                     // 13 ret
    // original:
    0x66, 0x83, 0x79, 0x14, 0x00,             // 14 cmp word [rcx+0x14], 0
    0xC3,                                     // 19 ret
];

/// Stands in for [`CASCADE_GATE_CODE`]. Vehicles (`([r15+0x30] & 0x1F) == 2`) return `ZF = 1`
/// so `je +0x25FB4AA` enters the normal cascade drawlist path even on RT-split far cascades;
/// all other entities restore `eax = 1` and run the original `shlx eax, eax, esi; test eax, r9d`.
#[rustfmt::skip]
const CASCADE_STUB: [u8; 28] = [
    0x41, 0x0F, 0xB6, 0x47, 0x30,             // 00 movzx eax, byte [r15+0x30]
    0x24, 0x1F,                               // 05 and al, 0x1f
    0x3C, 0x02,                               // 07 cmp al, 2
    0x75, 0x03,                               // 09 jne normal
    0x31, 0xC0,                               // 0b xor eax, eax (ZF = 1)
    0xC3,                                     // 0d ret
    // normal:
    0xB8, 0x01, 0x00, 0x00, 0x00,             // 0e mov eax, 1
    0xC4, 0xE2, 0x49, 0xF7, 0xC0,             // 13 shlx eax, eax, esi
    0x44, 0x85, 0xC8,                         // 18 test eax, r9d
    0xC3,                                     // 1b ret
];

/// # Safety
/// `at` is mapped code no thread executes; if it holds [`AREA_GATE_CODE`], `r15` and `rcx` are as
/// at [`AREA_GATE`] and nothing branches into the instruction.
unsafe fn patch_area(at: usize) -> Result<(), DetourError> {
    // SAFETY: as this function's contract; `call_stub` verifies `AREA_GATE_CODE` before writing.
    unsafe { xiaohu_native_loader::call_stub(at, &AREA_GATE_CODE, &AREA_STUB) }
}

/// # Safety
/// `at` is mapped code no thread executes; if it holds [`CASCADE_GATE_CODE`], `r15`, `esi`, and
/// `r9d` are as at [`CASCADE_GATE`] and nothing branches into the displaced instructions.
unsafe fn patch_cascade(at: usize) -> Result<(), DetourError> {
    // SAFETY: as this function's contract; `call_stub` verifies `CASCADE_GATE_CODE` before writing.
    unsafe { xiaohu_native_loader::call_stub(at, &CASCADE_GATE_CODE, &CASCADE_STUB) }
}

/// # Safety
/// [`Mend::place`].
unsafe fn place(base: usize) -> Result<(), DetourError> {
    // SAFETY: all four sites were just verified by `mends::install`; no title thread runs yet.
    unsafe { patch_area(base + AREA_GATE) }?;
    if let Err(e) = unsafe { patch_cascade(base + CASCADE_GATE) } {
        let mut live = [0u8; AREA_GATE_CODE.len()];
        // SAFETY: `base + AREA_GATE` is mapped code just patched by `patch_area`.
        unsafe { std::ptr::copy_nonoverlapping((base + AREA_GATE) as *const u8, live.as_mut_ptr(), live.len()) };
        if let Err(back) = unsafe { xiaohu_native_loader::patch(base + AREA_GATE, &live, &AREA_GATE_CODE) } {
            tracing::error!("the engine: title+{AREA_GATE:#x} could not be put back: {back}");
        }
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_itself_and_gate_bytes_sit_inside_verified_context() {
        assert!(!MEND.by_itself);
        assert_eq!(MEND.switch, "XIAOHU_NATIVE_FAR_CAR_SHADOWS");
        let area_off = AREA_GATE - AREA_CONTEXT;
        assert_eq!(&AREA_CONTEXT_CODE[area_off..area_off + AREA_GATE_CODE.len()], &AREA_GATE_CODE);
        let cascade_off = CASCADE_GATE - CASCADE_CONTEXT;
        assert_eq!(&CASCADE_CONTEXT_CODE[cascade_off..cascade_off + CASCADE_GATE_CODE.len()], &CASCADE_GATE_CODE);
        assert!(AREA_STUB.len() <= 64 && CASCADE_STUB.len() <= 64);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    mod code {
        use super::*;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
        };

        /// Allocates an executable page containing `bytes`. Never freed: a stub call stays.
        fn exec_page(bytes: &[u8]) -> usize {
            // SAFETY: a page of the test's own.
            unsafe {
                let page = VirtualAlloc(
                    std::ptr::null(),
                    0x1000,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                ) as usize;
                assert_ne!(page, 0);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), page as *mut u8, bytes.len());
                let mut old = 0;
                assert_ne!(VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
                page
            }
        }

        /// `fn(entity, thing) -> 1 if js taken (skips C2/C3 area cull), 0 otherwise`.
        #[rustfmt::skip]
        const AREA_HARNESS: [u8; 28] = [
            0x41, 0x57,                         // push r15
            0x49, 0x89, 0xCF,                   // mov r15, rcx (entity)
            0x48, 0x89, 0xD1,                   // mov rcx, rdx (thing)
            0x66, 0x83, 0x79, 0x14, 0x00,       // cmp word [rcx+0x14], 0 (offset 8)
            0x78, 0x05,                         // js skipped
            0x31, 0xC0,                         // xor eax, eax
            0x41, 0x5F,                         // pop r15
            0xC3,                               // ret
            // skipped:
            0xB8, 0x01, 0x00, 0x00, 0x00,       // mov eax, 1
            0x41, 0x5F,                         // pop r15
            0xC3,                               // ret
        ];
        const AREA_HARNESS_AT: usize = 8;

        /// `fn(entity, cascade, rt_mask) -> 1 if je taken (normal drawlist), 0 if gated`.
        #[rustfmt::skip]
        const CASCADE_HARNESS: [u8; 41] = [
            0x41, 0x57,                         // push r15
            0x56,                               // push rsi
            0x49, 0x89, 0xCF,                   // mov r15, rcx (entity)
            0x89, 0xD6,                         // mov esi, edx (cascade)
            0x45, 0x89, 0xC1,                   // mov r9d, r8d (rt_mask)
            0xB8, 0x01, 0x00, 0x00, 0x00,       // mov eax, 1
            0xC4, 0xE2, 0x49, 0xF7, 0xC0,       // shlx eax, eax, esi (offset 16)
            0x44, 0x85, 0xC8,                   // test eax, r9d
            0x74, 0x06,                         // je normal
            0x31, 0xC0,                         // xor eax, eax
            0x5E,                               // pop rsi
            0x41, 0x5F,                         // pop r15
            0xC3,                               // ret
            // normal:
            0xB8, 0x01, 0x00, 0x00, 0x00,       // mov eax, 1
            0x5E,                               // pop rsi
            0x41, 0x5F,                         // pop r15
            0xC3,                               // ret
        ];
        const CASCADE_HARNESS_AT: usize = 16;

        #[test]
        fn area_gate_skips_cull_for_vehicles_only() {
            let page = exec_page(&AREA_HARNESS);
            // SAFETY: executable harness page; no other thread runs it.
            unsafe {
                patch_area(page + AREA_HARNESS_AT).unwrap();
                let skips: unsafe extern "system" fn(*const u8, *const u8) -> u32 = std::mem::transmute(page);
                let mut entity = [0u8; 0x40];
                let mut thing = [0u8; 0x20];
                for kind in [0u8, 1, 2, 3, 4, 0x22, 0x1F] {
                    entity[0x30] = kind;
                    let is_vehicle = (kind & 0x1F) == 2;
                    for parts_word in [0i16, 1, 0x7FFF, -1, i16::MIN] {
                        thing[0x14..0x16].copy_from_slice(&parts_word.to_le_bytes());
                        let expected = u32::from(is_vehicle || parts_word < 0);
                        assert_eq!(skips(entity.as_ptr(), thing.as_ptr()), expected, "kind={kind:#x} parts={parts_word}");
                    }
                }
            }
        }

        #[test]
        fn cascade_gate_allows_vehicles_into_gated_cascades_only() {
            let page = exec_page(&CASCADE_HARNESS);
            // SAFETY: executable harness page; no other thread runs it.
            unsafe {
                patch_cascade(page + CASCADE_HARNESS_AT).unwrap();
                let normal: unsafe extern "system" fn(*const u8, u32, u32) -> u32 = std::mem::transmute(page);
                let mut entity = [0u8; 0x40];
                for kind in [0u8, 1, 2, 3, 4, 0x42] {
                    entity[0x30] = kind;
                    let is_vehicle = (kind & 0x1F) == 2;
                    for rt_mask in [0x00u32, 0x08, 0x0C] {
                        for cascade in 0u32..4 {
                            let expected = u32::from(is_vehicle || ((1u32 << cascade) & rt_mask) == 0);
                            assert_eq!(
                                normal(entity.as_ptr(), cascade, rt_mask),
                                expected,
                                "kind={kind:#x} cascade={cascade} rt_mask={rt_mask:#x}",
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn other_code_is_left_alone() {
            let mut bad_area = AREA_HARNESS;
            bad_area[AREA_HARNESS_AT + 4] = 0x01;
            let p1 = exec_page(&bad_area);
            assert!(unsafe { patch_area(p1 + AREA_HARNESS_AT) }.is_err());
            let now1 = unsafe { std::slice::from_raw_parts((p1 + AREA_HARNESS_AT) as *const u8, AREA_GATE_CODE.len()) };
            assert_eq!(now1, &bad_area[AREA_HARNESS_AT..AREA_HARNESS_AT + AREA_GATE_CODE.len()]);

            let mut bad_casc = CASCADE_HARNESS;
            bad_casc[CASCADE_HARNESS_AT + 7] = 0xC9;
            let p2 = exec_page(&bad_casc);
            assert!(unsafe { patch_cascade(p2 + CASCADE_HARNESS_AT) }.is_err());
            let now2 = unsafe { std::slice::from_raw_parts((p2 + CASCADE_HARNESS_AT) as *const u8, CASCADE_GATE_CODE.len()) };
            assert_eq!(now2, &bad_casc[CASCADE_HARNESS_AT..CASCADE_HARNESS_AT + CASCADE_GATE_CODE.len()]);
        }
    }
}
