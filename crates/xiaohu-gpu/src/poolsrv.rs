//! Textures of the alias pool that shaders read are kept in the layout for
//! shader reads alone (`XIAOHU_POOL_SRV_LAYOUT`, default off).
//!
//! `crate::barriers` makes GENERIC_READ of the title's SHADER_RESOURCE for
//! every texture, so that the layer may copy from a texture where the title
//! reads it, with no word of the layout it is in. For one class of textures
//! no such copy is made, or it can say the layout itself. A texture is of
//! the class ([`takes`]) if
//! - it lies in the alias pool's heap: the title takes it out of UNDEFINED
//!   for each use of its memory and leaves it there, and it is none of the
//!   textures handed to frame generation (depth, motion vectors, the shown
//!   picture are committed ones);
//! - it is no depth texture: no depth plane read by a target and a shader at
//!   once, no colour twin;
//! - the title created it in no layout, so the host made it in COMMON and
//!   the first barrier that names it leaves UNDEFINED;
//! - both host queues are DIRECT ones: the layout is a direct queue's.
//!
//! Whether it is of the class is settled when its host texture is made and
//! never changes. So the host layout stays a function of the title's layout
//! alone, for this texture (`crate::barriers::exact_read`): where the
//! title's barriers agree with one another across lists, whichever thread
//! recorded them, the host's do too, and nothing needs to be tracked. The
//! general layout is what every other texture keeps. The layer's own copies
//! out of a texture of the class inside a list go there and back from the
//! layout ([`there`], [`back`]): alias copies, frame generation's copies of
//! the upscaler's inputs, the recorders, and a copy of the title's where its
//! own barrier left the source in it. Those at a submission do already
//! (`crate::barriers::bracket`).
//!
//! `XIAOHU_POOL_SRV_LAYOUT_CHECK=1` follows each of these textures through
//! its barriers, in each list and across lists in the order of submission,
//! and names the first ones whose barrier leaves another layout than the
//! texture is in.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL};

use crate::barriers::{ACCESS_COPY_SOURCE, LAYOUT_COMMON, LAYOUT_UNDEFINED, Texture};
use crate::host::HostList;
use crate::resource::HostTexture;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_POOL_SRV_LAYOUT",
        "VICTORY_POOL_SRV_LAYOUT",
        "alias-pool colour textures read by shaders in the shader-read layout",
    )
}

/// Whether the textures of the class are followed through their barriers.
/// Asked for textures of the class only.
pub(crate) fn check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_POOL_SRV_LAYOUT_CHECK",
        "VICTORY_POOL_SRV_LAYOUT_CHECK",
        "follow the layouts of the textures XIAOHU_POOL_SRV_LAYOUT takes",
    )
}

/// Whether a title texture's host copy, just made in host layout `made_in`
/// with resource flags `flags`, is of the class (the module's notes).
pub(crate) fn takes(pooled: bool, flags: u32, made_in: u32) -> bool {
    if !enabled() {
        return false;
    }
    let direct = crate::queues::compute_type() == D3D12_COMMAND_LIST_TYPE_DIRECT;
    let taken = fits(direct, pooled, flags, made_in);
    static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    if pooled {
        let n = COUNTS[usize::from(taken)].fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                taken = COUNTS[1].load(Relaxed),
                left = COUNTS[0].load(Relaxed),
                direct,
                "shader-read layout: textures of the alias pool made so far (left: depth, or made in another layout)"
            );
        }
    }
    taken
}

fn fits(direct: bool, pooled: bool, flags: u32, made_in: u32) -> bool {
    direct && pooled && flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32 == 0 && made_in == LAYOUT_COMMON
}

/// Said for the first ones, then ever more rarely.
fn said(count: &AtomicU64) -> Option<u64> {
    let n = count.fetch_add(1, Relaxed) + 1;
    (n <= 16 || n.is_power_of_two()).then_some(n)
}

/// The layer copied out of a texture of the class inside a list, there and
/// back from the layout `layout`.
fn copied(copy: &HostTexture, layout: u32) {
    static COPIES: AtomicU64 = AtomicU64::new(0);
    if let Some(times) = said(&COPIES) {
        tracing::info!(
            times,
            layout,
            texture = copy.serial,
            "shader-read layout: a copy of the layer's went there and back from it"
        );
    }
}

