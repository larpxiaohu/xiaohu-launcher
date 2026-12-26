//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::bitcode::{Attr, FxHashMap, Md, Module, Ty, V};
use super::container::{self, Binding, Psv, SigElement};

#[cfg(test)]
thread_local! {
    /// `(sampler, nonuniform)` of each view-heap handle made on this thread
    /// ([`Shader::heap_handle`]), for tests.
    pub(crate) static HEAP_HANDLES: std::cell::RefCell<Vec<(bool, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// [`Module::listing`] of the last module finished on this thread, after
    /// its clean-up, for tests.
    pub(crate) static LISTING: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. A shader that has this
/// root SRV also tells the host that the buffer views of the whole heap
/// must be ready when it runs, not only those its tables name. The dword's
/// top bits say more of a typed buffer view ([`VIEW_INTEGER`],
/// [`VIEW_SIGNED`]): a reader of the stride takes [`VIEW_STRIDE_BITS`].
pub const SLOT_STRIDES: u8 = 255;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride when
/// [`super::table_atomics`] is off (NVIDIA, AMD, Wine).
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride when
/// [`super::table_atomics`] is on (Intel under Windows), leaving bit 29 free
/// for [`VIEW_ATOMIC_INT`] (D3D12 structured buffer strides are at most 2048).
pub const VIEW_STRIDE_BITS_ATOMIC: u32 = (1 << 29) - 1;
/// In a [`SLOT_STRIDES`] dword: a typed buffer view of an integer format
/// (`UINT` or `SINT`), whose 16-bit typed accesses (`_d16`) move the
/// channels' low 16 bits, not halves converted to and from floats (the
/// face network keeps its tensors in `R16G16B16A16_UINT` and `R16_UINT`
/// views).
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) format.
pub const VIEW_SIGNED: u32 = 1 << 30;
/// With [`super::table_atomics`] (Intel under Windows): a single-channel 32-bit
/// integer typed buffer view (`R32_UINT` or `R32_SINT` only, format 42 or 43).
/// Excludes multi-channel 4-byte integer formats (`R16G16_{UINT,SINT}`,
/// `R8G8B8A8_{UINT,SINT}`, `R10G10B10A2_UINT`), which also carry
/// [`VIEW_INTEGER`] and stride 4 but are illegal targets for D3D12
/// `RWTypedBuffer<U32>/<I32>` atomics.
pub const VIEW_ATOMIC_INT: u32 = 1 << 29;

/// The root SRV `t<SLOT_SHIFTS>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads a buffer through a descriptor from a table or the view heap: a raw
/// buffer of [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the
/// bytes (0, 4, 8 or 12) by which the raw view at host view heap slot `i`
/// begins before the console's view it was made from (0 for any other
/// kind of view). D3D12 requires a raw view to begin on 16 bytes; the
/// console's untyped views (structured and raw) begin on any dword (the
/// instance culling's index lists), so the host makes each from
/// the 16 bytes at or below its start. The shader adds the dword to every
/// byte offset through such a view, except where the sum passes 2^32 (an
/// offset the console finds outside the view stays outside it), and takes
/// it from the bytes a size query reports. Root views have their own
/// dword for it ([`USER_VIEW_BIAS`]).
///
/// A slot that shows a host ray-tracing structure has [`SHIFT_STRUCTURE`]
/// there instead.
///
/// With shift words ([`super::shift_words`]) the host binds another table there
/// for the stage: dword `i` is slot `i`'s [`SLOT_STRIDES`] dword and, in
/// [`JOINED_SHIFT`], its shift (0 for a slot that shows a ray-tracing structure).
pub const SLOT_SHIFTS: u8 = 253;

/// The bits of a dword of the joined table ([`SLOT_SHIFTS`] with shift words) that
/// hold the slot's shift: free in every [`SLOT_STRIDES`] dword (a stride has 14
/// bits, the kinds are bits 29 and up).
pub const JOINED_SHIFT: u32 = 0x0C00_0000;
/// How far down [`JOINED_SHIFT`] is shifted to give the shift in bytes.
pub const JOINED_SHIFT_AT: u32 = 24;

/// The bits [`JOINED_SHIFT`] holds for a slot whose [`SLOT_SHIFTS`] dword is `shift`.
pub const fn joined_shift(shift: u32) -> u32 {
    if shift <= 12 && shift & 3 == 0 { shift << JOINED_SHIFT_AT } else { 0 }
}

/// The [`SLOT_SHIFTS`] dword of a host view heap slot that shows a host
/// ray-tracing structure (`xiaohu_gpu::rt::show`), and of no other slot. A
/// replacement that picks a structure from the view heap by a slot it reads
/// from memory (a light record's) traces only a slot with it
/// (`shaders/replace/trace_shadow_rays.hlsli` `shows_structure`): any other
/// descriptor read as a structure is undefined, and on AMD RDNA 2 the walk
/// took its bytes as a node address, page-faulted in the descriptor range
/// and removed the device, or never ended and hung the GPU, at the world's
/// first frames. No raw read goes through such a slot, so no offset takes it.
pub const SHIFT_STRUCTURE: u32 = 0x80;

/// `t<SLOT_TABLES>` in [`ROOT_CBV_SPACE`] is a raw buffer of host view
/// slots the host binds for the stage: a view table's user-data dword is
/// the byte offset of the table's list there times 8, and the descriptor at
/// byte `b` of the table (its address as the console code computes it) is
/// the view at the heap slot in dword `b / 32` of the list. A stage that
/// reads a view table's descriptor lists the slot in
/// [`super::HostShader::root_srvs`]. Sampler tables are not read through
/// lists.
///
/// The dword of a constant view says where its constants lie, and the
/// shader reads them as raw bytes: with [`CONSTANTS_IN_HEAP`] set, at the
/// offset in its low 28 bits, in units of 16 bytes, of the raw view at
/// heap slot [`heap_view_slot`]; otherwise at byte 0 of the raw view at the
/// heap slot the dword names.
///
/// The dword of a buffer view may say the same of the view's bytes
/// ([`BYTES_IN_HEAP`]), except where the shader takes the dword as a slot
/// alone ([`super::HostShader::slot_views`]): the host then makes no view
/// of them.
pub const SLOT_TABLES: u8 = 252;

/// The bit of a constant view's dword in a table's list ([`SLOT_TABLES`])
/// that says its constants lie in title memory the card reads in place.
pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;

/// The bit of a buffer view's dword in a table's list ([`SLOT_TABLES`])
/// that says its bytes lie in title memory the card reads in place, in the
/// form of [`CONSTANTS_IN_HEAP`]: the view's first byte is at the offset in
/// the dword's low 28 bits, in units of 16 bytes, of the raw view at heap
/// slot [`heap_view_slot`], and [`BYTES_PLACE`] steps of 4 bytes into that
/// unit. The view has no end there: a read past its bytes reads what lies
/// after them in the title's memory. At no entry of
/// [`super::HostShader::slot_views`].
pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;

/// The bits of a [`BYTES_IN_HEAP`] dword that say how many steps of 4 bytes
/// into its first 16-byte unit the view's bytes begin. Clear in a
/// [`CONSTANTS_IN_HEAP`] dword: constants begin on 16 bytes.
pub const BYTES_PLACE: u32 = 0x3000_0000;

/// The most bytes the view at [`heap_view_slot`] may show: a list's dword
/// names an offset in 28 bits of 16 bytes ([`CONSTANTS_IN_HEAP`]), and the
/// translation keeps the byte offset of every raw load below 2^31 - 64.
pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

/// The view-heap slot of the raw view of the title memory the card reads
/// in place (the title's graphics heap), which a table's constants are
/// read through by offset ([`CONSTANTS_IN_HEAP`]): the first slot past the
/// null slot that ends the title's slots ([`view_title_limit`]), the same
/// in every shader translated under one limit. The host makes the view
/// there once and never again.
pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}

/// Entries of the loop report's buffer ([`loop_report_slot`]), a power of
/// two; an entry is four dwords.
pub const LOOP_REPORT_ENTRIES: u32 = 1 << 16;

/// The view-heap slot of the loop report's buffer ([`super::loop_report`]):
/// the slot after [`heap_view_slot`], the same in every shader translated
/// under one limit. The host shows the buffer there, writable; where it
/// does not, the slot is null and the stores do nothing.
pub fn loop_report_slot() -> u32 {
    heap_view_slot() + 1
}

/// What the loop at console offset `offset` of program `hash` stores when a
/// lane of it is stopped by the iteration limit: the entry it stores to,
/// and the entry's dwords (the hash's halves, the offset, and the three
/// exclusive-ored with a mark, by which [`loop_report_read`] tells an entry
/// two programs wrote at once from a whole one).
pub fn loop_report_entry(hash: u64, offset: u32) -> (u32, [u32; 4]) {
    let (hi, lo) = ((hash >> 32) as u32, hash as u32);
    let entry = (lo ^ offset.wrapping_mul(0x9e37_79b1)) & (LOOP_REPORT_ENTRIES - 1);
    (entry, [hi, lo, offset, hi ^ lo ^ offset ^ LOOP_REPORT_MARK])
}

const LOOP_REPORT_MARK: u32 = 0x4c4f_4f50;

/// The program and loop offset of a loop report entry, if it is whole
/// ([`loop_report_entry`]).
pub fn loop_report_read(d: [u32; 4]) -> Option<(u64, u32)> {
    (d[3] == d[0] ^ d[1] ^ d[2] ^ LOOP_REPORT_MARK).then(|| (u64::from(d[0]) << 32 | u64::from(d[1]), d[2]))
}

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet) and the page's byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV, and for the root SRVs of programs with
/// a spilled user-data table.
pub const USER_VIEW_BIAS: u32 = 0x103;
/// `RootType::Other` code of a user-data dword the host sets: the number of
/// the first thread group in x. The console dispatches any number of groups
/// in one dimension; the host at most 65,535, so a larger dispatch runs in
/// parts, each with the groups before it here. Asked for by compute programs
/// that are told the x number alone (the one-dimensional ones).
pub const USER_GROUP_BASE: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets: the pixels of
/// a 2 x 2 quad the draw enables (the title's quad sample mask), bit
/// `(x & 1) | (y & 1) << 1` for the pixel at window position (x, y). Asked
/// for by the quad mask variant of a pixel program
/// (`super::translate_quad_masked`) and by the pixel stage a pipeline
/// without one gets in its variant (`super::quad_mask_ps`).
/// (`sites::USER_RTAS` takes 0x110..=0x11B; `sites::USER_RTAS_HEAP` is 0x11C.)
pub const USER_QUAD_MASK: u32 = 0x109;
/// `RootType::Other` code of a user-data dword the host sets to 0. On NVIDIA,
/// every other user-data read of a graphics stage adds it to its row
/// (`lower.rs` `unknown_row`, `user_zero_wanted`), and opt-in
/// `XIAOHU_NVIDIA_PROMOTED_ZERO=1` / `XIAOHU_QUAD_MASK_ZERO=1` apply the same
/// dynamic row indirection to promoted graphics CBVs and generated quad-mask
/// pixel shaders, so the row is one the driver cannot fold at compile time.
/// NVIDIA drivers (seen on generations 20 to 50, drivers 566 to 621) return stale
/// values for some reads of root constants at a compile-time constant row in
/// graphics stages. The same rows read at a dynamic row are always right.
pub const USER_ZERO: u32 = 0x10a;

/// `RootType::Other` code of a user-data dword the host computes when Phase B
/// direct bindings (`XIAOHU_DIRECT_BINDINGS=b`) promote table raw-buffer SRVs:
/// packs up to sixteen 2-bit raw-view dword shifts (`shift >> 2`, for 0/4/8/12
/// bytes), with raw SRV slot `k` in bits `2*k .. 2*k+1`.
pub const USER_PROMOTED_SHIFTS: u32 = 0x10b;

/// A user-data dword the host computes (`root` `Other`): the word of the
/// list of the view table at root parameter `slot` at entry `dword`, the
/// word the program would otherwise read from `t<SLOT_TABLES>`
/// (`XIAOHU_USER_TABLE_WORDS`, `lower.rs` `heap_index`). The host takes it from
/// the list it builds for the bind, so the program reads it from its root
/// constants instead of a buffer.
pub const USER_TABLE_WORD: u32 = 0x10c;
// (0x110 was the first structure view's code too: the host took every program that traces rays
// for one with list words, and looked a word up at each of its dispatches)
const _: () = assert!(
    USER_TABLE_WORD < super::sites::USER_RTAS || USER_TABLE_WORD > super::sites::USER_RTAS_HEAP,
    "the list words and the structure views share a code"
);
/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const MIN_PRECISION: u64 = 1 << 5;
    pub const DOUBLES: u64 = 1 << 2;
    /// ForceEarlyDepthStencil (no `SFI0` bit).
    pub const EARLY_DEPTH: u64 = 1 << 3;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const NATIVE_16BIT: u64 = 1 << 23;
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    /// Inline ray queries (`crate::emit::sites`).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    /// Rasterizer-ordered views (`Shader::ordered_views`).
    pub const ROVS: u64 = 1 << 18;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

