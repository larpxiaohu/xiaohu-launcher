//! Frame-local copies of the retail title's camera-relative view constants.
use super::{HostList, Placed, Root, Source, State};
use crate::descriptor::{View, host::HostHeap};
use crate::pipeline::host::Plan;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once};
use xiaohu_core::mod_api::{
    PRE_VIEW, TITLE_CAMERA, VIEW_EPOCH, ViewPose, valid_view_pose as valid,
};
use xiaohu_shader::ResourceType;

fn temporal_aa(hash: u64) -> bool {
    matches!(hash, 0xac8367cf999810a6 | 0x72b07f1606fb310f)
}
// Compute temporal-resolve passes proven from offline DXIL to reproject via
// +0x1a0..+0x1d0 (prev VP) and take an explicit out-of-viewport skip-history
// branch when `abs(prev_ndc.x) > 1.0` or `prev_u > 1.0` (so `reject_taa_history`
// cleanly selects current-frame data with zero NaN/edge-clamping):
// - CS_TemporalResolveOpaque* (81c535cf, 4031c6c0, 3c9d23fa): slot 1, entry 18
// - CS_TemporalResolve1_* (6547aeee, 0ffd3b91, 34992f2b, cdaa46da): slot 1, entry 20
// - CS_TemporalResolveAlpha* / Water* (068786c4, 1069ceb5, 780546be, 441c0b39): slot 1, entry 12
// - CS_TemporalResolve_7c243909 (8c8c2931): slot 0, entry 5
// - CS_TransmissionVolumetricsTemporal* (5c79138e, 0dec87e3 @ 1/12; c7fd991b @ 1/13; 9e27bded @ 1/10)
// Excluded by negative DXIL proof: CS_TAA2_Resolve* (df11dcd0, 22f49712: reprojects
// from the velocity texture rather than +0x1a0) and CS_ScreenProbes_TemporalResolve*
// (2fc5d11e et al.: clamps prev UV to <1.0 rather than taking an out-of-bounds skip).
fn temporal_resolve_slot(hash: u64) -> Option<(u8, usize)> {
    match hash {
        0x81c535cf85fd9fd5 | 0x4031c6c05fa7ec48 | 0x3c9d23fa83d63d43 => Some((1, 18)),
        0x6547aeeef562cc81
        | 0x0ffd3b911e35e7d0
        | 0x34992f2b65a789a5
        | 0xcdaa46da629ca631 => Some((1, 20)),
        0x068786c4b7e04851
        | 0x1069ceb574bc92ca
        | 0x780546beec578f2c
        | 0x441c0b3940ddfa2d
        | 0x5c79138e77a33090
        | 0x0dec87e3f4dc77a5 => Some((1, 12)),
        0x8c8c2931614f0d21 => Some((0, 5)),
        0xc7fd991b910dc7fe => Some((1, 13)),
        0x9e27bded35fe7c33 => Some((1, 10)),
        _ => None,
    }
}
// Hair strand programs whose per-object 3x4 transforms stay relative to the
// title's own camera on the title-camera route:
// - VS_HairStrandGeometry: 8e7634e5 x2 (VBuffer), ca666146 (GBuffer),
//   540170d4 (PedEntityMask), 6c733d35 (CascadeShadow; cascade CBV is ortho
//   so native() returns None and leaves cascade draws untouched), and
//   5c1bc890 (LocalShadow, e3886531: shifts strand from main CBV +0xd0 to
//   local-light CBV +0x190/+0x1d0..+0x200).
// - CS_VisHair_969c6f85 (b6df66af, edc43d3e): reads the same 176-byte hair
//   transform record and re-projects strand endpoints through +0x160..+0x190.
// - PS_SmhPedEntityMask_540170d4 (316642a2): reads +0xc0.z to turn TEXCOORD4.z
//   (from f9f378aa, title-camera-relative) into world height.
// Deferred shadow receivers (CS_ShadowRenderTiledMiscHair*,
// PS_ShadowRender*_HAIR*, CS_GenerateShadowMasks*) are NOT listed: they read
// G-buffer pixels already in edited-camera space (zero hair-buffer reads).
fn hair_strand(hash: u64) -> bool {
    matches!(
        hash,
        0x1df91ec81a678fd0
            | 0xae6c164eea5aa84b
            | 0x43cfb5b69105e332
            | 0xf9f378aa4d487320
            | 0x643101624bd14159
            | 0xe38865315b050ed9
            | 0xb6df66af105d8b2d
            | 0xedc43d3e658a4b9d
            | 0x316642a29f9cd8b4
    )
}
type Words = [u32; 120];
type Mat = [[f32; 4]; 4];

fn matrix(data: &Words, word: usize) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| f32::from_bits(data[word + 4 * i + j])))
}
fn store(data: &mut Words, word: usize, m: Mat) {
    for (out, x) in data[word..word + 16]
        .iter_mut()
        .zip(m.into_iter().flatten())
    {
        *out = x.to_bits();
    }
}
fn product(a: Mat, b: Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}
fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}
fn native(w: &Words) -> Option<ViewPose> {
    let projection = matrix(w, 16);
    if projection[2][3] != -1.0
        || projection[3][3] != 0.0
        || projection[0][0] <= 0.0
        || projection[1][1] <= 0.0
        || projection[3][2] <= 0.0
    {
        return None;
    }
    let v = matrix(w, 0);
    let inv = matrix(w, 32);
    let vp = matrix(w, 88);
    let measured = product(v, projection);
    if !(0..4).all(|i| (0..4).all(|j| close(v[i][j], inv[j][i]) && close(measured[i][j], vp[i][j])))
        || !v[3].iter().zip([0., 0., 0., 1.]).all(|(a, b)| close(*a, b))
    {
        return None;
    }
    let mut pose = [0.; 13];
    for i in 0..3 {
        pose[i * 3..i * 3 + 3].copy_from_slice(&inv[i][..3]);
        pose[9 + i] = -f32::from_bits(w[48 + i]);
    }
    pose[12] = (2.0 * (1.0 / projection[1][1]).atan()).to_degrees();
    valid(&pose).then_some(pose)
}

