//! The ray tracing builds beside the title's draws: a lane of the layer's own
//! (`crate::lanes::LAYER`, `XIAOHU_LANES=1`).
//!
//! The title rebuilds its moving bottom levels and its top levels every frame in
//! the middle of a graphics list, and reads none of them before the lighting, a
//! submission later. A build keeps few of the card's cores at work, and on one
//! queue nothing else runs meanwhile.
//!
//! What a build call makes the layer do is parted in two:
//!
//! - its passes (index and position decodes, the instance passes, the copies of
//!   the positions) stay on the title's list. They read title memory that the
//!   title writes again right behind the builds (its instance arrays);
//! - the builds go on a list of the compute type behind them
//!   (`crate::list::beside`). They read what the passes made, vertices and
//!   indices, and write structures, sizes and scratch.
//!
//! The scratch is a buffer of ours: the title's lies in memory it hands on, and a
//! later list of the submission may have it. That a later list reads a structure
//! is noted at every binding (`HostList::note_rt_read`); one that writes what the
//! builds read meets the ranges noted here ([`inputs`]). At the submission's end
//! the graphics queue waits in any case.

use super::*;

/// The most scratch a call may ask for; above it the call stays where it was.
const SCRATCH_MOST_BESIDE: u64 = 64 << 20;

/// The scratch buffers' sizes go in steps of this.
const SCRATCH_STEP: u64 = 1 << 20;

/// Calls taken, builds in them, and calls that stayed because of their scratch.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

type Build = (D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<u32>);

/// The builds of one call of [`record_jobs`], to be recorded behind its passes.
pub(super) struct Later {
    /// Where the run's jobs begin in the part's.
    jobs_at: usize,
    descs: Vec<Build>,
    /// The bytes of each build's scratch and structure.
    bytes: Vec<(u64, u64)>,
    post: Option<Arc<PostBuild>>,
}

/// A call's builds on their way beside the title's draws.
pub(super) struct Beside {
    scratch: Arc<DecodePage<ID3D12Resource>>,
    /// [`Ready::beside_scratch`] holds it too, and may lend it again once no list holds it.
    pooled: bool,
    /// Made whole, of these bytes, and no list was told yet.
    committed: Option<u64>,
    len: u64,
    /// The next free byte of `scratch`.
    used: u64,
    /// Where the run being recorded begins in its part.
    pub(super) jobs_at: usize,
    later: Vec<Later>,
}

/// The scratch all of `sizes` (a full build's and an update's of each) may need,
/// whichever way they are built; `None`: more than [`SCRATCH_MOST_BESIDE`], or no
/// build.
fn scratch_for(sizes: impl IntoIterator<Item = (u64, u64)>) -> Option<u64> {
    let bytes = sizes
        .into_iter()
        .try_fold(0u64, |used, (full, update)| place(used, full.max(update), SCRATCH_MOST_BESIDE))?;
    (bytes != 0).then_some(bytes)
}

/// The next free byte behind `need` bytes at `used`, in a buffer of `len`.
fn place(used: u64, need: u64, len: u64) -> Option<u64> {
    let next = used.checked_add(need.max(1).checked_next_multiple_of(256)?)?;
    (next <= len).then_some(next)
}

/// Whether the switches the builds are recorded under leave the order this way
/// has: one barrier ahead of a run's builds and one behind.
fn plain() -> bool {
    !rt_compact()
        && !rt_stage_post_build_enabled()
        && !kept_tops::active()
        && !crate::barriers::Pending::from_switch().is_enabled()
        && effective_rt_batch_limit(rt_serial_builds_enabled(), rt_max_batch()).is_none()
}

