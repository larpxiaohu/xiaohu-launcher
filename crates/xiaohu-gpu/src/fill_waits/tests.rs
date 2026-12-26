//! A list that is none: an object with a table of methods that write down what
//! was called on it. What the card would be given is checked against that.

use super::*;
use crate::barriers::Texture;

#[derive(Debug, Clone, PartialEq)]
enum Said {
    Pso(usize),
    Root(usize),
    Table(u32, u64),
    Constants(u32, u32, Vec<u32>),
    Cbv(u32, u64),
    Dispatch(u32),
    Indirect(u32, u64),
    /// Global barriers, and the resources of the texture entries.
    Barrier(usize, Vec<usize>),
    Bounds(f32, f32),
    Copy(usize, u64, usize, u64, u64),
}

#[repr(C)]
struct Fake {
    table: *const usize,
    said: Vec<Said>,
}

unsafe fn say(this: This, what: Said) {
    unsafe { (*this.cast::<Fake>()).said.push(what) };
}
unsafe extern "system" fn f_pso(this: This, p: This) {
    unsafe { say(this, Said::Pso(p as usize)) }
}
unsafe extern "system" fn f_root(this: This, p: This) {
    unsafe { say(this, Said::Root(p as usize)) }
}
unsafe extern "system" fn f_table(this: This, param: u32, at: D3D12_GPU_DESCRIPTOR_HANDLE) {
    unsafe { say(this, Said::Table(param, at.ptr)) }
}
unsafe extern "system" fn f_constants(this: This, param: u32, n: u32, v: *const c_void, at: u32) {
    unsafe { say(this, Said::Constants(param, at, std::slice::from_raw_parts(v.cast(), n as usize).to_vec())) }
}
unsafe extern "system" fn f_cbv(this: This, param: u32, at: u64) {
    unsafe { say(this, Said::Cbv(param, at)) }
}
unsafe extern "system" fn f_dispatch(this: This, x: u32, _: u32, _: u32) {
    unsafe { say(this, Said::Dispatch(x)) }
}
unsafe extern "system" fn f_indirect(this: This, _: This, most: u32, _: This, at: u64, _: This, _: u64) {
    unsafe { say(this, Said::Indirect(most, at)) }
}
unsafe extern "system" fn f_barrier(this: This, n: u32, groups: *const D3D12_BARRIER_GROUP) {
    let (mut globals, mut textures) = (0, Vec::new());
    for g in unsafe { std::slice::from_raw_parts(groups, n as usize) } {
        if g.Type == D3D12_BARRIER_TYPE_GLOBAL {
            globals += g.NumBarriers as usize;
        } else if g.Type == D3D12_BARRIER_TYPE_TEXTURE {
            let all: &[Texture] =
                unsafe { std::slice::from_raw_parts(g.Anonymous.pTextureBarriers.cast(), g.NumBarriers as usize) };
            textures.extend(all.iter().map(|t| t.resource() as usize));
        }
    }
    unsafe { say(this, Said::Barrier(globals, textures)) }
}
unsafe extern "system" fn f_bounds(this: This, low: f32, high: f32) {
    unsafe { say(this, Said::Bounds(low, high)) }
}
unsafe extern "system" fn f_copy(this: This, to: This, to_at: u64, from: This, from_at: u64, len: u64) {
    unsafe { say(this, Said::Copy(to as usize, to_at, from as usize, from_at, len)) }
}
unsafe extern "system" fn f_type(_: This) -> i32 {
    7
}
extern "system" fn f_never() {
    unreachable!("a method the test does not call");
}

fn fake() -> Box<Fake> {
    static TABLE: LazyLock<[usize; SLOTS]> = LazyLock::new(|| {
        let mut t = [f_never as *const () as usize; SLOTS];
        macro_rules! put {
            ($($field:ident = $with:expr;)*) => {
                $( t[slot(offset_of!(ID3D12GraphicsCommandList_Vtbl, $field))] = $with as *const () as usize; )*
            };
        }
        put! {
            Dispatch = f_dispatch;
            ExecuteIndirect = f_indirect;
            SetPipelineState = f_pso;
            SetComputeRootSignature = f_root;
            SetComputeRootDescriptorTable = f_table;
            SetComputeRoot32BitConstants = f_constants;
            SetComputeRootConstantBufferView = f_cbv;
            CopyBufferRegion = f_copy;
        }
        use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList1_Vtbl;
        t[slot(offset_of!(ID3D12GraphicsCommandList1_Vtbl, OMSetDepthBounds))] = f_bounds as *const () as usize;
        t[BARRIER] = f_barrier as *const () as usize;
        t[GET_TYPE] = f_type as *const () as usize;
        t
    });
    Box::new(Fake { table: TABLE.as_ptr(), said: Vec::new() })
}

