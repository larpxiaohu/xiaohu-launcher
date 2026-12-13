//! Minimal writer for ActionScript 3 bytecode (`ABC` v46.16) embedded in
//! Scaleform GFx `DoABC` tags.
//!
//! Covers what is needed to define untyped AS3 classes with slots, instance
//! methods, and constructors so a UI movie can host live-switching prompt
//! wrappers without altering or reparsing the title's own scripts.

use std::collections::HashMap;

/// Largest value representable in an AVM2 `u30` variable-length integer.
pub const MAX_U30: u32 = (1 << 30) - 1;

const MINOR_VERSION: u16 = 16;
const MAJOR_VERSION: u16 = 46;

const NS_PACKAGE: u8 = 0x16;
const MN_QNAME: u8 = 0x07;

const TRAIT_SLOT: u8 = 0;
const TRAIT_METHOD: u8 = 1;
const TRAIT_CLASS: u8 = 4;

/// Ancestry of `flash.display.Sprite`, outermost base first.
pub const SPRITE_ANCESTRY: &[(&str, &str)] = &[
    ("", "Object"),
    ("flash.events", "EventDispatcher"),
    ("flash.display", "DisplayObject"),
    ("flash.display", "InteractiveObject"),
    ("flash.display", "DisplayObjectContainer"),
    ("flash.display", "Sprite"),
];

/// Ancestry of a class extending `Object` directly.
pub const OBJECT_ANCESTRY: &[(&str, &str)] = &[("", "Object")];

/// Encodes `value` as an AVM2 `u30` (1 to 5 bytes). Returns `None` when
/// `value` exceeds [`MAX_U30`].
#[must_use]
pub fn put_u30(out: &mut Vec<u8>, mut value: u32) -> Option<()> {
    if value > MAX_U30 {
        return None;
    }
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return Some(());
        }
        out.push(byte | 0x80);
    }
}

fn put_u30_usize(out: &mut Vec<u8>, value: usize) -> Option<()> {
    put_u30(out, u32::try_from(value).ok()?)
}

fn put_s24_into(dst: &mut [u8], value: i32) -> Option<()> {
    const MIN_S24: i32 = -(1 << 23);
    const MAX_S24: i32 = (1 << 23) - 1;
    if !(MIN_S24..=MAX_S24).contains(&value) || dst.len() < 3 {
        return None;
    }
    let bits = value.cast_unsigned();
    dst[0] = (bits & 0xFF) as u8;
    dst[1] = ((bits >> 8) & 0xFF) as u8;
    dst[2] = ((bits >> 16) & 0xFF) as u8;
    Some(())
}

/// A branch target inside a [`Code`] buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

/// Builder for an AVM2 method body's instruction stream with automatic `s24`
/// branch offset resolution.
#[derive(Default, Debug)]
pub struct Code {
    bytes: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize, Label)>,
    overflow: bool,
}

impl Code {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocates an unbound branch target.
    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    /// Binds `label` to the current byte offset.
    pub fn bind(&mut self, label: Label) {
        if let Some(slot) = self.labels.get_mut(label.0) {
            *slot = Some(self.bytes.len());
        }
    }

    fn op(&mut self, opcode: u8) -> &mut Self {
        self.bytes.push(opcode);
        self
    }

    fn op_u30(&mut self, opcode: u8, value: u32) -> &mut Self {
        self.bytes.push(opcode);
        if put_u30(&mut self.bytes, value).is_none() {
            self.overflow = true;
        }
        self
    }

    fn op_u30_u30(&mut self, opcode: u8, a: u32, b: u32) -> &mut Self {
        self.bytes.push(opcode);
        if put_u30(&mut self.bytes, a).is_none() || put_u30(&mut self.bytes, b).is_none() {
            self.overflow = true;
        }
        self
    }

    fn branch(&mut self, opcode: u8, target: Label) -> &mut Self {
        self.bytes.push(opcode);
        let patch_at = self.bytes.len();
        self.bytes.extend_from_slice(&[0, 0, 0]);
        let after = self.bytes.len();
        self.fixups.push((patch_at, after, target));
        self
    }