/// `None`: the builds of `jobs` are recorded where they always were.
pub(super) fn begin(ready: &Ready, jobs: &[Job], rehydrate: bool) -> Option<Beside> {
    if !crate::lanes::layer() || rehydrate || jobs.iter().all(|j| j.refused) || !plain() {
        return None;
    }
    // A size that goes into a host copy by a copy on the card stays in the
    // title's order; the others are stored when the submission has run.
    let stored_later = |&at: &u64| crate::pieces::holds(at, 8) || crate::regions::owned(at as usize, 8);
    if !jobs.iter().flat_map(|j| &j.posts).all(stored_later) {
        return None;
    }
    let sizes = jobs
        .iter()
        .filter(|j| !j.refused)
        .map(|j| (j.info.ScratchDataSizeInBytes, j.info.UpdateScratchDataSizeInBytes));
    let mut committed = None;
    let made = scratch_for(sizes).and_then(|len| {
        // (In steps, so that the next frame's call finds this one's large enough.)
        let bytes = len.next_multiple_of(SCRATCH_STEP);
        let page = decode_page(&ready.beside_scratch, bytes, crate::commit_pressure::current(), |size| {
            let (made, whole) = buffer_tagged(size, BufferUse::Scratch)?;
            committed = whole.then_some(size);
            Some(made)
        })?;
        Some((page, len))
    });
    let Some((scratch, len)) = made else {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    // (Only the pool gives leases: a second holder is the pool, and it lets go of none that is lent.)
    let pooled = Arc::strong_count(&scratch) > 1;
    Some(Beside { scratch, pooled, committed, len, used: 0, jobs_at: 0, later: Vec::new() })
}

impl Beside {
    pub(super) fn scratch(&self) -> &ID3D12Resource {
        &self.scratch.resource
    }

    /// `l` holds the scratch until it is reset.
    fn held_by(&mut self, l: &HostList) {
        if self.pooled {
            l.hold(Box::new(self.scratch.clone()));
        } else if let Some(bytes) = self.committed.take() {
            l.keep_rt_committed(&self.scratch.resource, bytes);
        } else {
            l.keep(&self.scratch.resource);
        }
    }

    /// Takes a run's builds, each with a scratch of its own; `false`: they do
    /// not fit, and nothing is taken.
    pub(super) fn takes(&mut self, descs: &mut Vec<Build>, bytes: Vec<(u64, u64)>, post: &Option<Arc<PostBuild>>) -> bool {
        let mut used = self.used;
        // SAFETY: a live buffer.
        let base = unsafe { self.scratch.resource.GetGPUVirtualAddress() };
        let mut places = Vec::with_capacity(descs.len());
        for &(need, _) in &bytes {
            let Some(next) = place(used, need, self.len) else { return false };
            places.push(base + used);
            used = next;
        }
        if places.len() != descs.len() {
            return false;
        }
        self.used = used;
        let mut descs = std::mem::take(descs);
        for ((desc, ..), at) in descs.iter_mut().zip(places) {
            desc.ScratchAccelerationStructureData = at;
        }
        self.later.push(Later { jobs_at: self.jobs_at, descs, bytes, post: post.clone() });
        true
    }

    /// Whether builds of this part wait to be recorded.
    pub(super) fn waits(&self) -> bool {
        !self.later.is_empty()
    }
}

/// Of the copies a part's jobs asked for (`copies` from `from` on), those the
/// bottom levels read: not a build's scratch, which is not used, and not the
/// title's instance arrays, which the passes read. `jobs`: for each whether it is
/// a top level, where its entries end, and the scratch the title gave it; `card`:
/// an entry's address on the card.
fn inputs<C>(
    jobs: impl IntoIterator<Item = (bool, usize, Option<u64>)>,
    copies: &[C],
    mut from: usize,
    card: impl Fn(&C) -> u64,
) -> Vec<&C> {
    let mut found = Vec::new();
    for (top, end, scratch) in jobs {
        let end = end.min(copies.len()).max(from);
        if !top {
            found.extend(copies[from..end].iter().filter(|c| Some(card(c)) != scratch));
        }
        from = end;
    }
    found
}

/// The builds put off while a part's passes were recorded, on `list`: on a list
/// of the compute type beside the title's draws, or on the title's own where none
/// could be had. `copies`: what the call's jobs read, the part's from `from` on.
pub(super) fn record(
    list: usize,
    beside: &mut Beside,
    part: &[Job],
    copies: &[(Arc<crate::shadow::Shadow>, u64, u64)],
    from: usize,
) {
    let later = std::mem::take(&mut beside.later);
    if later.is_empty() {
        return;
    }
    let builds: usize = later.iter().map(|l| l.descs.len()).sum();
    let units = crate::list::build_units(0, 0).saturating_mul(u32::try_from(builds).unwrap_or(u32::MAX));
    let recorded = crate::list::beside(list as crate::object::This, units, |l| {
        crate::barriers::drop_covered::opaque(l);
        crate::barriers::dirty_stages::mark_all(l);
        let jobs = part.iter().map(|j| (j.top, j.copies_end, j.scratch.map(|s| s.0)));
        l.reads_for_builds(
            inputs(jobs, copies, from, |(copy, at, _)| copy.gpu(*at))
                .into_iter()
                .map(|(copy, at, len)| (Arc::as_ptr(copy) as usize, *at as usize, at.saturating_add(*len) as usize)),
        );
        l.note_rt_write();
        for later in &later {
            record_builds(l, later, &part[later.jobs_at..]);
        }
        beside.held_by(l);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                builds,
                beside = l.is_compute(),
                scratch = beside.len,
                "host ray tracing: a call's builds are recorded beside the title's draws (XIAOHU_LANES, lane layer; said once)"
            );
        });
        true
    });
    if recorded.is_some() {
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        COUNTS[1].fetch_add(builds as u64, Ordering::Relaxed);
    }
}