/// The layout a subresource is taken out of for a copy, and back to: the one
/// this list's own barriers left it in (`own`), else `unsaid`. None if that
/// holds the copy's read, or is none.
fn leaves(own: Option<u32>, unsaid: Option<u32>) -> Option<u32> {
    own.or(unsaid)
        .filter(|&layout| layout != LAYOUT_UNDEFINED && !crate::barriers::holds(layout, ACCESS_COPY_SOURCE))
}

/// Ahead of a copy out of the subresources `subresources` of `copy` in
/// `list`: those of a texture of the class that are in a layout no copy
/// reads are taken to the copy's. `unsaid`: the layout of one this list has
/// no barrier of, None where it is not known to need a move. Gives what
/// [`back`] records behind the copy; nothing is recorded and nothing given
/// for any other texture.
pub(crate) fn there(
    list: &HostList,
    copy: &Arc<HostTexture>,
    subresources: impl IntoIterator<Item = u32>,
    unsaid: Option<u32>,
) -> Vec<Texture> {
    let mut behind: Vec<Texture> = Vec::new();
    if !copy.srv_exact() {
        return behind;
    }
    let mut ahead: Vec<Texture> = Vec::new();
    for index in subresources {
        if ahead.iter().any(|t| t.sub[0] == index) {
            continue;
        }
        let Some(layout) = leaves(list.own_layout_of(copy, index), unsaid) else { continue };
        let [to, from] = crate::barriers::around(&copy.texture, [index, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE);
        if check() {
            // The layout supposed here is compared at the submission too.
            let mut supposed = to;
            supposed.layout = [layout, layout];
            stated(list.id(), copy, &supposed);
        }
        if ahead.is_empty() {
            copied(copy, layout);
        }
        ahead.push(to);
        behind.push(from);
    }
    if !ahead.is_empty() {
        // Another host queue may read it meanwhile.
        list.note_bracket(copy);
        crate::barriers::flush(list);
        list.leave_mesh();
        crate::barriers::drop_covered::opaque(list);
        crate::barriers::dirty_stages::mark_all(list);
        crate::barriers::record_textures(&list.list, &ahead);
    }
    behind
}

/// Behind the copy: what [`there`] gave.
pub(crate) fn back(list: &HostList, behind: &[Texture]) {
    if !behind.is_empty() {
        crate::barriers::record_textures(&list.list, behind);
        crate::barriers::drop_covered::opaque(list);
    }
}

/// The layout of a texture handed over for shaders to read that the list has
/// no barrier of. None for a view placed in another texture's memory: the
/// title has no barriers of that, it rests in the common layout.
pub(crate) fn read_in(placed: bool) -> Option<u32> {
    (!placed).then_some(crate::barriers::LAYOUT_DIRECT_SHADER_RESOURCE)
}

/// Every subresource of `copy`.
pub(crate) fn whole(copy: &HostTexture) -> std::ops::Range<u32> {
    let [mips, slices, planes] = copy.shape();
    0..mips * slices * planes
}

/// What a barrier finds of a subresource in the list it is recorded in.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// The list's first barrier of it: compared when the list is submitted.
    First,
    Agrees,
    /// An earlier barrier of the list left it in this layout.
    Other(u32),
}

/// Whether a barrier that leaves `before` is wrong for a subresource in
/// layout `is` (UNDEFINED may be left from any).
fn broken(is: u32, before: u32) -> bool {
    before != LAYOUT_UNDEFINED && is != before
}

fn follow(now: &mut HashMap<(usize, u32), u32>, at: (usize, u32), [before, after]: [u32; 2]) -> Found {
    match now.insert(at, after) {
        None => Found::First,
        Some(is) if broken(is, before) => Found::Other(is),
        Some(_) => Found::Agrees,
    }
}

/// A list's textures of the class since its reset, for [`check`].
#[derive(Default)]
struct Followed {
    /// The layout the list's barriers left each subresource in.
    now: HashMap<(usize, u32), u32>,
    /// The layout the list's first barrier of each expects.
    first: Vec<(Arc<HostTexture>, u32, u32)>,
}

/// By the list's number since its reset (`HostList::id`). A list that never
/// runs leaves its entry: past [`MOST`] all are let go.
static LISTS: Mutex<Option<HashMap<u64, Followed>>> = Mutex::new(None);
const MOST: usize = 4096;

