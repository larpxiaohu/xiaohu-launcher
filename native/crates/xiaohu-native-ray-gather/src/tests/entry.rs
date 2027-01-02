use super::*;
use crate::head::Tangent;
use crate::mem::Sparse;
use crate::sse::v4::V4;

pub(crate) const S: u64 = 0x1_0000;
pub(crate) const E: u64 = 0x2_0000;
pub(crate) const L: u64 = 0x3_0000;
pub(crate) const MODEL: u64 = 0x4_0000;
pub(crate) const FRAME: u32 = 77;
use crate::world::World;

/// A title that answers from a table the test fills.
#[derive(Default)]
pub(crate) struct Fake {
    pub centre: V4,
    pub shape: u64,
    pub handle_flag: u32,
    pub level_for: u32,
    pub matrix: [V4; 4],
    pub bounds: [V4; 4],
    pub shape_switch: bool,
    pub shape_other: u64,
    pub kind9_record: u64,
    pub fade: V4,
    pub fade_of: Option<V4>,
    pub body_picture: u64,
    pub model_test_a: bool,
    pub model_test_b: u8,
    /// Parts of composites that are drawn, with their type; and what
    /// holds a part's model: the part, `far` and the answer.
    pub parts: Vec<(u64, u32)>,
    pub part_models: Vec<(u64, bool, u64)>,
    /// The parts' questions, in order: which, and the part.
    pub part_asked: std::sync::Mutex<Vec<(&'static str, u64)>>,
}

impl Tangent for Fake {
    fn tan(&self, radians: f32) -> f32 {
        radians.tan()
    }
}

impl Title for Fake {
    fn centre(&self, _: u64) -> V4 {
        self.centre
    }
    fn matrix(&self, _: u64) -> [V4; 4] {
        self.matrix
    }
    fn bounds(&self, _: u64) -> [V4; 4] {
        self.bounds
    }
    fn shape_switch(&self, _: u64) -> bool {
        self.shape_switch
    }
    fn shape_other(&self, _: u64) -> u64 {
        self.shape_other
    }
    fn fade(&self, _: u64) -> V4 {
        self.fade
    }
    fn fade_of(&self, _: u64, kind: u32) -> Option<V4> {
        self.fade_of.map(|[a, b, c, _]| [a, b, c, kind as f32])
    }
    fn body_picture(&self, _: u32) -> u64 {
        self.body_picture
    }
    /// A stand-in that shows what it was asked with.
    fn body_frame(&self, rows: &[V4; 4], axis: V4, place: V4, numbers: [f32; 5], turn: u32, number: u32) -> [V4; 4] {
        [rows[3], axis, place, [numbers.iter().sum(), turn as f32, number as f32, 0.0]]
    }
    fn strand_room(&self) -> u32 {
        0x1800
    }
    fn kind9_record(&self, _: u32) -> u64 {
        self.kind9_record
    }
    fn model_test_a(&self, _: u64, _: u8) -> bool {
        self.model_test_a
    }
    fn model_test_b(&self, _: u64, _: u8) -> u8 {
        self.model_test_b
    }
    fn shape(&self, _: u64) -> u64 {
        self.shape
    }
    fn handle_flag(&self, _: u32) -> u32 {
        self.handle_flag
    }
    fn level_for(&self, _: u32, _: u64) -> u32 {
        self.level_for
    }
    fn part_drawn(&self, part: u64) -> bool {
        self.part_asked.lock().unwrap().push(("drawn", part));
        self.parts.iter().any(|p| p.0 == part)
    }
    fn part_type(&self, part: u64) -> u32 {
        self.part_asked.lock().unwrap().push(("type", part));
        self.parts.iter().find(|p| p.0 == part).map_or(u32::MAX, |p| p.1)
    }
    fn part_model(&self, part: u64, far: bool) -> u64 {
        self.part_asked.lock().unwrap().push(("model", part));
        self.part_models.iter().find(|m| (m.0, m.1) == (part, far)).map_or(0, |m| m.2)
    }
}

/// An entity of `kind` in this frame's scene, at level `level` in its record.
pub(crate) fn scene(kind: u8, level: u64) -> Sparse {
    let mut m = Sparse::default();
    m.put_u64(L, E)
        .put_u64(L + 8, level << 3)
        .put_u32(E + ent::FRAME, FRAME)
        .put_u64(E + ent::MODEL, MODEL)
        .put_u8(E + ent::KIND, kind)
        .put_f32(E + ent::RADIUS, 2.0)
        .put_u64(MODEL + 0x10, 0x5555);
    for l in 0..4 {
        m.put_u64(MODEL + 0x50 + 8 * l, 0x5_0000 + 0x100 * l);
    }
    m
}

fn arm(m: &Sparse, t: &Fake) -> Arm {
    entry(m, t, &World::test(), S, L)
}

pub(crate) fn general(m: &Sparse, t: &Fake) -> Entry {
    match arm(m, t) {
        Arm::General(e) => e,
        other => panic!("not the general arm: {other:?}"),
    }
}

#[test]
fn an_entity_of_another_frame_or_without_slot_is_not_in_the_scene() {
    let t = Fake::default();
    let mut m = scene(5, 0);
    m.put_u32(E + ent::FRAME, FRAME - 1);
    assert_eq!(arm(&m, &t), Arm::NotInScene);
    let mut m = scene(5, 0);
    m.put_u32(E + ent::SLOT, u32::MAX);
    assert_eq!(arm(&m, &t), Arm::NotInScene);
}

#[test]
fn a_flagged_kind_needs_its_flag() {
    let t = Fake::default();
    for kind in [1u8, 13, 16] {
        assert_eq!(arm(&scene(kind, 0), &t), Arm::NotInScene, "kind {kind}");
    }
    let mut m = scene(13, 2);
    m.put_u8(E + ent::FLAGS_B16, 8);
    assert_eq!(general(&m, &t).level, 2);
}

#[test]
fn each_kind_goes_to_its_arm() {
    let t = Fake::default();
    let with_flag = |kind: u8, level: u64| {
        let mut m = scene(kind, level);
        m.put_u8(E + ent::FLAGS_B16, 8);
        m
    };
    assert!(matches!(arm(&scene(0, 0), &t), Arm::Given(Given { arm: Unported::Kind0Or21, .. })));
    assert!(matches!(arm(&scene(0x15, 0), &t), Arm::Given(Given { arm: Unported::Kind0Or21, .. })));
    assert!(matches!(arm(&scene(0x19, 0), &t), Arm::Given(Given { arm: Unported::Kind25, .. })));
    assert!(matches!(arm(&scene(8, 0), &t), Arm::Given(Given { arm: Unported::Kind8, .. })));
    assert!(matches!(arm(&scene(2, 0), &t), Arm::Given(Given { arm: Unported::Kind2, .. })));
    assert!(matches!(arm(&scene(0x17, 0), &t), Arm::Given(Given { arm: Unported::Kind23, .. })));
    // Kind 10h takes its level from the entity and then has no general arm.
    assert_eq!(arm(&with_flag(0x10, 0), &t), Arm::Nothing);
    // Kind 1 below level 3 is a composite; at 3 it is general, at level 0.
    let mut m = with_flag(1, 2);
    assert!(matches!(arm(&m, &t), Arm::Given(Given { arm: Unported::Composite, .. })));
    m.put_u64(L + 8, 3 << 3);
    let e = general(&m, &t);
    assert_eq!((e.asked, e.level, e.kind1), (3, 0, true));
    // ...unless the record or the entity say composite anyway.
    m.put_u64(L + 8, 3 << 3 | 0x80_0000_0000_0000);
    assert!(matches!(arm(&m, &t), Arm::Given(Given { arm: Unported::Composite, .. })));
    m.put_u64(L + 8, 3 << 3).put_u8(E + ent::FLAGS_B18, 2);
    assert!(matches!(arm(&m, &t), Arm::Given(Given { arm: Unported::Composite, .. })));
    // Kind 1 with level 0 in the record reads the entity's own level.
    let mut m = with_flag(1, 0);
    m.put_u8(E + ent::LEVEL, 3);
    assert_eq!(general(&m, &t).asked, 3);
}

#[test]
fn the_level_is_the_records_unless_the_model_must_choose() {
    let mut t = Fake::default();
    assert_eq!(general(&scene(5, 3), &t).level, 3);
    assert_eq!(arm(&scene(5, 4), &t), Arm::Nothing);
    t.level_for = 1;
    assert_eq!(general(&scene(5, 7), &t).level, 1);
    t.level_for = u32::MAX;
    assert_eq!(arm(&scene(5, 7), &t), Arm::Nothing);
    // A built kind whose parts are live works at level 0.
    let mut m = scene(4, 2);
    assert_eq!(general(&m, &t).level, 2);
    m.put_u8(E + 0x339, 8);
    let e = general(&m, &t);
    assert_eq!((e.level, e.built), (0, true));
}

#[test]
fn the_distance_leaves_the_fourth_lane_out() {
    let t = Fake { centre: [7.0, 4.0, 0.0, -50.0], ..Fake::default() };
    let e = general(&scene(5, 0), &t);
    assert_eq!(e.distance2, 25.0);
    assert_eq!((e.radius, e.model, e.v528), (2.0, MODEL, 0x5555));
}

#[test]
fn always_comes_from_the_record_the_entity_or_the_handle() {
    let mut t = Fake::default();
    let mut m = scene(5, 0);
    assert!(!general(&m, &t).always);
    m.put_u64(L + 8, 0x4000);
    assert!(general(&m, &t).always);
    m.put_u64(L + 8, 0x4001).put_u8(E + ent::FLAGS_12A, 0x80);
    assert!(general(&m, &t).always);
    // The handle's answer counts only with the record's bit 52.
    m.put_u8(E + ent::FLAGS_12A, 0).put_u32(E + ent::HANDLE, 9);
    t.handle_flag = 1;
    assert!(!general(&m, &t).always);
    m.put_u64(L + 8, 0x10_0000_0000_0000);
    let e = general(&m, &t);
    assert!(e.always);
    assert_eq!(e.handle_flag, 1);
}

fn simple(m: &mut Sparse) -> Fake {
    const PARTS: u64 = 0x6_0000;
    const SHAPE: u64 = 0x7_0000;
    m.put_u64(MODEL + 0x50, PARTS).put_u64(PARTS, PARTS + 0x100)
        .put_u64(PARTS + 0x100, PARTS + 0x200)
        .put_u8(PARTS + 0x200 + 0x31, 1)
        .put_u64(SHAPE, 1)
        .put_u32(SHAPE + 8, 1)
        .put_u8(S + 0x313, 1)
        .put_f32(S + 0x318, 1.0);
    Fake { shape: SHAPE, centre: [7.0, 0.0, 0.0, 0.0], ..Fake::default() }
}

#[test]
fn a_simple_model_within_reach_takes_its_own_arm() {
    // Radius 2 + 1 of the scene = 3: the entity is 3 away, so it is in.
    let mut m = scene(5, 0);
    let mut t = simple(&mut m);
    assert!(matches!(arm(&m, &t), Arm::Given(Given { arm: Unported::SimpleModel, .. })));
    // Further away it is general, unless it is "always".
    t.centre = [6.0, 0.0, 0.0, 0.0];
    assert!(matches!(arm(&m, &t), Arm::General(_)));
    m.put_u64(L + 8, 0x4000);
    assert!(matches!(arm(&m, &t), Arm::Given(Given { arm: Unported::SimpleModel, .. })));
    // The scene's byte must be 1, and the shape must be whole.
    m.put_u8(S + 0x313, 0);
    assert!(matches!(arm(&m, &t), Arm::General(_)));
    m.put_u8(S + 0x313, 1).put_u32(0x7_0000 + 0xC, u32::MAX);
    assert!(matches!(arm(&m, &t), Arm::General(_)));
}

#[test]
fn a_shape_that_asks_for_it_needs_its_second_byte_or_the_exemption() {
    let mut m = scene(5, 0);
    let t = simple(&mut m);
    m.put_u8(0x7_0000 + 0x25, 1);
    assert!(matches!(arm(&m, &t), Arm::General(_)));
    m.put_u8(0x7_0000 + 0x24, 1);
    assert!(matches!(arm(&m, &t), Arm::Given(Given { arm: Unported::SimpleModel, .. })));
    m.put_u8(0x7_0000 + 0x24, 0).put_u32(E + ent::OWNER, 3);
    let on = World { switches: [1, 1], ..World::test() };
    assert!(matches!(entry(&m, &t, &on, S, L), Arm::Given(Given { arm: Unported::SimpleModel, .. })));
    m.put_u8(L + 0xA, 1);
    assert!(matches!(entry(&m, &t, &on, S, L), Arm::General(_)));
}

#[test]
fn the_parts_test_reads_the_two_sets_of_bits() {
    let mut m = Sparse::default();
    assert!(!parts_flag(&m, E));
    m.put_u8(E + 0x260 + 5, 1);
    assert!(parts_flag(&m, E));
    m.put_u8(E + ent::STATE, 5);
    assert!(!parts_flag(&m, E));
    m.put_u64(E + ent::PART, 0x8_0000).put_u8(0x8_0000 + 0x40, 8);
    assert!(parts_flag(&m, E));
    // The second set counts only with bit 3 of the byte.
    let mut m = Sparse::default();
    m.put_u8(E + 0x2C0, 1);
    assert!(!parts_flag(&m, E));
    m.put_u8(E + 0x37D, 8);
    assert!(parts_flag(&m, E));
}

/// A memory that notes where it is read.
struct Noting(Sparse, std::cell::RefCell<Vec<u64>>);

impl Memory for Noting {
    fn bytes<const N: usize>(&self, at: u64) -> [u8; N] {
        self.1.borrow_mut().push(at);
        self.0.bytes(at)
    }
}

#[test]
fn an_entity_said_to_read_its_model_has_its_models_list_read_by_the_look() {
    let (t, w) = (Fake::default(), World::test());
    let mut said = 0;
    for kind in 0..=0x20u8 {
        for (frame, slot, b16) in [(FRAME, 0, 0), (FRAME, 0, 8), (FRAME - 1, 0, 8), (FRAME, u32::MAX, 8)] {
            let mut m = scene(kind, 0);
            m.put_u32(E + ent::FRAME, frame).put_u32(E + ent::SLOT, slot).put_u8(E + ent::FLAGS_B16, b16);
            let says = reads_model(&m, w.frame, E);
            let m = Noting(m, Default::default());
            entry(&m, &t, &w, S, L);
            let read = m.1.borrow().contains(&(MODEL + 0x50));
            assert!(!says || read, "kind {kind:#x} frame {frame} slot {slot:#x} b16 {b16}");
            assert!(!says || (frame == FRAME && slot == 0), "an entity that is not of the frame or the scene reads no model");
            said += u32::from(says);
        }
    }
    assert!(said > 20);
}

#[test]
fn simpler_rt_lod_steps_composites_simple_and_unguarded_general_beyond_distance() {
    let far_world = World { simpler_from_sq: 64.0, ..World::test() };
    let mut counts = SimplerCounts::default();
    let mut held = Held::default();

    // Composite (kind 1, asked = 0): near (3 m) stays 0; far (10 m, camera at x=10, centre at x=0) steps to level 2.
    let mut comp = scene(1, 0);
    comp.put_u8(E + ent::FLAGS_B16, 8);
    let near_t = Fake { centre: [7.0, 0.0, 0.0, 0.0], ..Fake::default() };
    let far_t = Fake::default();
    assert!(matches!(entry_held_with(&comp, &near_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::Given(Given { arm: Unported::Composite, asked: 0, .. })));
    assert_eq!(counts.near_kept, 1);
    assert!(matches!(entry_held_with(&comp, &far_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::Given(Given { arm: Unported::Composite, asked: 2, .. })));
    assert_eq!(counts.composites, 1);

    // Populate valid LOD 1 piece list for SimpleModel and General tests.
    let populate_lod1 = |m: &mut Sparse, simple_flag: bool| {
        m.put_u64(0x5_0100, 0x5_0120).put_u16(0x5_0108, 1).put_u64(0x5_0120, 0x5_0140);
        if simple_flag {
            m.put_u8(0x5_0140 + 0x31, 1);
        }
    };

    // SimpleModel (level 0) beyond threshold steps to level 1 only when level 1 has simple pieces and no kept/attached records.
    let mut sm = scene(5, 0);
    let mut sm_t = simple(&mut sm);
    sm_t.centre = [0.0, 0.0, 0.0, 0.0];
    sm.put_f32(S + 0x318, 20.0).put_u32(L + rec::KEPT, u32::MAX);
    // Empty LOD 1 piece list stays guarded at level 0.
    assert!(matches!(entry_held_with(&sm, &sm_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::Given(Given { arm: Unported::SimpleModel, asked: 0, .. })));
    populate_lod1(&mut sm, true);
    assert!(matches!(entry_held_with(&sm, &sm_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::Given(Given { arm: Unported::SimpleModel, asked: 1, .. })));
    assert_eq!(counts.simple, 1);

    // General entity without attached/kept records steps 0 -> 1 beyond 8 m.
    let mut gen_ok = scene(5, 0);
    gen_ok.put_u32(L + rec::KEPT, u32::MAX);
    populate_lod1(&mut gen_ok, false);
    assert!(matches!(entry_held_with(&gen_ok, &far_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::General(Entry { level: 1, .. })));
    assert_eq!(counts.general, 1);

    // Guarded general entities (kept records present, attached != 0, empty/missing next level) stay at level 0.
    let gen_kept = scene(5, 0);
    let mut gen_empty = scene(5, 0);
    gen_empty.put_u32(L + rec::KEPT, u32::MAX);
    assert!(matches!(entry_held_with(&gen_empty, &far_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::General(Entry { level: 0, .. })));
    assert!(matches!(entry_held_with(&gen_kept, &far_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::General(Entry { level: 0, .. })));
    let mut gen_attached = scene(5, 0);
    gen_attached.put_u32(L + rec::KEPT, u32::MAX).put_u64(E + ent::ATTACHED, 0x9000);
    assert!(matches!(entry_held_with(&gen_attached, &far_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::General(Entry { level: 0, .. })));
    let mut gen_no_next = scene(5, 0);
    gen_no_next.put_u32(L + rec::KEPT, u32::MAX).put_u64(MODEL + 0x58, 0);
    assert!(matches!(entry_held_with(&gen_no_next, &far_t, &far_world, S, L, &mut held, Some(&mut counts)), Arm::General(Entry { level: 0, .. })));
    assert_eq!(counts.guarded_kept, 5);

    // Off by default (World::test() has simpler_from_sq = INFINITY): nothing steps.
    assert!(matches!(entry(&comp, &far_t, &World::test(), S, L), Arm::Given(Given { arm: Unported::Composite, asked: 0, .. })));
    assert!(matches!(entry(&gen_ok, &far_t, &World::test(), S, L), Arm::General(Entry { level: 0, .. })));
}