const A: usize = 0x1000;
const B: usize = 0x2000;
const C: usize = 0x3000;

struct Recorder {
    list: Box<Fake>,
}

impl Recorder {
    fn new() -> Recorder {
        Recorder { list: fake() }
    }

    fn this(&mut self) -> This {
        std::ptr::from_mut(&mut *self.list).cast()
    }

    fn begin(&mut self) {
        let this = self.this();
        unsafe {
            begin_on(this, 0);
            (plain(this).SetComputeRootSignature)(this, 0x77 as This);
        }
    }

    /// A dispatch of `x` groups that reads and writes textures, as a bind sets it.
    fn job(&mut self, x: u32, program: u64, reads: &[usize], writes: &[usize]) {
        let this = self.this();
        let touch = |at: &usize, writes| Touch { place: Place::texture(*at), writes };
        let touches = reads.iter().map(|r| touch(r, false)).chain(writes.iter().map(|w| touch(w, true))).collect();
        // (As [`before`] does for each dispatch: the barriers so far were the title's,
        // not the bind's own.)
        if let Some(block) = unsafe { block(this) } {
            unsafe { (*block.held).bind_barrier = false };
        }
        unsafe {
            (plain(this).SetPipelineState)(this, (0x100 + x as usize) as This);
            (plain(this).SetComputeRootDescriptorTable)(this, 1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: x.into() });
            let words = [x, 5];
            (plain(this).SetComputeRoot32BitConstants)(this, 0, 2, words.as_ptr().cast(), 2);
            announce_on(this, program, touches, false);
            (plain(this).Dispatch)(this, x, 1, 1);
        }
    }

    /// The title's barrier on `names`, one entry of the host's for each.
    fn wait(&mut self, names: &[usize]) {
        let this = self.this();
        let held = unsafe { &mut *block(this).unwrap().held };
        held.names = Names {
            told: true,
            unread: false,
            list: names
                .iter()
                .map(|&n| (plan::Name { place: Place::texture(n), stays: false }, [n, usize::MAX]))
                .collect(),
        };
        self.host_wait(names);
    }

    fn host_wait(&mut self, names: &[usize]) {
        let entries: Vec<Texture> = names.iter().map(|&n| Texture::between_reads_for_test(n)).collect();
        unsafe { crate::barriers::record_raw(self.this(), &[FULL], &[], &entries) };
    }

    fn end(mut self) -> Vec<Said> {
        let this = self.this();
        unsafe { (methods(this).base__.base__.base__.base__.base__.base__.OMSetDepthBounds)(this, 0.25, 0.75) };
        assert_eq!(self.list.table, fake().table);
        std::mem::take(&mut self.list.said)
    }
}

/// The dispatches with the state each ran with, and the barriers between.
fn ran(said: &[Said]) -> Vec<(u32, usize, u64, u32)> {
    let (mut pso, mut table, mut word) = (0, 0, 0);
    let mut out = Vec::new();
    for s in said {
        match s {
            Said::Pso(p) => pso = *p,
            Said::Table(_, at) => table = *at,
            Said::Constants(_, at, words) => {
                if let Some(w) = 2u32.checked_sub(*at).and_then(|i| words.get(i as usize)) {
                    word = *w;
                }
            }
            Said::Dispatch(x) => out.push((*x, pso, table, word)),
            Said::Barrier(..) => out.push((0, 0, 0, 0)),
            _ => {}
        }
    }
    out
}

// CS_Primary_Shade, a long one, and one that is hardly there.
const LONG: u64 = 0x2fe0_7814_0000_0000;
fn long() -> u64 {
    costs::COSTS.iter().find(|c| c.0 >> 32 == LONG >> 32).expect("in the list").0
}