fn violation(copy: &HostTexture, subresource: u32, is: u32, before: u32, place: &'static str) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if let Some(times) = said(&COUNT) {
        let [mips, slices, _] = copy.shape();
        tracing::error!(
            times,
            texture = copy.serial,
            mips,
            slices,
            subresource,
            is_in = is,
            barrier_leaves = before,
            place,
            "shader-read layout: VIOLATION, a barrier leaves another layout than the texture is in"
        );
    }
}

/// [`check`]: `barrier` on `copy`, a texture of the class, is recorded into
/// the list numbered `list`.
pub(crate) fn stated(list: u64, copy: &Arc<HostTexture>, barrier: &Texture) {
    let key = Arc::as_ptr(copy) as usize;
    let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    let lists = lists.get_or_insert_with(HashMap::new);
    if lists.len() >= MOST && !lists.contains_key(&list) {
        lists.clear();
    }
    let Followed { now, first } = lists.entry(list).or_default();
    crate::barriers::for_subresources(copy.shape(), barrier.sub, |index| {
        match follow(now, (key, index), barrier.layout) {
            Found::First if barrier.layout[0] != LAYOUT_UNDEFINED => {
                first.push((copy.clone(), index, barrier.layout[0]));
            }
            Found::Other(is) => violation(copy, index, is, barrier.layout[0], "inside one list"),
            _ => {}
        }
    });
}

/// [`check`]: the list numbered `list` is submitted; the textures still have
/// the layouts the lists before it left them in.
pub(crate) fn submitted(list: u64) {
    let followed = LISTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|lists| lists.remove(&list));
    let Some(followed) = followed else { return };
    for (copy, index, before) in &followed.first {
        if let Some(is) = copy.layout_of(*index)
            && broken(is, *before)
        {
            violation(copy, *index, is, *before, "from the lists before it");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_colour_textures_of_the_pool_made_in_common_on_direct_queues_are_taken() {
        const TARGET_AND_UNORDERED: u32 = 0x1 | 0x4;
        assert!(fits(true, true, TARGET_AND_UNORDERED, LAYOUT_COMMON));
        assert!(!fits(false, true, TARGET_AND_UNORDERED, LAYOUT_COMMON), "a compute-type queue");
        assert!(!fits(true, false, TARGET_AND_UNORDERED, LAYOUT_COMMON), "a committed texture");
        assert!(!fits(true, true, 0x2, LAYOUT_COMMON), "a depth texture");
        assert!(!fits(true, true, TARGET_AND_UNORDERED, 1), "made in a read layout");
    }

    #[test]
    fn a_copy_leaves_the_lists_own_layout_and_the_supposed_one_only_where_there_is_none() {
        use crate::barriers::{LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET};
        let read = Some(LAYOUT_DIRECT_SHADER_RESOURCE);
        assert_eq!(leaves(None, read), read);
        assert_eq!(leaves(read, None), read, "the title copies where its shaders read");
        assert_eq!(leaves(Some(LAYOUT_RENDER_TARGET), read), Some(LAYOUT_RENDER_TARGET));
        assert_eq!(leaves(Some(LAYOUT_COPY_SOURCE), read), None, "the title moved it itself");
        assert_eq!(leaves(Some(LAYOUT_COMMON), read), None);
        assert_eq!(leaves(Some(LAYOUT_UNDEFINED), read), None, "never back to no layout: the texels would go");
        assert_eq!(leaves(None, None), None);
        assert_eq!(leaves(None, read_in(true)), None, "a placed view rests in the common layout");
        assert_eq!(leaves(None, read_in(false)), read);
    }

    #[test]
    fn a_barrier_from_another_layout_is_found_and_a_discard_is_not() {
        let mut now = HashMap::new();
        assert_eq!(follow(&mut now, (1, 0), [LAYOUT_UNDEFINED, 2]), Found::First);
        assert_eq!(follow(&mut now, (1, 0), [2, 21]), Found::Agrees);
        assert_eq!(follow(&mut now, (1, 1), [21, 3]), Found::First, "another subresource");
        assert_eq!(follow(&mut now, (1, 0), [1, 3]), Found::Other(21));
        assert_eq!(follow(&mut now, (1, 0), [LAYOUT_UNDEFINED, 2]), Found::Agrees);
        assert!(broken(0, 21) && !broken(21, 21) && !broken(21, LAYOUT_UNDEFINED));
    }
}
