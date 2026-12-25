//! How many ray-tracing bottom levels the title hands over in one call
//! (`XIAOHU_RT_BIG_BATCHES`).
//!
//! The title gathers the moving bodies of a frame and gives them to
//! `BuildRaytracingAccelerationStructureBatched2X` 16 at a time. Between two
//! such calls it records no wait of its own: it waits only when its scratch
//! buffer is used up, and then starts again at the buffer's front. So the
//! calls between two of its waits may run beside each other on the console.
//! Our layer sees each call alone: it decodes, waits, builds and waits again
//! for every 16 bodies.
//!
//! The sites raise the 16 to 64, in both copies of the function (build
//! 1.0.2.1: `0xFE4E50` and `0x2490110`, one for each kind of list):
//! - `mov eax, 500h` before the stack probe: room for 16 descriptions of 80
//!   bytes on the stack, now for 64;
//! - `cmp ebx, 0Fh; ja`: hand over what is gathered, now at 64.
//!
//! The title's own wait at the end of its scratch buffer stays as it is, and
//! so does its other loop (`cmp r8d, 10h`), which only shares the larger room
//! on the stack.
//!
//! Only for the host's builder: the title's own library may count on 16.

use crate::weather::Site;

/// Descriptions in one call, as the title has it and with the switch on.
pub const TITLE_BATCH: usize = 16;
pub const BIG_BATCH: usize = 64;
/// Bytes of one description.
pub const DESCRIPTION: usize = 80;

const ROOM_OLD: &[u8] = &[0xB8, 0x00, 0x05, 0x00, 0x00];
const ROOM_NEW: &[u8] = &[0xB8, 0x00, 0x14, 0x00, 0x00];
// (with the `ja` behind it, which stays)
const FULL_OLD: &[u8] = &[0x83, 0xFB, 0x0F, 0x77, 0x12];
const FULL_NEW: &[u8] = &[0x83, 0xFB, 0x3F, 0x77, 0x12];

/// Room first: a write that fails half way leaves too much room, never too little.
const BUILD_1021: [Site; 4] = [
    Site { rva: 0xFE_4F3D, old: ROOM_OLD, new: ROOM_NEW },
    Site { rva: 0x249_01FD, old: ROOM_OLD, new: ROOM_NEW },
    Site { rva: 0xFE_4FB3, old: FULL_OLD, new: FULL_NEW },
    Site { rva: 0x249_0273, old: FULL_OLD, new: FULL_NEW },
];

/// The sites for the build with this BLAKE3 hash, if there are any.
pub fn build(blake3_hex: &str) -> Option<&'static [Site]> {
    const SITES: &[Site] = &BUILD_1021;
    blake3_hex
        .eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        .then_some(SITES)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number in `mov eax, imm32`.
    fn room(bytes: &[u8]) -> usize {
        assert_eq!(bytes[0], 0xB8);
        u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize
    }

    #[test]
    fn the_stack_has_room_for_every_description_of_a_call() {
        assert_eq!(room(ROOM_OLD), TITLE_BATCH * DESCRIPTION);
        assert_eq!(room(ROOM_NEW), BIG_BATCH * DESCRIPTION);
        // `ja` with the count so far: at one above the number the call goes out.
        assert_eq!(usize::from(FULL_OLD[2]) + 1, TITLE_BATCH);
        assert_eq!(usize::from(FULL_NEW[2]) + 1, BIG_BATCH);
        // The byte is signed: from 80h on it would mean a huge number.
        assert!(FULL_NEW[2] < 0x80);
    }

    #[test]
    fn the_sites_keep_their_length_and_lie_apart() {
        for (i, a) in BUILD_1021.iter().enumerate() {
            assert_eq!(a.old.len(), a.new.len());
            assert_ne!(a.old, a.new);
            for b in &BUILD_1021[i + 1..] {
                assert!(a.rva + a.len() <= b.rva || b.rva + b.len() <= a.rva);
            }
        }
        // Both copies of the function are changed at the same places.
        assert_eq!(BUILD_1021[0].rva - 0xFE_4E50, BUILD_1021[1].rva - 0x249_0110);
        assert_eq!(BUILD_1021[2].rva - 0xFE_4E50, BUILD_1021[3].rva - 0x249_0110);
    }

    #[test]
    fn the_sites_are_for_the_build_we_know() {
        assert!(crate::KNOWN_BUILDS.iter().any(|b| build(b.blake3).is_some()));
        assert!(build("00").is_none());
    }
}
