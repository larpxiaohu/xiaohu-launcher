//! Where the engine has what the walk calls and reads (`b99f876b`). After EngineHook's table of places (see [`super`]).
use std::sync::atomic::Ordering::Acquire;

use xiaohu_native_ray_gather::fade::Fades;
use xiaohu_native_ray_gather::mem::Memory;
use xiaohu_native_ray_gather::world::World;

pub(super) const WALK: usize = 0x326_1FD0;

// What the walk calls and the commit calls too.
pub(super) const GEOMETRY: usize = 0x29_1A00;
pub(super) const INSTANCE: usize = 0x4E9_3BD0;
/// In the order of `ARMS`: kinds 0 and 15h, composites, 19h, 8, simple models, 2, 17h.
pub(super) const GIVEN: [usize; 7] = [0x326_6D10, 0x6A_8870, 0x515_F6E0, 0x326_8480, 0x536_D5F0, 0x326_8D30, 0x326_94E0];
pub(super) const NEAR: usize = 0x326_9CD0;
pub(super) const TAIL: usize = 0x326_BE60;
pub(super) const TAGGED: usize = 0x6A_8720;
pub(super) const BUILD_RECORD: usize = 0x4EE_0570;
pub(super) const ENTITY_RECORD: usize = 0x509_4FA0;
pub(super) const TAG_ROW: usize = 0x531_0DD0;
pub(super) const TOUCH: [usize; 2] = [0x4E8_9F90, 0x4E2_F880];
pub(super) const HEIGHT_PLACE: usize = 0x4E9_4180;
pub(super) const KIND_RECORD: usize = 0x6A_87C0;
pub(super) const POOL_ROOM: usize = 0x4EE_01B0;
/// The second for a body's own geometry.
pub(super) const BODY_GEOMETRY_FOR: [usize; 2] = [0x552_D4C0, 0x326_B1E0];
pub(super) const CURVE: usize = 0x4DA_CF70;
pub(super) const MARK: usize = 0x261_EE30;
pub(super) const GROW_MARKED_ROWS: usize = 0x5D4_2850;

// What the look asks. All of them only read.
pub(super) const TAN: usize = 0x5F4_0840;
pub(super) const HANDLE_FLAG: usize = 0x4E3_E340;
pub(super) const LEVEL_FOR: usize = 0x52E_C9D0;
pub(super) const MODEL_TEST_A: usize = 0x4EC_8070;
pub(super) const MODEL_TEST_B: usize = 0x4EC_AFF0;
pub(super) const KIND9_POOL: usize = 0x4E9_29D0;
pub(super) const KIND9_SECOND: usize = 0x4E4_C850;
/// In the pool's record: what the second question is asked with.
pub(super) const KIND9_KEY: usize = 0x58;
pub(super) const KIND9_FLAGS: usize = 0x84;
pub(super) const BODY_PICTURE: usize = 0x173_6B20;
pub(super) const BODY_FRAME: usize = 0x261_DF20;
pub(super) const STRAND_ROOM: usize = 0x554_F7C0;
/// What holds the model of a composite's part: of the levels before the third, and of that one.
pub(super) const PART_MODEL: [usize; 2] = [0x4E5_1EE0, 0x4E5_1ED0];
pub(super) const FADE_SHARED: usize = 0x4E6_5350;
pub(super) const FADE_SHARED_FIRST: usize = 0x4E6_56E0;
pub(super) const FADE_OWN: usize = 0x557_9B90;
pub(super) const FADE_OWN_FIRST: usize = 0x4ED_F480;

/// In the table of a thing's class.
pub(super) mod slot {
    pub(in super::super) const MATRIX: usize = 0xA0;
    pub(in super::super) const BOUNDS: usize = 0xB0;
    pub(in super::super) const CENTRE: usize = 0xC0;
    pub(in super::super) const SHAPE_SWITCH: usize = 0xE0;
    pub(in super::super) const SHAPE: usize = 0xF8;
    pub(in super::super) const SHAPE_OTHER: usize = 0x100;
    pub(in super::super) const FADE: usize = 0x178;
    pub(in super::super) const FADE_FIRST: usize = 0x180;
    /// ... and of a part's.
    pub(in super::super) const PART_DRAWN: usize = 0x60;
    pub(in super::super) const PART_TYPE: usize = 0x68;
}

