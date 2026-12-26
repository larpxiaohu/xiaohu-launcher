//! Versioned on-disk format (`XRC1`) for deterministic compute replay captures.
//!
//! Layout inside a capture folder:
//! - `manifest.xrc1`: little-endian versioned binary manifest (`MAGIC` = `"XRC1"`,
//!   `VERSION` = `1`, programs table, ordered compute dispatch records, trailer
//!   magic `"END1"`, and a 32-byte BLAKE3 integrity digest over all preceding bytes).
//! - `programs/<hash>.cdxil`: original console shader containers, stored once per
//!   unique compute program hash so offline replay can re-translate them under
//!   different shader switches.
//! - `blobs/<blake3>.bin`: content-addressed binary payloads for constant buffers,
//!   buffer inputs/outputs, and tightly-packed (row-pitch-stripped) texture
//!   subresources.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

/// File header magic for `manifest.xrc1`.
pub const MAGIC: [u8; 4] = *b"XRC1";
/// Supported manifest format version.
pub const VERSION: u32 = 1;
/// File trailer magic preceding the 32-byte BLAKE3 digest.
pub const TRAILER_MAGIC: [u8; 4] = *b"END1";
/// Relative filename of the manifest inside a capture folder.
pub const MANIFEST_FILE: &str = "manifest.xrc1";

// Dispatch capability / completeness flags.
/// Shader reads title memory by raw address (`SLOT_MEMORY`).
pub const FLAG_USES_MEMORY: u32 = 1 << 0;
/// Shader traces ray-tracing acceleration structures (`SLOT_RTAS*` / heap structures).
pub const FLAG_USES_RTAS: u32 = 1 << 1;
/// Shader dynamically indexes buffer views in the global descriptor heap (`SLOT_STRIDES`).
pub const FLAG_USES_DYNAMIC_HEAP: u32 = 1 << 2;
/// One or more captured buffers exceeded the per-buffer capture cap and were truncated.
pub const FLAG_TRUNCATED_BUFFER: u32 = 1 << 3;
/// One or more input bindings could not be captured on the GPU.
pub const FLAG_INCOMPLETE_INPUT: u32 = 1 << 4;
/// One or more UAV output bindings could not be captured on the GPU.
pub const FLAG_INCOMPLETE_OUTPUT: u32 = 1 << 5;
/// Dispatch exceeded `PART` in X and ran in split parts using `USER_GROUP_BASE`.
pub const FLAG_SPLIT_PARTS: u32 = 1 << 6;
/// The record stands for `groups[0]` dispatches of one group behind one another with no barrier
/// between them (`crate::fuse_groups`): each block of root constants holds one row a dispatch.
pub const FLAG_ROWS: u32 = 1 << 7;

/// Errors returned when decoding or loading an `XRC1` capture bundle.
#[derive(Debug)]
pub enum FormatError {
    BadMagic([u8; 4]),
    UnsupportedVersion(u32),
    Truncated(&'static str),
    TrailingBytes(usize),
    BadTrailerMagic([u8; 4]),
    BadChecksum,
    InvalidTag(&'static str, u8),
    InvalidUtf8,
    CountTooLarge(&'static str, u32),
    ProgramMismatch { hash: String, why: &'static str },
    BlobMismatch { hash: String },
    Io(std::io::Error),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic(m) => write!(f, "invalid XRC1 header magic: {m:?}"),
            Self::UnsupportedVersion(v) => {
                write!(f, "unsupported XRC1 version {v} (expected {VERSION})")
            }
            Self::Truncated(field) => write!(f, "truncated XRC1 manifest while reading {field}"),
            Self::TrailingBytes(n) => write!(f, "unexpected {n} trailing byte(s) after XRC1 trailer"),
            Self::BadTrailerMagic(m) => write!(f, "invalid XRC1 trailer magic: {m:?}"),
            Self::BadChecksum => write!(f, "XRC1 manifest BLAKE3 checksum mismatch"),
            Self::InvalidTag(what, tag) => write!(f, "invalid {what} tag {tag}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string in XRC1 manifest"),
            Self::CountTooLarge(what, n) => write!(f, "implausible {what} count {n}"),
            Self::ProgramMismatch { hash, why } => {
                write!(f, "program container {hash}.cdxil verification failed: {why}")
            }
            Self::BlobMismatch { hash } => {
                write!(f, "blob {hash}.bin failed BLAKE3 verification")
            }
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for FormatError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for FormatError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Top-level manifest for one captured frame of compute dispatches.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub frame: u64,
    pub flags: u32,
    pub programs: Vec<ProgramEntry>,
    pub dispatches: Vec<DispatchRecord>,
}

/// One unique compute shader program referenced by dispatches in the frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramEntry {
    /// 16 lowercase hex digits (the short hash logged by the runtime).
    pub hash: String,
    /// Full 32-byte BLAKE3 digest of `programs/<hash>.cdxil`.
    pub full_hash: [u8; 32],
    /// Exact byte length of `programs/<hash>.cdxil`.
    pub container_len: u64,
    /// Whether a shader replacement was active for this program during capture.
    pub replaced: bool,
}

/// One captured compute dispatch in GPU submission/recording order.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchRecord {
    pub dispatch_id: u32,
    pub program_idx: u32,
    pub groups: [u32; 3],
    pub submission: u64,
    pub list_id: u64,
    pub flags: u32,
    pub root_constants: Vec<RootConstants>,
    pub root_cbvs: Vec<RootBuffer>,
    pub root_srvs: Vec<RootBuffer>,
    pub root_uavs: Vec<RootBuffer>,
    pub table_entries: Vec<TableEntry>,
}

/// Title root constant parameter (`Root::Constants`) bound at dispatch time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootConstants {
    pub slot: u8,
    pub dwords: Vec<u32>,
}

/// Root CBV, SRV, or UAV buffer bound directly in a compute root parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootBuffer {
    pub slot: u8,
    /// Byte bias (`0..15`) passed via `USER_VIEW_BIAS` when the shader biases this root view.
    pub bias: u32,
    pub byte_len: u64,
    pub pre_blob: Option<[u8; 32]>,
    pub post_blob: Option<[u8; 32]>,
}