fn view(p: &ViewPose, origin: &[f32]) -> Mat {
    let mut v = [[0.; 4]; 4];
    for axis in 0..3 {
        for k in 0..3 {
            v[k][axis] = p[axis * 3 + k];
            v[3][axis] += (origin[k] - p[9 + k]) * v[k][axis];
        }
    }
    v[3][3] = 1.;
    v
}

fn projection(mut p: Mat, fov: f32) -> Mat {
    let focal = 1.0 / (0.5 * fov.to_radians()).tan();
    p[0][0] *= focal / p[1][1];
    p[1][1] = focal;
    p
}

fn rewrite(
    original: &Words,
    base: &ViewPose,
    edited: &ViewPose,
    previous: &ViewPose,
) -> Option<Words> {
    if !valid(edited) || !valid(previous) {
        return None;
    }
    let origin = &base[9..12];
    let v = view(edited, origin);
    let old = view(previous, origin);
    let mut inv = [[0.; 4]; 4];
    for i in 0..3 {
        inv[i][..3].copy_from_slice(&edited[i * 3..i * 3 + 3]);
        inv[3][i] = edited[9 + i] - origin[i];
    }
    inv[3][3] = 1.;
    let p = projection(matrix(original, 16), edited[12]);
    // The title reprojects with this frame's jitter, even for the previous view.
    let old_p = projection(matrix(original, 72), previous[12]);
    let mut out = *original;
    // Keep the native geometry origin and packed XY cell. Draws already hold
    // positions relative to it. Apply the camera displacement in V exactly once.
    for (offset, m) in [
        (0, v),
        (16, p),
        (32, inv),
        (56, old),
        (72, old_p),
        (88, product(v, p)),
        (104, product(old, old_p)),
    ] {
        if !m.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        store(&mut out, offset, m);
    }
    Some(out)
}

// In CS_ApplyTemporalAA, the out-of-viewport branch selects current colour.
// Its homogeneous divide maps (3, 0, 0, 1) to UV (2, 0.5) for every point.
fn reject_taa_history(words: &mut Words) {
    let mut offscreen = [[0.; 4]; 4];
    offscreen[3] = [3., 0., 0., 1.];
    store(words, 104, offscreen);
}

// Only the measured scene mesh shaders establish which title-space pose
// corresponds to rendered world geometry. A title callback may run earlier
// than a draw, so both consumers share one editor decision per interval.
#[derive(Default)]
struct Decision {
    epoch: u64,
    frame: u64,
    observed: Option<(u64, ViewPose)>,
    edited: Option<(ViewPose, bool)>,
    published: Option<ViewPose>,
    published_frame: u64,
    last_confirmation: Option<bool>,
    // The title's own main-view pose at its last matched publication.
    title_native: Option<(u64, ViewPose)>,
}

static DECISION: Mutex<Decision> = Mutex::new(Decision {
    epoch: 0,
    frame: 0,
    observed: None,
    edited: None,
    published: None,
    published_frame: 0,
    last_confirmation: None,
    title_native: None,
});

fn same_view(a: &ViewPose, b: &ViewPose) -> bool {
    a[..9]
        .iter()
        .zip(&b[..9])
        .all(|(x, y)| (x - y).abs() < 0.015)
        && a[9..12]
            .iter()
            .zip(&b[9..12])
            .all(|(x, y)| (x - y).abs() < 0.25)
        && (a[12] - b[12]).abs() < 0.5
}

impl Decision {
    fn published_matches(&self, frame: u64, pose: &ViewPose) -> bool {
        frame
            .checked_sub(self.published_frame)
            .is_some_and(|age| age <= 1)
            && self.published.is_some_and(|p| received(pose, &p))
    }
    // True on the title-camera route when an editor camera is active this frame
    // and the title actually published and rendered with that edited pose.
    fn title_active(&self, frame: u64, received_pose: &ViewPose) -> bool {
        let Some((pose, _)) = self.edited else {
            return false;
        };
        self.frame == frame
            && self.published_matches(frame, received_pose)
            && received(received_pose, &pose)
    }
    // On the title route, world geometry is relative to the edited camera once
    // the title receives the pose, while hair strands stay relative to the
    // title's own camera. Returns (title camera, edited camera) for this frame.
    fn hair_frame(&self, frame: u64, received_pose: &ViewPose) -> Option<(ViewPose, ViewPose)> {
        let (pose, _) = self.edited?;
        let (seen, native) = self.title_native?;
        (self.title_active(frame, received_pose)
            && frame.checked_sub(seen).is_some_and(|age| age <= 1))
            .then_some((native, pose))
    }
    fn recognizes(&self, frame: u64, pose: &ViewPose) -> bool {
        self.observed.is_some_and(|(seen, base)| {
            frame.checked_sub(seen).is_some_and(|age| age <= 1) && same_view(&base, pose)
        })
    }
}

fn received(a: &ViewPose, b: &ViewPose) -> bool {
    a[..9]
        .iter()
        .zip(&b[..9])
        .all(|(x, y)| (x - y).abs() < 0.0005)
        && a[9..12]
            .iter()
            .zip(&b[9..12])
            .all(|(x, y)| (x - y).abs() < 0.005)
        && (a[12] - b[12]).abs() < 0.01
}