fn record_builds(l: &HostList, later: &Later, jobs: &[Job]) {
    let top = later.descs.iter().any(|(_, k, _)| jobs[*k].top);
    crate::cardzones::own(
        l,
        if top { "layer: ray-tracing builds: top levels" } else { "layer: ray-tracing builds: bottom levels" },
    );
    static NAME: OnceLock<Arc<str>> = OnceLock::new();
    l.used_pipeline(NAME.get_or_init(|| Arc::from("[layer: host ray-tracing builds]")));
    let l4 = match l.list.cast::<ID3D12GraphicsCommandList4>() {
        Ok(l4) => l4,
        // (The cast of the title's list held for these very jobs, and every list
        // is of one device. The structures would stay as the last build left them.)
        Err(e) => {
            tracing::error!(error = %e, "host ray tracing: a compute list takes no builds; a call's are left out");
            return;
        }
    };
    record_build_pre_barriers_with_mode(
        RtBarrierMode::Legacy,
        l,
        later.post.as_ref().map(|p| &p.resource),
        top,
        std::iter::empty(),
        false,
        false,
    );
    let post_gpu = later.post.as_ref().map_or(0, |p| {
        // SAFETY: a live buffer.
        unsafe { p.resource.GetGPUVirtualAddress() }
    });
    let (mut scratches, mut dests) = (Vec::new(), Vec::new());
    for ((desc, _, slot), &(need, size)) in later.descs.iter().zip(&later.bytes) {
        let scratch = build_batch_range(RtBarrierMode::Legacy, desc.ScratchAccelerationStructureData, need);
        let dest = build_batch_range(RtBarrierMode::Legacy, desc.DestAccelerationStructureData, size);
        if batch_needs_barrier(RtBarrierMode::Legacy, &mut scratches, &mut dests, scratch, dest) {
            record_build_overlap_barrier_with_mode(RtBarrierMode::Legacy, l);
        }
        let info = slot.map(|s| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: post_gpu + 8 * u64::from(s),
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
        });
        l.note_own("layer: ray-tracing structure build (the builder's build call)");
        // SAFETY: an open list of the direct or the compute type; structures, scratch and inputs
        // live while the submission holds them, the geometry descriptions (the jobs') through
        // the call.
        unsafe { l4.BuildRaytracingAccelerationStructure(desc, info.as_ref().map(std::slice::from_ref)) };
    }
    record_build_post_barrier_with_mode(RtBarrierMode::Legacy, l, false, false);
    give_sizes(l, later.post.as_ref(), jobs, &later.descs);
}

/// The calls taken since the last line, for the report of the lanes.
pub(crate) fn line(frames: usize) -> Option<String> {
    let [calls, builds, stayed] = COUNTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames.max(1) as f64);
    (frames != 0 && calls + stayed != 0.0).then(|| {
        format!(
            "lanes: ray-tracing builds beside the draws, per frame over {frames} frames: calls {calls:.2} with {builds:.2} \
             builds; calls that stayed for want of scratch {stayed:.2}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_build_has_a_scratch_of_its_own_whichever_way_it_is_built() {
        assert_eq!(scratch_for([(1000, 100), (10, 300), (0, 0)]), Some(1024 + 512 + 256));
        assert_eq!(scratch_for([]), None);
        assert_eq!(scratch_for([(SCRATCH_MOST_BESIDE, 0)]), Some(SCRATCH_MOST_BESIDE));
        assert_eq!(scratch_for([(SCRATCH_MOST_BESIDE, 0), (1, 0)]), None);
        assert_eq!(scratch_for([(u64::MAX, 0)]), None);
        // What was reserved holds the larger of the two for each, so the smaller fits as well.
        let len = scratch_for([(1000, 100), (10, 300)]).unwrap();
        let used = [100, 300].into_iter().try_fold(0, |used, need| place(used, need, len));
        assert_eq!(used, Some(256 + 512));
        assert_eq!(place(1024, 1, 1024), None);
        assert_eq!(place(0, 0, 256), Some(256));
    }

    #[test]
    fn the_builds_read_the_bottom_levels_copies_without_the_scratch() {
        // Two copies of an earlier part, a bottom level with vertices, indices and its scratch, a
        // refused job, a top level with its instances and scratch, a bottom level.
        let copies = [1u64, 2, 10, 11, 99, 20, 98, 30, 97];
        let jobs = [(false, 5, Some(99)), (false, 0, None), (true, 7, Some(98)), (false, 9, Some(97))];
        assert_eq!(inputs(jobs, &copies, 2, |c| *c), [&10, &11, &30]);
        // Ends that lie beyond the entries, or before the part, name nothing twice.
        assert_eq!(inputs([(false, 1, None), (false, 50, None)], &copies, 7, |c| *c), [&30, &97]);
        assert!(inputs([(false, 3, None)], &copies[..0], 0, |c| *c).is_empty());
    }
}
