//! `native.pack`: the finished PC programs of the whole game in one file.
//!
//! The file, all numbers little endian: `XNATIVE2`, the number of programs (u32), nought (u32); for each program 56 bytes, by rising key:
//! hash (u64), stage (u8, the order of [`Stage`]), form (u8), nought (u16), length of the code (u32), place in the file (u64), the first 24
//! bytes of the BLAKE3 of what lies there, length of the binding data (u32), nought (u32); then for each its binding data and its code, a
//! DXIL container.
//!
//! It is mapped, not read: 800 MB of which a place of the game needs a few dozen, and the driver takes the code from where it lies.
//! A program's binding data is read when it is first asked for and kept.
//!
//! Of the forms three are of use here. [`USUAL`] is the program as it is. [`JOINED`] is one half of a pair of a mesh and a pixel program
//! whose values between them would not fit a mesh program's output if the mesh program handed on all it can: there the usual mesh program
//! hands on its positions alone (what the depth passes want), and the joined one the values the pixel program reads. A joined program
//! reads the same bindings as its usual form, so the file has none beside it. [`super::joined`] says which are whose. [`PLAIN`] is the program
//! once more, made another way, for a driver that refuses its usual form; it, too, reads the same bindings. The pack of an NVIDIA card has four more,
//! which [`super::nvidia`] asks for: two of them whole programs, with bindings of their own.
//!
//! A file can come to harm on a disk with its length, its name and its list as they were: one had nothing but noughts behind two thirds of its
//! list, and the picture was black. So where a program does not read, or the card refuses it, its digest is looked at, and a word beside the
//! file ([`DAMAGED`]) has `xiaohu-native.exe` make it anew.
use std::cmp::Ordering;
use std::fs::File;
use std::ops::Deref;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, PrefetchVirtualMemory, UnmapViewOfFile,
    WIN32_MEMORY_RANGE_ENTRY,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::bindings::Bindings;
use super::desc::Stage;

const TAG: &[u8; 8] = b"XNATIVE2";
const HEAD: usize = 16;
const ENTRY: usize = 56;
const STAGES: [Stage; 5] = [Stage::Quad, Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh];

/// A program as it is.
pub(super) const USUAL: u8 = 0;
/// One half of a mesh and pixel pair joined with each other.
const JOINED: u8 = 2;
/// A program for a driver that refuses its usual form.
pub(super) const PLAIN: u8 = 3;
/// The forms for NVIDIA's cards: half of a pair with 16-bit values two in a number, its code alone; one of ours, whole; ours for a pair, the code alone;
/// ours in its wide build, whole; the wide build of ours for a pair, the code alone.
pub(super) const PACKED: u8 = 4;
pub(super) const OWN: u8 = 5;
pub(super) const OWN_PAIR: u8 = 6;
pub(super) const WIDE: u8 = 7;
pub(super) const OWN_PAIR_WIDE: u8 = 8;
/// So much more for the four of ours in the builds that ask us for something (9 to 12).
pub(super) const ASKS: u8 = 4;

/// The end of the name of the file beside a pack that came to harm (`apps/start`'s `making.rs` looks for it).
const DAMAGED: &str = "damaged";

/// The file in memory, for as long as anything of it is in use.
struct Map {
    at: *const u8,
    len: usize,
    /// Part of this program, not a file.
    ours: bool,
}
// SAFETY: a read-only view of a file, unmapped by the last owner.
unsafe impl Send for Map {}
// SAFETY: as above, nobody writes it.
unsafe impl Sync for Map {}

impl Map {
    fn of(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
        // (An empty file cannot be mapped.)
        if len < HEAD as u64 {
            return Err(format!("{}: {len} bytes are no pack of programs", path.display()));
        }
        // SAFETY: a read-only mapping of the whole open file. The view keeps the mapping and the file alive by itself, so both handles
        // may go. Opened as `File` opens it, others may still replace the file by renaming another over it, but not shorten it while it
        // is mapped.
        let at = unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, 0, 0, None).map_err(|e| format!("{}: {e}", path.display()))?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let why = windows::core::Error::from_thread();
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return Err(format!("{}: {why}", path.display()));
            }
            view.Value
        };
        Ok(Self { at: at.cast::<u8>(), len: len as usize, ours: false })
    }

    fn ours(code: &'static [u8]) -> Self {
        Self { at: code.as_ptr(), len: code.len(), ours: true }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the view is `len` bytes and lives as long as this.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        if self.ours {
            return;
        }
        // SAFETY: the view made in `of`, unmapped once.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() });
        }
    }
}

struct Entry {
    hash: u64,
    stage: Stage,
    form: u8,
    at: usize,
    bindings: usize,
    code: usize,
    /// The digest of both.
    mark: [u8; 24],
    read: OnceLock<Result<Arc<Bindings>, String>>,
}

impl Entry {
    fn key(&self) -> (u64, Stage, u8) {
        (self.hash, self.stage, self.form)
    }
}