    pub fn jump(&mut self, target: Label) -> &mut Self {
        self.branch(0x10, target)
    }
    pub fn iftrue(&mut self, target: Label) -> &mut Self {
        self.branch(0x11, target)
    }
    pub fn iffalse(&mut self, target: Label) -> &mut Self {
        self.branch(0x12, target)
    }
    pub fn ifeq(&mut self, target: Label) -> &mut Self {
        self.branch(0x13, target)
    }
    pub fn ifne(&mut self, target: Label) -> &mut Self {
        self.branch(0x14, target)
    }
    pub fn ifstricteq(&mut self, target: Label) -> &mut Self {
        self.branch(0x19, target)
    }
    pub fn ifstrictne(&mut self, target: Label) -> &mut Self {
        self.branch(0x1A, target)
    }

    pub fn popscope(&mut self) -> &mut Self {
        self.op(0x1D)
    }
    pub fn pushnull(&mut self) -> &mut Self {
        self.op(0x20)
    }
    pub fn pushbyte(&mut self, value: i8) -> &mut Self {
        self.bytes.push(0x24);
        self.bytes.push(value.cast_unsigned());
        self
    }
    pub fn pushtrue(&mut self) -> &mut Self {
        self.op(0x26)
    }
    pub fn pushfalse(&mut self) -> &mut Self {
        self.op(0x27)
    }
    pub fn pop(&mut self) -> &mut Self {
        self.op(0x29)
    }
    pub fn dup(&mut self) -> &mut Self {
        self.op(0x2A)
    }
    pub fn pushstring(&mut self, string_index: u32) -> &mut Self {
        self.op_u30(0x2C, string_index)
    }
    pub fn pushscope(&mut self) -> &mut Self {
        self.op(0x30)
    }
    pub fn construct(&mut self, arg_count: u32) -> &mut Self {
        self.op_u30(0x42, arg_count)
    }
    pub fn callproperty(&mut self, multiname: u32, arg_count: u32) -> &mut Self {
        self.op_u30_u30(0x46, multiname, arg_count)
    }
    pub fn returnvoid(&mut self) -> &mut Self {
        self.op(0x47)
    }
    pub fn constructsuper(&mut self, arg_count: u32) -> &mut Self {
        self.op_u30(0x49, arg_count)
    }
    pub fn callpropvoid(&mut self, multiname: u32, arg_count: u32) -> &mut Self {
        self.op_u30_u30(0x4F, multiname, arg_count)
    }
    pub fn newclass(&mut self, class_index: u32) -> &mut Self {
        self.op_u30(0x58, class_index)
    }
    pub fn getlex(&mut self, multiname: u32) -> &mut Self {
        self.op_u30(0x60, multiname)
    }
    pub fn setproperty(&mut self, multiname: u32) -> &mut Self {
        self.op_u30(0x61, multiname)
    }
    pub fn getlocal(&mut self, index: u32) -> &mut Self {
        match index {
            0 => self.op(0xD0),
            1 => self.op(0xD1),
            2 => self.op(0xD2),
            3 => self.op(0xD3),
            other => self.op_u30(0x62, other),
        }
    }
    pub fn setlocal(&mut self, index: u32) -> &mut Self {
        match index {
            0 => self.op(0xD4),
            1 => self.op(0xD5),
            2 => self.op(0xD6),
            3 => self.op(0xD7),
            other => self.op_u30(0x63, other),
        }
    }
    pub fn getscopeobject(&mut self, index: u8) -> &mut Self {
        self.bytes.push(0x65);
        self.bytes.push(index);
        self
    }
    pub fn getproperty(&mut self, multiname: u32) -> &mut Self {
        self.op_u30(0x66, multiname)
    }
    pub fn initproperty(&mut self, multiname: u32) -> &mut Self {
        self.op_u30(0x68, multiname)
    }

