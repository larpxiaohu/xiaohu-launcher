//! Where the things of the traced scene are and were, for how their mirror images move (`shaders/rr_objects.hlsl`).
//!
//! The scene the engine's reflections are traced through is one structure over all others, built anew each frame out of a list of instances. That
//! list is kept at the build ([`Recorder::take_instances`]); the trace says which structure it is and where it writes what its rays hit
//! ([`Recorder::tell_of_hits`]). Before a picture each instance looks for itself in the list of the picture before: the nearest one of the same
//! structure within 4 metres. Where instances lie is counted from the eye, so one at rest moves by the eye's step. From Xiaohu Native's
//! `dlss/rr/object_motion.rs` (GPL-3.0-or-later).
use super::super::rays;
use super::super::records::Says;
use super::*;

/// The dispatch that traces reflections; in its table: the scene, what the rays hit, and whose they are.
const TRACES: u64 = 0x6d7f_e774_5ab9_c6d8;
const SCENE: u32 = 4;
const HITS: u32 = 16;
const WHOSE: u32 = 20;

/// So many instances at most: a hit names its own in 15 bits, all set for none. (The programs run for one more.)
const MOST: u32 = 32767;
/// The count and the build's number, then 64 bytes each; the count, then two places of 48 bytes each, with what the search for the partner needs.
const LIST_BYTES: u64 = 16 + (MOST as u64 + 1) * 64;
const BUCKETS: u32 = 65536;
const PAIR_BYTES: u64 = 16 + (MOST as u64 + 1) * (96 + 4 + 4 + 4) + BUCKETS as u64 * 4;
const THREADS: u32 = 64;

const PROGRAMS: [&[u8]; 5] = [
    include_bytes!("../../../shaders/rr_objects_take.dxil"),
    include_bytes!("../../../shaders/rr_objects_ask.dxil"),
    include_bytes!("../../../shaders/rr_objects_pair.dxil"),
    include_bytes!("../../../shaders/rr_objects_reset.dxil"),
    include_bytes!("../../../shaders/rr_objects_keep.dxil"),
];
const TAKE: usize = 0;

/// The programs, and the lists: this picture's, that of the one before, and the pairs.
struct Store {
    passes: [Pass; 5],
    buffers: [ID3D12Resource; 3],
    /// Instances in the list taken last.
    count: u32,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Store {}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// The structures reflections were traced through last (the card's addresses): the engine may build the scene in turn at several places.
static SCENES: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());
/// Where the last traces wrote what they hit, by the texture that says whose the rays are: the title's address, and how many bytes.
static WROTE: Mutex<VecDeque<(u32, u64, u64)>> = Mutex::new(VecDeque::new());

impl Store {
    fn new(device: &ID3D12Device) -> Result<Store, String> {
        let pass = |code| Pass::with_buffers(device, code, 4, 0, 0, [1, 3]);
        let [take, ask, pair, reset, keep] = PROGRAMS.map(pass);
        let [now, before, pairs] = [LIST_BYTES, LIST_BYTES, PAIR_BYTES].map(|bytes| rays::own_buffer(device, bytes));
        Ok(Store { passes: [take?, ask?, pair?, reset?, keep?], buffers: [now?, before?, pairs?], count: 0 })
    }

    fn run_bare(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, program: usize, words: [u32; 4], from: u64, groups: u32) {
        // SAFETY: plain questions.
        let [now, before, pairs] = self.buffers.each_ref().map(|b| unsafe { b.GetGPUVirtualAddress() });
        let from = if from == 0 { pairs } else { from };
        self.passes[program].run_with(device, list, &words, &[], &[], &[from, now, before, pairs], [groups, 1]);
    }

    fn run(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, program: usize, words: [u32; 4], from: u64, groups: u32) {
        self.run_bare(device, list, program, words, from, groups);
        rays::barrier(list);
    }
}

/// Puts one in place of the one like it; the last four stay.
fn latest<T>(all: &mut VecDeque<T>, one: T, like: impl Fn(&T) -> bool) {
    all.retain(|other| !like(other));
    if all.len() >= 4 {
        all.pop_front();
    }
    all.push_back(one);
}