/// The code of a program: a DXIL container in the mapped file.
#[derive(Clone)]
pub struct Code {
    map: Arc<Map>,
    at: usize,
    len: usize,
}

impl Deref for Code {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.map.bytes()[self.at..self.at + self.len]
    }
}

/// A finished program.
#[derive(Clone)]
pub struct Program {
    pub code: Code,
    pub bindings: Arc<Bindings>,
}

pub struct Pack {
    map: Arc<Map>,
    /// The programs of the two forms, by rising key.
    programs: Vec<Entry>,
    /// See [`Self::with_others`].
    others: Option<PathBuf>,
    /// See [`Self::with_raw`].
    raw: Option<Box<Pack>>,
    /// See [`Self::with_rr`].
    rr: Option<Box<Pack>>,
    /// See [`Self::with_more`].
    more: Option<Box<Pack>>,
    /// It is such a pack of raw forms.
    is_raw: bool,
    file: PathBuf,
    /// It came to harm, and the word is beside it.
    damaged: AtomicBool,
}

/// What program `hash` is called in its raw form. (Its own inverse.)
pub(super) fn raw_of(hash: u64) -> u64 {
    hash ^ 0x7261_775f_7261_7973
}

impl Pack {
    /// Has Windows read all of the file, in order, while others go on. For whoever is about to look into every program: one by one, a hard disk
    /// takes ten times as long.
    pub fn read_ahead(&self) {
        let map = self.map.clone();
        let read = move || {
            let all = WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: map.at.cast_mut().cast(), NumberOfBytes: map.len };
            // SAFETY: the view is there as long as this.
            if let Err(e) = unsafe { PrefetchVirtualMemory(GetCurrentProcess(), &[all], 0) } {
                tracing::debug!("the programs are read as they are needed: {e}");
            }
        };
        let _ = std::thread::Builder::new().name("pc-pack".into()).spawn(read);
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let map = Map::of(path)?;
        let programs = index(map.bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { map: Arc::new(map), programs, others: None, raw: None, rr: None, more: None, is_raw: false, file: path.to_owned(), damaged: AtomicBool::new(false) })
    }

    /// With the programs of `file` that come out otherwise with Ray Reconstruction (`render.rr.pack`, `XIAOHU_NATIVE_RR_PACK=1`), which stand before
    /// this pack's own of the same hash: `xiaohu-native.exe` makes them for players who ask for them. Without the file it is this pack.
    pub(crate) fn with_rr(self, file: &Path) -> Self {
        if !file.is_file() {
            return self;
        }
        match Self::open(file) {
            Ok(rr) => {
                tracing::info!("PC renderer: {} programs of Ray Reconstruction stand before the pack's (render.rr.pack)", rr.programs.len());
                Self { rr: Some(Box::new(Self { is_raw: true, ..rr })), ..self }
            }
            Err(why) => {
                tracing::warn!("PC renderer: no programs of Ray Reconstruction: {why}");
                self
            }
        }
    }

    /// With the programs of `file` as the raw forms of its own ([`raw_of`]), if it is there: `xiaohu-native.exe` makes one for players who want raw
    /// reflections. Without them it is the same pack.
    pub(crate) fn with_raw(self, file: &Path) -> Self {
        if !file.is_file() {
            return self;
        }
        match Self::open(file) {
            Ok(raw) => Self { raw: Some(Box::new(Self { is_raw: true, ..raw })), ..self },
            Err(why) => {
                tracing::warn!("PC renderer: no raw reflections: {why}");
                self
            }
        }
    }

    /// With the programs of `file` behind its own, if it is there: those the game's files do not have, as mods bring them. ([`super::met`] writes down what
    /// the engine asks for in vain, and the next start of `xiaohu-native.exe` makes a pack of that.)
    pub(crate) fn with_more(self, file: &Path) -> Self {
        if !file.is_file() {
            return self;
        }
        match Self::open(file) {
            Ok(more) => {
                tracing::info!("PC renderer: {} programs the game's own files do not have (a mod's, as a rule)", more.programs().count());
                Self { more: Some(Box::new(more)), ..self }
            }
            Err(why) => {
                tracing::warn!("PC renderer: programs of mods are left out: {why}");
                self
            }
        }
    }

    /// The other pack, where this one does not have the program.
    fn behind(&self, key: (u64, Stage, u8)) -> Option<&Self> {
        self.more.as_deref().filter(|more| self.entry(key).is_none() && more.entry(key).is_some())
    }

    /// Whether program `hash` of `stage` has a raw form.
    pub(super) fn has_raw(&self, hash: u64, stage: Stage) -> bool {
        self.raw.as_ref().is_some_and(|raw| raw.has(hash, stage))
    }

    /// Whether any has.
    pub(crate) fn any_raw(&self) -> bool {
        self.raw.as_ref().is_some_and(|raw| !raw.programs.is_empty())
    }

    /// Programs of a folder run in the place of the pack's, for tests: the code of `<hash>.<stage>.dxil`, with the bindings of the one it
    /// stands in for.
    pub(crate) fn with_others(self, folder: Option<PathBuf>) -> Self {
        Self { others: folder, ..self }
    }

    fn other(&self, hash: u64, stage: Stage) -> Option<Code> {
        let file = self.others.as_ref()?.join(format!("{hash:016x}.{}.dxil", name(stage).replace(' ', "-")));
        let map = Map::of(&file).ok()?;
        tracing::warn!(file = %file.display(), "PC renderer: a program of a folder runs in the place of the pack's");
        Some(Code { at: 0, len: map.len, map: Arc::new(map) })
    }

    /// Whether it has a finished program `hash` of `stage`.
    pub(super) fn has(&self, hash: u64, stage: Stage) -> bool {
        self.entry((hash, stage, USUAL)).is_some() || self.behind((hash, stage, USUAL)).is_some()
    }

    fn entry(&self, key: (u64, Stage, u8)) -> Option<&Entry> {
        self.programs.binary_search_by(|e| e.key().cmp(&key)).ok().map(|i| &self.programs[i])
    }

    /// Program `hash` of `stage`; none where the pack does not have it or its binding data does not read ([`Self::program`] says which).
    pub fn find(&self, hash: u64, stage: Stage) -> Option<Program> {
        self.program(hash, stage).ok()
    }

    /// [`Self::find`] with the reason.
    pub fn program(&self, hash: u64, stage: Stage) -> Result<Program, String> {
        if let Some(raw) = self.raw.as_ref().filter(|raw| raw.has(raw_of(hash), stage)) {
            return raw.program(raw_of(hash), stage);
        }
        // (The same hash, of the small pack that stands before this one: a pack of its own, so no key of the usual one can be taken for it.)
        if let Some(rr) = self.rr.as_ref().filter(|rr| rr.has(hash, stage)) {
            return rr.program(hash, stage);
        }
        if let Some(more) = self.behind((hash, stage, USUAL)) {
            return more.program(hash, stage);
        }
        let entry = self.entry((hash, stage, USUAL)).ok_or_else(|| format!("no finished {} program {hash:016x} in the pack", name(stage)))?;
        let bindings = self.bindings(entry)?;
        let code = self.other(hash, stage).unwrap_or_else(|| {
            let code = self.code(entry);
            // (The newer ones are all of the usual form: in the place of a raw one it would be as if nobody had asked for that.)
            match super::renewed::of(hash, stage, &code).filter(|_| !self.is_raw) {
                Some(newer) => Code { map: Arc::new(Map::ours(newer)), at: 0, len: newer.len() },
                None => code,
            }
        });
        Ok(Program { code, bindings })
    }

    /// What the program of `entry` reads.
    fn bindings(&self, entry: &Entry) -> Result<Arc<Bindings>, String> {
        let (hash, stage) = (entry.hash, entry.stage);
        let bindings = entry.read.get_or_init(|| {
            let read = Bindings::read(&self.map.bytes()[entry.at..entry.at + entry.bindings])?;
            let of = if stage == Stage::Quad { Stage::Pixel } else { stage };
            if read.stage == of { Ok(Arc::new(read)) } else { Err(format!("its binding data is that of a {} program", name(read.stage))) }
        });
        if bindings.is_err() {
            self.look(entry);
        }
        bindings.clone().map_err(|e| format!("{} program {hash:016x}: {e}", name(stage)))
    }

    /// Program `hash` in a whole form beside the usual one ([`OWN`], [`WIDE`]), if the pack has that and nobody put another in the program's place.
    pub(super) fn beside(&self, hash: u64, stage: Stage, form: u8) -> Option<Result<Program, String>> {
        let entry = self.entry((hash, stage, form)).filter(|_| self.other(hash, stage).is_none())?;
        Some(self.bindings(entry).map(|bindings| Program { code: self.code(entry), bindings }))
    }

    /// What stands beside the code alone of a [`PACKED`] or [`OWN_PAIR`] form in the place of binding data: a digest of the values the two programs of a
    /// pair have between them on the console, which say how the words are laid out. Empty: a form of another kind.
    pub(super) fn layout(&self, hash: u64, stage: Stage, form: u8) -> Option<&[u8]> {
        self.entry((hash, stage, form)).map(|e| &self.map.bytes()[e.at..e.at + e.bindings])
    }

    /// The code alone of such a form ([`PACKED`], [`OWN_PAIR`]).
    pub(super) fn code_beside(&self, hash: u64, stage: Stage, form: u8) -> Option<Code> {
        self.entry((hash, stage, form)).filter(|_| self.other(hash, stage).is_none()).map(|e| self.code(e))
    }

    /// The pack's own code of program `hash`, where `ours` is the newer one that runs in its place.
    pub(super) fn own(&self, hash: u64, stage: Stage, ours: &[u8]) -> Option<Code> {
        let code = self.code(self.entry((hash, stage, USUAL))?);
        (super::renewed::of(hash, stage, &code)? == ours && *code != *ours).then_some(code)
    }

    /// The usual code of program `hash`, where `ours` is the one that stands in its place ([`OWN`]) and both bind the same: it runs with the same root
    /// signature.
    pub(super) fn usual_instead(&self, hash: u64, stage: Stage, ours: &[u8]) -> Option<Code> {
        let [own, usual] = [self.entry((hash, stage, OWN))?, self.entry((hash, stage, USUAL))?];
        let binds = |e: &Entry| &self.map.bytes()[e.at..e.at + e.bindings];
        (*self.code(own) == *ours && binds(own) == binds(usual)).then(|| self.code(usual))
    }

    /// The code of a joined program: of `stage` `Mesh` under a key of [`super::joined`], of `Pixel` or `Quad` under the program's hash.
    /// What it reads stands with the usual form.
    pub fn joined(&self, key: u64, stage: Stage) -> Option<Code> {
        let of = self.behind((key, stage, JOINED)).unwrap_or(self);
        of.entry((key, stage, JOINED)).map(|e| of.code(e))
    }

    /// The code of program `hash` for a driver that refuses its usual form.
    pub(super) fn plain(&self, hash: u64, stage: Stage) -> Option<Code> {
        let of = self.behind((hash, stage, PLAIN)).unwrap_or(self);
        of.entry((hash, stage, PLAIN)).map(|e| of.code(e))
    }

    /// Whether what lies in the file for `entry`, of which something is wrong, is what was written there; if it is not, the word goes beside
    /// the file.
    fn look(&self, entry: &Entry) {
        if self.damaged.load(Relaxed) || self.is_as_written(entry) || self.damaged.swap(true, Relaxed) {
            return;
        }
        let what = format!("{} program {:016x}", name(entry.stage), entry.hash);
        let beside = PathBuf::from(format!("{}.{DAMAGED}", self.file.display()));
        match std::fs::write(&beside, &what) {
            Ok(()) => tracing::warn!("PC renderer: {} came to harm on the disk ({what} is not what was written); the next start makes it anew", self.file.display()),
            Err(why) => tracing::warn!("PC renderer: {} came to harm on the disk ({what} is not what was written): delete it, and the next start makes it anew ({why})", self.file.display()),
        }
    }

    fn is_as_written(&self, entry: &Entry) -> bool {
        blake3::hash(&self.map.bytes()[entry.at..entry.at + entry.bindings + entry.code]).as_bytes()[..24] == entry.mark
    }

    /// Whether `code` is out of the file and not what was written there: then a refusal says nothing of the program. (Its name would not tell: a container
    /// has the sum of its bytes in front, and that may be as it was.)
    pub(super) fn came_to_harm(&self, code: &Code) -> bool {
        let mut packs = [Some(self), self.raw.as_deref(), self.rr.as_deref(), self.more.as_deref()].into_iter().flatten().filter(|pack| Arc::ptr_eq(&pack.map, &code.map));
        packs.any(|pack| pack.programs.iter().any(|e| e.at + e.bindings == code.at && e.code == code.len && !pack.is_as_written(e)))
    }

    /// [`Self::look`] for a code the card refuses. (One that is not out of the file has nothing to do with it.)
    pub(super) fn look_at(&self, code: &Code) {
        for pack in [Some(self), self.raw.as_deref(), self.rr.as_deref(), self.more.as_deref()].into_iter().flatten().filter(|pack| Arc::ptr_eq(&pack.map, &code.map) && !pack.damaged.load(Relaxed)) {
            pack.programs.iter().filter(|e| e.at + e.bindings == code.at && e.code == code.len).for_each(|e| pack.look(e));
        }
    }

    fn code(&self, entry: &Entry) -> Code {
        Code { map: self.map.clone(), at: entry.at + entry.bindings, len: entry.code }
    }

    /// The keys of its joined programs of `stage`, rising.
    #[cfg(test)]
    pub(crate) fn joined_keys(&self, stage: Stage) -> impl Iterator<Item = u64> + '_ {
        self.programs.iter().filter(move |e| e.form == JOINED && e.stage == stage).map(|e| e.hash)
    }

    /// The programs it has as they are.
    pub fn programs(&self) -> impl Iterator<Item = (u64, Stage)> + '_ {
        let more = self.more.iter().flat_map(|more| &more.programs).filter(|e| self.entry(e.key()).is_none());
        self.programs.iter().chain(more).filter(|e| e.form == USUAL).map(|e| (e.hash, e.stage))
    }
}