/// DXIL `dx.op.rayQuery_*` opcodes (SM 6.5/6.6, DXR 1.1).
/// (Ported from Leslie-d-a/VIctory-NVIDIA-HWRT 570a7f7c; original by dakisback2 85b0b11b.)
#[allow(dead_code)]
pub(crate) mod rq_op {
    pub const ALLOCATE: u32 = 178;
    pub const TRACE_INLINE: u32 = 179;
    pub const PROCEED: u32 = 180;
    pub const ABORT: u32 = 181;
    pub const COMMIT_NON_OPAQUE_TRIANGLE: u32 = 182;
    pub const COMMITTED_STATUS: u32 = 184;
    pub const CANDIDATE_TYPE: u32 = 185;
    pub const CANDIDATE_OBJ_TO_WORLD_3X4: u32 = 186;
    pub const CANDIDATE_WORLD_TO_OBJ_3X4: u32 = 187;
    pub const COMMITTED_OBJ_TO_WORLD_3X4: u32 = 188;
    pub const COMMITTED_WORLD_TO_OBJ_3X4: u32 = 189;
    pub const CANDIDATE_TRIANGLE_FRONT_FACE: u32 = 191;
    pub const COMMITTED_TRIANGLE_FRONT_FACE: u32 = 192;
    pub const CANDIDATE_TRIANGLE_BARYCENTRICS: u32 = 193;
    pub const COMMITTED_TRIANGLE_BARYCENTRICS: u32 = 194;
    pub const RAY_FLAGS: u32 = 195;
    pub const WORLD_RAY_ORIGIN: u32 = 196;
    pub const WORLD_RAY_DIR: u32 = 197;
    pub const RAY_T_MIN: u32 = 198;
    pub const CANDIDATE_TRIANGLE_RAY_T: u32 = 199;
    pub const COMMITTED_RAY_T: u32 = 200;
    pub const CANDIDATE_INSTANCE_INDEX: u32 = 201;
    pub const CANDIDATE_INSTANCE_ID: u32 = 202;
    pub const CANDIDATE_GEOMETRY_INDEX: u32 = 203;
    pub const CANDIDATE_PRIMITIVE_INDEX: u32 = 204;
    pub const CANDIDATE_OBJECT_RAY_ORIGIN: u32 = 205;
    pub const CANDIDATE_OBJECT_RAY_DIR: u32 = 206;
    pub const COMMITTED_INSTANCE_INDEX: u32 = 207;
    pub const COMMITTED_INSTANCE_ID: u32 = 208;
    pub const COMMITTED_GEOMETRY_INDEX: u32 = 209;
    pub const COMMITTED_PRIMITIVE_INDEX: u32 = 210;
    pub const COMMITTED_OBJECT_RAY_ORIGIN: u32 = 211;
    pub const COMMITTED_OBJECT_RAY_DIR: u32 = 212;
    pub const CANDIDATE_INSTANCE_CONTRIBUTION: u32 = 214;
    pub const COMMITTED_INSTANCE_CONTRIBUTION: u32 = 215;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The end of the title's slots in the host's view heap, itself a null
/// slot (0: none). The host's own regions lie past it,
/// so an index a program computes into the heap (root type `ResourceHeap`)
/// is clamped to it; indices read from a table's list are not.
static TITLE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`TITLE_LIMIT`].
pub fn set_view_title_limit(null_slot: u32) {
    TITLE_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`TITLE_LIMIT`].
pub fn view_title_limit() -> u32 {
    TITLE_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate samplers, bound as `s0..` in [`SAMPLER_SPACE`].
    pub samplers: u32,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    // A definition in one arm need not dominate a sample in another.
    sampler_handles: FxHashMap<(usize, u32, bool), V>,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    /// Promoted table CBVs (`b<reg>` in [`super::PROMOTED_SPACE`]), with their handles.
    pub promoted_cbvs: Vec<(u8, V)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Promoted table SRVs (`t<reg>` in [`super::PROMOTED_SPACE`]):
    /// `(reg, dxil_kind, elem_type, handle)`.
    pub promoted_srvs: Vec<(u8, u8, u8, V)>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    pub flags: u64,
    /// Every UAV heap handle is rasterizer ordered (`by_hash::ORDERED_VIEWS`).
    pub ordered_views: bool,
    /// Every UAV heap handle is globally coherent on AMD WGP compute programs
    /// that exchange data across `s_barrier` (`amd_coherent_views`).
    pub coherent_views: bool,
    /// Pixel shader kills pixels via a quad sample mask (`USER_QUAD_MASK`).
    pub quad_masked: bool,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    lds: Option<V>,
    main: V,
    pub entry: usize,
}

impl Shader {
    /// Whether a compute shader's thread group is declared as one row (see
    /// [`Shader::host_threads`]).
    pub fn flat_group(&self) -> bool {
        match (self.threads, self.wave_size, self.mesh) {
            (Some(t), Some(wave), None) => {
                wave != 0 && t[0] % wave != 0 && t.iter().product::<u32>() % wave == 0
            }
            _ => false,
        }
    }