fn decision(frame: u64, epoch: u64, native: ViewPose, source: Sample) -> Option<(ViewPose, bool)> {
    let mut state = DECISION.lock().unwrap_or_else(|e| e.into_inner());
    if state.epoch != epoch {
        *state = Decision {
            epoch,
            ..Decision::default()
        };
    }
    if frame < state.frame {
        return None;
    }
    let was_published = state.published_matches(frame, &native);
    match source {
        Sample::Title if !state.recognizes(frame, &native) => return None,
        Sample::Mesh => {
            OBSERVED_FRAME.store(frame, Ordering::Release);
            let baseline = if was_published {
                state.observed.map_or(native, |(_, p)| p)
            } else {
                native
            };
            state.observed = Some((frame, baseline));
            if state.published.is_some() && state.last_confirmation != Some(was_published) {
                tracing::info!(frame, position=?&native[9..12], title_pose_received=was_published,
                    "editor main mesh sampled before constants fallback");
                state.last_confirmation = Some(was_published);
            }
        }
        _ => {}
    }
    if state.frame != frame {
        let edit = PRE_VIEW
            .edited_pose(frame, native)
            .filter(|(p, _)| valid(p));
        if VIEW_EPOCH.get().map_or(0, |query| query()) != epoch {
            return None;
        }
        if edit.map(|(p, _)| p) != state.edited.map(|(p, _)| p) {
            tracing::info!(frame, requested=?edit.map(|(p,_)| [p[9],p[10],p[11],p[12]]),
                native_position=?&native[9..12], "editor world camera request changed");
            crate::dlss::editor_camera_cut(frame);
        }
        state.edited = edit;
        state.frame = frame;
        if edit.is_none() {
            state.published = None;
            state.last_confirmation = None;
            state.title_native = None;
            crate::dlss::clear_editor_title_active();
        }
    }
    if matches!(source, Sample::Title) {
        let (pose, hide) = state.edited?;
        if state.published != Some(pose) {
            tracing::info!(frame, position=?&native[9..12], edited=?&pose[9..12], "editor world title input matched");
            state.last_confirmation = None;
        }
        state.published = Some(pose);
        state.published_frame = frame;
        state.title_native = Some((frame, native));
        if hide {
            crate::hudless::request(frame, epoch);
        }
    }
    state.edited
}

#[derive(Clone, Copy)]
enum Sample {
    Title,
    Mesh,
    OtherDraw,
}

pub fn title_camera_pose(frame: u64, epoch: u64, native: ViewPose) -> Option<ViewPose> {
    decision(frame, epoch, native, Sample::Title).map(|(pose, _)| pose)
}

struct Frame {
    epoch: u64,
    id: u64,
    original: Words,
    output: Option<Words>,
    pose: Option<ViewPose>,
    geometry_seen: bool,
}
static FRAME: Mutex<Option<Frame>> = Mutex::new(None);
// When the editor observes a native view and declines it (normal gameplay),
// subsequent binds for that frame can use the ordinary stage caches.
static OBSERVED_FRAME: AtomicU64 = AtomicU64::new(0);
static DECLINED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(super) struct Bind {
    frame: u64,
    epoch: u64,
}

pub(super) fn begin(pipeline: &super::HostPipeline) -> Option<Bind> {
    let frame = crate::queue::presented().checked_add(1)?;
    // A declined frame can still need a temporal reset or its first named
    // mesh observation to validate the next title publication.
    let taa_cut = crate::dlss::editor_cut_frame(frame)
        && pipeline.stages.iter().any(|s| {
            temporal_aa(s.shader.hash_u64)
                || (TITLE_CAMERA.load(Ordering::Acquire)
                    && temporal_resolve_slot(s.shader.hash_u64).is_some())
        });
    if !PRE_VIEW.active()
        || (!taa_cut
            && DECLINED.load(Ordering::Acquire) == frame
            && !(TITLE_CAMERA.load(Ordering::Acquire)
                && OBSERVED_FRAME.load(Ordering::Acquire) != frame
                && pipeline.stages.iter().any(|s| {
                    matches!(
                        s.shader.hash_u64,
                        0xadc5c689b0552cc2 | 0x89a622617919c92a | 0xfd08d25a8c755b78
                    )
                })))
    {
        return None;
    }
    if pipeline.stages.iter().any(|s| {
        matches!(
            s.shader.hash_u64,
            0xff2afa5e9a460ff0 | 0x9b330a4c15bc3e97 | 0x92615d286d0dd6e8
        )
    }) {
        return None;
    }
    let epoch = VIEW_EPOCH.get()?();
    (epoch != 0).then_some(Bind { frame, epoch })
}