    /// Resolves all branch labels and returns the finished bytecode stream.
    #[must_use]
    pub fn finish(mut self) -> Option<Vec<u8>> {
        if self.overflow {
            return None;
        }
        for (patch_at, after, label) in self.fixups {
            let target = (*self.labels.get(label.0)?)?;
            let delta = i64::try_from(target).ok()? - i64::try_from(after).ok()?;
            let delta = i32::try_from(delta).ok()?;
            put_s24_into(self.bytes.get_mut(patch_at..patch_at + 3)?, delta)?;
        }
        Some(self.bytes)
    }
}

/// Method signature and body to emit into an ABC file.
pub struct MethodSpec {
    pub param_count: u32,
    pub max_stack: u32,
    pub local_count: u32,
    pub init_scope_depth: u32,
    pub max_scope_depth: u32,
    pub code: Vec<u8>,
}

/// Class definition to emit into an ABC file.
pub struct ClassSpec {
    /// QName multiname index of the class.
    pub name: u32,
    /// QName multiname index of its direct base class.
    pub super_name: u32,
    /// Outermost-first QName multiname indices of its inheritance chain (ending
    /// with `super_name`).
    pub ancestry: Vec<u32>,
    /// Instance constructor method index.
    pub iinit: u32,
    /// Static class initializer method index.
    pub cinit: u32,
    /// Instance slot traits (each a QName multiname index, untyped `*`).
    pub slots: Vec<u32>,
    /// Instance method traits: `(name_qname, method_index)`.
    pub methods: Vec<(u32, u32)>,
}

/// Assembles a complete AVM2 ABC v46.16 binary payload.
#[derive(Default)]
pub struct AbcBuilder {
    strings: Vec<String>,
    string_map: HashMap<String, u32>,
    namespaces: Vec<(u8, u32)>,
    namespace_map: HashMap<(u8, u32), u32>,
    multinames: Vec<(u32, u32)>,
    multiname_map: HashMap<(u32, u32), u32>,
    methods: Vec<MethodSpec>,
    classes: Vec<ClassSpec>,
}