/// The stage's name in a message.
pub(super) fn name(stage: Stage) -> &'static str {
    match stage {
        Stage::Quad => "quad mask pixel",
        Stage::Vertex => "vertex",
        Stage::Pixel => "pixel",
        Stage::Compute => "compute",
        Stage::Mesh => "mesh",
    }
}

/// The entries of the forms we use, sorted, every one inside the file and every code a container of its length.
fn index(file: &[u8]) -> Result<Vec<Entry>, String> {
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"));
    let u64_at = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("eight bytes"));
    if file.len() < HEAD || !file.starts_with(TAG) {
        return Err("not a pack of programs".to_owned());
    }
    let count = u32_at(8) as usize;
    let data = HEAD + count * ENTRY;
    if data > file.len() {
        return Err(format!("a list of {count} programs in {} bytes", file.len()));
    }
    let mut out = Vec::with_capacity(count);
    for e in (HEAD..data).step_by(ENTRY) {
        let (hash, stage, form) = (u64_at(e), file[e + 8], file[e + 9]);
        let (code, at, bindings) = (u32_at(e + 12) as usize, u64_at(e + 16), u32_at(e + 48) as usize);
        let end = at.checked_add((bindings + code) as u64);
        if at < data as u64 || end.is_none_or(|end| end > file.len() as u64) {
            return Err(format!("program {hash:016x} lies outside the file"));
        }
        let Some(&stage) = STAGES.get(usize::from(stage)) else {
            return Err(format!("program {hash:016x} of stage number {stage}"));
        };
        if [USUAL, JOINED, PLAIN].contains(&form) || (PACKED..=OWN_PAIR_WIDE + ASKS).contains(&form) {
            let mark = *file[e + 24..].first_chunk().expect("inside a row");
            out.push(Entry { hash, stage, form, at: at as usize, bindings, code, mark, read: OnceLock::new() });
        }
    }
    // (Written in this order; what a search depends on is not taken on trust.)
    out.sort_by_key(Entry::key);
    match out.windows(2).find(|p| p[0].key().cmp(&p[1].key()) == Ordering::Equal) {
        Some(twice) => Err(format!("program {:016x} stands in it twice", twice[0].hash)),
        None => Ok(out),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::bindings::tests::{COMPUTE, Data, MESH, PIXEL, VERTEX};
    use super::*;

    /// The pack of this PC, for the tests that go through all of it (another one: `XIAOHU_NATIVE_TEST_PACK=<file>`).
    pub(crate) fn real() -> PathBuf {
        std::env::var_os("XIAOHU_NATIVE_TEST_PACK").map_or_else(|| PathBuf::from(r"WORK\xiaohu-native\bin-htest\shader-replace\native.pack"), PathBuf::from)
    }

    /// A pack to write: hash, stage, form, binding data, code.
    pub(crate) fn written(programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut at = (HEAD + ENTRY * programs.len()) as u64;
        let mut out = TAG.to_vec();
        out.extend((programs.len() as u32).to_le_bytes());
        out.extend([0; 4]);
        for (hash, stage, form, bindings, code) in programs {
            out.extend(hash.to_le_bytes());
            out.extend([*stage, *form, 0, 0]);
            out.extend((code.len() as u32).to_le_bytes());
            out.extend(at.to_le_bytes());
            out.extend(&blake3::hash(&[&bindings[..], code].concat()).as_bytes()[..24]);
            out.extend((bindings.len() as u32).to_le_bytes());
            out.extend([0; 4]);
            at += (bindings.len() + code.len()) as u64;
        }
        for (.., bindings, code) in programs {
            out.extend(bindings);
            out.extend(code);
        }
        out
    }

    /// A pack of these programs from a file of its own.
    pub(crate) fn pack(name: &str, programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Pack {
        let dir = std::env::temp_dir().join("xiaohu_native_pc_render_test");
        std::fs::create_dir_all(&dir).unwrap();
        // (Tests side by side may ask for the same name, and a file that is mapped cannot be written.)
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = dir.join(format!("{name}-{}-{}.pack", std::process::id(), MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::write(&path, written(programs)).unwrap();
        let pack = Pack::open(&path).unwrap();
        // (Mapped, it may not go. It is a small one.)
        let _ = std::fs::remove_file(&path);
        pack
    }

    #[test]
    fn a_program_is_found_by_hash_and_stage_with_its_bindings() {
        let pixel = Data::of(PIXEL).with_words(3).written();
        let pack = pack(
            "found",
            &[
                (7, 0, 0, Data::of(PIXEL).with_words(6).written(), b"the quad one".to_vec()),
                (7, 2, 0, pixel, b"the pixel one".to_vec()),
                (7, 2, 1, vec![1], b"another form".to_vec()),
                (7, 2, 2, vec![], b"joined".to_vec()),
                (7, 2, 3, vec![], b"plain".to_vec()),
                (3, 4, 0, Data::of(MESH).written(), b"a mesh".to_vec()),
                (4, 1, 0, Data::of(PIXEL).written(), b"says pixel".to_vec()),
                (5, 1, 0, b"VSH5 and nonsense".to_vec(), b"x".to_vec()),
            ],
        );
        let found = pack.find(7, Stage::Pixel).unwrap();
        assert_eq!((&found.code[..], found.bindings.word_count()), (&b"the pixel one"[..], 4));
        assert_eq!(pack.find(7, Stage::Quad).unwrap().bindings.word_count(), 8);
        assert_eq!(&pack.find(3, Stage::Mesh).unwrap().code[..], b"a mesh");
        assert_eq!(&pack.joined(7, Stage::Pixel).unwrap()[..], b"joined");
        assert_eq!(&pack.plain(7, Stage::Pixel).unwrap()[..], b"plain");
        assert!(pack.joined(3, Stage::Mesh).is_none() && pack.plain(3, Stage::Mesh).is_none() && pack.find(3, Stage::Vertex).is_none());
        assert_eq!(pack.program(3, Stage::Vertex).err().unwrap(), "no finished vertex program 0000000000000003 in the pack");
        assert!(pack.program(4, Stage::Vertex).err().unwrap().contains("that of a pixel program"));
        assert!(pack.program(5, Stage::Vertex).err().unwrap().contains("digest"));
        assert_eq!(pack.programs().count(), 5);
        // Read once, the binding data is the same one for everybody; the code outlives the pack.
        assert!(Arc::ptr_eq(&found.bindings, &pack.find(7, Stage::Pixel).unwrap().bindings));
        drop(pack);
        assert_eq!(&found.code[..], b"the pixel one");
    }

    #[test]
    fn programs_of_mods_stand_behind_the_games_own() {
        let words = |n| Data::of(PIXEL).with_words(n).written();
        let dir = std::env::temp_dir().join(format!("xiaohu_native_pc_render_more_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("render.more.pack");
        let own = || pack("own", &[(1, 2, 0, words(3), b"the game's".to_vec()), (1, 2, 3, vec![], b"plain".to_vec())]);
        // (Without the file it is the same pack.)
        assert!(own().with_more(&file).program(2, Stage::Pixel).is_err());
        std::fs::write(&file, written(&[(1, 2, 0, words(5), b"another".to_vec()), (2, 2, 0, words(6), b"a mod's".to_vec()), (2, 2, 2, vec![], b"half".to_vec()), (2, 2, 3, vec![], b"its plain".to_vec())])).unwrap();
        let both = own().with_more(&file);
        let of = |hash| both.program(hash, Stage::Pixel).map(|p| (p.code.to_vec(), p.bindings.word_count()));
        assert_eq!((of(1), of(2)), (Ok((b"the game's".to_vec(), 4)), Ok((b"a mod's".to_vec(), 8))));
        assert_eq!([1, 2, 3].map(|hash| both.has(hash, Stage::Pixel)), [true, true, false]);
        assert_eq!(both.program(3, Stage::Pixel).err().unwrap(), "no finished pixel program 0000000000000003 in the pack");
        assert_eq!(both.programs().collect::<Vec<_>>(), [(1, Stage::Pixel), (2, Stage::Pixel)]);
        assert_eq!([1, 2].map(|hash| both.plain(hash, Stage::Pixel).unwrap().to_vec()), [b"plain".to_vec(), b"its plain".to_vec()]);
        assert_eq!(&both.joined(2, Stage::Pixel).unwrap()[..], b"half");
        // One that is no pack costs nobody the other.
        std::fs::write(dir.join("broken.pack"), b"nothing of the kind, but long enough").unwrap();
        assert!(own().with_more(&dir.join("broken.pack")).has(1, Stage::Pixel));
        drop(both);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_word_goes_beside_a_pack_that_came_to_harm() {
        let dir = std::env::temp_dir().join(format!("xiaohu_native_pc_render_damaged_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, word) = (dir.join("render.pack"), dir.join("render.pack.damaged"));
        let bindings = || Data::of(PIXEL).with_words(3).written();
        // (The third never read, whole as it is: the fault is in what made it, and another would be the same.)
        let good = written(&[(1, 2, 0, bindings(), b"one".to_vec()), (2, 2, 0, bindings(), b"two".to_vec()), (3, 2, 0, b"VSH5 and nonsense".to_vec(), b"three".to_vec())]);
        let at = |hash: u8| HEAD + 3 * ENTRY + usize::from(hash - 1) * (bindings().len() + 3);
        let opened = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = good.clone();
            change(&mut bytes);
            std::fs::write(&file, bytes).unwrap();
            Pack::open(&file).unwrap()
        };
        let pack = opened(&|_| {});
        let codes = [1, 2].map(|hash| pack.find(hash, Stage::Pixel).unwrap().code);
        codes.iter().for_each(|code| pack.look_at(code));
        assert!(pack.program(3, Stage::Pixel).is_err() && !word.exists());
        drop((codes, pack));
        // The binding data of the second is noughts.
        let pack = opened(&|bytes| bytes[at(2)..][..bindings().len()].fill(0));
        assert!(pack.program(1, Stage::Pixel).is_ok() && !word.exists());
        assert!(pack.program(2, Stage::Pixel).err().unwrap().contains("without its tag"));
        assert!(std::fs::read_to_string(&word).unwrap().contains("pixel program 0000000000000002"));
        std::fs::remove_file(&word).unwrap();
        drop(pack);
        // Its code is: only the card says so. A code from elsewhere says nothing of this file.
        let pack = opened(&|bytes| bytes[at(3) - 3..at(3)].fill(0));
        let of = |hash| pack.find(hash, Stage::Pixel).unwrap().code;
        assert!(!pack.came_to_harm(&of(1)) && pack.came_to_harm(&of(2)) && !pack.came_to_harm(&Code { map: Arc::new(Map::ours(b"two")), ..of(2) }));
        pack.look_at(&of(1));
        pack.look_at(&Code { map: Arc::new(Map::ours(b"two")), ..of(2) });
        assert!(!word.exists());
        pack.look_at(&of(2));
        assert!(word.exists());
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "reads all of this PC's pack (`XIAOHU_NATIVE_TEST_PACK=<file>`)"]
    fn every_program_of_this_pcs_pack_is_as_it_was_written() {
        let pack = Pack::open(&real()).unwrap();
        let whole = |e: &&Entry| blake3::hash(&pack.map.bytes()[e.at..e.at + e.bindings + e.code]).as_bytes()[..24] == e.mark;
        let n = pack.programs.iter().filter(whole).count();
        println!("{n} of {}", pack.programs.len());
        assert_eq!(n, pack.programs.len());
    }

    #[test]
    fn a_program_of_a_folder_runs_in_the_place_of_the_packs() {
        let folder = std::env::temp_dir().join(format!("xiaohu_native_pc_render_others_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let code = b"another program of the same bindings";
        std::fs::write(folder.join("0000000000000007.quad-mask-pixel.dxil"), code).unwrap();
        let words = |n| Data::of(PIXEL).with_words(n).written();
        let programs = [(7, 0, 0, words(6), b"the quad one".to_vec()), (7, 2, 0, words(3), b"the pixel one".to_vec())];
        let pack = pack("others", &programs).with_others(Some(folder.clone()));
        let quad = pack.find(7, Stage::Quad).unwrap();
        assert_eq!((&quad.code[..], quad.bindings.word_count()), (&code[..], 8));
        assert_eq!(&pack.find(7, Stage::Pixel).unwrap().code[..], b"the pixel one");
        drop((quad, pack));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_raw_form_stands_beside_the_usual_one() {
        const OF: u64 = 0x11;
        const ALONE: u64 = 0x22;
        let one = |hash: u64, code: &[u8]| (hash, 3u8, USUAL, Data::of(COMPUTE).written(), code.to_vec());
        let file = std::env::temp_dir().join(format!("xiaohu-native-raw-{}.pack", std::process::id()));
        std::fs::write(&file, written(&[one(OF, b"raw")])).unwrap();
        let both = pack("raw", &[one(OF, b"usual"), one(ALONE, b"alone")]).with_raw(&file);
        let code = |hash| both.program(hash, Stage::Compute).map(|p| p.code.to_vec());
        assert_eq!([code(OF), code(raw_of(OF)), code(ALONE)], [Ok(b"usual".to_vec()), Ok(b"raw".to_vec()), Ok(b"alone".to_vec())]);
        assert!(code(raw_of(ALONE)).is_err());
        assert!(both.any_raw() && both.has_raw(OF, Stage::Compute) && !both.has_raw(ALONE, Stage::Compute) && !both.has_raw(OF, Stage::Pixel));
        // (What is not there, or no pack, changes nothing.)
        assert!(!pack("raw-none", &[one(OF, b"usual")]).with_raw(Path::new(r"C:\there is no such pack")).any_raw());
        // (A mapped file cannot be written.)
        drop(both);
        std::fs::write(&file, [1; 64]).unwrap();
        assert!(!pack("raw-broken", &[one(OF, b"usual")]).with_raw(&file).any_raw());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_program_of_ray_reconstruction_stands_before_the_usual_one() {
        const OF: u64 = 0x11;
        const ALONE: u64 = 0x22;
        let one = |hash: u64, code: &[u8]| (hash, 2u8, USUAL, Data::of(PIXEL).written(), code.to_vec());
        let file = std::env::temp_dir().join(format!("xiaohu-native-rr-{}.pack", std::process::id()));
        std::fs::write(&file, written(&[one(OF, b"rr")])).unwrap();
        let both = pack("rr", &[one(OF, b"usual"), one(ALONE, b"alone")]).with_rr(&file);
        let code = |hash| both.program(hash, Stage::Pixel).map(|p| p.code.to_vec());
        // (The same hash, from the small pack: what is not there stays the pack's own.)
        assert_eq!([code(OF), code(ALONE)], [Ok(b"rr".to_vec()), Ok(b"alone".to_vec())]);
        assert!(code(0x33).is_err());
        // (It stands before a form of the pack's own too: another stage of the program is not touched.)
        let with_plain = pack("rr-plain", &[(OF, 2u8, USUAL, Data::of(PIXEL).written(), b"usual".to_vec()), (OF, 2u8, PLAIN, vec![], b"plain".to_vec())]).with_rr(&file);
        assert_eq!((with_plain.program(OF, Stage::Pixel).unwrap().code.to_vec(), with_plain.plain(OF, Stage::Pixel).unwrap().to_vec()), (b"rr".to_vec(), b"plain".to_vec()));
        drop((both, with_plain));
        // (A pack that is not there, or no pack, changes nothing.)
        assert_eq!(pack("rr-none", &[one(OF, b"usual")]).with_rr(Path::new(r"C:\there is no such pack")).program(OF, Stage::Pixel).unwrap().code.to_vec(), b"usual".to_vec());
        std::fs::write(&file, [1; 64]).unwrap();
        assert_eq!(pack("rr-broken", &[one(OF, b"usual")]).with_rr(&file).program(OF, Stage::Pixel).unwrap().code.to_vec(), b"usual".to_vec());
        let _ = std::fs::remove_file(&file);
    }

    /// The one program of ours that has a raw form is also one of those a newer usual form runs in the place of ([`super::super::renewed`]).
    #[test]
    fn a_newer_program_does_not_take_the_place_of_a_raw_form() {
        const HASH: u64 = 0xf0c9_1b4d_2578_f5bf;
        const NEWER: &[u8] = include_bytes!("../../shaders/programs/f0c91b4d2578f5bf.tabled.dxil");
        // (Another program that binds the same.)
        let other = |mark: u8| {
            let mut code = NEWER.to_vec();
            code[4..20].fill(mark);
            code
        };
        let one = |code: Vec<u8>| (HASH, 3u8, USUAL, Data::of(COMPUTE).written(), code);
        let file = std::env::temp_dir().join(format!("xiaohu-native-raw-newer-{}.pack", std::process::id()));
        std::fs::write(&file, written(&[one(other(2))])).unwrap();
        let both = pack("raw-newer", &[one(other(1))]).with_raw(&file);
        let code = |hash| both.program(hash, Stage::Compute).unwrap().code.to_vec();
        assert!(code(HASH) == NEWER && code(raw_of(HASH)) == other(2));
        drop(both);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_file_that_is_no_pack_is_refused() {
        let good = written(&[(1, 2, 0, vec![1, 2], vec![3])]);
        assert_eq!(index(&good).unwrap().len(), 1);
        for n in 0..good.len() {
            assert!(index(&good[..n]).is_err(), "cut at {n}");
        }
        let mut huge = good.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(index(&huge).err().unwrap().contains("4294967295 programs"));
        let mut far = good.clone();
        far[HEAD + 16..HEAD + 24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(index(&far).err().unwrap().contains("outside"));
        let mut stage = good;
        stage[HEAD + 8] = 5;
        assert!(index(&stage).err().unwrap().contains("stage number 5"));
        assert!(index(&written(&[(1, 2, 0, vec![], vec![]), (1, 2, 0, vec![], vec![])])).err().unwrap().contains("twice"));
        assert!(Pack::open(Path::new(r"C:\there is no such pack")).is_err());
    }

    /// The order the file is written in is not what the search depends on.
    #[test]
    fn a_pack_in_another_order_is_searched_as_well() {
        let programs: Vec<_> = [9u64, 2, 5, 7, 1].iter().map(|&h| (h, 1, 0, Data::of(VERTEX).written(), h.to_le_bytes().to_vec())).collect();
        let pack = pack("order", &programs);
        for h in [9u64, 2, 5, 7, 1] {
            assert_eq!(&pack.find(h, Stage::Vertex).unwrap().code[..], h.to_le_bytes());
        }
    }

    /// (a) Every program of the real pack reads, as a program of its stage, and its code is one whole container.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn every_finished_program_reads() {
        let began = std::time::Instant::now();
        let pack = Pack::open(&real()).unwrap();
        let opened = began.elapsed();
        let mut count = std::collections::BTreeMap::new();
        let mut refused = Vec::new();
        for (hash, stage) in pack.programs() {
            match pack.program(hash, stage) {
                Ok(p) => {
                    let len = u32::from_le_bytes(p.code[24..28].try_into().unwrap()) as usize;
                    assert!(p.code.starts_with(b"DXBC") && len == p.code.len(), "{hash:016x}");
                    *count.entry(stage).or_insert(0) += 1;
                }
                Err(e) => refused.push(e),
            }
        }
        println!("opened in {opened:?}, all read after {:?}: {count:?}; refused: {refused:?}", began.elapsed());
        assert!(refused.is_empty());
        assert_eq!(count.values().sum::<usize>(), pack.programs().count());
    }
}