fn edited_words(frame: u64, epoch: u64, words: &Words, seed: bool) -> Option<Words> {
    let mut held = FRAME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(current) = held.as_mut().filter(|f| f.epoch == epoch) {
        if current.id == frame {
            if seed
                && !current.geometry_seen
                && current.original == *words
                && TITLE_CAMERA.load(Ordering::Acquire)
                && let Some(base) = native(words)
            {
                decision(frame, epoch, base, Sample::Mesh);
                current.geometry_seen = true;
            }
            return (current.original == *words)
                .then_some(current.output)
                .flatten();
        }
        if current.id > frame {
            return None;
        }
    }
    let base = native(words)?;
    // Before the first measured main mesh, a matching title viewport can
    // identify the same buffer in an earlier depth/velocity/compute pass.
    let title = TITLE_CAMERA.load(Ordering::Acquire);
    // On the title route seed every frame from a measured main mesh. An
    // unrelated viewport can also match its own thread-local viewport.
    if !seed {
        if !crate::dlssfg::matches_camera_pose(&base) {
            return None;
        }
        if title {
            let state = DECISION.lock().unwrap_or_else(|e| e.into_inner());
            if state.epoch != epoch
                || !(state.recognizes(frame, &base) || state.published_matches(frame, &base))
            {
                return None;
            }
        }
    }
    static FIRST: Once = Once::new();
    FIRST.call_once(|| tracing::info!(frame, position=?&base[9..12], vertical_fov=base[12], seed, "editor main view observed"));
    let request = if title {
        decision(
            frame,
            epoch,
            base,
            if seed {
                Sample::Mesh
            } else {
                Sample::OtherDraw
            },
        )
    } else {
        PRE_VIEW
            .edited_pose(frame, base)
            .filter(|(pose, _)| valid(pose))
    };
    let (edited, hide) = request.map_or((None, false), |(pose, hide)| (Some(pose), hide));
    if VIEW_EPOCH.get().map_or(0, |query| query()) != epoch {
        return None;
    }
    let prev = held
        .as_ref()
        .filter(|p| p.epoch == epoch && p.id.checked_add(1) == Some(frame))
        .and_then(|p| p.pose);
    let was_edited = held.as_ref().is_some_and(|f| f.pose.is_some());
    let cut = edited != prev || (was_edited && edited.is_none());
    let output = if let Some(pose) = edited {
        rewrite(words, &base, &pose, &pose)
    } else if was_edited {
        // First native frame after the edit. Velocity and temporal shaders must
        // see this frame's native pose in both transforms.
        rewrite(words, &base, &base, &base)
    } else {
        None
    };
    if title {
        if edited.is_some() && title_active_view(frame, epoch, words) {
            crate::dlss::editor_title_active(frame);
        } else {
            crate::dlss::clear_editor_title_active();
        }
    }
    if cut && output.is_some() {
        crate::dlss::editor_camera_cut(frame);
        if title && let Some(pose) = edited {
            tracing::info!(frame, native_position=?&base[9..12], requested_position=?&pose[9..12],
                main_constants_received_pose=received(&base, &pose),
                "editor world camera render check before fallback");
        }
    }
    if edited.is_some() && output.is_some() && hide {
        crate::hudless::request(frame, epoch);
    }
    if output.is_none() {
        DECLINED.store(frame, Ordering::Release);
    }
    if was_edited != edited.is_some() {
        tracing::info!(
            frame,
            applied = edited.is_some(),
            "editor draw camera transition"
        );
    }
    *held = Some(Frame {
        epoch,
        id: frame,
        original: *words,
        output,
        pose: edited,
        geometry_seen: seed,
    });
    output
}

// Pack world origin into the retail +0xd0 layout: (rem_x, rem_y, z, i16(cx, cy))
// where 32 * cx + rem_x == origin_x and 32 * cy + rem_y == origin_y.
fn pack_origin(pose: &ViewPose) -> Option<[u32; 4]> {
    let mut rem = [pose[9], pose[10], pose[11]];
    let mut packed = 0u32;
    for axis in 0..2 {
        let cell = (rem[axis] / 32.).trunc();
        if !(i16::MIN as f32..=i16::MAX as f32).contains(&cell) {
            return None;
        }
        packed |= u32::from(cell as i16 as u16) << (16 * axis);
        rem[axis] -= cell * 32.;
    }
    Some([rem[0].to_bits(), rem[1].to_bits(), rem[2].to_bits(), packed])
}

// Hair main-view CBV on the title route: V/inv/VP express the edited camera
// relative to the title's own camera, while +0xc0 and +0xd0 carry the title's
// own origin so local-shadow (e3886531) and ped-mask (316642a2) shaders recover
// true world coordinates from title-camera-relative strand transforms.
fn hair_rewrite(received: &Words, title: &ViewPose, edited: &ViewPose) -> Option<Words> {
    let mut out = rewrite(received, title, edited, edited)?;
    let origin = pack_origin(title)?;
    for k in 0..3 {
        out[48 + k] = (-title[9 + k]).to_bits();
    }
    out[52..56].copy_from_slice(&origin);
    Some(out)
}

// True only on the opt-in title-camera route when the title actually rendered
// this frame with the active edited camera pose.
fn title_active_view(frame: u64, epoch: u64, words: &Words) -> bool {
    if !TITLE_CAMERA.load(Ordering::Acquire) {
        return false;
    }
    let Some(received_pose) = native(words) else {
        return false;
    };
    let state = DECISION.lock().unwrap_or_else(|e| e.into_inner());
    state.epoch == epoch && state.title_active(frame, &received_pose)
}

// Main constants for hair strands on the title route: the edited view expressed
// relative to the title's own camera, so their transforms land with the world.
fn hair_words(frame: u64, epoch: u64, words: &Words) -> Option<Words> {
    if !TITLE_CAMERA.load(Ordering::Acquire) {
        return None;
    }
    let received_pose = native(words)?;
    let (title, edited) = {
        let state = DECISION.lock().unwrap_or_else(|e| e.into_inner());
        if state.epoch != epoch {
            return None;
        }
        state.hair_frame(frame, &received_pose)?
    };
    hair_rewrite(words, &title, &edited)
}

pub(super) struct Cached {
    list: u64,
    part: u64,
    heap: usize,
    frame: u64,
    epoch: u64,
    words: Words,
    slot: u32,
}

impl State {
    fn camera_slot(
        &mut self,
        list: &HostList,
        host: &HostHeap,
        heap: usize,
        frame: u64,
        epoch: u64,
        words: Words,
    ) -> Option<u32> {
        if let Some(c) = &self.camera_copy
            && c.list == list.id()
            && c.part == self.part
            && c.heap == heap
            && c.frame == frame
            && c.epoch == epoch
            && c.words == words
        {
            return Some(c.slot);
        }
        let (buffer, offset, _, dst) = list.scratch_view(480)?;
        let slot = self.single(heap, host)?;
        // The allocation and raw descriptor are owned by this list until retirement.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), dst, 480) };
        if host.raw_at_list_held(slot, &buffer, offset, 480).is_none() {
            self.return_single(heap, slot);
            return None;
        }
        self.camera_copy = Some(Box::new(Cached {
            list: list.id(),
            part: self.part,
            heap,
            frame,
            epoch,
            words,
            slot,
        }));
        Some(slot)
    }