impl AbcBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns a UTF-8 string into the constant pool (1-based index).
    pub fn string(&mut self, value: &str) -> u32 {
        if let Some(&idx) = self.string_map.get(value) {
            return idx;
        }
        let idx = u32::try_from(self.strings.len() + 1).expect("ABC string pool overflow");
        self.strings.push(value.to_owned());
        self.string_map.insert(value.to_owned(), idx);
        idx
    }

    /// Interns a package namespace (`CONSTANT_PackageNamespace`, 1-based index).
    pub fn package_ns(&mut self, package: &str) -> u32 {
        let name = self.string(package);
        let key = (NS_PACKAGE, name);
        if let Some(&idx) = self.namespace_map.get(&key) {
            return idx;
        }
        let idx = u32::try_from(self.namespaces.len() + 1).expect("ABC namespace pool overflow");
        self.namespaces.push(key);
        self.namespace_map.insert(key, idx);
        idx
    }

    /// Interns a `QName` multiname (`package::name`, 1-based index).
    pub fn qname(&mut self, package: &str, name: &str) -> u32 {
        let ns = self.package_ns(package);
        let local = self.string(name);
        let key = (ns, local);
        if let Some(&idx) = self.multiname_map.get(&key) {
            return idx;
        }
        let idx = u32::try_from(self.multinames.len() + 1).expect("ABC multiname pool overflow");
        self.multinames.push(key);
        self.multiname_map.insert(key, idx);
        idx
    }

    /// Interns a dot-qualified class name (e.g. `"a.b.Icon"` or `"Icon"`).
    pub fn qname_dotted(&mut self, full: &str) -> u32 {
        match full.rsplit_once('.') {
            Some((pkg, name)) => self.qname(pkg, name),
            None => self.qname("", full),
        }
    }

    /// Interns an ancestry list of `(package, name)` pairs.
    pub fn ancestry(&mut self, chain: &[(&str, &str)]) -> Vec<u32> {
        chain.iter().map(|&(pkg, name)| self.qname(pkg, name)).collect()
    }

    /// Appends a method and returns its 0-based method index.
    pub fn add_method(&mut self, spec: MethodSpec) -> u32 {
        let idx = u32::try_from(self.methods.len()).expect("ABC method table overflow");
        self.methods.push(spec);
        idx
    }

    /// Adds a trivial static class initializer (`getlocal0; pushscope; returnvoid`)
    /// for a class whose ancestry has `ancestry_len` entries.
    pub fn add_empty_cinit(&mut self, ancestry_len: u32) -> u32 {
        let mut code = Code::new();
        code.getlocal(0).pushscope().returnvoid();
        let bytes = code.finish().expect("empty cinit bytecode is valid");
        let init_scope = ancestry_len + 2;
        self.add_method(MethodSpec {
            param_count: 0,
            max_stack: 1,
            local_count: 1,
            init_scope_depth: init_scope,
            max_scope_depth: init_scope + 1,
            code: bytes,
        })
    }

    /// Adds a trivial 0-arg constructor (`super()`) for a class whose ancestry
    /// has `ancestry_len` entries.
    pub fn add_empty_iinit(&mut self, ancestry_len: u32) -> u32 {
        let mut code = Code::new();
        code.getlocal(0)
            .pushscope()
            .getlocal(0)
            .constructsuper(0)
            .returnvoid();
        let bytes = code.finish().expect("empty iinit bytecode is valid");
        let init_scope = ancestry_len + 3;
        self.add_method(MethodSpec {
            param_count: 0,
            max_stack: 1,
            local_count: 1,
            init_scope_depth: init_scope,
            max_scope_depth: init_scope + 1,
            code: bytes,
        })
    }

    /// Appends a class definition (must be added in base-before-derived order)
    /// and returns its 0-based class index.
    pub fn add_class(&mut self, spec: ClassSpec) -> u32 {
        let idx = u32::try_from(self.classes.len()).expect("ABC class table overflow");
        self.classes.push(spec);
        idx
    }

    /// Serializes the complete ABC v46.16 binary.
    #[must_use]
    pub fn emit(mut self) -> Option<Vec<u8>> {
        // Synthesize one script that defines every class in order.
        let mut script_code = Code::new();
        script_code.getlocal(0).pushscope();
        let mut max_ancestry: u32 = 0;
        for (idx, class) in self.classes.iter().enumerate() {
            let class_idx = u32::try_from(idx).ok()?;
            let anc_len = u32::try_from(class.ancestry.len()).ok()?;
            max_ancestry = max_ancestry.max(anc_len);
            script_code.getscopeobject(0);
            for &anc in &class.ancestry {
                script_code.getlex(anc).pushscope();
            }
            script_code.getlex(class.super_name).newclass(class_idx);
            for _ in &class.ancestry {
                script_code.popscope();
            }
            script_code.initproperty(class.name);
        }
        script_code.returnvoid();
        let script_bytes = script_code.finish()?;
        let script_init = self.add_method(MethodSpec {
            param_count: 0,
            max_stack: 2,
            local_count: 1,
            init_scope_depth: 1,
            max_scope_depth: 2 + max_ancestry,
            code: script_bytes,
        });

        let mut out = Vec::with_capacity(2048);
        out.extend_from_slice(&MINOR_VERSION.to_le_bytes());
        out.extend_from_slice(&MAJOR_VERSION.to_le_bytes());

        // Constant pool: ints, uints, doubles (all empty).
        put_u30(&mut out, 0)?;
        put_u30(&mut out, 0)?;
        put_u30(&mut out, 0)?;

        // Strings (index 0 implicit).
        if self.strings.is_empty() {
            put_u30(&mut out, 0)?;
        } else {
            put_u30_usize(&mut out, self.strings.len() + 1)?;
            for s in &self.strings {
                put_u30_usize(&mut out, s.len())?;
                out.extend_from_slice(s.as_bytes());
            }
        }

        // Namespaces (index 0 implicit).
        if self.namespaces.is_empty() {
            put_u30(&mut out, 0)?;
        } else {
            put_u30_usize(&mut out, self.namespaces.len() + 1)?;
            for &(kind, name) in &self.namespaces {
                out.push(kind);
                put_u30(&mut out, name)?;
            }
        }

        // Namespace sets (empty).
        put_u30(&mut out, 0)?;

        // Multinames (all QNames; index 0 implicit).
        if self.multinames.is_empty() {
            put_u30(&mut out, 0)?;
        } else {
            put_u30_usize(&mut out, self.multinames.len() + 1)?;
            for &(ns, name) in &self.multinames {
                out.push(MN_QNAME);
                put_u30(&mut out, ns)?;
                put_u30(&mut out, name)?;
            }
        }

        // Method signatures.
        put_u30_usize(&mut out, self.methods.len())?;
        for m in &self.methods {
            put_u30(&mut out, m.param_count)?;
            put_u30(&mut out, 0)?; // return_type: *
            for _ in 0..m.param_count {
                put_u30(&mut out, 0)?; // param_type: *
            }
            put_u30(&mut out, 0)?; // name: unnamed
            out.push(0); // flags: none
        }

        // Metadata (empty).
        put_u30(&mut out, 0)?;

        // Instances and classes.
        put_u30_usize(&mut out, self.classes.len())?;
        for c in &self.classes {
            put_u30(&mut out, c.name)?;
            put_u30(&mut out, c.super_name)?;
            out.push(0); // flags: dynamic (matches timeline/DisplayObject subclasses)
            put_u30(&mut out, 0)?; // intrf_count
            put_u30(&mut out, c.iinit)?;
            put_u30_usize(&mut out, c.slots.len() + c.methods.len())?;
            for &slot_name in &c.slots {
                put_u30(&mut out, slot_name)?;
                out.push(TRAIT_SLOT);
                put_u30(&mut out, 0)?; // slot_id: auto
                put_u30(&mut out, 0)?; // type_name: *
                put_u30(&mut out, 0)?; // vindex: none
            }
            for &(method_name, method_idx) in &c.methods {
                put_u30(&mut out, method_name)?;
                out.push(TRAIT_METHOD);
                put_u30(&mut out, 0)?; // disp_id: auto
                put_u30(&mut out, method_idx)?;
            }
        }
        for c in &self.classes {
            put_u30(&mut out, c.cinit)?;
            put_u30(&mut out, 0)?; // static trait_count
        }

        // Scripts (one script defining all classes).
        put_u30(&mut out, 1)?;
        put_u30(&mut out, script_init)?;
        put_u30_usize(&mut out, self.classes.len())?;
        for (idx, c) in self.classes.iter().enumerate() {
            put_u30(&mut out, c.name)?;
            out.push(TRAIT_CLASS);
            put_u30(&mut out, 0)?; // slot_id: auto
            put_u30_usize(&mut out, idx)?;
        }

        // Method bodies.
        put_u30_usize(&mut out, self.methods.len())?;
        for (idx, m) in self.methods.iter().enumerate() {
            put_u30_usize(&mut out, idx)?;
            put_u30(&mut out, m.max_stack)?;
            put_u30(&mut out, m.local_count)?;
            put_u30(&mut out, m.init_scope_depth)?;
            put_u30(&mut out, m.max_scope_depth)?;
            put_u30_usize(&mut out, m.code.len())?;
            out.extend_from_slice(&m.code);
            put_u30(&mut out, 0)?; // exception_count
            put_u30(&mut out, 0)?; // trait_count
        }

        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{AbcBuilder, ClassSpec, Code, MAX_U30, MethodSpec, OBJECT_ANCESTRY, SPRITE_ANCESTRY, put_u30};

    fn read_u30(bytes: &[u8], at: &mut usize) -> u32 {
        let mut result = 0u32;
        for shift in (0..35).step_by(7) {
            let b = bytes[*at];
            *at += 1;
            result |= u32::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                break;
            }
        }
        result
    }

    #[test]
    fn u30_encodes_boundaries_and_rejects_out_of_range() {
        for value in [0u32, 1, 127, 128, 16_383, 16_384, MAX_U30] {
            let mut buf = Vec::new();
            assert_eq!(put_u30(&mut buf, value), Some(()));
            let mut at = 0;
            assert_eq!(read_u30(&buf, &mut at), value);
            assert_eq!(at, buf.len());
        }
        let mut buf = Vec::new();
        assert_eq!(put_u30(&mut buf, MAX_U30 + 1), None);
        assert_eq!(put_u30(&mut buf, u32::MAX), None);
        assert!(buf.is_empty());
    }

    #[test]
    fn code_patches_forward_and_backward_branches() {
        let mut code = Code::new();
        let start = code.label();
        let done = code.label();
        code.bind(start);
        code.pushbyte(1).pushbyte(1).ifstricteq(done);
        code.jump(start);
        code.bind(done);
        code.returnvoid();

        let bytes = code.finish().unwrap();
        // pushbyte 1 (2) + pushbyte 1 (2) + ifstricteq (4) + jump (4) + returnvoid (1) = 13
        assert_eq!(bytes.len(), 13);
        // ifstricteq at offset 4, after=8, target=12 => delta = +4
        assert_eq!(&bytes[5..8], &[4, 0, 0]);
        // jump at offset 8, after=12, target=0 => delta = -12 (0xFFFFF4)
        assert_eq!(&bytes[9..12], &[0xF4, 0xFF, 0xFF]);
    }

    #[test]
    fn emitted_abc_decodes_cleanly_through_every_section() {
        let mut abc = AbcBuilder::new();

        let obj_anc = abc.ancestry(OBJECT_ANCESTRY);
        let obj = *obj_anc.last().unwrap();
        let marker = abc.qname("", "xh_look_xbox");
        let cinit = abc.add_empty_cinit(1);
        let iinit = abc.add_empty_iinit(1);
        abc.add_class(ClassSpec {
            name: marker,
            super_name: obj,
            ancestry: obj_anc,
            iinit,
            cinit,
            slots: Vec::new(),
            methods: Vec::new(),
        });

        let spr_anc = abc.ancestry(SPRITE_ANCESTRY);
        let spr = *spr_anc.last().unwrap();
        let live_cls = abc.qname("", "XhTest");
        let slot_a = abc.qname("", "a");
        let method_name = abc.qname("", "ping");
        let mut mcode = Code::new();
        mcode.getlocal(0).pushscope().returnvoid();
        let m_idx = abc.add_method(MethodSpec {
            param_count: 1,
            max_stack: 1,
            local_count: 2,
            init_scope_depth: 9,
            max_scope_depth: 10,
            code: mcode.finish().unwrap(),
        });
        let cinit2 = abc.add_empty_cinit(6);
        let iinit2 = abc.add_empty_iinit(6);
        abc.add_class(ClassSpec {
            name: live_cls,
            super_name: spr,
            ancestry: spr_anc,
            iinit: iinit2,
            cinit: cinit2,
            slots: vec![slot_a],
            methods: vec![(method_name, m_idx)],
        });

        let bytes = abc.emit().unwrap();
        assert_eq!(&bytes[0..4], &[16, 0, 46, 0]);

        let mut at = 4;
        assert_eq!(read_u30(&bytes, &mut at), 0); // ints
        assert_eq!(read_u30(&bytes, &mut at), 0); // uints
        assert_eq!(read_u30(&bytes, &mut at), 0); // doubles
        let str_count = read_u30(&bytes, &mut at);
        assert!(str_count > 1);
        for _ in 1..str_count {
            let len = read_u30(&bytes, &mut at) as usize;
            assert!(std::str::from_utf8(&bytes[at..at + len]).is_ok());
            at += len;
        }
        let ns_count = read_u30(&bytes, &mut at);
        assert!(ns_count > 1);
        for _ in 1..ns_count {
            assert_eq!(bytes[at], 0x16);
            at += 1;
            let _ = read_u30(&bytes, &mut at);
        }
        assert_eq!(read_u30(&bytes, &mut at), 0); // ns_sets
        let mn_count = read_u30(&bytes, &mut at);
        assert!(mn_count > 1);
        for _ in 1..mn_count {
            assert_eq!(bytes[at], 0x07);
            at += 1;
            let _ = read_u30(&bytes, &mut at);
            let _ = read_u30(&bytes, &mut at);
        }

        // Methods: 2 + 3 + 1 script init = 6
        let method_count = read_u30(&bytes, &mut at);
        assert_eq!(method_count, 6);
        for _ in 0..method_count {
            let params = read_u30(&bytes, &mut at);
            let _ret = read_u30(&bytes, &mut at);
            for _ in 0..params {
                let _ = read_u30(&bytes, &mut at);
            }
            let _name = read_u30(&bytes, &mut at);
            let _flags = bytes[at];
            at += 1;
        }

        assert_eq!(read_u30(&bytes, &mut at), 0); // metadata
        let class_count = read_u30(&bytes, &mut at);
        assert_eq!(class_count, 2);
        // Skip instance_info
        for i in 0..class_count {
            let _name = read_u30(&bytes, &mut at);
            let _super = read_u30(&bytes, &mut at);
            let _flags = bytes[at];
            at += 1;
            let intrfs = read_u30(&bytes, &mut at);
            assert_eq!(intrfs, 0);
            let _iinit = read_u30(&bytes, &mut at);
            let traits = read_u30(&bytes, &mut at);
            assert_eq!(traits, if i == 0 { 0 } else { 2 });
            for _ in 0..traits {
                let _tname = read_u30(&bytes, &mut at);
                let tkind = bytes[at] & 0x0F;
                at += 1;
                match tkind {
                    0 => {
                        let _slot = read_u30(&bytes, &mut at);
                        let _ty = read_u30(&bytes, &mut at);
                        assert_eq!(read_u30(&bytes, &mut at), 0);
                    }
                    1 => {
                        let _disp = read_u30(&bytes, &mut at);
                        let _m = read_u30(&bytes, &mut at);
                    }
                    other => panic!("unexpected trait kind {other}"),
                }
            }
        }
        // class_info
        for _ in 0..class_count {
            let _cinit = read_u30(&bytes, &mut at);
            assert_eq!(read_u30(&bytes, &mut at), 0);
        }
        // scripts
        assert_eq!(read_u30(&bytes, &mut at), 1);
        let _sinit = read_u30(&bytes, &mut at);
        let straits = read_u30(&bytes, &mut at);
        assert_eq!(straits, 2);
        for _ in 0..straits {
            let _tname = read_u30(&bytes, &mut at);
            assert_eq!(bytes[at], 4);
            at += 1;
            let _slot = read_u30(&bytes, &mut at);
            let _ci = read_u30(&bytes, &mut at);
        }
        // method_bodies
        let body_count = read_u30(&bytes, &mut at);
        assert_eq!(body_count, method_count);
        for _ in 0..body_count {
            let _m = read_u30(&bytes, &mut at);
            let _max_stack = read_u30(&bytes, &mut at);
            let _locals = read_u30(&bytes, &mut at);
            let init_scope = read_u30(&bytes, &mut at);
            let max_scope = read_u30(&bytes, &mut at);
            assert!(max_scope > init_scope);
            let clen = read_u30(&bytes, &mut at) as usize;
            at += clen;
            assert_eq!(read_u30(&bytes, &mut at), 0); // exceptions
            assert_eq!(read_u30(&bytes, &mut at), 0); // traits
        }
        assert_eq!(at, bytes.len(), "entire ABC payload consumed exactly");
    }
}