fn store<T>(device: &ID3D12Device, f: impl FnOnce(&mut Store) -> T) -> Result<T, String> {
    let mut store = held(&STORE);
    if store.is_none() {
        *store = Some(Store::new(device)?);
    }
    Ok(f(store.as_mut().ok_or("no store")?))
}

/// Keeps `count` instances from `instances` on (the card's address, which programs can read by now).
pub(super) fn take(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, instances: u64, count: u32) -> Result<(), String> {
    store(device, |s| {
        if crate::engine::parts::RR_OWN_LEAN.on() {
            s.run_bare(device, list, TAKE, [0, 0, 0, count], instances, count.div_ceil(THREADS));
            buffer_uav(list, &[&s.buffers[0]]);
        } else {
            s.run(device, list, TAKE, [0, 0, 0, count], instances, count.div_ceil(THREADS));
        }
        s.count = count.min(MOST);
    })
}

/// Whether `ask` and `pair` dispatches produce data that `rr_motion.hlsl` will actually read this frame.
/// Without a prior camera (`before.is_none()`) or without a reflection hit buffer (`hits == 0`), `rr_motion`
/// sets `hit_texels = 0` and never reads `instance_pairs`; only `reset` + `keep` are needed for the next frame.
#[inline]
pub(super) fn needs_pair(has_before: bool, hits: u64) -> bool {
    has_before && hits != 0
}

/// What [`super::motion`] reads of things that move: where the pairs are on the card, and the eye's step.
pub(super) struct Pairs {
    pub(super) at: u64,
    pub(super) step: [f32; 3],
}

/// Staged execution handle for `rr_own_lean`: overlaps `ask`, `pair`, and `reset` with `guides`/`water`/`glass`
/// using targeted buffer UAV barriers instead of five full-GPU `rays::barrier` (`SYNC_ALL + RT_AS`) flushes.
pub(super) struct Wave {
    words: [u32; 4],
    groups: u32,
    do_pair: bool,
    pub(super) pairs: Pairs,
    buf_before: ID3D12Resource,
    buf_pairs: ID3D12Resource,
}

impl Wave {
    /// Prepares a wave for the current frame without recording any dispatches yet.
    pub(super) fn start(device: &ID3D12Device, eye: [f32; 3], before: Option<[f32; 3]>, hits: u64) -> Result<Wave, String> {
        store(device, |s| {
            let step: [f32; 3] = std::array::from_fn(|i| before.map_or(0.0, |b| b[i] - eye[i]));
            let words = [step[0].to_bits(), step[1].to_bits(), step[2].to_bits(), before.is_some().into()];
            let groups = s.count.div_ceil(THREADS);
            let do_pair = groups != 0 && needs_pair(before.is_some(), hits);
            // SAFETY: a plain question.
            let at = unsafe { s.buffers[2].GetGPUVirtualAddress() };
            Wave {
                words,
                groups,
                do_pair,
                pairs: Pairs { at, step },
                buf_before: s.buffers[1].clone(),
                buf_pairs: s.buffers[2].clone(),
            }
        })
    }

    pub(super) fn active(&self) -> bool {
        self.groups != 0
    }

    pub(super) fn skipped_pair(&self) -> bool {
        self.groups != 0 && !self.do_pair
    }

    pub(super) fn pairs_buf(&self) -> Option<&ID3D12Resource> {
        self.do_pair.then_some(&self.buf_pairs)
    }

    pub(super) fn reset_buf(&self) -> Option<&ID3D12Resource> {
        (self.groups != 0).then_some(&self.buf_pairs)
    }

    pub(super) fn keep_bufs(&self) -> [&ID3D12Resource; 2] {
        [&self.buf_before, &self.buf_pairs]
    }

    pub(super) fn ask(&self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        if self.do_pair {
            store(device, |s| s.run_bare(device, list, 1, self.words, 0, self.groups))?;
        }
        Ok(())
    }