    pub(super) fn camera_tables(
        &mut self,
        list: &HostList,
        host: &HostHeap,
        heap: usize,
        compute: bool,
        plan: &Plan,
        hash: u64,
        words: &mut Vec<u32>,
        starts: &mut [Placed],
        bind: Bind,
    ) -> Option<()> {
        let Bind { frame, epoch } = bind;
        for placed in starts {
            let Some(table_plan) = plan.tables.get(usize::from(placed.table_idx)) else {
                continue;
            };
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(placed.slot))
            else {
                continue;
            };
            for (index, kind) in table_plan.named.iter().take(placed.len).enumerate() {
                if *kind != Some(ResourceType::Cbv) {
                    continue;
                }
                let Some(descriptor) = table
                    .checked_add(index as u64 * 32)
                    .and_then(crate::descriptor::view)
                else {
                    continue;
                };
                let range = match descriptor {
                    View::Constant(a, n) => Some((a, u64::from(n))),
                    v => crate::descriptor::host::buffer_range(&v),
                };
                let temporal_aa_slot =
                    compute && temporal_aa(hash) && placed.slot == 1 && index == 24;
                let temporal_resolve = compute
                    && TITLE_CAMERA.load(Ordering::Acquire)
                    && temporal_resolve_slot(hash) == Some((placed.slot, index));
                let temporal = temporal_aa_slot || temporal_resolve;
                let Some((address, len)) =
                    range.filter(|&(_, len)| len == 480 || (temporal && len >= 480))
                else {
                    continue;
                };
                let Some(original) = super::camera_cb::snapshot(address, len) else {
                    continue;
                };
                let seed = placed.slot == 1
                    && matches!(
                        (hash, index),
                        (0xadc5c689b0552cc2, 10)
                            | (0x89a622617919c92a, 12)
                            | (0xfd08d25a8c755b78, 9)
                    );
                let mut edited = edited_words(frame, epoch, &original, seed);
                if edited.is_some()
                    && hair_strand(hash)
                    && let Some(hair) = hair_words(frame, epoch, &original)
                {
                    edited = Some(hair);
                }
                let has_taa_mask =
                    temporal_aa_slot && table_plan.named.get(13) == Some(&Some(ResourceType::Srv));
                let cut_frame = crate::dlss::editor_cut_frame(frame);
                let title_bypass = temporal
                    && TITLE_CAMERA.load(Ordering::Acquire)
                    && (title_active_view(frame, epoch, &original)
                        || (cut_frame && native(&original).is_some()));
                let fallback_taa_cut = has_taa_mask && cut_frame;
                let mut mask_slot = None;
                let out = if title_bypass || fallback_taa_cut {
                    // Reject previous-frame reprojection via offscreen +0x1a0.
                    // For CS_ApplyTemporalAA*, entry 13 supplies the per-pixel
                    // mask: a typed null selects the matrix path for moving
                    // objects as well as scenery.
                    let mut copy = edited.unwrap_or(original);
                    reject_taa_history(&mut copy);
                    if has_taa_mask {
                        let slot = self.single(heap, host)?;
                        host.make_null(slot);
                        mask_slot = Some(slot);
                    }
                    Some(copy)
                } else {
                    edited
                };
                let Some(out) = out else {
                    continue;
                };
                let slot = self.camera_slot(list, host, heap, frame, epoch, out)?;
                let start = match placed.source {
                    Source::Own(off) => off,
                    Source::Table(at) => {
                        let off = words.len();
                        words.extend_from_slice(&self.built_ref(compute, at).words[..placed.len]);
                        placed.source = Source::Own(off);
                        off
                    }
                    // (None is kept or named under a camera override.)
                    Source::Kept(at, i) => {
                        let off = words.len();
                        words.extend_from_slice(self.built_ref(compute, at).own_words(i));
                        placed.source = Source::Own(off);
                        off
                    }
                };
                if let Some(mask) = mask_slot {
                    words[start + 13] = mask;
                }
                words[start + index] = slot;
            }
        }
        Some(())
    }

    /// Rewrites a promoted root CBV (`XIAOHU_DIRECT_BINDINGS`) when the camera
    /// override is active, returning a 256-byte aligned scratch GPU address if
    /// the view was rewritten.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn camera_promoted_cbv(
        &mut self,
        list: &HostList,
        compute: bool,
        hash: u64,
        slot: u8,
        index: usize,
        address: u64,
        len: u64,
        bind: Bind,
    ) -> Option<u64> {
        let Bind { frame, epoch } = bind;
        let temporal_aa_slot = compute && temporal_aa(hash) && slot == 1 && index == 24;
        let temporal_resolve = compute
            && TITLE_CAMERA.load(Ordering::Acquire)
            && temporal_resolve_slot(hash) == Some((slot, index));
        let temporal = temporal_aa_slot || temporal_resolve;
        if !(len == 480 || (temporal && len >= 480)) {
            return None;
        }
        let original = super::camera_cb::snapshot(address, len)?;
        let seed = slot == 1
            && matches!(
                (hash, index),
                (0xadc5c689b0552cc2, 10)
                    | (0x89a622617919c92a, 12)
                    | (0xfd08d25a8c755b78, 9)
            );
        let mut edited = edited_words(frame, epoch, &original, seed);
        if edited.is_some()
            && hair_strand(hash)
            && let Some(hair) = hair_words(frame, epoch, &original)
        {
            edited = Some(hair);
        }
        let cut_frame = crate::dlss::editor_cut_frame(frame);
        let title_bypass = temporal
            && TITLE_CAMERA.load(Ordering::Acquire)
            && (title_active_view(frame, epoch, &original)
                || (cut_frame && native(&original).is_some()));
        let out = if title_bypass || (temporal_aa_slot && cut_frame) {
            let mut copy = edited.unwrap_or(original);
            reject_taa_history(&mut copy);
            Some(copy)
        } else {
            edited
        }?;
        let (_, _, gpu, dst) = list.scratch_view(480)?;
        // SAFETY: `list.scratch_view(480)` reserves >= 480 writable bytes held until retirement.
        unsafe { std::ptr::copy_nonoverlapping(out.as_ptr().cast::<u8>(), dst, 480) };
        Some(gpu)
    }
}