    /// The thread group the DXIL declares: the console's, except that a
    /// compute shader requiring a wave size its group's width is not a
    /// multiple of (8x4 threads in waves of 32) declares the same threads
    /// in one row, and takes each thread's place in the console's group
    /// from its flat index.
    ///
    /// Such a shader takes a host wave to hold a wave-aligned run of the
    /// group's flat thread indices (`Lower::thread_id`). D3D12 drivers form
    /// waves that way. Vulkan promises full subgroups only to a compute
    /// shader whose group width is a multiple of the subgroup size, and
    /// vkd3d-proton asks for them only then (`state.c`: `cs_workgroup_size[0]
    /// % subgroup_size_alignment`); otherwise the lanes of a wave are the
    /// driver's choice, two threads can take the same place in the group,
    /// and the title's ray-tracing programs, which keep a stack per thread
    /// in shared memory, never finish (seen
    /// under Proton on an NVIDIA GPU: the submission stood on
    /// the card until the title's watchdog ended the run).
    pub fn host_threads(&self) -> Option<[u32; 3]> {
        let t = self.threads?;
        Some(if self.flat_group() { [t.iter().product(), 1, 1] } else { t })
    }

    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
            },
            pixel,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            samplers: 0,
            cmp_samplers: 0,
            sampler_handles: FxHashMap::default(),
            root_cbvs: Vec::new(),
            promoted_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            promoted_srvs: Vec::new(),
            root_uavs: Vec::new(),
            flags: 0,
            ordered_views: false,
            coherent_views: false,
            quad_masked: false,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            lds: None,
            main,
            entry,
        }
    }

    /// A compute shader written for waves of 64 lanes, rewritten for host waves of 32 whose
    /// threads each carry console lanes `n` and `n + 32` ([`super::bitcode`]'s lane pairs): it
    /// then requires waves of 32 and declares half the console's threads, in one row (a
    /// width that is a multiple of the wave size, so the host fills its waves). A group of
    /// several console waves gets one dword of group memory, from which its host waves take
    /// their console wave's number behind a group barrier of `mode` in the entry block, and
    /// can have no other group memory. A group of one console wave may have it: that group is
    /// one host wave, which holds all of the wave's lanes.
    pub fn pair_lanes(&mut self, mode: u32) -> Result<(), &'static str> {
        let threads = self.threads.map(|t| t.iter().product::<u32>());
        let no_memory = self.lds_dwords == 0 && self.lds.is_none();
        let group = match (threads, self.wave_size, self.mesh) {
            (Some(g), Some(64), None) if g % 64 == 0 && (no_memory || g == 64) => g,
            _ => {
                return Err(
                    "lane pairs: not a compute program of whole 64-lane waves, with group memory only in one wave",
                );
            }
        };
        let counter = if group > 64 {
            self.lds_dwords = 1;
            Some((self.lds(), 0, mode))
        } else {
            None
        };
        self.m.pair_lanes(counter)?;
        self.threads = Some([group / 2, 1, 1]);
        self.wave_size = Some(32);
        self.flags |= flags::WAVE_OPS;
        Ok(())
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        self.op_inner(block, name, attr, ret, opcode, args, true)
    }

    pub fn raw_buffer_load_i32(
        &mut self,
        block: usize,
        handle: V,
        byte_offset: V,
        mask: u8,
        align: u32,
        proven_in_bounds: bool,
    ) -> V {
        let i32t = self.t.i32;
        let iu = self.m.undef(i32t);
        let m = self.m.i8(mask);
        let a = self.m.i32(align);
        let ret = self.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        self.op_inner(
            block,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            ret,
            139,
            &[handle, byte_offset, iu, m, a],
            !proven_in_bounds,
        )
    }

    fn op_inner(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
        clamp_offset: bool,
    ) -> V {
        #[cfg(test)]
        record(|| name.to_owned());
        // A buffer offset or element index stays below 2 GiB of bytes.
        // Offsets the title computes from data wrap to near 2^32 (a record
        // before the first, `(x - 1) * stride`); the console reads zeros
        // there and so does a host that bounds the access, but NVIDIA's
        // card under vkd3d-proton adds such an offset to the buffer's
        // address without bounding it: an MMU fault on memory that is no
        // buffer's, a submission that never ends, and the title's watchdog
        // (its breadcrumbs named a different program every run; the base
        // project's pull requests 526 and 542 measured the same on an RTX
        // 5090). Clamped, the access is still past every host buffer, which
        // is bounded as before.
        let mut bounded_stack = [V::Const(0); 16];
        let bounded_heap: Vec<V>;
        let args = match opcode {
            // rawBufferLoad, rawBufferStore: bytes. bufferLoad, bufferStore:
            // elements of at most 16 bytes. atomicCompareExchange, atomicBinOp:
            // the first coordinate.
            139 | 140 | 68 | 69 | 79 | 78 if clamp_offset => {
                let at = if opcode == 78 { 2 } else { 1 };
                let most = if matches!(opcode, 68 | 69) { 0x07ff_ffff } else { 0x7fff_ffc0 };
                let i32t = self.t.i32;
                if args.len() > at && self.m.type_of(args[at]) == i32t {
                    let last = self.m.i32(most);
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[args[at], last]);
                    if args.len() <= bounded_stack.len() {
                        bounded_stack[..args.len()].copy_from_slice(args);
                        bounded_stack[at] = v;
                        &bounded_stack[..args.len()]
                    } else {
                        let mut all = args.to_vec();
                        all[at] = v;
                        bounded_heap = all;
                        &bounded_heap[..]
                    }
                } else {
                    args
                }
            }
            _ => args,
        };
        let f = if let Some(f) = self.m.existing_dx_op(name, ret, self.t.i32, args) {
            f
        } else {
            let mut params = Vec::with_capacity(1 + args.len());
            params.push(self.t.i32);
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            self.m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false)
        };
        let mut all = Vec::with_capacity(1 + args.len());
        all.push(self.m.i32(opcode));
        all.extend_from_slice(args);
        self.m.call(block, f, all)
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `finish`, which fixes this placeholder.
        self.annotate(block, h, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    /// The handle of promoted table CBV `b<reg>` in [`super::PROMOTED_SPACE`],
    /// made in the entry block.
    pub fn promoted_cbv_handle(&mut self, reg: u8) -> V {
        if let Some(&(_, h)) = self.promoted_cbvs.iter().find(|r| r.0 == reg) {
            return h;
        }
        let r = self.m.i32(u32::from(reg));
        let bind = [r, r, self.m.i32(super::PROMOTED_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.promoted_cbvs.push((reg, h));
        h
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of promoted table SRV `t<reg>` in [`super::PROMOTED_SPACE`],
    /// made in the entry block (`dxil_kind` 1/2/4/6/7/9 for textures with
    /// `elem_type` 9=F32 or 5=U32, or `11` for raw buffers with `elem_type` 0).
    pub fn promoted_srv_handle(&mut self, reg: u8, dxil_kind: u8, elem_type: u8) -> V {
        if let Some(&(_, _, _, h)) = self.promoted_srvs.iter().find(|r| r.0 == reg) {
            return h;
        }
        let r = self.m.i32(u32::from(reg));
        let bind = [r, r, self.m.i32(super::PROMOTED_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let prop1 = if dxil_kind == 11 {
            0
        } else {
            0x400 | u32::from(elem_type)
        };
        let h = self.annotate(block, h, u32::from(dxil_kind), prop1);
        if dxil_kind == 11 {
            self.flags |= flags::RAW_BUFFERS;
        }
        self.promoted_srvs.push((reg, dxil_kind, elem_type, h));
        h
    }

    /// The handle of the host ray-tracing structure `t<slot>` in [`ROOT_CBV_SPACE`]
    /// (`crate::emit::sites::SLOT_RTAS`), made in the entry block.
    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        // (shape 16: a ray-tracing structure)
        let h = self.annotate(block, h, 16, 0);
        self.flags |= flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, h));
        h
    }

    /// Allocates a DXR 1.1 `RayQuery` handle (`dx.op.allocateRayQuery`).
    pub fn allocate_ray_query(&mut self, block: usize, const_ray_flags: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f = self.m.i32(const_ray_flags);
        let i32t = self.t.i32;
        self.op(block, "allocateRayQuery", Attr::NoUnwind, i32t, rq_op::ALLOCATE, &[f])
    }

    /// Starts an inline ray traversal (`dx.op.rayQuery_TraceRayInline`).
    #[allow(clippy::too_many_arguments)]
    pub fn ray_query_trace_inline(
        &mut self,
        block: usize,
        rq: V,
        tlas: V,
        ray_flags: V,
        instance_mask: V,
        origin: [V; 3],
        tmin: V,
        dir: [V; 3],
        tmax: V,
    ) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(
            block,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            void,
            rq_op::TRACE_INLINE,
            &[
                rq,
                tlas,
                ray_flags,
                instance_mask,
                origin[0],
                origin[1],
                origin[2],
                tmin,
                dir[0],
                dir[1],
                dir[2],
                tmax,
            ],
        );
    }

    /// Advances an inline ray query (`dx.op.rayQuery_Proceed.i1`); returns `i1`.
    pub fn ray_query_proceed(&mut self, block: usize, rq: V) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let i1t = self.t.i1;
        self.op(block, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, rq_op::PROCEED, &[rq])
    }

    /// Aborts traversal (`dx.op.rayQuery_Abort`).
    pub fn ray_query_abort(&mut self, block: usize, rq: V) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(block, "rayQuery_Abort", Attr::NoUnwind, void, rq_op::ABORT, &[rq]);
    }

    /// Commits the current non-opaque triangle candidate (`dx.op.rayQuery_CommitNonOpaqueTriangleHit`).
    pub fn ray_query_commit_non_opaque(&mut self, block: usize, rq: V) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(
            block,
            "rayQuery_CommitNonOpaqueTriangleHit",
            Attr::NoUnwind,
            void,
            rq_op::COMMIT_NON_OPAQUE_TRIANGLE,
            &[rq],
        );
    }

    /// Scalar `i32` state getter (`dx.op.rayQuery_StateScalar.i32`).
    pub fn ray_query_state_i32(&mut self, block: usize, rq: V, opcode: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let i32t = self.t.i32;
        self.op(block, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, opcode, &[rq])
    }

    /// Scalar `i1` state getter (`dx.op.rayQuery_StateScalar.i1`).
    pub fn ray_query_state_i1(&mut self, block: usize, rq: V, opcode: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let i1t = self.t.i1;
        self.op(block, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, opcode, &[rq])
    }

    /// Scalar `f32` state getter (`dx.op.rayQuery_StateScalar.f32`).
    pub fn ray_query_state_f32(&mut self, block: usize, rq: V, opcode: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f32t = self.t.f32;
        self.op(block, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, opcode, &[rq])
    }

    /// Vector `f32` component state getter (`dx.op.rayQuery_StateVector.f32`).
    pub fn ray_query_state_vec_f32(&mut self, block: usize, rq: V, opcode: u32, comp: u8) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f32t = self.t.f32;
        let c = self.m.i8(comp);
        self.op(block, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, opcode, &[rq, c])
    }

    /// 3x4 matrix element state getter (`dx.op.rayQuery_StateMatrix.f32`).
    pub fn ray_query_state_matrix_f32(
        &mut self,
        block: usize,
        rq: V,
        opcode: u32,
        row: u8,
        col: u8,
    ) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f32t = self.t.f32;
        let r = self.m.i32(u32::from(row));
        let c = self.m.i8(col);
        self.op(block, "rayQuery_StateMatrix.f32", Attr::ReadOnly, f32t, opcode, &[rq, r, c])
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set).
    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        let comparison = self.cmp_samplers >> n & 1 != 0;
        let key = (block, n, comparison);
        if let Some(&handle) = self.sampler_handles.get(&key) {
            return handle;
        }
        let bind = [
            self.m.i32(n),
            self.m.i32(n),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(n), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if comparison { 0x8000 } else { 0 };
        let handle = self.annotate(block, h, 14 | cmp, 0);
        self.sampler_handles.insert(key, handle);
        handle
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        #[cfg(test)]
        record(|| format!("handle {props0:#x} {props1:#x}"));
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        self.heap_handle_with_first_lane(
            block,
            index,
            sampler,
            nonuniform,
            props,
            super::amd_heap_first_lane(),
        )
    }

    fn heap_handle_with_first_lane(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
        first_lane: bool,
    ) -> V {
        // On Windows AMD (`amdxc64.dll`, RDNA 2/3/4): table-backed descriptor
        // indices loaded via `rawBufferLoad` live in a VGPR. Passing a non-scalar
        // VGPR into `createHandleFromHeap(..., nonuniform=false)` in pixel shaders
        // with divergent control flow can miscompile into an out-of-bounds
        // view-heap page fault (`0x887A0006`). Scalarizing non-constant uniform
        // pixel-shader indices ahead of the clamp keeps the handle load scalar
        // while leaving compute shaders untouched.
        let index = if first_lane
            && self.pixel
            && !nonuniform
            && !matches!(index, V::Const(_))
            && !super::lower::in_lane_pairs()
        {
            self.flags |= flags::WAVE_OPS;
            self.op(
                block,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                self.t.i32,
                118,
                &[index],
            )
        } else {
            index
        };
        // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
        let limit = VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
        // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
            v
        } else if sampler {
            // A sampler heap has at most 2,048 samplers on any host: an
            // index past that (a number read from memory the host has not
            // got yet) stays inside the largest heap there is.
            // shortcut: not the bound heap's own count, which a title
            // heap smaller than 2,048 would need.
            let last = self.m.i32(2047);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
            v
        } else {
            index
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        #[cfg(test)]
        HEAP_HANDLES.with(|h| h.borrow_mut().push((sampler, nonuniform)));
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        // a UAV (bit 12) of a program of ordered views: rasterizer ordered (bit 13)
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        // bit 14: globally coherent on AMD WGP compute programs (`amd_coherent_views`)
        let props0 = if self.coherent_views && props0 & 0x1000 != 0 {
            props0 | 0x4000
        } else {
            props0
        };
        self.annotate(block, h, props0, props.1)
    }

    /// Stores, in `block`, the loop report's entry of the loop at console
    /// offset `offset` of program `hash` ([`loop_report_entry`]) through the
    /// view at [`loop_report_slot`]. Every lane that gets here stores the
    /// same dwords.
    pub fn report_loop(&mut self, block: usize, hash: u64, offset: u32) {
        let (entry, d) = loop_report_entry(hash, offset);
        let slot = self.m.i32(loop_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, writable)
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        let at = self.m.i32(entry * 16);
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d.map(|x| self.m.i32(x));
        let (all, align) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, at, undef, d0, d1, d2, d3, all, align]);
    }

    /// Kills the pixel in `block` when its bit of `mask` (a [`USER_QUAD_MASK`]
    /// dword) is clear: bit `(x & 1) | (y & 1) << 1` of its window position,
    /// read from input element `position` (`SV_Position`, the pixel's
    /// centre). A killed pixel goes on as a helper of its quad: it writes no
    /// target, no depth or stencil and stores nothing.
    pub fn kill_by_quad_mask(&mut self, block: usize, position: usize, mask: V) {
        use super::bitcode::{Bin, Cast, pred};
        self.quad_masked = true;
        self.inputs[position].usage |= 0b11;
        let one = self.m.i32(1);
        let parity = |s: &mut Self, col: u8| {
            let args = [s.m.i32(position as u32), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let f = s.op(block, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let i = s.m.cast(block, Cast::FpToUi, f, s.t.i32);
            s.m.bin(block, Bin::And, i, one)
        };
        let x = parity(self, 0);
        let y = parity(self, 1);
        let y = self.m.bin(block, Bin::Shl, y, one);
        let bit = self.m.bin(block, Bin::Or, x, y);
        let shifted = self.m.bin(block, Bin::LShr, mask, bit);
        let keep = self.m.bin(block, Bin::And, shifted, one);
        let zero = self.m.i32(0);
        let kill = self.m.cmp(block, pred::EQ, keep, zero);
        self.op(block, "discard", Attr::NoUnwind, self.t.void, 82, &[kill]);
    }

    /// Whether this shader is a pixel shader that does not need late depth:
    /// non-quad-masked, no ROVs, no `SV_Coverage` input, no depth/stencil/coverage
    /// outputs (`kind 14 | 17 | 18 | 19 | 20`), and no reachable `discard` or
    /// UAV/memory writes in the lowered module.
    pub(crate) fn can_recover_early_depth(&self) -> bool {
        self.pixel
            && !self.quad_masked
            && self.threads.is_none()
            && self.mesh.is_none()
            && self.geometry.is_none()
            && !self.ordered_views
            && self.flags & (flags::ROVS | flags::STENCIL_REF) == 0
            && !self
                .outputs
                .iter()
                .any(|o| matches!(o.kind, 14 | 17 | 18 | 19 | 20))
            && !self.inputs.iter().any(|i| i.kind == 14)
            && !self.m.has_early_depth_blockers()
    }

    /// Opt-in (`XIAOHU_MESH_FOLD=1` / `VICTORY_MESH_FOLD=1`, default OFF):
    /// folds a 64..=128-thread triangle mesh shader on a Wave32 host into one
    /// 32-lane wave iterating `threads / 32` times, including computed output
    /// counts and thread 0's group-shared counts broadcast
    /// ([`super::bitcode::Module::fold_mesh_wave32_with`]).
    /// `XIAOHU_INTEL_MESH_FOLD=1` ([`super::intel_mesh_fold`]) asks for programs with constant
    /// output counts and no group memory alone.
    ///
    /// Strictly switch-only: does nothing on any host when both are off so
    /// existing shader outputs stay unchanged.
    pub(crate) fn try_fold_mesh_wave32(&mut self) -> bool {
        if !super::host_uses_wave32() || !(mesh_fold_asked() || super::intel_mesh_fold()) {
            return false;
        }
        let Some(mesh) = self.mesh else {
            return false;
        };
        if mesh.topology != 2 {
            return false;
        }
        if self.wave_size.is_some_and(|w| w != 32) {
            return false;
        }
        let Some([threads, 1, 1]) = self.threads else {
            return false;
        };
        if threads <= 32 || threads % 32 != 0 || threads > 128 {
            return false;
        }
        let passes = threads / 32;
        if self.m.fold_mesh_wave32_with(passes, self.t.i32, mesh_fold_asked()) {
            self.threads = Some([32, 1, 1]);
            FOLDED_TRANSLATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            #[cfg(test)]
            MESH_FOLDS.set(MESH_FOLDS.get() + 1);
            true
        } else {
            false
        }
    }

    /// The barriers that threads which leave a compute program early go around
    /// ([`super::bitcode::Module::every_thread_waits`]), where [`super::every_thread_waits`]
    /// asks for them. A group no larger than the narrowest wave (16 lanes) arrives as one.
    fn give_leavers_their_barriers(&mut self) {
        let group = self.threads.map_or(0, |t| t.iter().product::<u32>());
        if self.mesh.is_none()
            && group > 16
            && super::every_thread_waits()
            && self.m.every_thread_waits().0 > 0
        {
            // (they ask the wave whether a lane of it stays)
            self.flags |= flags::WAVE_OPS;
        }
    }

    /// The finished container.
    pub fn finish(self) -> Vec<u8> {
        self.finish_with_options(None, None).0
    }

    #[cfg(test)]
    fn finish_with_defer_discards(self, defer_override: Option<bool>) -> (Vec<u8>, usize) {
        let (dxil, moved, _, _) = self.finish_with_options(defer_override, None);
        (dxil, moved)
    }

    fn finish_with_options(
        self,
        defer_override: Option<bool>,
        early_depth_override: Option<bool>,
    ) -> (Vec<u8>, usize, u64, Option<Vec<u32>>) {
        self.finish_inspecting(defer_override, early_depth_override, &mut |_| {})
    }

    /// Inspect surviving calls after the normal cleanup, before serialization.
    pub(super) fn finish_inspecting(
        mut self,
        defer_override: Option<bool>,
        early_depth_override: Option<bool>,
        inspect: &mut dyn FnMut(&Module),
    ) -> (Vec<u8>, usize, u64, Option<Vec<u32>>) {
        let recover_early_depth = early_depth_override.unwrap_or_else(super::early_depth_recover);
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        let mut passes = super::shader_opt() & super::bitcode::opt::MODULE;
        if passes & super::bitcode::opt::FOLD != 0 && super::shader_cfg_simplify() {
            passes |= super::bitcode::opt::CFG_SIMPLIFY;
        }
        if passes & super::bitcode::opt::FOLD != 0 && super::shader_float_bitcast_opt() {
            passes |= super::bitcode::opt::FLOAT_BITCAST_OPT;
        }
        if passes & super::bitcode::opt::FOLD != 0 && super::shader_known_bits() {
            passes |= super::bitcode::opt::KNOWN_BITS;
        }
        if passes & super::bitcode::opt::FOLD != 0 && super::shader_fp_clean() {
            passes |= super::bitcode::opt::FP_CLEAN;
        }
        if passes & super::bitcode::opt::FOLD != 0 && super::shader_fp_class() {
            passes |= super::bitcode::opt::FP_CLASS;
        }
        if passes & super::bitcode::opt::FOLD != 0 && super::shader_wave_uniform() {
            passes |= super::bitcode::opt::WAVE_UNIFORM_FOLD;
        }
        if super::shader_plain_branch() {
            passes |= super::bitcode::opt::PLAIN_BRANCH;
        }
        let dxil_opt = super::dxil_opt_effective();
        let d2 = super::shader_d2();
        if passes != 0 || dxil_opt != 0 {
            if dxil_opt != 0 || d2 {
                self.m.optimise_shader_with_dxil(passes, dxil_opt, self.pixel, self.mesh.is_some(), d2);
            } else {
                self.m.optimise(passes);
            }
            if self.mesh.is_some() && mesh_flat_asked() {
                let (folds, reads) = self.m.fold_read_diamonds();
                if folds > 0 {
                    // The arms share a block now: one value for what both computed.
                    use super::bitcode::opt::{DEAD, FOLD, LOADS, REUSE};
                    self.m.optimise(passes & (DEAD | FOLD | LOADS | REUSE));
                    FLAT_BRANCHES.fetch_add(folds, std::sync::atomic::Ordering::Relaxed);
                    FLAT_READS.fetch_add(reads, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let used = self.m.usage();
            if dxil_opt != 0 && used.wave_ops {
                self.flags |= flags::WAVE_OPS;
            }
            for (flag, used) in [
                (flags::WAVE_OPS, used.wave_ops),
                (flags::INT64, used.int64),
                (flags::MIN_PRECISION | flags::NATIVE_16BIT, used.native_16bit),
                (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
                (flags::RESOURCE_HEAP, used.heap_views),
                (flags::SAMPLER_HEAP, used.heap_samplers),
                (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
                (flags::RAYTRACING_TIER_1_1, used.raytracing_tier_1_1),
            ] {
                if !used {
                    self.flags &= !flag;
                }
            }
            if used.native_16bit {
                self.flags |= flags::MIN_PRECISION | flags::NATIVE_16BIT;
            }
        } else if self.m.usage().native_16bit {
            self.flags |= flags::MIN_PRECISION | flags::NATIVE_16BIT;
        } else {
            self.flags &= !(flags::MIN_PRECISION | flags::NATIVE_16BIT);
        }
        inspect(&self.m);
        #[cfg(test)]
        LISTING.with(|l| l.replace(self.m.listing()));
        // After the clean-up passes: none counts or takes out barriers behind it.
        self.give_leavers_their_barriers();
        // After the clean-up passes and before the metadata and PSV0, which
        // name the group size the fold may change. The fold removes the last
        // call of a declaration the clean-up kept (the thread index in the
        // group), which the validator refuses unused.
        if self.try_fold_mesh_wave32() {
            self.m.drop_unused_functions();
        }
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0
            || !self.root_cbvs.is_empty()
            || !self.promoted_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.promoted_srvs.is_empty()
            || !self.root_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            for (reg, _) in self.promoted_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, super::PROMOTED_SPACE)),
                    Some(i32c(&mut self, u32::from(reg))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: super::PROMOTED_SPACE,
                    register: u32::from(reg),
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            if !self.root_srvs.is_empty() || !self.promoted_srvs.is_empty() {
                let mut list = Vec::new();
                if !self.root_srvs.is_empty() {
                    let ty = self
                        .m
                        .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                    let p = self.m.ptr(ty);
                    let u = self.m.undef(p);
                    for (slot, _) in self.root_srvs.clone() {
                        // A host ray-tracing structure (`crate::emit::sites`): shape 16, its element
                        // type (tag 0) i32 (4), as the HLSL compiler declares one.
                        let rtas = super::sites::is_rtas_slot(slot);
                        let (u, shape, extra) = if rtas {
                            let ty = self.m.named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                            let p = self.m.ptr(ty);
                            let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                            (self.m.undef(p), 16, Some(self.m.md_node(extra)))
                        } else {
                            (u, 11, None)
                        };
                        let ops = vec![
                            Some(i32c(&mut self, list.len() as u32)),
                            Some(self.m.md_value(u)),
                            Some(empty),
                            Some(i32c(&mut self, ROOT_CBV_SPACE)),
                            Some(i32c(&mut self, u32::from(slot))),
                            Some(i32c(&mut self, 1)),
                            Some(i32c(&mut self, shape)),
                            Some(i32c(&mut self, 0)),
                            extra,
                        ];
                        list.push(Some(self.m.md_node(ops)));
                        bindings.push(Binding {
                            kind: 4,
                            space: ROOT_CBV_SPACE,
                            register: u32::from(slot),
                            dxil_kind: shape,
                        });
                    }
                }
                for (reg, dxil_kind, elem_type, _) in self.promoted_srvs.clone() {
                    let (u, psv_kind, extra) = if dxil_kind == 11 {
                        let ty = self
                            .m
                            .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        (self.m.undef(p), 4u32, None)
                    } else {
                        let scalar = if elem_type == 5 { self.t.i32 } else { self.t.f32 };
                        let vec4 = self.m.vector(4, scalar);
                        let dim_name = match dxil_kind {
                            1 => "Texture1D",
                            2 => "Texture2D",
                            4 => "Texture3D",
                            6 => "Texture1DArray",
                            7 => "Texture2DArray",
                            9 => "TextureCubeArray",
                            _ => "Texture2D",
                        };
                        let elem_name = if elem_type == 5 { "unsigned int" } else { "float" };
                        let sname = format!("class.{dim_name}<vector<{elem_name}, 4>>");
                        let ty = self.m.named_struct(&sname, vec![vec4]);
                        let p = self.m.ptr(ty);
                        let extra = vec![
                            Some(i32c(&mut self, 0)),
                            Some(i32c(&mut self, u32::from(elem_type))),
                        ];
                        (self.m.undef(p), 3u32, Some(self.m.md_node(extra)))
                    };
                    let ops = vec![
                        Some(i32c(&mut self, list.len() as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, super::PROMOTED_SPACE)),
                        Some(i32c(&mut self, u32::from(reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(dxil_kind))),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: psv_kind,
                        space: super::PROMOTED_SPACE,
                        register: u32::from(reg),
                        dxil_kind: u32::from(dxil_kind),
                    });
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    // Id, variable, name, space, lower bound, range size,
                    // shape (11: raw buffer), globally coherent, counter,
                    // rasterizer ordered, no extra properties.
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(no),
                        Some(no),
                        Some(no),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 7,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for n in 0..self.samplers {
                    let kind = (self.cmp_samplers >> n & 1) as u32;
                    let ops = vec![
                        Some(i32c(&mut self, n)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, n)),
                        Some(i32c(&mut self, 1)),
                        // Sampler kind: 1 comparison.
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: n,
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            // PSV0 lists them as the module does: CBVs, samplers, SRVs, UAVs.
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        let mut exact_io_deps: Option<Vec<u32>> = None;
        if graphics {
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            let mut view = vec![ni, no];
            // Mesh shaders have no inputs: then the primitive outputs' count.
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            if recover_early_depth && ni > 0 && no > 0 {
                exact_io_deps = self.m.view_id_dependencies(&self.inputs, &self.outputs);
            }
            if let Some(table) = &exact_io_deps {
                view.extend_from_slice(table);
            } else {
                // shortcut: every output is declared to depend on every input; the
                // exact sets need a dependence pass. Drivers read this state.
                for _ in 0..ni {
                    for k in 0..no.div_ceil(32) {
                        let bits = (no - 32 * k).min(32);
                        view.push(if bits == 32 {
                            u32::MAX
                        } else {
                            (1 << bits) - 1
                        });
                    }
                }
            }
            // A geometry shader lists four streams: the other three have
            // no outputs.
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        if recover_early_depth && self.can_recover_early_depth() {
            self.flags |= flags::EARLY_DEPTH;
        }
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.host_threads() {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        if let Some(n) = self.wave_size {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("xiaohu");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        // Program kinds: 0 pixel, 1 vertex, 2 geometry, 5 compute, 13 mesh.
        let (name, kind) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        if super::amd_join_edges() {
            self.m.skip_empty_edges();
        }
        // dxil-spirv's structurizer (vkd3d-proton v3.1-83 and later) takes
        // the module as the lowering made it, once every loop has one latch.
        // Tests can exercise both discard policies without changing process-wide switches.
        let defer = defer_override.unwrap_or_else(super::defer_pixel_discards);
        let moved = if kind == 0 && defer {
            self.m.unify_pixel_discards()
        } else {
            0
        };
        if moved != 0 {
            xiaohu_tracy::message!("XIAOHU_DEFER_DISCARDS moved {} discard calls", moved);
        }
        self.m.single_latches();
        let bitcode = self.m.write();
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::NATIVE_16BIT != 0 {
            features |= 0x4_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = container::signature(&self.inputs, true);
        let osg1 = container::signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|m| (m, self.lds_dwords * 4)),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.host_threads().unwrap_or_default(),
            wave_size: self.wave_size,
            io_deps: exact_io_deps.as_deref(),
        });
        let hash = [0u8; 20];
        let psg1 = container::signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        (container::build(&parts), moved, self.flags, exact_io_deps)
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Bin, Term};

    #[test]
    fn micro_sampler_reuse_is_local_to_block_index_and_comparison_kind() {
        let mut s = Shader::new(true);
        let e = s.entry;
        let other = s.m.new_block();
        let a = s.sampler_handle(e, 2);
        let b = s.sampler_handle(e, 3);
        assert_ne!(a, b);
        assert_ne!(s.sampler_handle(other, 2), a);
        assert_eq!(s.sampler_handle(e, 2), a);
        s.cmp_samplers |= 1 << 2;
        let cmp = s.sampler_handle(e, 2);
        assert_ne!(a, cmp);
        assert_eq!(s.sampler_handle(e, 2), cmp);
    }

    fn slow_op(
        s: &mut Shader,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let mut params = vec![s.t.i32];
        params.extend(args.iter().map(|&a| s.m.type_of(a)));
        let fty = s.m.func_ty(ret, params);
        s.m.ptr(fty);
        let f = s.m.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![s.m.i32(opcode)];
        all.extend(args);
        s.m.call(block, f, all)
    }

    fn build_shader(use_fast: bool) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(1);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let undef = s.m.undef(s.t.i32);
        let four = s.m.i32(4);
        let mask = s.m.i8(15);
        let i32t = s.t.i32;
        let res_ret = s.t.res_ret;
        let voidt = s.t.void;
        let mut acc = zero;
        for step in 0..16u32 {
            let off = s.m.i32(step * 4);
            let loaded = if use_fast {
                s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, off, undef, mask, four])
            } else {
                let last = s.m.i32(0x7fff_ffc0);
                let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[off, last]);
                slow_op(&mut s, b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, clamped, undef, mask, four])
            };
            let v0 = s.m.extract(b, loaded, 0);
            let sum = if use_fast {
                s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            } else {
                slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            };
            acc = s.m.bin(b, Bin::Add, sum, one);
        }
        let store_off = s.m.i32(64);
        if use_fast {
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, store_off, undef, acc, acc, acc, acc, mask, four]);
        } else {
            let last = s.m.i32(0x7fff_ffc0);
            let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[store_off, last]);
            slow_op(&mut s, b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, clamped, undef, acc, acc, acc, acc, mask, four]);
        }
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    #[test]
    fn shader_op_fast_path_matches_slow_path_bit_exact() {
        assert_eq!(build_shader(true), build_shader(false));
    }

    #[test]
    fn heap_handle_first_lane_pixel_only_and_off_unchanged() {
        // Pixel + dynamic + uniform + enabled => sets WAVE_OPS and emits waveReadLaneFirst.i32.
        let (dxil_on, flags_on) = {
            let mut ps = Shader::new(true);
            let b = ps.entry;
            let h_cbv = ps.user_data_handle();
            ps.user_data = 1;
            let row = ps.m.i32(0);
            let loaded = ps.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, ps.t.cbuf_ret, 59, &[h_cbv, row]);
            let idx = ps.m.extract(b, loaded, 0);
            let _h = ps.heap_handle_with_first_lane(b, idx, false, false, (2, 0x409), true);
            ps.m.terminate(b, Term::Ret);
            let f = ps.flags;
            (ps.finish(), f)
        };
        let (dxil_off, flags_off) = {
            let mut ps = Shader::new(true);
            let b = ps.entry;
            let h_cbv = ps.user_data_handle();
            ps.user_data = 1;
            let row = ps.m.i32(0);
            let loaded = ps.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, ps.t.cbuf_ret, 59, &[h_cbv, row]);
            let idx = ps.m.extract(b, loaded, 0);
            let _h = ps.heap_handle_with_first_lane(b, idx, false, false, (2, 0x409), false);
            ps.m.terminate(b, Term::Ret);
            let f = ps.flags;
            (ps.finish(), f)
        };
        assert_ne!(flags_on & flags::WAVE_OPS, 0);
        assert_eq!(flags_off & flags::WAVE_OPS, 0);
        assert_ne!(dxil_on, dxil_off);

        // Compute shader: even when first_lane=true, does NOT scalarize (WAVE_OPS stays 0).
        let mut cs = Shader::new(false);
        cs.threads = Some([64, 1, 1]);
        let b = cs.entry;
        let h_cbv = cs.user_data_handle();
        cs.user_data = 1;
        let row = cs.m.i32(0);
        let loaded = cs.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, cs.t.cbuf_ret, 59, &[h_cbv, row]);
        let idx = cs.m.extract(b, loaded, 0);
        let _h = cs.heap_handle_with_first_lane(b, idx, false, false, (2, 0x409), true);
        assert_eq!(cs.flags & flags::WAVE_OPS, 0);
    }

    #[test]
    fn coherent_views_sets_globally_coherent_only_on_uav_handles() {
        let mut s = Shader::new(false);
        s.coherent_views = true;
        let b = s.entry;
        let k0 = s.m.i32(0);
        let (_, ops) = recording(|| {
            let _srv = s.heap_handle_with_first_lane(b, k0, false, false, (11, 0), false);
            let _uav = s.heap_handle_with_first_lane(b, k0, false, false, (11 | 0x1000, 0), false);
        });
        assert!(ops.iter().any(|o| o.contains("0x500b")), "expected coherent UAV bit 0x4000 in {ops:?}");
        assert!(!ops.iter().any(|o| o.contains("0x400b")), "SRV must not get coherent bit in {ops:?}");
    }

    #[test]
    fn translation_finalization_defers_discard_for_multi_return_pixel_shader() {
        fn shader() -> Shader {
            let mut shader = Shader::new(true);
            let discard = shader.m.new_block();
            let normal = shader.m.new_block();
            let condition = shader.m.undef(shader.t.i1);
            shader
                .m
                .terminate(shader.entry, Term::CondBr(condition, discard, normal));
            let kill = shader.m.bool(true);
            shader.op(discard, "discard", Attr::NoUnwind, shader.t.void, 82, &[kill]);
            shader.m.terminate(discard, Term::Ret);
            shader.m.terminate(normal, Term::Ret);
            shader
        }

        let (off, off_moved) = shader().finish_with_defer_discards(Some(false));
        let (again, _) = shader().finish_with_defer_discards(Some(false));
        let (on, on_moved) = shader().finish_with_defer_discards(Some(true));
        assert_eq!(off_moved, 0);
        assert_eq!(off, again, "disabled output changed");
        assert_eq!(on_moved, 1);
        assert_ne!(off, on, "discard did not change DXIL");
    }

    fn validate_if_available(dxil: &mut [u8]) {
        use super::super::validator::Validator;
        match Validator::load(Validator::default_path().as_deref()) {
            Ok(mut v) => v.validate(dxil).expect("dxil.dll accepts emitted DXIL"),
            Err(e) => eprintln!("no dxil.dll ({e}): skipped validation"),
        }
    }

    fn sig_el(
        name: &str,
        index: u32,
        kind: u8,
        comp: u8,
        interp: u8,
        row: Option<u32>,
        col: u8,
        cols: u8,
    ) -> SigElement {
        SigElement {
            name: name.into(),
            index,
            kind,
            comp,
            interp,
            row,
            col,
            cols,
            usage: 0,
            half: false,
        }
    }

    fn load_f32(s: &mut Shader, b: usize, id: usize, col: u8) -> V {
        s.inputs[id].usage |= 1 << col;
        let args = [
            s.m.i32(id as u32),
            s.m.i32(0),
            s.m.i8(col),
            s.m.undef(s.t.i32),
        ];
        s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args)
    }

    fn store_f32(s: &mut Shader, b: usize, id: usize, col: u8, val: V) {
        s.outputs[id].usage |= 1 << col;
        let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), val];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
    }

    fn store_i32(s: &mut Shader, b: usize, id: usize, col: u8, val: V) {
        s.outputs[id].usage |= 1 << col;
        let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), val];
        s.op(b, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &args);
    }

    /// Reads the trailing input-to-output dependency `u32` words from a DXBC
    /// container's `PSV0` part for the given `(in_vectors, out_vectors)`.
    fn psv_io_dep_words(dxil: &[u8], in_vectors: u32, out_vectors: u32) -> Vec<u32> {
        let c = crate::dxbc::Container::parse(dxil).expect("valid DXBC container");
        let psv = c
            .part(crate::dxbc::FourCC::PSV0)
            .expect("PSV0 part present")
            .data;
        let per = (out_vectors * 4).div_ceil(32);
        let count = (in_vectors * 4 * per) as usize;
        let byte_len = count * 4;
        assert!(psv.len() >= byte_len, "PSV0 too short for io_deps");
        psv[psv.len() - byte_len..]
            .chunks_exact(4)
            .map(|ch| u32::from_le_bytes(ch.try_into().unwrap()))
            .collect()
    }

    fn simple_opaque_ps() -> Shader {
        let mut s = Shader::new(true);
        s.inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 2, Some(0), 0, 4));
        s.inputs
            .push(sig_el("TEXCOORD", 1, 0, 9, 2, Some(1), 0, 4));
        s.outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        s.outputs
            .push(sig_el("SV_Target", 1, 16, 9, 0, Some(1), 0, 4));
        let b = s.entry;
        // Target0.xyzw depends only on TEXCOORD0.xyzw (channel-by-channel).
        for c in 0..4u8 {
            let v = load_f32(&mut s, b, 0, c);
            store_f32(&mut s, b, 0, c, v);
        }
        // Target1.xy depends only on TEXCOORD1.xy; Target1.zw are constants (no input dep).
        let u = load_f32(&mut s, b, 1, 0);
        let v = load_f32(&mut s, b, 1, 1);
        let one = s.m.f32(1.0f32.to_bits());
        store_f32(&mut s, b, 1, 0, u);
        store_f32(&mut s, b, 1, 1, v);
        store_f32(&mut s, b, 1, 2, one);
        store_f32(&mut s, b, 1, 3, one);
        s.m.terminate(b, Term::Ret);
        s
    }

    #[test]
    fn early_depth_recover_switch_parser() {
        use super::super::parse_early_depth_recover as parse;
        assert!(!parse(None, None));
        assert!(!parse(Some(""), None));
        assert!(!parse(Some("0"), None));
        assert!(!parse(Some("off"), None));
        assert!(!parse(Some("false"), None));
        assert!(!parse(Some("no"), None));
        assert!(!parse(Some("bogus"), None));
        assert!(parse(Some("1"), None));
        assert!(parse(Some("on"), None));
        assert!(parse(Some("TRUE"), None));
        assert!(parse(Some("  yes  "), None));
        assert!(parse(None, Some("1")));
        assert!(parse(Some("   "), Some("on")));
        assert!(!parse(Some("0"), Some("1")));
    }

    #[test]
    fn early_depth_recovers_on_opaque_ps_and_emits_exact_view_id_state() {
        let (dxil_off, _, flags_off, deps_off) =
            simple_opaque_ps().finish_with_options(Some(false), Some(false));
        let (dxil_off_again, _, _, _) =
            simple_opaque_ps().finish_with_options(Some(false), Some(false));
        assert_eq!(dxil_off, dxil_off_again, "off output must be deterministic");
        assert_eq!(flags_off & flags::EARLY_DEPTH, 0);
        assert!(deps_off.is_none());
        // Conservative all-ones in PSV0 when OFF (8 inputs -> 8 outputs = 0xff each).
        assert_eq!(psv_io_dep_words(&dxil_off, 2, 2), vec![0xff; 8]);

        let (mut dxil_on, _, flags_on, deps_on) =
            simple_opaque_ps().finish_with_options(Some(false), Some(true));
        assert_ne!(
            flags_on & flags::EARLY_DEPTH,
            0,
            "opaque PS without discard/UAV-writes/depth-write must get EARLY_DEPTH"
        );
        // 8 input scalars (rows 0..1), 8 output scalars (rows 0..1):
        // in 0..3 -> out 0..3; in 4..5 -> out 4..5; in 6..7 -> 0.
        let expected = vec![
            1 << 0,
            1 << 1,
            1 << 2,
            1 << 3,
            1 << 4,
            1 << 5,
            0,
            0,
        ];
        assert_eq!(deps_on.as_deref(), Some(expected.as_slice()));
        assert_eq!(psv_io_dep_words(&dxil_on, 2, 2), expected);
        assert_ne!(dxil_off, dxil_on);
        validate_if_available(&mut dxil_on);
    }

    #[test]
    fn early_depth_recovers_on_depth_only_ps_and_uav_read_only_ps() {
        // Depth-only PS (no color outputs, no discard, no UAV writes).
        let mut depth_only = Shader::new(true);
        let b = depth_only.entry;
        depth_only.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = depth_only.finish_with_options(Some(false), Some(true));
        assert_ne!(f & flags::EARLY_DEPTH, 0);
        validate_if_available(&mut dxil);

        // PS that only READS a UAV (no writes/atomics): safe for early depth.
        let mut read_uav = Shader::new(true);
        read_uav
            .outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let b = read_uav.entry;
        let h = read_uav.root_uav_handle(0);
        let zero = read_uav.m.i32(0);
        let undef = read_uav.m.undef(read_uav.t.i32);
        let mask = read_uav.m.i8(15);
        let four = read_uav.m.i32(4);
        let res_ret = read_uav.t.res_ret;
        let loaded = read_uav.op(
            b,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res_ret,
            139,
            &[h, zero, undef, mask, four],
        );
        for c in 0..4u8 {
            let v = read_uav.m.extract(b, loaded, u32::from(c));
            store_f32(&mut read_uav, b, 0, c, v);
        }
        read_uav.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = read_uav.finish_with_options(Some(false), Some(true));
        assert_ne!(
            f & flags::EARLY_DEPTH,
            0,
            "read-only UAV access must still qualify for EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);
    }

    #[test]
    fn early_depth_never_set_on_discard_or_quad_mask_ps() {
        // Reachable dx.op.discard disqualifies EARLY_DEPTH and taints outputs with discard input.
        let mut s = Shader::new(true);
        s.inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 2, Some(0), 0, 2));
        s.outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let b = s.entry;
        let color_in = load_f32(&mut s, b, 0, 0);
        let alpha_in = load_f32(&mut s, b, 0, 1);
        let half = s.m.f32(0.5f32.to_bits());
        let kill = s.m.cmp(b, super::super::bitcode::pred::OLT, alpha_in, half);
        s.op(b, "discard", Attr::NoUnwind, s.t.void, 82, &[kill]);
        for c in 0..4u8 {
            store_f32(&mut s, b, 0, c, color_in);
        }
        s.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, deps) = s.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0, "discard PS must NEVER get EARLY_DEPTH");
        // Both input 0 (color) and input 1 (discard condition) must taint all 4 outputs.
        assert_eq!(deps.as_deref(), Some(&[0b1111, 0b1111][..]));
        validate_if_available(&mut dxil);

        // Quad-masked PS (kill_by_quad_mask) must NEVER get EARLY_DEPTH.
        let mut qm = Shader::new(true);
        qm.inputs
            .push(sig_el("SV_Position", 0, 3, 9, 4, Some(0), 0, 4));
        qm.outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        qm.user_data = 1;
        let b = qm.entry;
        let h_cbv = qm.user_data_handle();
        let row0 = qm.m.i32(0);
        let loaded = qm.op(
            b,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            qm.t.cbuf_ret,
            59,
            &[h_cbv, row0],
        );
        let mask = qm.m.extract(b, loaded, 0);
        qm.kill_by_quad_mask(b, 0, mask);
        let one = qm.m.f32(1.0f32.to_bits());
        for c in 0..4u8 {
            store_f32(&mut qm, b, 0, c, one);
        }
        qm.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, deps) = qm.finish_with_options(Some(false), Some(true));
        assert_eq!(
            f & flags::EARLY_DEPTH,
            0,
            "quad-masked PS must NEVER get EARLY_DEPTH"
        );
        // SV_Position.xy feed kill_by_quad_mask's discard -> taint all 4 outputs; .zw do not.
        assert_eq!(deps.as_deref(), Some(&[0b1111, 0b1111, 0, 0][..]));
        validate_if_available(&mut dxil);
    }

    #[test]
    fn early_depth_ignores_unreachable_discard_block() {
        let mut s = Shader::new(true);
        s.outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let entry = s.entry;
        let dead = s.m.new_block();
        let one = s.m.f32(1.0f32.to_bits());
        for c in 0..4u8 {
            store_f32(&mut s, entry, 0, c, one);
        }
        s.m.terminate(entry, Term::Ret);
        let kill = s.m.bool(true);
        s.op(dead, "discard", Attr::NoUnwind, s.t.void, 82, &[kill]);
        s.m.terminate(dead, Term::Ret);
        let (mut dxil, _, f, _) = s.finish_with_options(Some(false), Some(true));
        assert_ne!(
            f & flags::EARLY_DEPTH,
            0,
            "unreachable discard block must not block EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);
    }

    #[test]
    fn early_depth_never_set_on_depth_stencil_or_coverage_outputs() {
        for (name, kind, comp) in [
            ("SV_Depth", 17u8, 9u8),
            ("SV_DepthLessEqual", 18, 9),
            ("SV_DepthGreaterEqual", 19, 9),
            ("SV_StencilRef", 20, 5),
            ("SV_Coverage", 14, 5),
        ] {
            let mut s = Shader::new(true);
            s.outputs.push(sig_el(name, 0, kind, comp, 0, None, 0, 1));
            let b = s.entry;
            if comp == 9 {
                let v = s.m.f32(0.5f32.to_bits());
                store_f32(&mut s, b, 0, 0, v);
            } else {
                let v = s.m.i32(1);
                store_i32(&mut s, b, 0, 0, v);
            }
            s.m.terminate(b, Term::Ret);
            let (mut dxil, _, f, _) = s.finish_with_options(Some(false), Some(true));
            assert_eq!(
                f & flags::EARLY_DEPTH,
                0,
                "PS writing {name} (kind={kind}) must NEVER get EARLY_DEPTH"
            );
            validate_if_available(&mut dxil);
        }
    }

    #[test]
    fn early_depth_never_set_on_uav_writes_or_rovs() {
        // 1. rawBufferStore to a root UAV
        let mut raw_uav = Shader::new(true);
        let b = raw_uav.entry;
        let h = raw_uav.root_uav_handle(0);
        let zero = raw_uav.m.i32(0);
        let undef = raw_uav.m.undef(raw_uav.t.i32);
        let mask = raw_uav.m.i8(15);
        let four = raw_uav.m.i32(4);
        let voidt = raw_uav.t.void;
        raw_uav.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[h, zero, undef, zero, zero, zero, zero, mask, four],
        );
        raw_uav.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = raw_uav.finish_with_options(Some(false), Some(true));
        assert_eq!(
            f & flags::EARLY_DEPTH,
            0,
            "PS with rawBufferStore must NEVER get EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);

        // 2. atomicBinOp on a root UAV
        let mut atomic_uav = Shader::new(true);
        let b = atomic_uav.entry;
        let h = atomic_uav.root_uav_handle(0);
        let add_op = atomic_uav.m.i32(0);
        let zero = atomic_uav.m.i32(0);
        let one = atomic_uav.m.i32(1);
        let undef = atomic_uav.m.undef(atomic_uav.t.i32);
        let i32t = atomic_uav.t.i32;
        atomic_uav.op(
            b,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[h, add_op, zero, undef, undef, one],
        );
        atomic_uav.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = atomic_uav.finish_with_options(Some(false), Some(true));
        assert_eq!(
            f & flags::EARLY_DEPTH,
            0,
            "PS with atomicBinOp must NEVER get EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);

        // 3. bufferStore.i32 on a heap UAV
        let mut buf_uav = Shader::new(true);
        let b = buf_uav.entry;
        let k0 = buf_uav.m.i32(0);
        let h = buf_uav.heap_handle_with_first_lane(b, k0, false, false, (10 | 0x1000, 0x0405), false);
        let undef = buf_uav.m.undef(buf_uav.t.i32);
        let mask = buf_uav.m.i8(15);
        let voidt = buf_uav.t.void;
        buf_uav.op(
            b,
            "bufferStore.i32",
            Attr::NoUnwind,
            voidt,
            69,
            &[h, k0, undef, k0, k0, k0, k0, mask],
        );
        buf_uav.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = buf_uav.finish_with_options(Some(false), Some(true));
        assert_eq!(
            f & flags::EARLY_DEPTH,
            0,
            "PS with bufferStore must NEVER get EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);

        // 4. textureStore.f32 on a heap UAV
        let mut tex_uav = Shader::new(true);
        let b = tex_uav.entry;
        let k0 = tex_uav.m.i32(0);
        let f0 = tex_uav.m.f32(0.0f32.to_bits());
        let h = tex_uav.heap_handle_with_first_lane(b, k0, false, false, (2 | 0x1000, 0x0409), false);
        let undef = tex_uav.m.undef(tex_uav.t.i32);
        let mask = tex_uav.m.i8(15);
        let voidt = tex_uav.t.void;
        tex_uav.op(
            b,
            "textureStore.f32",
            Attr::NoUnwind,
            voidt,
            67,
            &[h, k0, k0, undef, f0, f0, f0, f0, mask],
        );
        tex_uav.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = tex_uav.finish_with_options(Some(false), Some(true));
        assert_eq!(
            f & flags::EARLY_DEPTH,
            0,
            "PS with textureStore must NEVER get EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);

        // 5. atomicCompareExchange.i32 on a root UAV
        let mut cas_uav = Shader::new(true);
        let b = cas_uav.entry;
        let h = cas_uav.root_uav_handle(0);
        let zero = cas_uav.m.i32(0);
        let one = cas_uav.m.i32(1);
        let undef = cas_uav.m.undef(cas_uav.t.i32);
        let i32t = cas_uav.t.i32;
        cas_uav.op(
            b,
            "atomicCompareExchange.i32",
            Attr::NoUnwind,
            i32t,
            79,
            &[h, zero, undef, undef, zero, one],
        );
        cas_uav.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = cas_uav.finish_with_options(Some(false), Some(true));
        assert_eq!(
            f & flags::EARLY_DEPTH,
            0,
            "PS with atomicCompareExchange must NEVER get EARLY_DEPTH"
        );
        validate_if_available(&mut dxil);

        // 6. ROVs (ordered_views = true)
        let mut rov = Shader::new(true);
        rov.ordered_views = true;
        let b = rov.entry;
        let k0 = rov.m.i32(0);
        let _h = rov.heap_handle_with_first_lane(b, k0, false, false, (11 | 0x1000, 0), false);
        rov.m.terminate(b, Term::Ret);
        let (_, _, f, _) = rov.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0, "ROV PS must NEVER get EARLY_DEPTH");
    }

    #[test]
    fn early_depth_never_set_on_non_pixel_stages() {
        // Vertex shader
        let mut vs = Shader::new(false);
        vs.inputs.push(sig_el("TEXCOORD", 0, 0, 9, 0, Some(0), 0, 4));
        vs.outputs
            .push(sig_el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4));
        let b = vs.entry;
        for c in 0..4u8 {
            let v = load_f32(&mut vs, b, 0, c);
            store_f32(&mut vs, b, 0, c, v);
        }
        vs.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, deps) = vs.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0, "VS must NEVER get EARLY_DEPTH");
        assert_eq!(deps.as_deref(), Some(&[1, 2, 4, 8][..]));
        validate_if_available(&mut dxil);

        // Geometry shader
        let mut gs = Shader::new(false);
        gs.geometry = Some(Geometry { max_vertices: 3 });
        gs.inputs
            .push(sig_el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4));
        gs.outputs
            .push(sig_el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4));
        let b = gs.entry;
        let stream = gs.m.i8(0);
        for vtx in 0..3u32 {
            for c in 0..4u8 {
                gs.inputs[0].usage |= 1 << c;
                let args = [
                    gs.m.i32(0),
                    gs.m.i32(0),
                    gs.m.i8(c),
                    gs.m.i32(vtx),
                ];
                let v = gs.op(b, "loadInput.f32", Attr::ReadNone, gs.t.f32, 4, &args);
                store_f32(&mut gs, b, 0, c, v);
            }
            gs.op(b, "emitStream", Attr::NoUnwind, gs.t.void, 97, &[stream]);
        }
        gs.op(b, "cutStream", Attr::NoUnwind, gs.t.void, 98, &[stream]);
        gs.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, deps) = gs.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0, "GS must NEVER get EARLY_DEPTH");
        assert_eq!(deps.as_deref(), Some(&[1, 2, 4, 8][..]));
        validate_if_available(&mut dxil);

        // Mesh shader
        let mut ms = Shader::new(false);
        ms.threads = Some([32, 1, 1]);
        ms.mesh = Some(Mesh {
            max_vertices: 3,
            max_primitives: 1,
            topology: 2,
        });
        ms.outputs
            .push(sig_el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4));
        let b = ms.entry;
        let v3 = ms.m.i32(3);
        let p1 = ms.m.i32(1);
        let z = ms.m.i32(0);
        ms.op(b, "setMeshOutputCounts", Attr::NoUnwind, ms.t.void, 168, &[v3, p1]);
        let flat = ms.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, ms.t.i32, 96, &[]);
        let in_v = ms.m.cmp(b, super::super::bitcode::pred::IULT, flat, v3);
        let write_v = ms.m.new_block();
        let after_v = ms.m.new_block();
        ms.m.terminate(b, Term::CondBr(in_v, write_v, after_v));
        let f0 = ms.m.f32(0.0f32.to_bits());
        for c in 0..4u8 {
            ms.outputs[0].usage |= 1 << c;
            let args = [ms.m.i32(0), ms.m.i32(0), ms.m.i8(c), f0, flat];
            ms.op(write_v, "storeVertexOutput.f32", Attr::NoUnwind, ms.t.void, 171, &args);
        }
        ms.m.terminate(write_v, Term::Br(after_v));
        let in_p = ms.m.cmp(after_v, super::super::bitcode::pred::IULT, flat, p1);
        let write_p = ms.m.new_block();
        let done = ms.m.new_block();
        ms.m.terminate(after_v, Term::CondBr(in_p, write_p, done));
        let one = ms.m.i32(1);
        let two = ms.m.i32(2);
        ms.op(write_p, "emitIndices", Attr::NoUnwind, ms.t.void, 169, &[z, z, one, two]);
        ms.m.terminate(write_p, Term::Br(done));
        ms.m.terminate(done, Term::Ret);
        let (mut dxil, _, f, deps) = ms.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0, "MS must NEVER get EARLY_DEPTH");
        assert!(deps.is_none());
        validate_if_available(&mut dxil);

        // Compute shader
        let mut cs = Shader::new(false);
        cs.threads = Some([64, 1, 1]);
        let b = cs.entry;
        cs.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, _) = cs.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0, "CS must NEVER get EARLY_DEPTH");
        validate_if_available(&mut dxil);
    }

    #[test]
    fn exact_view_id_tracks_control_dependence_phi_loops_and_wide_outputs() {
        use super::super::bitcode::pred;

        // 1. Diamond with constant Phi selected by in0 (in1 unused by out0, feeds out1).
        let mut diamond = Shader::new(true);
        diamond
            .inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 2, Some(0), 0, 2));
        diamond
            .outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let entry = diamond.entry;
        let then_b = diamond.m.new_block();
        let else_b = diamond.m.new_block();
        let merge_b = diamond.m.new_block();
        let in0 = load_f32(&mut diamond, entry, 0, 0);
        let in1 = load_f32(&mut diamond, entry, 0, 1);
        let zero = diamond.m.f32(0.0f32.to_bits());
        let one = diamond.m.f32(1.0f32.to_bits());
        let cond = diamond.m.cmp(entry, pred::OGT, in0, zero);
        diamond.m.terminate(entry, Term::CondBr(cond, then_b, else_b));
        diamond.m.terminate(then_b, Term::Br(merge_b));
        diamond.m.terminate(else_b, Term::Br(merge_b));
        let phi = diamond.m.phi(merge_b, diamond.t.f32);
        diamond.m.set_phi(phi, vec![(one, then_b), (zero, else_b)]);
        store_f32(&mut diamond, merge_b, 0, 0, phi);
        store_f32(&mut diamond, merge_b, 0, 1, in1);
        store_f32(&mut diamond, merge_b, 0, 2, zero);
        store_f32(&mut diamond, merge_b, 0, 3, one);
        diamond.m.terminate(merge_b, Term::Ret);
        let (mut dxil, _, f, deps) = diamond.finish_with_options(Some(false), Some(true));
        assert_ne!(f & flags::EARLY_DEPTH, 0);
        // in0 -> out0 (bit 0); in1 -> out1 (bit 1).
        assert_eq!(deps.as_deref(), Some(&[1u32 << 0, 1u32 << 1][..]));
        validate_if_available(&mut dxil);

        // 2. Conditional storeOutput of a constant (one-sided if on in0).
        let mut cond_store = Shader::new(true);
        cond_store
            .inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 2, Some(0), 0, 2));
        cond_store
            .outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let entry = cond_store.entry;
        let then_b = cond_store.m.new_block();
        let exit_b = cond_store.m.new_block();
        let in0 = load_f32(&mut cond_store, entry, 0, 0);
        let in1 = load_f32(&mut cond_store, entry, 0, 1);
        let zero = cond_store.m.f32(0.0f32.to_bits());
        let one = cond_store.m.f32(1.0f32.to_bits());
        let cond = cond_store.m.cmp(entry, pred::OGT, in0, zero);
        cond_store.m.terminate(entry, Term::CondBr(cond, then_b, exit_b));
        store_f32(&mut cond_store, then_b, 0, 0, one);
        cond_store.m.terminate(then_b, Term::Br(exit_b));
        store_f32(&mut cond_store, exit_b, 0, 1, in1);
        store_f32(&mut cond_store, exit_b, 0, 2, zero);
        store_f32(&mut cond_store, exit_b, 0, 3, one);
        cond_store.m.terminate(exit_b, Term::Ret);
        let (mut dxil, _, f, deps) = cond_store.finish_with_options(Some(false), Some(true));
        assert_ne!(f & flags::EARLY_DEPTH, 0);
        assert_eq!(deps.as_deref(), Some(&[1u32 << 0, 1u32 << 1][..]));
        validate_if_available(&mut dxil);

        // 3. Loop whose trip count depends on in0; counter stored to out0 at exit.
        let mut loop_ps = Shader::new(true);
        loop_ps
            .inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 2, Some(0), 0, 2));
        loop_ps
            .outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let entry = loop_ps.entry;
        let header = loop_ps.m.new_block();
        let exit_b = loop_ps.m.new_block();
        let in0 = load_f32(&mut loop_ps, entry, 0, 0);
        let in1 = load_f32(&mut loop_ps, entry, 0, 1);
        let zero = loop_ps.m.f32(0.0f32.to_bits());
        let one = loop_ps.m.f32(1.0f32.to_bits());
        loop_ps.m.terminate(entry, Term::Br(header));
        let acc = loop_ps.m.phi(header, loop_ps.t.f32);
        let next = loop_ps.m.bin(header, Bin::Add, acc, one);
        let keep = loop_ps.m.cmp(header, pred::OLT, next, in0);
        loop_ps.m.set_phi(acc, vec![(zero, entry), (next, header)]);
        loop_ps.m.terminate(header, Term::CondBr(keep, header, exit_b));
        store_f32(&mut loop_ps, exit_b, 0, 0, acc);
        store_f32(&mut loop_ps, exit_b, 0, 1, in1);
        store_f32(&mut loop_ps, exit_b, 0, 2, zero);
        store_f32(&mut loop_ps, exit_b, 0, 3, one);
        loop_ps.m.terminate(exit_b, Term::Ret);
        let (mut dxil, _, f, deps) = loop_ps.finish_with_options(Some(false), Some(true));
        assert_ne!(f & flags::EARLY_DEPTH, 0);
        assert_eq!(deps.as_deref(), Some(&[1u32 << 0, 1u32 << 1][..]));
        validate_if_available(&mut dxil);

        // 4. Vertex shader with >32 output scalars (9 float4 outputs = 36 scalars, 2 words/input).
        let mut wide_vs = Shader::new(false);
        wide_vs
            .inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 0, Some(0), 0, 2));
        wide_vs
            .outputs
            .push(sig_el("SV_Position", 0, 3, 9, 0, Some(0), 0, 4));
        for idx in 0..8u32 {
            wide_vs
                .outputs
                .push(sig_el("TEXCOORD", idx, 0, 9, 0, Some(idx + 1), 0, 4));
        }
        let b = wide_vs.entry;
        let in0 = load_f32(&mut wide_vs, b, 0, 0);
        let in1 = load_f32(&mut wide_vs, b, 0, 1);
        let zero = wide_vs.m.f32(0.0f32.to_bits());
        // in0 -> output scalar 0 (SV_Position.x); in1 -> output scalar 35 (TEXCOORD7.w).
        store_f32(&mut wide_vs, b, 0, 0, in0);
        for c in 1..4u8 {
            store_f32(&mut wide_vs, b, 0, c, zero);
        }
        for out_id in 1..=8usize {
            for c in 0..4u8 {
                let v = if out_id == 8 && c == 3 { in1 } else { zero };
                store_f32(&mut wide_vs, b, out_id, c, v);
            }
        }
        wide_vs.m.terminate(b, Term::Ret);
        let (mut dxil, _, f, deps) = wide_vs.finish_with_options(Some(false), Some(true));
        assert_eq!(f & flags::EARLY_DEPTH, 0);
        let expected_words = vec![1u32 << 0, 0, 0, 1u32 << 3];
        assert_eq!(deps.as_deref(), Some(expected_words.as_slice()));
        // PSV0 pads input vectors to 4 scalars (rows 0 => 4 inputs * 2 words = 8 words).
        assert_eq!(
            psv_io_dep_words(&dxil, 1, 9),
            vec![1u32 << 0, 0, 0, 1u32 << 3, 0, 0, 0, 0]
        );
        validate_if_available(&mut dxil);
    }

    #[test]
    fn exact_view_id_falls_back_on_non_terminating_loop() {
        let mut s = Shader::new(true);
        s.inputs
            .push(sig_el("TEXCOORD", 0, 0, 9, 2, Some(0), 0, 1));
        s.outputs
            .push(sig_el("SV_Target", 0, 16, 9, 0, Some(0), 0, 4));
        let entry = s.entry;
        let spin = s.m.new_block();
        let v = load_f32(&mut s, entry, 0, 0);
        store_f32(&mut s, entry, 0, 0, v);
        s.m.terminate(entry, Term::Br(spin));
        s.m.terminate(spin, Term::Br(spin));
        assert!(
            s.m.view_id_dependencies(&s.inputs, &s.outputs).is_none(),
            "unreachable-from-Ret loop must trigger conservative fallback"
        );
    }
}