#[test]
fn the_costs_are_in_order() {
    assert!(costs::COSTS.is_sorted_by(|a, b| a.0 < b.0));
    assert!(cost(long()).0 > 20.0);
}

#[test]
fn an_independent_dispatch_runs_beside_the_long_one_with_its_own_state() {
    let mut r = Recorder::new();
    r.begin();
    r.job(1, long(), &[], &[A]);
    r.wait(&[A]);
    r.job(2, 1, &[A], &[B]);
    r.wait(&[C]);
    r.job(3, long(), &[], &[C]);
    let said = r.end();
    let w = (0, 0, 0, 0);
    let own = |x: u32| (x, 0x100 + x as usize, u64::from(x), x);
    // C's barrier goes up with the dispatch, both ahead of the first wait's.
    assert_eq!(ran(&said), [w, own(1), own(3), w, own(2), w], "{said:?}");
    assert!(said.contains(&Said::Barrier(1, vec![C])) && said.contains(&Said::Barrier(1, vec![A])));
    // What the caller believes set is set: the third dispatch's.
    let last = |f: fn(&Said) -> bool| said.iter().rev().find(|s| f(s)).cloned();
    assert_eq!(last(|s| matches!(s, Said::Pso(_))), Some(Said::Pso(0x103)));
    assert_eq!(last(|s| matches!(s, Said::Table(..))), Some(Said::Table(1, 3)));
    // (Its first word is another than the second dispatch's; the one behind it goes
    // along in the same call, as it is.)
    assert_eq!(last(|s| matches!(s, Said::Constants(..))), Some(Said::Constants(0, 2, vec![3, 5])));
    // The call that ended the run comes last, its numbers whole.
    assert_eq!(said.last(), Some(&Said::Bounds(0.25, 0.75)));
}

#[test]
fn a_run_without_moves_is_as_it_came() {
    let mut r = Recorder::new();
    r.begin();
    r.job(1, long(), &[], &[A]);
    r.wait(&[A]);
    r.wait(&[B]);
    r.job(2, long(), &[A], &[B]);
    let said = r.end();
    let waits: Vec<_> = said.iter().filter(|s| matches!(s, Said::Barrier(..))).collect();
    assert_eq!(waits, [&Said::Barrier(1, vec![A]), &Said::Barrier(1, vec![B])]);
    assert_eq!(ran(&said).iter().map(|r| r.0).collect::<Vec<_>>(), [1, 0, 0, 2]);
}

#[test]
fn a_barrier_nobody_named_and_a_pass_nobody_announced_keep_their_place() {
    let mut r = Recorder::new();
    r.begin();
    r.job(1, long(), &[], &[A]);
    r.host_wait(&[A]);
    r.job(2, long(), &[], &[B]);
    assert_eq!(ran(&r.end()).iter().map(|r| r.0).collect::<Vec<_>>(), [1, 0, 2]);

    let mut r = Recorder::new();
    r.begin();
    r.job(1, long(), &[], &[A]);
    r.wait(&[A]);
    let this = r.this();
    unsafe { (plain(this).Dispatch)(this, 9, 1, 1) };
    assert!(unsafe { block(this) }.is_none());
    assert_eq!(ran(&r.end()).iter().map(|r| r.0).collect::<Vec<_>>(), [1, 0, 9]);
}

#[test]
fn a_method_that_is_not_ours_gets_all_its_arguments_behind_the_run() {
    let mut r = Recorder::new();
    r.begin();
    r.job(1, long(), &[], &[A]);
    let this = r.this();
    unsafe {
        // Asked of a held list all the time; the run goes on.
        assert_eq!((plain(this).base__.GetType)(this).0, 7);
        assert!(block(this).is_some());
        (plain(this).CopyBufferRegion)(this, 0x51 as This, 0x52, 0x53 as This, 0x54, 0x55);
    }
    assert_eq!(r.list.said.last(), Some(&Said::Copy(0x51, 0x52, 0x53, 0x54, 0x55)));
    assert!(matches!(r.list.said[r.list.said.len() - 2], Said::Dispatch(1)));
}

#[test]
fn the_words_of_the_switch() {
    assert_eq!(asked(None), None);
    assert_eq!(asked(Some("0")), None);
    assert_eq!(asked(Some("1")), Some(ON));
    assert_eq!(asked(Some(" Check ")), Some(CHECK));
}