/// One logical descriptor entry resolved from a bound descriptor table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableEntry {
    pub table_slot: u8,
    pub entry_index: u32,
    pub kind: TableEntryKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableEntryKind {
    Null,
    Cbv {
        byte_len: u64,
        pre_blob: Option<[u8; 32]>,
    },
    BufferSrv(BufferViewData),
    BufferUav(BufferViewData),
    TextureSrv(TextureViewData),
    TextureUav(TextureViewData),
    Sampler(SamplerData),
}

/// Captured buffer SRV/UAV descriptor and its pre-/post-dispatch contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferViewData {
    /// Per-dispatch resource identity so aliased views share one replay resource.
    pub resource_key: u64,
    /// Host PC `DXGI_FORMAT` (`0` for raw/structured views).
    pub format: u32,
    /// `true` when the host view is raw (`R32_TYPELESS` + `RAW` flag).
    pub raw: bool,
    /// `SLOT_STRIDES` dword (`stride | VIEW_INTEGER | VIEW_SIGNED | VIEW_ATOMIC_INT`).
    pub stride_word: u32,
    /// `SLOT_SHIFTS` byte shift (`0, 4, 8, 12`).
    pub shift: u32,
    /// Element offset within the captured buffer (`0` when captured tightly from view start).
    pub first_element: u64,
    pub num_elements: u32,
    pub byte_len: u64,
    pub pre_blob: Option<[u8; 32]>,
    pub post_blob: Option<[u8; 32]>,
}

/// Captured texture SRV/UAV descriptor and its tightly-packed subresource payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureViewData {
    /// Per-dispatch resource identity so multiple views of one texture share one replay resource.
    pub resource_key: u64,
    /// `D3D12_RESOURCE_DIMENSION` (`2`=Tex1D, `3`=Tex2D, `4`=Tex3D).
    pub dimension: u32,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mip_levels: u16,
    /// Underlying D3D12 resource `DXGI_FORMAT`.
    pub resource_format: u32,
    /// PC-format-adjusted 10-dword D3D12 SRV or UAV descriptor words.
    pub view_desc_words: [u32; 10],
    pub pre_subresources: Vec<SubresourceData>,
    pub post_subresources: Vec<SubresourceData>,
}

/// Tightly-packed (row-pitch-stripped) bytes of one texture subresource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubresourceData {
    pub subresource: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Valid bytes per row (excluding D3D12 256-byte row-pitch padding).
    pub row_bytes: u32,
    /// Number of rows per depth slice (`GetCopyableFootprints` `num_rows`).
    pub num_rows: u32,
    /// Footprint `DXGI_FORMAT`.
    pub footprint_format: u32,
    /// BLAKE3 hash of the tightly packed `row_bytes * num_rows * depth` byte blob.
    pub blob: [u8; 32],
}