#[cfg(test)]
thread_local! {
    /// While set ([`recording`]): the `dx.op` calls a translation on this
    /// thread emits, by name, and its handles' properties, in order.
    static RECORDED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record(what: impl FnOnce() -> String) {
    RECORDED.with(|r| {
        if let Some(all) = r.borrow_mut().as_mut() {
            all.push(what());
        }
    });
}

/// Runs `f`, and gives what it emitted ([`RECORDED`]) with its result.
#[cfg(test)]
pub(crate) fn recording<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    RECORDED.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let out = f();
    let all = RECORDED.with(|r| r.borrow_mut().take()).unwrap_or_default();
    (out, all)
}

/// Whether `XIAOHU_MESH_FOLD` (alias `VICTORY_MESH_FOLD`, default off) asks
/// for [`Shader::try_fold_mesh_wave32`] on Wave32 hosts. Part of the shader
/// cache key only when on ([`crate::SWITCHES`]).
pub fn mesh_fold_asked() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_MESH_FOLD.with(|c| c.get()) {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_MESH_FOLD", "VICTORY_MESH_FOLD").unwrap_or(false)
    })
}

/// Whether `XIAOHU_MESH_FLAT` (default off) asks for
/// [`super::bitcode::Module::fold_read_diamonds`] in mesh programs, on any host. Part of
/// the shader cache key ([`crate::SWITCHES`]).
pub fn mesh_flat_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_MESH_FLAT"))
}