    pub(super) fn pair(&self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        if self.do_pair {
            store(device, |s| s.run_bare(device, list, 2, self.words, 0, self.groups))?;
        }
        Ok(())
    }

    pub(super) fn reset(&self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        if self.groups != 0 {
            store(device, |s| s.run_bare(device, list, 3, self.words, 0, (BUCKETS / 4).div_ceil(THREADS)))?;
        }
        Ok(())
    }

    pub(super) fn keep(&self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        if self.groups != 0 {
            store(device, |s| s.run_bare(device, list, 4, self.words, 0, self.groups))?;
        }
        Ok(())
    }
}

/// Pairs the instances of this picture with those of the one before, whose eye is `before` (`None`: there was none), and keeps them for the next.
pub(super) fn pair(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, eye: [f32; 3], before: Option<[f32; 3]>) -> Result<Pairs, String> {
    store(device, |s| {
        let step: [f32; 3] = std::array::from_fn(|i| before.map_or(0.0, |b| b[i] - eye[i]));
        let words = [step[0].to_bits(), step[1].to_bits(), step[2].to_bits(), before.is_some().into()];
        let groups = s.count.div_ceil(THREADS);
        if groups != 0 {
            rays::barrier(list);
            for (program, groups) in [(1, groups), (2, groups), (3, (BUCKETS / 4).div_ceil(THREADS)), (4, groups)] {
                s.run(device, list, program, words, 0, groups);
            }
        }
        // SAFETY: a plain question.
        Pairs { at: unsafe { s.buffers[2].GetGPUVirtualAddress() }, step }
    })
}

/// Where what the rays hit is on the card, for the rays `whose` tells of: three words for each point of a picture of this size. `None`: nobody said,
/// or no instances were kept.
pub(super) fn hits(r: &Renderer, whose: &Tex, render: [u32; 2]) -> Option<u64> {
    held(&STORE).as_ref().filter(|s| s.count != 0)?;
    let (_, address, bytes) = *held(&WROTE).iter().rev().find(|w| w.0 == whose.id)?;
    let wanted = u64::from(render[0]) * u64::from(render[1]) * 12;
    let at = if bytes == wanted && r.space.backed(address, bytes) { r.space.va(address) } else { 0 };
    (at != 0).then_some(at)
}

impl Recorder {
    /// The last dispatch may be the one that traces reflections.
    ///
    /// # Safety
    /// As [`Recorder::tell_of_rays`].
    pub(super) unsafe fn tell_of_hits(&mut self, pipe: Pipe) {
        if self.hashes()[0] != Some(TRACES) {
            return;
        }
        let r = self.shared();
        // SAFETY: the caller's, all the way down.
        unsafe {
            let Some(Says::Unordered { resource, .. }) = self.says(pipe, 1, WHOSE) else { return };
            let Some(whose) = r.textures.get(resource.object) else { return };
            let Some((address, bytes)) = self.bytes_said(pipe, 1, HITS) else { return };
            let Some(scene) = self.structure_said(pipe, 1, SCENE) else { return };
            latest(&mut held(&SCENES), scene, |s| *s == scene);
            latest(&mut held(&WROTE), (whose.id, address, bytes), |w| w.0 == whose.id);
        }
    }

    /// A structure over others is built at `to`, out of so many instances at `instances`, all of it recorded into `list`: are they those of the
    /// reflections, they are kept. Whether something was recorded: the engine's program and arguments have to be set again.
    pub(in crate::render) fn take_instances(&mut self, list: &ID3D12GraphicsCommandList7, to: u64, instances: u64, count: u32) -> bool {
        if !on() || to == 0 || instances == 0 || count == 0 || !held(&SCENES).contains(&to) {
            return false;
        }
        take(&self.shared().device, list, instances, count).inspect_err(|why| _ = lacks::<()>("things that move", why)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_pair_requires_both_prior_frame_and_hit_buffer() {
        assert!(!needs_pair(false, 0));
        assert!(!needs_pair(false, 0x1000));
        assert!(!needs_pair(true, 0));
        assert!(needs_pair(true, 0x1000));
    }
}