/// Decoded `D3D12_SAMPLER_DESC` fields.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SamplerData {
    pub filter: u32,
    pub address: [u32; 3],
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: [f32; 4],
    pub min_lod: f32,
    pub max_lod: f32,
}

/// Formats a 32-byte BLAKE3 digest as 64 lowercase hex characters.
pub fn hex32(hash: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in hash {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Strips D3D12 row-pitch padding from a `CopyTextureRegion` readback slice into
/// tightly-packed `row_bytes * num_rows * depth` bytes.
pub fn strip_row_pitch(
    src: &[u8],
    row_pitch: usize,
    row_bytes: usize,
    num_rows: usize,
    depth: usize,
) -> Vec<u8> {
    let total_rows = num_rows.saturating_mul(depth);
    let mut out = Vec::with_capacity(row_bytes.saturating_mul(total_rows));
    for r in 0..total_rows {
        let start = r.saturating_mul(row_pitch);
        let end = start.saturating_add(row_bytes);
        if end <= src.len() {
            out.extend_from_slice(&src[start..end]);
        } else {
            let avail = src.len().saturating_sub(start);
            if avail > 0 {
                out.extend_from_slice(&src[start..start + avail]);
            }
            out.resize(out.len() + (row_bytes - avail), 0);
        }
    }
    out
}

/// Encodes a [`Manifest`] to the versioned `XRC1` binary wire format.
pub fn encode_manifest(manifest: &Manifest) -> Vec<u8> {
    let mut w = Writer::new();
    w.bytes(&MAGIC);
    w.u32(VERSION);
    w.u64(manifest.frame);
    w.u32(manifest.flags);
    w.u32(manifest.programs.len() as u32);
    w.u32(manifest.dispatches.len() as u32);

    for p in &manifest.programs {
        w.str(&p.hash);
        w.bytes(&p.full_hash);
        w.u64(p.container_len);
        w.u8(u8::from(p.replaced));
    }

    for d in &manifest.dispatches {
        w.u32(d.dispatch_id);
        w.u32(d.program_idx);
        for g in d.groups {
            w.u32(g);
        }
        w.u64(d.submission);
        w.u64(d.list_id);
        w.u32(d.flags);

        w.u32(d.root_constants.len() as u32);
        for rc in &d.root_constants {
            w.u8(rc.slot);
            w.u32(rc.dwords.len() as u32);
            for &dw in &rc.dwords {
                w.u32(dw);
            }
        }

        write_root_buffers(&mut w, &d.root_cbvs);
        write_root_buffers(&mut w, &d.root_srvs);
        write_root_buffers(&mut w, &d.root_uavs);

        w.u32(d.table_entries.len() as u32);
        for te in &d.table_entries {
            w.u8(te.table_slot);
            w.u32(te.entry_index);
            match &te.kind {
                TableEntryKind::Null => w.u8(0),
                TableEntryKind::Cbv { byte_len, pre_blob } => {
                    w.u8(1);
                    w.u64(*byte_len);
                    w.opt_hash(*pre_blob);
                }
                TableEntryKind::BufferSrv(b) => {
                    w.u8(2);
                    write_buffer_view(&mut w, b);
                }
                TableEntryKind::BufferUav(b) => {
                    w.u8(3);
                    write_buffer_view(&mut w, b);
                }
                TableEntryKind::TextureSrv(t) => {
                    w.u8(4);
                    write_texture_view(&mut w, t);
                }
                TableEntryKind::TextureUav(t) => {
                    w.u8(5);
                    write_texture_view(&mut w, t);
                }
                TableEntryKind::Sampler(s) => {
                    w.u8(6);
                    w.u32(s.filter);
                    for a in s.address {
                        w.u32(a);
                    }
                    w.f32(s.mip_lod_bias);
                    w.u32(s.max_anisotropy);
                    w.u32(s.comparison_func);
                    for c in s.border_color {
                        w.f32(c);
                    }
                    w.f32(s.min_lod);
                    w.f32(s.max_lod);
                }
            }
        }
    }

    w.bytes(&TRAILER_MAGIC);
    let digest = blake3::hash(&w.buf);
    w.bytes(digest.as_bytes());
    w.buf
}

fn write_root_buffers(w: &mut Writer, items: &[RootBuffer]) {
    w.u32(items.len() as u32);
    for b in items {
        w.u8(b.slot);
        w.u32(b.bias);
        w.u64(b.byte_len);
        w.opt_hash(b.pre_blob);
        w.opt_hash(b.post_blob);
    }
}

fn write_buffer_view(w: &mut Writer, b: &BufferViewData) {
    w.u64(b.resource_key);
    w.u32(b.format);
    w.u8(u8::from(b.raw));
    w.u32(b.stride_word);
    w.u32(b.shift);
    w.u64(b.first_element);
    w.u32(b.num_elements);
    w.u64(b.byte_len);
    w.opt_hash(b.pre_blob);
    w.opt_hash(b.post_blob);
}

fn write_texture_view(w: &mut Writer, t: &TextureViewData) {
    w.u64(t.resource_key);
    w.u32(t.dimension);
    w.u64(t.width);
    w.u32(t.height);
    w.u16(t.depth_or_array);
    w.u16(t.mip_levels);
    w.u32(t.resource_format);
    for &dw in &t.view_desc_words {
        w.u32(dw);
    }
    write_subresources(w, &t.pre_subresources);
    write_subresources(w, &t.post_subresources);
}

fn write_subresources(w: &mut Writer, subs: &[SubresourceData]) {
    w.u32(subs.len() as u32);
    for s in subs {
        w.u32(s.subresource);
        w.u32(s.width);
        w.u32(s.height);
        w.u32(s.depth);
        w.u32(s.row_bytes);
        w.u32(s.num_rows);
        w.u32(s.footprint_format);
        w.bytes(&s.blob);
    }
}

/// Decodes and integrity-checks an `XRC1` manifest byte slice.
pub fn decode_manifest(bytes: &[u8]) -> Result<Manifest, FormatError> {
    if bytes.len() < 8 {
        return Err(FormatError::Truncated("header"));
    }
    let magic: [u8; 4] = bytes[0..4].try_into().unwrap();
    if magic != MAGIC {
        return Err(FormatError::BadMagic(magic));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if version != VERSION {
        return Err(FormatError::UnsupportedVersion(version));
    }
    if bytes.len() < 8 + 4 + 32 {
        return Err(FormatError::Truncated("trailer"));
    }
    let payload_end = bytes.len() - 32;
    let stored_digest = &bytes[payload_end..];
    let computed = blake3::hash(&bytes[..payload_end]);
    if computed.as_bytes() != stored_digest {
        return Err(FormatError::BadChecksum);
    }

    let mut r = Reader::new(&bytes[8..payload_end]);
    let frame = r.u64("frame")?;
    let flags = r.u32("flags")?;
    let program_count = r.count("program_count", 65_536)?;
    let dispatch_count = r.count("dispatch_count", 1_000_000)?;

    let mut programs = Vec::with_capacity(program_count);
    for _ in 0..program_count {
        let hash = r.str("program.hash")?;
        let full_hash = r.hash("program.full_hash")?;
        let container_len = r.u64("program.container_len")?;
        let replaced = r.bool("program.replaced")?;
        programs.push(ProgramEntry {
            hash,
            full_hash,
            container_len,
            replaced,
        });
    }

    let mut dispatches = Vec::with_capacity(dispatch_count);
    for _ in 0..dispatch_count {
        let dispatch_id = r.u32("dispatch.id")?;
        let program_idx = r.u32("dispatch.program_idx")?;
        let groups = [
            r.u32("dispatch.groups[0]")?,
            r.u32("dispatch.groups[1]")?,
            r.u32("dispatch.groups[2]")?,
        ];
        let submission = r.u64("dispatch.submission")?;
        let list_id = r.u64("dispatch.list_id")?;
        let d_flags = r.u32("dispatch.flags")?;

        let rc_count = r.count("root_constants", 256)?;
        let mut root_constants = Vec::with_capacity(rc_count);
        for _ in 0..rc_count {
            let slot = r.u8("root_constants.slot")?;
            let dw_count = r.count("root_constants.dwords", 4096)?;
            let mut dwords = Vec::with_capacity(dw_count);
            for _ in 0..dw_count {
                dwords.push(r.u32("root_constants.dword")?);
            }
            root_constants.push(RootConstants { slot, dwords });
        }

        let root_cbvs = read_root_buffers(&mut r, "root_cbvs")?;
        let root_srvs = read_root_buffers(&mut r, "root_srvs")?;
        let root_uavs = read_root_buffers(&mut r, "root_uavs")?;

        let te_count = r.count("table_entries", 65_536)?;
        let mut table_entries = Vec::with_capacity(te_count);
        for _ in 0..te_count {
            let table_slot = r.u8("table_entry.slot")?;
            let entry_index = r.u32("table_entry.index")?;
            let tag = r.u8("table_entry.kind")?;
            let kind = match tag {
                0 => TableEntryKind::Null,
                1 => TableEntryKind::Cbv {
                    byte_len: r.u64("cbv.byte_len")?,
                    pre_blob: r.opt_hash("cbv.pre_blob")?,
                },
                2 => TableEntryKind::BufferSrv(read_buffer_view(&mut r)?),
                3 => TableEntryKind::BufferUav(read_buffer_view(&mut r)?),
                4 => TableEntryKind::TextureSrv(read_texture_view(&mut r)?),
                5 => TableEntryKind::TextureUav(read_texture_view(&mut r)?),
                6 => TableEntryKind::Sampler(SamplerData {
                    filter: r.u32("sampler.filter")?,
                    address: [
                        r.u32("sampler.address[0]")?,
                        r.u32("sampler.address[1]")?,
                        r.u32("sampler.address[2]")?,
                    ],
                    mip_lod_bias: r.f32("sampler.mip_lod_bias")?,
                    max_anisotropy: r.u32("sampler.max_anisotropy")?,
                    comparison_func: r.u32("sampler.comparison_func")?,
                    border_color: [
                        r.f32("sampler.border[0]")?,
                        r.f32("sampler.border[1]")?,
                        r.f32("sampler.border[2]")?,
                        r.f32("sampler.border[3]")?,
                    ],
                    min_lod: r.f32("sampler.min_lod")?,
                    max_lod: r.f32("sampler.max_lod")?,
                }),
                other => return Err(FormatError::InvalidTag("table_entry", other)),
            };
            table_entries.push(TableEntry {
                table_slot,
                entry_index,
                kind,
            });
        }

        dispatches.push(DispatchRecord {
            dispatch_id,
            program_idx,
            groups,
            submission,
            list_id,
            flags: d_flags,
            root_constants,
            root_cbvs,
            root_srvs,
            root_uavs,
            table_entries,
        });
    }

    let trailer = r.fixed::<4>("trailer_magic")?;
    if trailer != TRAILER_MAGIC {
        return Err(FormatError::BadTrailerMagic(trailer));
    }
    if r.remaining() != 0 {
        return Err(FormatError::TrailingBytes(r.remaining()));
    }

    Ok(Manifest {
        frame,
        flags,
        programs,
        dispatches,
    })
}

fn read_root_buffers(r: &mut Reader<'_>, label: &'static str) -> Result<Vec<RootBuffer>, FormatError> {
    let n = r.count(label, 256)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(RootBuffer {
            slot: r.u8("root_buffer.slot")?,
            bias: r.u32("root_buffer.bias")?,
            byte_len: r.u64("root_buffer.byte_len")?,
            pre_blob: r.opt_hash("root_buffer.pre_blob")?,
            post_blob: r.opt_hash("root_buffer.post_blob")?,
        });
    }
    Ok(out)
}

fn read_buffer_view(r: &mut Reader<'_>) -> Result<BufferViewData, FormatError> {
    Ok(BufferViewData {
        resource_key: r.u64("buf_view.resource_key")?,
        format: r.u32("buf_view.format")?,
        raw: r.bool("buf_view.raw")?,
        stride_word: r.u32("buf_view.stride_word")?,
        shift: r.u32("buf_view.shift")?,
        first_element: r.u64("buf_view.first_element")?,
        num_elements: r.u32("buf_view.num_elements")?,
        byte_len: r.u64("buf_view.byte_len")?,
        pre_blob: r.opt_hash("buf_view.pre_blob")?,
        post_blob: r.opt_hash("buf_view.post_blob")?,
    })
}

fn read_texture_view(r: &mut Reader<'_>) -> Result<TextureViewData, FormatError> {
    let resource_key = r.u64("tex_view.resource_key")?;
    let dimension = r.u32("tex_view.dimension")?;
    let width = r.u64("tex_view.width")?;
    let height = r.u32("tex_view.height")?;
    let depth_or_array = r.u16("tex_view.depth_or_array")?;
    let mip_levels = r.u16("tex_view.mip_levels")?;
    let resource_format = r.u32("tex_view.resource_format")?;
    let mut view_desc_words = [0u32; 10];
    for w in &mut view_desc_words {
        *w = r.u32("tex_view.view_desc_words")?;
    }
    let pre_subresources = read_subresources(r, "tex_view.pre_subresources")?;
    let post_subresources = read_subresources(r, "tex_view.post_subresources")?;
    Ok(TextureViewData {
        resource_key,
        dimension,
        width,
        height,
        depth_or_array,
        mip_levels,
        resource_format,
        view_desc_words,
        pre_subresources,
        post_subresources,
    })
}

fn read_subresources(
    r: &mut Reader<'_>,
    label: &'static str,
) -> Result<Vec<SubresourceData>, FormatError> {
    let n = r.count(label, 4096)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(SubresourceData {
            subresource: r.u32("sub.index")?,
            width: r.u32("sub.width")?,
            height: r.u32("sub.height")?,
            depth: r.u32("sub.depth")?,
            row_bytes: r.u32("sub.row_bytes")?,
            num_rows: r.u32("sub.num_rows")?,
            footprint_format: r.u32("sub.footprint_format")?,
            blob: r.hash("sub.blob")?,
        });
    }
    Ok(out)
}

/// Writes a full `XRC1` capture bundle (`programs/`, `blobs/`, `manifest.xrc1`) into `folder`.
pub fn write_bundle(
    folder: &Path,
    manifest: &Manifest,
    programs: &BTreeMap<String, Vec<u8>>,
    blobs: &BTreeMap<[u8; 32], Vec<u8>>,
) -> Result<(), FormatError> {
    let prog_dir = folder.join("programs");
    let blob_dir = folder.join("blobs");
    std::fs::create_dir_all(&prog_dir)?;
    std::fs::create_dir_all(&blob_dir)?;

    for (hash, bytes) in programs {
        let path = prog_dir.join(format!("{hash}.cdxil"));
        if !path.exists() {
            std::fs::write(path, bytes)?;
        }
    }
    for (digest, bytes) in blobs {
        let path = blob_dir.join(format!("{}.bin", hex32(digest)));
        if !path.exists() {
            std::fs::write(path, bytes)?;
        }
    }
    let encoded = encode_manifest(manifest);
    std::fs::write(folder.join(MANIFEST_FILE), encoded)?;
    Ok(())
}

/// Loads and validates `manifest.xrc1` from `folder`.
pub fn read_manifest(folder: &Path) -> Result<Manifest, FormatError> {
    let bytes = std::fs::read(folder.join(MANIFEST_FILE))?;
    decode_manifest(&bytes)
}

/// Loads and verifies `programs/<hash>.cdxil` against its manifest entry.
pub fn read_program(folder: &Path, entry: &ProgramEntry) -> Result<Vec<u8>, FormatError> {
    let path = folder.join("programs").join(format!("{}.cdxil", entry.hash));
    let bytes = std::fs::read(path)?;
    if bytes.len() as u64 != entry.container_len {
        return Err(FormatError::ProgramMismatch {
            hash: entry.hash.clone(),
            why: "byte length disagrees with manifest",
        });
    }
    if blake3::hash(&bytes).as_bytes() != &entry.full_hash {
        return Err(FormatError::ProgramMismatch {
            hash: entry.hash.clone(),
            why: "BLAKE3 digest disagrees with manifest",
        });
    }
    Ok(bytes)
}

/// Loads and verifies `blobs/<hex>.bin` against its expected BLAKE3 digest.
pub fn read_blob(folder: &Path, digest: &[u8; 32]) -> Result<Vec<u8>, FormatError> {
    let hex = hex32(digest);
    let path = folder.join("blobs").join(format!("{hex}.bin"));
    let bytes = std::fs::read(path)?;
    if blake3::hash(&bytes).as_bytes() != digest {
        return Err(FormatError::BlobMismatch { hash: hex });
    }
    Ok(bytes)
}

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Self { buf: Vec::with_capacity(4096) }
    }
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.bytes(s.as_bytes());
    }
    fn opt_hash(&mut self, h: Option<[u8; 32]>) {
        match h {
            Some(digest) => {
                self.u8(1);
                self.bytes(&digest);
            }
            None => self.u8(0),
        }
    }
}

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self { src, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.src.len().saturating_sub(self.pos)
    }
    fn take(&mut self, n: usize, field: &'static str) -> Result<&'a [u8], FormatError> {
        let end = self.pos.checked_add(n).ok_or(FormatError::Truncated(field))?;
        if end > self.src.len() {
            return Err(FormatError::Truncated(field));
        }
        let slice = &self.src[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn fixed<const N: usize>(&mut self, field: &'static str) -> Result<[u8; N], FormatError> {
        let s = self.take(N, field)?;
        Ok(s.try_into().unwrap())
    }
    fn u8(&mut self, field: &'static str) -> Result<u8, FormatError> {
        Ok(self.take(1, field)?[0])
    }
    fn bool(&mut self, field: &'static str) -> Result<bool, FormatError> {
        match self.u8(field)? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(FormatError::InvalidTag(field, other)),
        }
    }
    fn u16(&mut self, field: &'static str) -> Result<u16, FormatError> {
        Ok(u16::from_le_bytes(self.fixed::<2>(field)?))
    }
    fn u32(&mut self, field: &'static str) -> Result<u32, FormatError> {
        Ok(u32::from_le_bytes(self.fixed::<4>(field)?))
    }
    fn u64(&mut self, field: &'static str) -> Result<u64, FormatError> {
        Ok(u64::from_le_bytes(self.fixed::<8>(field)?))
    }
    fn f32(&mut self, field: &'static str) -> Result<f32, FormatError> {
        Ok(f32::from_bits(self.u32(field)?))
    }
    fn count(&mut self, field: &'static str, max: u32) -> Result<usize, FormatError> {
        let n = self.u32(field)?;
        if n > max {
            return Err(FormatError::CountTooLarge(field, n));
        }
        Ok(n as usize)
    }
    fn str(&mut self, field: &'static str) -> Result<String, FormatError> {
        let len = self.count(field, 4096)?;
        let raw = self.take(len, field)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| FormatError::InvalidUtf8)
    }
    fn hash(&mut self, field: &'static str) -> Result<[u8; 32], FormatError> {
        self.fixed::<32>(field)
    }
    fn opt_hash(&mut self, field: &'static str) -> Result<Option<[u8; 32]>, FormatError> {
        match self.u8(field)? {
            0 => Ok(None),
            1 => Ok(Some(self.hash(field)?)),
            other => Err(FormatError::InvalidTag(field, other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest() -> Manifest {
        let h1 = *blake3::hash(b"prog1").as_bytes();
        let b1 = *blake3::hash(b"cbv-data").as_bytes();
        let b2 = *blake3::hash(b"buf-in").as_bytes();
        let b3 = *blake3::hash(b"buf-out").as_bytes();
        let b4 = *blake3::hash(b"tex-in").as_bytes();
        let b5 = *blake3::hash(b"tex-out").as_bytes();
        Manifest {
            frame: 4321,
            flags: 0,
            programs: vec![ProgramEntry {
                hash: "0123456789abcdef".to_owned(),
                full_hash: h1,
                container_len: 5,
                replaced: false,
            }],
            dispatches: vec![DispatchRecord {
                dispatch_id: 0,
                program_idx: 0,
                groups: [16, 8, 1],
                submission: 77,
                list_id: 9,
                flags: FLAG_SPLIT_PARTS,
                root_constants: vec![RootConstants {
                    slot: 0,
                    dwords: vec![1, 2, 3, 4],
                }],
                root_cbvs: vec![RootBuffer {
                    slot: 1,
                    bias: 0,
                    byte_len: 8,
                    pre_blob: Some(b1),
                    post_blob: None,
                }],
                root_srvs: vec![RootBuffer {
                    slot: 2,
                    bias: 4,
                    byte_len: 6,
                    pre_blob: Some(b2),
                    post_blob: None,
                }],
                root_uavs: vec![RootBuffer {
                    slot: 3,
                    bias: 0,
                    byte_len: 7,
                    pre_blob: Some(b2),
                    post_blob: Some(b3),
                }],
                table_entries: vec![
                    TableEntry {
                        table_slot: 4,
                        entry_index: 0,
                        kind: TableEntryKind::Null,
                    },
                    TableEntry {
                        table_slot: 4,
                        entry_index: 1,
                        kind: TableEntryKind::Cbv {
                            byte_len: 8,
                            pre_blob: Some(b1),
                        },
                    },
                    TableEntry {
                        table_slot: 4,
                        entry_index: 2,
                        kind: TableEntryKind::BufferSrv(BufferViewData {
                            resource_key: 100,
                            format: 0,
                            raw: true,
                            stride_word: 16,
                            shift: 4,
                            first_element: 0,
                            num_elements: 16,
                            byte_len: 64,
                            pre_blob: Some(b2),
                            post_blob: None,
                        }),
                    },
                    TableEntry {
                        table_slot: 4,
                        entry_index: 3,
                        kind: TableEntryKind::BufferUav(BufferViewData {
                            resource_key: 101,
                            format: 42,
                            raw: false,
                            stride_word: 4,
                            shift: 0,
                            first_element: 0,
                            num_elements: 16,
                            byte_len: 64,
                            pre_blob: Some(b2),
                            post_blob: Some(b3),
                        }),
                    },
                    TableEntry {
                        table_slot: 4,
                        entry_index: 4,
                        kind: TableEntryKind::TextureSrv(TextureViewData {
                            resource_key: 200,
                            dimension: 3,
                            width: 16,
                            height: 16,
                            depth_or_array: 1,
                            mip_levels: 1,
                            resource_format: 28,
                            view_desc_words: [28, 4, 5768, 0, 1, 0, 0, 0, 0, 0],
                            pre_subresources: vec![SubresourceData {
                                subresource: 0,
                                width: 16,
                                height: 16,
                                depth: 1,
                                row_bytes: 64,
                                num_rows: 16,
                                footprint_format: 28,
                                blob: b4,
                            }],
                            post_subresources: Vec::new(),
                        }),
                    },
                    TableEntry {
                        table_slot: 4,
                        entry_index: 5,
                        kind: TableEntryKind::TextureUav(TextureViewData {
                            resource_key: 201,
                            dimension: 3,
                            width: 8,
                            height: 8,
                            depth_or_array: 1,
                            mip_levels: 1,
                            resource_format: 28,
                            view_desc_words: [28, 4, 0, 0, 0, 0, 0, 0, 0, 0],
                            pre_subresources: vec![SubresourceData {
                                subresource: 0,
                                width: 8,
                                height: 8,
                                depth: 1,
                                row_bytes: 32,
                                num_rows: 8,
                                footprint_format: 28,
                                blob: b4,
                            }],
                            post_subresources: vec![SubresourceData {
                                subresource: 0,
                                width: 8,
                                height: 8,
                                depth: 1,
                                row_bytes: 32,
                                num_rows: 8,
                                footprint_format: 28,
                                blob: b5,
                            }],
                        }),
                    },
                    TableEntry {
                        table_slot: 5,
                        entry_index: 0,
                        kind: TableEntryKind::Sampler(SamplerData {
                            filter: 21,
                            address: [3, 3, 3],
                            mip_lod_bias: -0.5,
                            max_anisotropy: 1,
                            comparison_func: 1,
                            border_color: [0.0, 0.0, 0.0, 1.0],
                            min_lod: 0.0,
                            max_lod: 16.0,
                        }),
                    },
                ],
            }],
        }
    }

    #[test]
    fn manifest_round_trip_preserves_every_field() {
        let orig = sample_manifest();
        let encoded = encode_manifest(&orig);
        let decoded = decode_manifest(&encoded).expect("valid manifest decodes");
        assert_eq!(decoded, orig);
    }

    #[test]
    fn refuses_wrong_magic_and_wrong_version() {
        let orig = sample_manifest();
        let encoded = encode_manifest(&orig);

        let mut bad_magic = encoded.clone();
        bad_magic[0..4].copy_from_slice(b"NOPE");
        assert!(matches!(
            decode_manifest(&bad_magic),
            Err(FormatError::BadMagic(_))
        ));

        for wrong_ver in [0u32, 2, 99] {
            let mut bad_ver = encoded.clone();
            bad_ver[4..8].copy_from_slice(&wrong_ver.to_le_bytes());
            assert!(
                matches!(
                    decode_manifest(&bad_ver),
                    Err(FormatError::UnsupportedVersion(v)) if v == wrong_ver
                ),
                "version {wrong_ver} must be refused"
            );
        }
    }

    #[test]
    fn refuses_truncated_corrupted_and_trailing_files() {
        let orig = sample_manifest();
        let encoded = encode_manifest(&orig);

        // Truncated at every prefix length must fail cleanly.
        for cut in [0, 3, 7, 8, 16, encoded.len() / 2, encoded.len() - 33, encoded.len() - 1] {
            assert!(
                decode_manifest(&encoded[..cut]).is_err(),
                "truncated slice of len {cut} must fail"
            );
        }

        // Single bit flip in payload fails BLAKE3 checksum.
        let mut flipped = encoded.clone();
        flipped[20] ^= 0x01;
        assert!(matches!(
            decode_manifest(&flipped),
            Err(FormatError::BadChecksum)
        ));

        // Trailing bytes (even with recomputed checksum) fail TrailingBytes / BadTrailerMagic.
        let mut with_tail = encoded[..encoded.len() - 32].to_vec();
        with_tail.extend_from_slice(&[0u8; 4]);
        let digest = blake3::hash(&with_tail);
        with_tail.extend_from_slice(digest.as_bytes());
        assert!(decode_manifest(&with_tail).is_err());
    }

    #[test]
    fn strip_row_pitch_removes_padding_cleanly() {
        let mut padded = vec![0xAAu8; 256 * 2];
        padded[0..4].copy_from_slice(&[1, 2, 3, 4]);
        padded[256..260].copy_from_slice(&[5, 6, 7, 8]);
        let packed = strip_row_pitch(&padded, 256, 4, 2, 1);
        assert_eq!(packed, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