/// The thread's kind, in its block of the program's thread-local data.
const THREAD_KIND: usize = 0x12D8;

// The engine's data.
pub(super) const BUILD_WORD: usize = 0x840_D918;
const FADE_COPIES: usize = 0xA15_E080;
const FADE_STEP: usize = 0x615_9CE0;
const FADE_PICK: usize = 0x617_2270;
const ONE: usize = 0x5FC_6ED8;
/// The heap of kept records of materials, and where in it its beginning is.
const KEPT_HEAP: usize = 0x840_63E0;
const KEPT_HEAP_BEGIN: u64 = 0x20;

/// An address in the engine, for the walk's memory.
#[inline]
pub(super) fn at(place: usize) -> u64 {
    (super::BASE.load(Acquire) + place) as u64
}

pub(super) fn fades() -> Fades {
    Fades {
        slot: slot::FADE as u64,
        slot_first: slot::FADE_FIRST as u64,
        shared: at(FADE_SHARED),
        shared_first: at(FADE_SHARED_FIRST),
        own: at(FADE_OWN),
        own_first: at(FADE_OWN_FIRST),
        copies: at(FADE_COPIES),
        one: at(ONE),
        step: at(FADE_STEP),
        pick: at(FADE_PICK),
    }
}

/// The calling thread's kind; none on a thread without the program's data.
pub(super) fn thread_kind() -> Option<u32> {
    match crate::engine::thread_block() {
        0 => None,
        // SAFETY: the thread's own block.
        block => Some(unsafe { crate::title::get(block + THREAD_KIND) }),
    }
}

/// What the walk reads outside the scene, as it is now.
pub(super) fn world<M: Memory>(m: &M, simpler_from_sq: f32) -> World {
    World {
        frame: m.u32(at(0x77A_E494)),
        camera: m.v4(at(0x840_D8D0)),
        camera_cell: m.bytes(at(0x840_D8C0)),
        fade: m.v4(at(0x6AD_B3C4)),
        switches: m.bytes(at(0x840_D8E1)),
        scales: at(0xAB4_A400),
        cell: m.f32(at(0x615_A290)),
        one: m.f32(at(ONE)),
        cell_weights: m.v4(at(0x615_9C90)),
        cell_back: m.f32(at(0x615_AD78)),
        height_step: m.f32(at(0x615_9C28)),
        piece_switch: m.u8(at(0x840_DC58)),
        heights: at(0x840_6468),
        heights_count: at(0x840_647A),
        body_axis: m.v4(at(0x8FD_BDB0)),
        strand_count: at(0x840_647C),
        marked_count: at(0x840_647E),
        marked_on: at(0x840_D8E3),
        entity_records: at(0x840_6440),
        scene_geometry: at(0x840_DB40),
        build_word: at(BUILD_WORD),
        body_geometry: at(0x840_DBC0),
        marked_list: at(0x840_63E8),
        marked_rows: at(0x840_D890),
        mark_scale: m.f32(at(0x615_B98C)),
        head_owner: at(0x856_26B0),
        head_words: at(0x616_DE60),
        head_list: at(0x840_6390),
        head_base: at(0xA94_3AA0),
        build_records: at(0x840_63D8),
        cleared_word: at(0x840_DB58),
        kept_records: match m.u64(at(KEPT_HEAP)) {
            0 => 0,
            heap => m.u64(heap + KEPT_HEAP_BEGIN),
        },
        heights_halves: at(0x840_6460),
        geometry_tables: at(0x840_D850),
        geometry_current: at(0x840_D8A8),
        row1: [m.f32(at(0x615_9BC0)), m.f32(at(0x615_9BC4))],
        row2: [m.i32(at(0x615_AFB0)), m.i32(at(0x615_AFB4))],
        simpler_from_sq,
    }
}