/// Whether the camera override forces a promoted table SRV at `(slot, index)`
/// to a null view (matching `CS_ApplyTemporalAA*` entry 13 on cut frames).
pub(super) fn force_null_srv(
    compute: bool,
    hash: u64,
    slot: u8,
    index: u32,
    bind: Bind,
) -> bool {
    compute
        && temporal_aa(hash)
        && slot == 1
        && index == 13
        && crate::dlss::editor_cut_frame(bind.frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(data: &[u8; 480]) -> Words {
        std::array::from_fn(|i| u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap()))
    }

    #[test]
    fn retail_geometry_and_cascade_views_at_4205() {
        let original = words(include_bytes!("camera_fixtures/main.bin"));
        let native = native(&original).unwrap();
        assert!((native[12] - 49.55).abs() < 0.01);
        assert!((native[9] + 2392.5527).abs() < 0.001);
        assert!(super::native(&words(include_bytes!("camera_fixtures/cascade.bin"))).is_none());
    }

    #[test]
    fn world_authority_rejects_local_stale_and_future_camera_samples() {
        let mut world = [
            1., 0., 0., 0., 1., 0., 0., 0., 1., -2344.8, -5857.5, 11.5, 51.28,
        ];
        let state = Decision {
            observed: Some((4400, world)),
            ..Decision::default()
        };
        assert!(state.recognizes(4401, &world));
        assert!(!state.recognizes(4399, &world));
        assert!(!state.recognizes(4402, &world));
        world[9..12].copy_from_slice(&[0., -3., 1.]);
        assert!(!state.recognizes(4400, &world));
    }

    #[test]
    fn temporal_cut_rejects_history_without_changing_the_current_view() {
        let original = words(include_bytes!("camera_fixtures/main.bin"));
        let mut cut = original;
        reject_taa_history(&mut cut);
        assert_eq!(cut[..104], original[..104]);
        for point in [[0., 0., 0., 1.], [150., -480., 17., 1.]] {
            let clip = product([point; 4], matrix(&cut, 104))[0];
            assert_eq!(clip, [3., 0., 0., 1.]);
        }
    }

    fn clip(point: [f32; 3], vp: Mat) -> [f32; 4] {
        product([[point[0], point[1], point[2], 1.]; 4], vp)[0]
    }

    // fable-freecam-script-phases-h: 'move 3 -2 1 12' from the frozen title
    // camera. The title renders world geometry relative to the edited camera;
    // hair strand transforms stay relative to the title's own camera.
    fn moved_title_scene() -> (Words, ViewPose, ViewPose, Words) {
        let original = words(include_bytes!("camera_fixtures/main.bin"));
        let title = native(&original).unwrap();
        let (sin, cos) = 12f32.to_radians().sin_cos();
        let mut edited = title;
        for axis in 0..3 {
            let [x, y] = [title[axis * 3], title[axis * 3 + 1]];
            edited[axis * 3] = x * cos - y * sin;
            edited[axis * 3 + 1] = x * sin + y * cos;
        }
        for (k, d) in [3., -2., 1.].into_iter().enumerate() {
            edited[9 + k] += d;
        }
        // The title builds the frame from the edited camera: zero view
        // translation and the edited position in +0xc0 and +0xd0.
        let mut received = rewrite(&original, &edited, &edited, &edited).unwrap();
        for k in 0..3 {
            received[48 + k] = (-edited[9 + k]).to_bits();
        }
        received[52..56].copy_from_slice(&pack_origin(&edited).unwrap());
        (original, title, edited, received)
    }

    #[test]
    fn hair_strands_land_with_world_geometry_after_the_title_receives_the_edit() {
        let (_, title, edited, received) = moved_title_scene();
        assert!(super::received(&native(&received).unwrap(), &edited));
        let hair = hair_rewrite(&received, &title, &edited).unwrap();
        // Projection, jitter and +0xcc stay; +0xc0/+0xd0 hold the title origin.
        assert_eq!(hair[51], received[51]);
        assert_eq!(matrix(&hair, 16), matrix(&received, 16));
        let mut ghost = 0f32;
        // Points a few metres around the character, as offsets from the title camera.
        for near in [[0.5f32, 4., -1.], [-2., 9., 0.3], [6., -3., 2.]] {
            let strand: [f32; 3] = near;
            let geometry = std::array::from_fn(|k| near[k] + (title[9 + k] - edited[9 + k]));
            let want = clip(geometry, matrix(&received, 88));
            let got = clip(strand, matrix(&hair, 88));
            for c in 0..4 {
                assert!((want[c] - got[c]).abs() < 1e-2, "{want:?} {got:?}");
            }
            // Without the hair copy the strands keep the title camera's place.
            let before = clip(strand, matrix(&received, 88));
            ghost = ghost.max((before[0] / before[3] - want[0] / want[3]).abs());
            let prev_want = clip(geometry, matrix(&received, 104));
            let prev_got = clip(strand, matrix(&hair, 104));
            for c in 0..4 {
                assert!((prev_want[c] - prev_got[c]).abs() < 1e-2);
            }
        }
        assert!(ghost > 0.1);
        // The inverse places the camera at the edited pose in strand space.
        let inv = matrix(&hair, 32);
        for k in 0..3 {
            assert!((inv[3][k] - (edited[9 + k] - title[9 + k])).abs() < 1e-4);
        }
    }

    // Exact arithmetic of VS_HairStrandGeometry_5c1bc890 (e38865315b050ed9)
    // lines 716-765 & 991-998: shifts a main-camera-relative strand point into
    // local-light space using cb_main[+0xd0] and cb_light[+0x190].
    fn local_shadow_pos(strand: [f32; 3], cb_main: &Words, light_origin: [f32; 3]) -> [f32; 3] {
        let rx = f32::from_bits(cb_main[52]);
        let ry = f32::from_bits(cb_main[53]);
        let rz = f32::from_bits(cb_main[54]);
        let cells = cb_main[55];
        let cx = (cells as i16) as f32;
        let cy = ((cells >> 16) as i16) as f32;
        let tx = (light_origin[0] * 0.03125).trunc();
        let ty = (light_origin[1] * 0.03125).trunc();
        let out_x = -32. * (tx - cx) + (32. * tx + ((rx + strand[0]) - light_origin[0]));
        let out_y = -32. * (ty - cy) + (32. * ty + ((ry + strand[1]) - light_origin[1]));
        let out_z = strand[2] - (light_origin[2] - rz);
        [out_x, out_y, out_z]
    }

    #[test]
    fn hair_local_shadow_and_ped_mask_recover_world_position_through_title_origin() {
        let (_, title, edited, received) = moved_title_scene();
        let hair = hair_rewrite(&received, &title, &edited).unwrap();
        // A nearby streetlamp / local shadow caster in world coordinates.
        let light = [title[9] + 5.5, title[10] - 8.25, title[11] + 4.0];
        for strand in [[0.5f32, 4., -1.], [-2., 9., 0.3], [6., -3., 2.]] {
            let world: [f32; 3] = std::array::from_fn(|k| title[9 + k] + strand[k]);
            let want: [f32; 3] = std::array::from_fn(|k| world[k] - light[k]);
            let got = local_shadow_pos(strand, &hair, light);
            let before = local_shadow_pos(strand, &received, light);
            for k in 0..3 {
                assert!((got[k] - want[k]).abs() < 1e-4, "{got:?} {want:?}");
            }
            let err_before = (0..3)
                .map(|k| (before[k] - want[k]).powi(2))
                .sum::<f32>()
                .sqrt();
            // Without the title origin, the local shadow shifts by ||(3,-2,1)|| = 3.74 m.
            assert!((err_before - 14f32.sqrt()).abs() < 1e-3, "{err_before}");
            // PS_SmhPedEntityMask (316642a2) recovers world Z as TEXCOORD4.z - cb[+0xc0].z.
            let world_z_got = strand[2] - f32::from_bits(hair[50]);
            let world_z_before = strand[2] - f32::from_bits(received[50]);
            assert!((world_z_got - world[2]).abs() < 1e-4);
            assert!((world_z_before - world[2] - 1.0).abs() < 1e-4);
        }
        // Out-of-range world coordinate fails pack_origin cleanly.
        let mut outside = title;
        outside[9] = 1_048_576.;
        assert!(pack_origin(&outside).is_none());
        assert!(hair_rewrite(&received, &outside, &edited).is_none());
    }

    #[test]
    fn hair_copy_needs_a_received_title_edit_in_this_interval() {
        let (_, title, edited, _) = moved_title_scene();
        let state = Decision {
            epoch: 7,
            frame: 4451,
            edited: Some((edited, false)),
            published: Some(edited),
            published_frame: 4451,
            title_native: Some((4451, title)),
            ..Decision::default()
        };
        assert_eq!(state.hair_frame(4451, &edited), Some((title, edited)));
        // Constants fallback: the frame still holds the title's pose, and the
        // ordinary rewrite already moves world and hair together.
        assert_eq!(state.hair_frame(4451, &title), None);
        assert_eq!(state.hair_frame(4452, &edited), None);
        assert_eq!(state.hair_frame(4450, &edited), None);
        let stale = Decision {
            title_native: Some((4449, title)),
            ..state
        };
        assert_eq!(stale.hair_frame(4451, &edited), None);
        let restored = Decision {
            edited: None,
            ..state
        };
        assert_eq!(restored.hair_frame(4451, &edited), None);
        let unpublished = Decision {
            published: None,
            ..state
        };
        assert_eq!(unpublished.hair_frame(4451, &edited), None);
    }

    #[test]
    fn hair_programs_cover_strands_local_shadow_vishair_and_exclude_deferred_receivers() {
        for h in [
            0x1df91ec81a678fd0,
            0xae6c164eea5aa84b,
            0x43cfb5b69105e332,
            0xf9f378aa4d487320,
            0x643101624bd14159,
            0xe38865315b050ed9,
            0xb6df66af105d8b2d,
            0xedc43d3e658a4b9d,
            0x316642a29f9cd8b4,
        ] {
            assert!(hair_strand(h), "expected hair_strand({h:#x})");
        }
        // Deferred screen-space shadow receivers (CS_ShadowRenderTiledMiscHair*,
        // PS_ShadowRender*_HAIR*, CS_GenerateShadowMasks*), world mesh VS, and
        // local-space strand generation must stay on the edited camera.
        for h in [
            0x240cb516c1af0bc3,
            0x1d44a723bdebbf27,
            0xb4b0427232707598,
            0xabd7a22106898c66,
            0x6bd53ecf467637c6,
            0xfd2805573aefa442,
            0x78b4d3bd707e20cc,
            0x8ec2c9086ca763e4,
            0xb34b1133cb5eea06,
            0x5c5db2d5e56c6865,
            0x36c47ce4df7d6904,
            0x400f9f493e7bf3b8,
            0x0a5ecfee6b79e13b,
            0x2889c21328c69e58,
            0xfd08d25a8c755b78,
            0x72f552f4553fb5f9,
        ] {
            assert!(!hair_strand(h), "unexpected hair_strand({h:#x})");
        }
        // Cascade shadow CBV (used by 643101624bd14159) is orthographic, so
        // native() returns None and hair_words never alters cascade passes.
        assert!(native(&words(include_bytes!("camera_fixtures/cascade.bin"))).is_none());
    }

    #[test]
    fn edited_view_has_inverse_and_history_relative_to_this_frames_native_origin() {
        let original = words(include_bytes!("camera_fixtures/main.bin"));
        let base = native(&original).unwrap();
        let mut now = [
            1.,
            0.,
            0.,
            0.,
            1.,
            0.,
            0.,
            0.,
            1.,
            base[9] + 4.,
            base[10] - 2.,
            base[11] + 1.,
            82.,
        ];
        let mut prev = now;
        prev[9] -= 0.5;
        prev[12] = 60.;
        let output = rewrite(&original, &base, &now, &prev).unwrap();
        assert_eq!(&output[48..56], &original[48..56]);
        let v = matrix(&output, 0);
        assert_eq!(v[3], [-4., 2., -1., 1.]);
        let identity = product(v, matrix(&output, 32));
        for i in 0..4 {
            for j in 0..4 {
                assert!(close(identity[i][j], if i == j { 1. } else { 0. }));
            }
        }
        assert_eq!(matrix(&output, 56)[3], [-3.5, 2., -1., 1.]);
        assert_eq!(matrix(&output, 88), product(v, matrix(&output, 16)));
        assert_eq!(
            matrix(&output, 104),
            product(matrix(&output, 56), matrix(&output, 72))
        );
        assert_eq!(matrix(&output, 16)[2], matrix(&original, 16)[2]);
        assert_eq!(matrix(&output, 72)[2], matrix(&original, 72)[2]);
        assert!(matrix(&output, 16)[1][1] < matrix(&output, 72)[1][1]);
        now[3] = f32::NAN;
        assert!(rewrite(&original, &base, &now, &prev).is_none());
    }

    #[test]
    fn title_active_history_bypass_requires_published_and_received_moved_camera() {
        let (_, title, edited, _) = moved_title_scene();
        let state = Decision {
            epoch: 3,
            frame: 7500,
            edited: Some((edited, true)),
            published: Some(edited),
            published_frame: 7500,
            title_native: Some((7500, title)),
            ..Decision::default()
        };
        assert!(state.title_active(7500, &edited));
        // Constants fallback (title still sees native pose): must NOT activate.
        assert!(!state.title_active(7500, &title));
        // Stale frame, cleared edit, or unpublished pose: must NOT activate.
        assert!(!state.title_active(7501, &edited));
        assert!(!Decision { edited: None, ..state }.title_active(7500, &edited));
        assert!(!Decision { published: None, ..state }.title_active(7500, &edited));
        assert!(
            !Decision {
                published_frame: 7498,
                ..state
            }
            .title_active(7500, &edited)
        );
    }

    #[test]
    fn temporal_resolve_slots_match_dxil_proven_shaders_and_exclude_clamped_or_non_temporal_passes()
    {
        for (h, slot, idx) in [
            (0x81c535cf85fd9fd5, 1, 18),
            (0x4031c6c05fa7ec48, 1, 18),
            (0x3c9d23fa83d63d43, 1, 18),
            (0x6547aeeef562cc81, 1, 20),
            (0x0ffd3b911e35e7d0, 1, 20),
            (0x34992f2b65a789a5, 1, 20),
            (0xcdaa46da629ca631, 1, 20),
            (0x068786c4b7e04851, 1, 12),
            (0x1069ceb574bc92ca, 1, 12),
            (0x780546beec578f2c, 1, 12),
            (0x441c0b3940ddfa2d, 1, 12),
            (0x8c8c2931614f0d21, 0, 5),
            (0x5c79138e77a33090, 1, 12),
            (0x0dec87e3f4dc77a5, 1, 12),
            (0xc7fd991b910dc7fe, 1, 13),
            (0x9e27bded35fe7c33, 1, 10),
        ] {
            assert_eq!(temporal_resolve_slot(h), Some((slot, idx)), "hash {h:#x}");
            assert!(!hair_strand(h), "temporal shader {h:#x} must not overlap hair_strand");
        }
        // Excluded by negative DXIL proof (CS_TAA2_Resolve*, CS_ScreenProbes_TemporalResolve*,
        // PS_VelocityFill, cable mesh VS, world mesh VS).
        for h in [
            0xdf11dcd012cd7382,
            0x22f4971293b8fdcc,
            0x2fc5d11ece80c884,
            0x34fb51b8a0312e82,
            0x5053352ac4370ca1,
            0x2bed88a03a2f5558,
            0xcf76630573822d04,
            0x3b4f6eb5edb79848,
            0x9ab96b7a002d6ac8,
            0x38ad582f523fd7cf,
            0xadc5c689b0552cc2,
        ] {
            assert_eq!(temporal_resolve_slot(h), None, "unexpected temporal_resolve_slot({h:#x})");
        }
        // Verify reject_taa_history satisfies both NDC-bounds (|ndc.x| > 1) and
        // UV-bounds (u > 1) rejection tests used across all 18 temporal shaders.
        let original = words(include_bytes!("camera_fixtures/main.bin"));
        let mut rejected = original;
        reject_taa_history(&mut rejected);
        let clip = clip([12.5, -44.0, 3.25], matrix(&rejected, 104));
        let ndc_x = clip[0] / clip[3];
        let prev_u = ndc_x * 0.5 + 0.5;
        assert!(ndc_x.abs() > 1.0 && prev_u > 1.0);
        assert_eq!(rejected[..104], original[..104]);
    }
}