static FLAT_BRANCHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FLAT_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The branches `XIAOHU_MESH_FLAT` made selects in this process's translations, and the
/// buffer reads in them.
pub fn flat_mesh_branches() -> (usize, usize) {
    let of = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::Relaxed);
    (of(&FLAT_BRANCHES), of(&FLAT_READS))
}

static FOLDED_TRANSLATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Successful folds in this process, before shader replacement. Cache hits skip translation.
pub fn folded_mesh_translations() -> usize {
    FOLDED_TRANSLATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MESH_FOLD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// How many mesh shaders [`Shader::try_fold_mesh_wave32`] folded on this thread, for tests.
    pub(crate) static MESH_FOLDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod mesh_fold_tests {
    use super::*;
    use super::super::bitcode::{Bin, Term, pred};

    /// The host and the switch the fold sees on this thread, put back when dropped, a failed
    /// assertion included.
    struct Hosts(Option<bool>, Option<bool>, Option<bool>);

    impl Hosts {
        fn set(wave32: bool, intel: bool, switch: Option<bool>) -> Self {
            use super::super::TEST_HOST_INTEL;
            use super::super::lower::TEST_HOST_WAVE32;
            Hosts(
                TEST_HOST_WAVE32.replace(Some(wave32)),
                TEST_HOST_INTEL.replace(Some(intel)),
                TEST_MESH_FOLD.replace(switch),
            )
        }
    }

    impl Drop for Hosts {
        fn drop(&mut self) {
            use super::super::TEST_HOST_INTEL;
            use super::super::lower::TEST_HOST_WAVE32;
            TEST_HOST_WAVE32.set(self.0);
            TEST_HOST_INTEL.set(self.1);
            TEST_MESH_FOLD.set(self.2);
        }
    }

    #[test]
    fn a_mesh_whose_lanes_never_meet_folds_to_one_wave_of_32_only_under_switch() {
        let make_mesh = |out_rows: u32, with_lds: bool, with_barrier: bool, with_quad: bool, with_uav_store: bool| {
            let mut s = Shader::new(false);
            s.threads = Some([128, 1, 1]);
            s.mesh = Some(Mesh {
                max_vertices: 128,
                max_primitives: 128,
                topology: 2,
            });
            for row in 0..out_rows {
                s.outputs.push(SigElement {
                    name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                    index: if row == 0 { 0 } else { row - 1 },
                    kind: if row == 0 { 3 } else { 0 },
                    comp: 9,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 4,
                    usage: 0xF,
                    half: false,
                });
            }
            if with_lds {
                s.lds_dwords = 16;
                let _ = s.lds();
            }
            let b = s.entry;
            let void = s.t.void;
            let i32t = s.t.i32;
            let c128 = s.m.i32(128);
            s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c128, c128]);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if with_barrier {
                let m9 = s.m.i32(9);
                s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m9]);
            }
            if with_quad {
                let lane0 = s.m.i32(0);
                let _ = s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[tid, lane0]);
            }
            if with_uav_store {
                let uav = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let undef = s.m.undef(i32t);
                let mask = s.m.i8(1);
                let align = s.m.i32(4);
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, tid, undef, undef, undef, mask, align]);
            }
            let z = s.m.i32(0);
            let zero_f = s.m.f32(0);
            for col in 0..4u8 {
                let col = s.m.i8(col);
                let args = [z, z, col, zero_f, tid];
                s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
            s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
            s.m.terminate(b, Term::Ret);
            s
        };
        let rows_written = |s: &Shader| {
            let mut vertices = Vec::new();
            let mut primitives = Vec::new();
            for lane in 0..32 {
                for (code, row) in s.m.mesh_rows_of_lane(lane) {
                    if code == 171 {
                        vertices.push(row);
                    } else {
                        primitives.push(row);
                    }
                }
            }
            vertices.sort_unstable();
            vertices.dedup();
            primitives.sort_unstable();
            (vertices, primitives)
        };
        let validate = |dxil: Vec<u8>, what: &str| {
            use super::super::validator::Validator;
            if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
                let mut copy = dxil;
                v.validate(&mut copy)
                    .unwrap_or_else(|e| panic!("{what}: DXIL validation failed: {e:?}"));
            }
        };

        // 0. Switch OFF: never folds on NVIDIA or Intel.
        for intel in [false, true] {
            let _off = Hosts::set(true, intel, Some(false));
            let mut s = make_mesh(1, false, false, false, false);
            assert!(!s.try_fold_mesh_wave32(), "switch off, intel={intel}: must not fold");
            assert_eq!(s.threads, Some([128, 1, 1]));
        }

        // 1. Waves of 64 (AMD): left as it is even with switch ON.
        {
            let _w64 = Hosts::set(false, false, Some(true));
            let mut s_wave64 = make_mesh(1, false, false, false, false);
            assert!(!s_wave64.try_fold_mesh_wave32());
            assert_eq!(s_wave64.threads, Some([128, 1, 1]));
        }

        // 2. Waves of 32 with switch ON: folds, whatever its outputs' size.
        let _on = Hosts::set(true, false, Some(true));
        for rows in [1, 9, 16] {
            let mut s = make_mesh(rows, false, false, false, false);
            assert!(s.try_fold_mesh_wave32(), "{rows} rows");
            assert_eq!(s.threads, Some([32, 1, 1]));
            let (counts_b0, counts_all, flat_calls, reached) = s.m.mesh_fold_summary();
            assert_eq!((counts_b0, counts_all), (1, 1), "setMeshOutputCounts once, in block 0");
            assert_eq!(flat_calls, 1, "flattenedThreadIdInGroup once, in block 0");
            assert!(reached >= 4, "entry, loop header, body, latch, exit");
            let (vertices, primitives) = rows_written(&s);
            let all: Vec<i64> = (0..128).collect();
            assert_eq!(vertices, all, "{rows} rows: each pass writes its own 32 vertices");
            assert_eq!(primitives, all, "{rows} rows: each primitive exactly once");
            let dxil = s.finish();
            assert!(!dxil.is_empty());
            validate(dxil, "folded");
        }

        // The control: unfolded, one lane writes only its own row.
        {
            let _off = Hosts::set(true, false, Some(false));
            let unfolded = make_mesh(1, false, false, false, false);
            let five = vec![(171, 5), (171, 5), (171, 5), (171, 5), (169, 5)];
            assert_eq!(unfolded.m.mesh_rows_of_lane(5), five);
            validate(unfolded.finish(), "unfolded");
        }

        // Early return + waveReadLaneFirst: thread-dependent lane read refused;
        // group-uniform lane read folds; early return without lane read folds.
        let early_return = |read_first: bool| {
            let mut s = make_mesh(1, false, false, false, false);
            let i32t = s.t.i32;
            let entry = s.entry;
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if read_first {
                let _ = s.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[tid]);
            }
            assert!(matches!(s.m.term(entry), Some(Term::Ret)), "the fixture ends in Ret");
            let rest = s.m.new_block();
            let early = s.m.new_block();
            let k64 = s.m.i32(64);
            let low = s.m.cmp(entry, super::super::bitcode::pred::IULT, tid, k64);
            s.m.terminate(entry, Term::CondBr(low, early, rest));
            s.m.terminate(early, Term::Ret);
            s.m.terminate(rest, Term::Ret);
            s
        };
        let mut thread_read = early_return(true);
        assert!(!thread_read.try_fold_mesh_wave32(), "a lane read of the thread's value: no fold");
        assert_eq!(thread_read.threads, Some([128, 1, 1]));
        let mut folds = early_return(false);
        assert!(folds.try_fold_mesh_wave32(), "an early return alone still folds");
        let mut group_read = early_return(false);
        {
            let entry = group_read.entry;
            let i32t = group_read.t.i32;
            let x = group_read.m.i32(0);
            let group = group_read.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[x]);
            let _ = group_read.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[group]);
        }
        assert!(group_read.try_fold_mesh_wave32(), "a lane read of the group's value folds");

        // 3. Never folded: barrier after counts, quad ops, UAV stores,
        //    stateful RayQuery intrinsics, and WaveSize(64) declarations.
        let mut bad_rayquery = make_mesh(1, false, false, false, false);
        {
            let b = bad_rayquery.entry;
            let i32t = bad_rayquery.t.i32;
            let zero = bad_rayquery.m.i32(0);
            let _ = bad_rayquery.op(b, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[zero]);
        }
        let mut bad_wave64 = make_mesh(1, false, false, false, false);
        bad_wave64.wave_size = Some(64);

        for (label, mut bad) in [
            ("barrier", make_mesh(1, false, true, false, false)),
            ("quad", make_mesh(1, false, false, true, false)),
            ("uav_store", make_mesh(1, false, false, false, true)),
            ("allocateRayQuery", bad_rayquery),
            ("wave_size_64", bad_wave64),
        ] {
            assert!(!bad.try_fold_mesh_wave32(), "{label}, XIAOHU_MESH_FOLD: no fold");
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label}");
        }
    }

    /// Constant-count mesh fixtures exercising hoisted group values, thread
    /// diamonds, early returns, uniform lane reads, 64/96-thread groups, and
    /// `threadIdInGroup.x`.
    fn pinned_fixture(kind: u32) -> Shader {
        let threads = match kind {
            4 => 64,
            5 => 96,
            _ => 128,
        };
        let mut s = Shader::new(false);
        s.threads = Some([threads, 1, 1]);
        s.mesh = Some(Mesh {
            max_vertices: threads,
            max_primitives: threads,
            topology: 2,
        });
        for row in 0..2u32 {
            s.outputs.push(SigElement {
                name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                index: if row == 0 { 0 } else { row - 1 },
                kind: if row == 0 { 3 } else { 0 },
                comp: 9,
                interp: 0,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0xF,
                half: false,
            });
        }
        let b = s.entry;
        let (void, i32t) = (s.t.void, s.t.i32);
        let n = s.m.i32(threads);
        s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
        let zero = s.m.i32(0);
        let tid = if kind == 6 {
            s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero])
        } else {
            s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[])
        };
        let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let three = s.m.i32(3);
        let scaled = s.m.bin(b, Bin::Mul, group, three);
        let nothing = s.m.bin(b, Bin::And, scaled, zero);
        let row = s.m.bin(b, Bin::Add, tid, nothing);
        let write = |s: &mut Shader, blk: usize, row: V| {
            let f0 = s.m.f32(0);
            for col in 0..4u8 {
                let col = s.m.i8(col);
                let args = [zero, zero, col, f0, row];
                s.op(blk, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
            s.op(blk, "emitIndices", Attr::NoUnwind, void, 169, &[row, zero, zero, zero]);
        };
        match kind {
            1 => {
                let (a, c, j) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
                let k64 = s.m.i32(64);
                let low = s.m.cmp(b, pred::IULT, tid, k64);
                s.m.terminate(b, Term::CondBr(low, a, c));
                let x = s.m.bin(a, Bin::Or, row, zero);
                s.m.terminate(a, Term::Br(j));
                let y = s.m.bin(c, Bin::Xor, row, zero);
                s.m.terminate(c, Term::Br(j));
                let p = s.m.phi(j, i32t);
                s.m.set_phi(p, vec![(x, a), (y, c)]);
                write(&mut s, j, p);
                s.m.terminate(j, Term::Ret);
            }
            2 => {
                let (early, rest) = (s.m.new_block(), s.m.new_block());
                let k64 = s.m.i32(64);
                let low = s.m.cmp(b, pred::IULT, tid, k64);
                s.m.terminate(b, Term::CondBr(low, early, rest));
                write(&mut s, early, row);
                s.m.terminate(early, Term::Ret);
                write(&mut s, rest, row);
                s.m.terminate(rest, Term::Ret);
            }
            3 => {
                let first = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[group]);
                let none = s.m.bin(b, Bin::And, first, zero);
                let row = s.m.bin(b, Bin::Add, row, none);
                write(&mut s, b, row);
                s.m.terminate(b, Term::Ret);
            }
            _ => {
                write(&mut s, b, row);
                s.m.terminate(b, Term::Ret);
            }
        }
        s
    }

    fn digest(s: &Shader) -> String {
        blake3::hash(&s.m.write()).to_hex().to_string()
    }

    /// With `XIAOHU_MESH_FOLD` off, neither Intel nor NVIDIA changes any
    /// shader's bitcode; with it on, Wave32 hosts fold constant-count shaders
    /// identically to `Module::fold_mesh_wave32`, while Wave64 hosts stay untouched.
    #[test]
    fn switch_off_leaves_all_hosts_unchanged_and_switch_on_folds_wave32() {
        for kind in 0..7u32 {
            let built = digest(&pinned_fixture(kind));
            for intel in [false, true] {
                let _off = Hosts::set(true, intel, Some(false));
                let mut s = pinned_fixture(kind);
                assert!(!s.try_fold_mesh_wave32(), "kind {kind}, intel={intel}: off must not fold");
                assert_eq!(digest(&s), built, "kind {kind}, intel={intel}: untouched when off");
            }
            let mut direct = pinned_fixture(kind);
            let passes = direct.threads.map_or(0, |t| t[0] / 32);
            let i32t = direct.t.i32;
            assert!(direct.m.fold_mesh_wave32(passes, i32t), "kind {kind}");
            let folded = digest(&direct);
            assert_ne!(folded, built, "kind {kind}: fold transforms module");
            for intel in [false, true] {
                let _on = Hosts::set(true, intel, Some(true));
                let mut s = pinned_fixture(kind);
                assert!(s.try_fold_mesh_wave32(), "kind {kind}, intel={intel}: folds");
                assert_eq!(s.threads, Some([32, 1, 1]));
                assert_eq!(digest(&s), folded, "kind {kind}, intel={intel}: matches direct fold");
            }
            let _amd = Hosts::set(false, false, Some(true));
            let mut s = pinned_fixture(kind);
            assert!(!s.try_fold_mesh_wave32(), "kind {kind}: waves of 64, no fold");
            assert_eq!(digest(&s), built);
        }
    }

    /// The Intel switch folds what has constant counts, to the bytes `XIAOHU_MESH_FOLD` gives,
    /// and leaves group memory to that one.
    #[test]
    fn the_intel_switch_folds_constant_counts_alone() {
        use super::super::lower::{INTEL_MESH_FOLD, TEST_INTEL_FORMS};
        struct Forms(Option<u8>);
        impl Drop for Forms {
            fn drop(&mut self) {
                TEST_INTEL_FORMS.set(self.0);
            }
        }
        let _hosts = Hosts::set(true, true, Some(false));
        let _forms = Forms(TEST_INTEL_FORMS.replace(Some(INTEL_MESH_FOLD)));
        for kind in 0..7u32 {
            let mut direct = pinned_fixture(kind);
            let passes = direct.threads.map_or(0, |t| t[0] / 32);
            let i32t = direct.t.i32;
            assert!(direct.m.fold_mesh_wave32(passes, i32t), "kind {kind}");
            let mut s = pinned_fixture(kind);
            assert!(s.try_fold_mesh_wave32(), "kind {kind}");
            assert_eq!(s.threads, Some([32, 1, 1]), "kind {kind}");
            assert_eq!(digest(&s), digest(&direct), "kind {kind}");
        }
        assert!(!computed_counts().try_fold_mesh_wave32(), "computed counts");
        assert!(!group_shared(Store::Thread0).try_fold_mesh_wave32(), "group memory");
        TEST_INTEL_FORMS.set(Some(0));
        assert!(!pinned_fixture(0).try_fold_mesh_wave32(), "neither switch");
    }

    /// The barriers of threads that leave early come with a question to the wave, which the
    /// program's flags declare (the validator refuses it otherwise). Without the Intel bit
    /// nothing is touched.
    #[test]
    fn barriers_of_leavers_declare_wave_operations() {
        use super::super::lower::{INTEL_EVERY_THREAD_WAITS, TEST_INTEL_FORMS};
        struct Forms(Option<u8>);
        impl Drop for Forms {
            fn drop(&mut self) {
                TEST_INTEL_FORMS.set(self.0);
            }
        }
        let _forms = Forms(TEST_INTEL_FORMS.get());
        for forms in [0, INTEL_EVERY_THREAD_WAITS] {
            TEST_INTEL_FORMS.set(Some(forms));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let (entry, i32t, void) = (s.entry, s.t.i32, s.t.void);
            let (steps, end) = (s.m.new_block(), s.m.new_block());
            let x = s.m.i32(0);
            let id = s.op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[x]);
            let c = s.m.cmp(entry, pred::EQ, id, x);
            s.m.terminate(entry, Term::CondBr(c, end, steps));
            let mode = s.m.i32(1 | 2 | 8);
            s.op(steps, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
            s.m.terminate(steps, Term::Br(end));
            s.m.terminate(end, Term::Ret);
            s.give_leavers_their_barriers();
            assert_eq!(s.flags & flags::WAVE_OPS != 0, forms != 0, "forms {forms}");
            assert_eq!(s.m.usage().wave_ops, forms != 0, "forms {forms}");
        }
    }

    /// A mesh program of `threads` lanes with two output rows and no code yet.
    fn mesh_program(threads: u32) -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([threads, 1, 1]);
        s.mesh = Some(Mesh {
            max_vertices: threads,
            max_primitives: threads,
            topology: 2,
        });
        for row in 0..2u32 {
            s.outputs.push(SigElement {
                name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                index: if row == 0 { 0 } else { row - 1 },
                kind: if row == 0 { 3 } else { 0 },
                comp: 9,
                interp: 0,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0xF,
                half: false,
            });
        }
        s
    }

    fn thread_id(s: &mut Shader, block: usize) -> V {
        let i32t = s.t.i32;
        s.op(block, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[])
    }

    fn group_id(s: &mut Shader, block: usize) -> V {
        let (i32t, x) = (s.t.i32, s.m.i32(0));
        s.op(block, "groupId.i32", Attr::ReadNone, i32t, 94, &[x])
    }

    fn set_counts(s: &mut Shader, block: usize, vertices: V, primitives: V) {
        let void = s.t.void;
        s.op(block, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[vertices, primitives]);
    }

    fn barrier(s: &mut Shader, block: usize) {
        let (void, mode) = (s.t.void, s.m.i32(9));
        s.op(block, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    fn branch_to_phi(s: &mut Shader, block: usize, tid: V, on_thread: bool) -> (usize, V) {
        let group = group_id(s, block);
        let (low, join) = (s.m.new_block(), s.m.new_block());
        let (k4, k64) = (s.m.i32(4), s.m.i32(64));
        let c = if on_thread {
            s.m.cmp(block, pred::IULT, tid, k64)
        } else {
            s.m.cmp(block, pred::IULT, group, k4)
        };
        s.m.terminate(block, Term::CondBr(c, low, join));
        s.m.terminate(low, Term::Br(join));
        let i32t = s.t.i32;
        let x = s.m.phi(join, i32t);
        let zero = s.m.i32(0);
        s.m.set_phi(x, vec![(zero, low), (k64, block)]);
        (join, x)
    }

    fn low_row_or(s: &mut Shader, block: usize, tid: V, x: V) -> V {
        let k63 = s.m.i32(63);
        let low = s.m.bin(block, Bin::And, tid, k63);
        s.m.bin(block, Bin::Or, low, x)
    }

    fn write_row(s: &mut Shader, block: usize, row: V) {
        let void = s.t.void;
        let (zero, f0) = (s.m.i32(0), s.m.f32(0));
        for col in 0..4u8 {
            let col = s.m.i8(col);
            let args = [zero, zero, col, f0, row];
            s.op(block, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
        }
        s.op(block, "emitIndices", Attr::NoUnwind, void, 169, &[row, zero, zero, zero]);
    }

    fn write_rows_below(s: &mut Shader, block: usize, tid: V, n: V) {
        let (write, done) = (s.m.new_block(), s.m.new_block());
        let below = s.m.cmp(block, pred::IULT, tid, n);
        s.m.terminate(block, Term::CondBr(below, write, done));
        write_row(s, write, tid);
        s.m.terminate(write, Term::Br(done));
        s.m.terminate(done, Term::Ret);
    }

    fn rows_of(s: &Shader, lanes: i64, group: i64) -> Vec<(i64, i64)> {
        let mut lds = std::collections::HashMap::new();
        let mut all: Vec<(i64, i64)> = (0..lanes).flat_map(|l| s.m.mesh_rows_in(l, group, &mut lds)).collect();
        all.sort_unstable();
        all
    }

    const GROUPS: [i64; 2] = [0, 63];

    fn folds_alike(mut s: Shader, what: &str) {
        let threads = s.threads.map_or(0, |t| t[0]);
        let before = GROUPS.map(|g| rows_of(&s, i64::from(threads), g));
        assert!(s.try_fold_mesh_wave32(), "{what}: folds");
        assert_eq!(s.threads, Some([32, 1, 1]), "{what}");
        assert!(s.m.mesh_counts_set_once_before_outputs(), "{what}: counts once, before outputs");
        for (g, before) in GROUPS.iter().zip(before) {
            assert_eq!(rows_of(&s, 32, *g), before, "{what}: the rows the program wrote in group {g}");
        }
    }

    fn rows_below(n: i64) -> Vec<(i64, i64)> {
        let mut rows: Vec<(i64, i64)> =
            (0..n).flat_map(|r| [(169, r), (171, r), (171, r), (171, r), (171, r)]).collect();
        rows.sort_unstable();
        rows
    }

    #[test]
    fn computed_counts_guard_the_rows_before_and_after_the_fold() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn() -> Shader); 2] =
            [("in the entry block", computed_counts), ("thread 0's broadcast", || group_shared(Store::Thread0))];
        for (what, make) in forms {
            let mut s = make();
            for (g, n) in GROUPS.iter().zip([65, 128]) {
                assert_eq!(rows_of(&s, 128, *g), rows_below(n), "{what}: group {g} before the fold");
            }
            assert!(s.try_fold_mesh_wave32(), "{what}: folds");
            for (g, n) in GROUPS.iter().zip([65, 128]) {
                assert_eq!(rows_of(&s, 32, *g), rows_below(n), "{what}: group {g} after the fold");
            }
        }
    }

    fn computed_counts() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let (k63, k65) = (s.m.i32(63), s.m.i32(65));
        let low = s.m.bin(b, Bin::And, group, k63);
        let n = s.m.bin(b, Bin::Add, low, k65);
        let i32t = s.t.i32;
        s.flags |= flags::WAVE_OPS;
        let n = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[n]);
        set_counts(&mut s, b, n, n);
        write_rows_below(&mut s, b, tid, n);
        s
    }

    fn counts_after_a_group_branch() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let (other, join) = (s.m.new_block(), s.m.new_block());
        let four = s.m.i32(4);
        let few = s.m.cmp(b, pred::IULT, group, four);
        s.m.terminate(b, Term::CondBr(few, other, join));
        s.m.terminate(other, Term::Br(join));
        let i32t = s.t.i32;
        let n = s.m.phi(join, i32t);
        let (k64, k128) = (s.m.i32(64), s.m.i32(128));
        s.m.set_phi(n, vec![(k64, b), (k128, other)]);
        set_counts(&mut s, join, n, n);
        write_rows_below(&mut s, join, tid, n);
        s
    }

    fn thread_counts() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let one = s.m.i32(1);
        let n = s.m.bin(b, Bin::Add, tid, one);
        set_counts(&mut s, b, n, n);
        write_row(&mut s, b, tid);
        s.m.terminate(b, Term::Ret);
        s
    }

    fn thread_phi_before_counts() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let (other, join) = (s.m.new_block(), s.m.new_block());
        let four = s.m.i32(4);
        let few = s.m.cmp(b, pred::IULT, group, four);
        s.m.terminate(b, Term::CondBr(few, other, join));
        let zero = s.m.i32(0);
        let same = s.m.bin(other, Bin::Or, tid, zero);
        s.m.terminate(other, Term::Br(join));
        let i32t = s.t.i32;
        let row = s.m.phi(join, i32t);
        s.m.set_phi(row, vec![(tid, b), (same, other)]);
        let k128 = s.m.i32(128);
        set_counts(&mut s, join, k128, k128);
        write_row(&mut s, join, row);
        s.m.terminate(join, Term::Ret);
        s
    }

    fn phi_then_barrier(on_thread: bool) -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let (join, x) = branch_to_phi(&mut s, b, tid, on_thread);
        barrier(&mut s, join);
        let k128 = s.m.i32(128);
        set_counts(&mut s, join, k128, k128);
        let row = low_row_or(&mut s, join, tid, x);
        write_row(&mut s, join, row);
        s.m.terminate(join, Term::Ret);
        s
    }

    fn lane_read_of_a_phi_then_an_early_return(on_thread: bool) -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let k128 = s.m.i32(128);
        set_counts(&mut s, b, k128, k128);
        let tid = thread_id(&mut s, b);
        let (join, x) = branch_to_phi(&mut s, b, tid, on_thread);
        let i32t = s.t.i32;
        s.flags |= flags::WAVE_OPS;
        let read = s.op(join, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[x]);
        let (out, rest) = (s.m.new_block(), s.m.new_block());
        let k100 = s.m.i32(100);
        let past = s.m.cmp(join, pred::IUGE, tid, k100);
        s.m.terminate(join, Term::CondBr(past, out, rest));
        s.m.terminate(out, Term::Ret);
        let row = low_row_or(&mut s, rest, tid, read);
        write_row(&mut s, rest, row);
        s.m.terminate(rest, Term::Ret);
        s
    }

    #[test]
    fn shared_return_sets_do_not_prove_lanes_return_together() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let mut s = mesh_program(128);
        let entry = s.entry;
        let (zero, one, total) = (s.m.i32(0), s.m.i32(1), s.m.i32(128));
        set_counts(&mut s, entry, total, total);
        let tid = thread_id(&mut s, entry);
        let group = group_id(&mut s, entry);
        let bit = s.m.bin(entry, Bin::And, tid, one);
        let even = s.m.cmp(entry, pred::IULT, bit, one);
        let first_group = s.m.cmp(entry, pred::IULT, group, one);
        let (left, right) = (s.m.new_block(), s.m.new_block());
        let (a, b) = (s.m.new_block(), s.m.new_block());
        s.m.terminate(entry, Term::CondBr(even, left, right));
        // Both arms reach {a, b}, but for any given group they take opposite exits.
        write_row(&mut s, left, tid);
        s.m.terminate(left, Term::CondBr(first_group, a, b));
        s.flags |= flags::WAVE_OPS;
        let i32t = s.t.i32;
        let first = s.op(right, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[tid]);
        let void = s.t.void;
        s.op(right, "emitIndices", Attr::NoUnwind, void, 169, &[tid, first, zero, zero]);
        s.m.terminate(right, Term::CondBr(first_group, b, a));
        s.m.terminate(a, Term::Ret);
        s.m.terminate(b, Term::Ret);

        assert!(!s.try_fold_mesh_wave32());
        assert_eq!(s.threads, Some([128, 1, 1]));
    }

    #[test]
    fn the_switch_takes_a_phi_a_branch_on_the_thread_decides_as_the_threads() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn(bool) -> Shader); 2] = [
            ("a phi, a barrier and the counts", phi_then_barrier),
            ("a lane read of a phi, an early return", lane_read_of_a_phi_then_an_early_return),
        ];
        for (what, make) in forms {
            let mut s = make(true);
            assert!(!s.try_fold_mesh_wave32(), "{what}, on the thread: no fold");
            assert_eq!(s.threads, Some([128, 1, 1]), "{what}");
            folds_alike(make(false), &format!("{what}, on the group"));
        }
    }

    #[derive(Clone, Copy)]
    enum Store {
        Thread0,
        Thread127,
        SlotPerThread,
        BarrierOfThread0,
        LoadOfTheThread,
        AfterTheCounts,
    }

    fn group_shared(form: Store) -> Shader {
        let mut s = mesh_program(128);
        s.lds_dwords = 128;
        let lds = s.lds();
        let b = s.entry;
        if let Store::AfterTheCounts = form {
            let k128 = s.m.i32(128);
            set_counts(&mut s, b, k128, k128);
        }
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let zero = s.m.i32(0);
        let join = s.m.new_block();
        if let Store::SlotPerThread = form {
            let slot = s.m.element(b, lds, tid);
            s.m.store(b, slot, tid);
            s.m.terminate(b, Term::Br(join));
        } else {
            let writer = s.m.i32(if let Store::Thread127 = form { 127 } else { 0 });
            let write = s.m.new_block();
            let is_writer = s.m.cmp(b, pred::EQ, tid, writer);
            s.m.terminate(b, Term::CondBr(is_writer, write, join));
            let (k63, k65) = (s.m.i32(63), s.m.i32(65));
            let low = s.m.bin(write, Bin::And, group, k63);
            let n = s.m.bin(write, Bin::Add, low, k65);
            let slot = s.m.element(write, lds, zero);
            s.m.store(write, slot, n);
            if let Store::BarrierOfThread0 = form {
                barrier(&mut s, write);
            }
            s.m.terminate(write, Term::Br(join));
        }
        barrier(&mut s, join);
        let slot0 = s.m.element(join, lds, zero);
        let n = s.m.load(join, slot0);
        let own = if let Store::LoadOfTheThread = form {
            let slot = s.m.element(join, lds, tid);
            Some(s.m.load(join, slot))
        } else {
            None
        };
        if !matches!(form, Store::AfterTheCounts) {
            set_counts(&mut s, join, n, n);
        }
        let row = match own {
            Some(x) => {
                let none = s.m.bin(join, Bin::And, x, zero);
                s.m.bin(join, Bin::Add, tid, none)
            }
            None => tid,
        };
        write_rows_below(&mut s, join, row, n);
        s
    }

    #[test]
    fn the_switch_folds_thread_0s_broadcast_of_the_counts() {
        {
            let _intel = Hosts::set(true, true, Some(false));
            let mut s = group_shared(Store::Thread0);
            assert!(!s.try_fold_mesh_wave32(), "no fold without the switch");
        }
        let _nvidia = Hosts::set(true, false, Some(true));
        folds_alike(group_shared(Store::Thread0), "thread 0's broadcast");
    }

    #[test]
    fn the_switch_refuses_group_shared_memory_the_first_pass_would_not_write_alike() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let folded: Vec<&str> = [
            ("thread 127's store", Store::Thread127),
            ("a slot per thread", Store::SlotPerThread),
            ("a barrier only thread 0 reaches", Store::BarrierOfThread0),
            ("a load of the thread's own slot before the counts", Store::LoadOfTheThread),
            ("thread 0's store after counts set in the entry block", Store::AfterTheCounts),
        ]
        .into_iter()
        .filter(|&(_, form)| group_shared(form).try_fold_mesh_wave32())
        .map(|(what, _)| what)
        .collect();
        assert!(folded.is_empty(), "folded: {folded:?}");
    }

    #[test]
    fn the_switch_folds_counts_computed_from_the_group() {
        let forms: [(&str, fn() -> Shader); 2] = [
            ("counts in the entry block", computed_counts),
            ("counts after a branch on the group", counts_after_a_group_branch),
        ];
        for (what, make) in forms {
            {
                let _intel = Hosts::set(true, true, Some(false));
                let mut s = make();
                assert!(!s.try_fold_mesh_wave32(), "{what}: no fold without the switch");
            }
            let _nvidia = Hosts::set(true, false, Some(true));
            folds_alike(make(), what);
        }
    }

    #[test]
    fn the_switch_refuses_counts_of_the_thread_and_counts_left_in_the_passes() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn() -> Shader); 2] = [
            ("counts of tid + 1", thread_counts),
            ("a phi of the thread's values before the counts", thread_phi_before_counts),
        ];
        for (what, make) in forms {
            let mut s = make();
            assert!(!s.try_fold_mesh_wave32(), "{what}: no fold");
            assert_eq!(s.threads, Some([128, 1, 1]), "{what}");
        }
    }

    fn finish_folded(s: Shader, what: &str) -> Option<Result<(), String>> {
        use super::super::validator::Validator;
        let before = MESH_FOLDS.get();
        let mut dxil = s.finish();
        assert!(MESH_FOLDS.get() > before, "{what}: folds in finish");
        let mut v = Validator::load(Validator::default_path().as_deref()).ok()?;
        Some(v.validate(&mut dxil))
    }

    #[test]
    fn the_switch_forms_pass_dxil_validation_needs_dxil_dll() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn() -> Shader); 6] = [
            ("constant counts", || pinned_fixture(1)),
            ("counts in the entry block", computed_counts),
            ("counts after a branch on the group", counts_after_a_group_branch),
            ("a group phi, a barrier and the counts", || phi_then_barrier(false)),
            ("a lane read, an early return", || lane_read_of_a_phi_then_an_early_return(false)),
            ("thread 0's broadcast of the counts", || group_shared(Store::Thread0)),
        ];
        let mut validated = 0;
        for (what, make) in forms {
            match finish_folded(make(), what) {
                Some(Ok(())) => validated += 1,
                Some(Err(e)) => panic!("{what}: DXIL validation failed: {e}"),
                None => {}
            }
        }
        if validated == 0 {
            eprintln!("no dxil.dll: the forms folded, none was validated (set XIAOHU_DXIL)");
        }
    }
}
