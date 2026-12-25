//! Fallback root-signature creation for the layer's own HLSL shaders.
//!
//! Microsoft's `D3DCompile` embeds `[RootSignature(RS)]` as an `RTS0` chunk in
//! the compiled DXBC bytecode, so `device.CreateRootSignature(0, bytecode)`
//! succeeds directly on native Windows. Under Wine/Proton, `vkd3d-shader`
//! compiles the shader body but omits the `RTS0` chunk, causing
//! `CreateRootSignature(0, bytecode)` to fail with `E_FAIL` (`0x80004005`) and
//! dropping the pass.
//!
//! [`create_root_signature_or_text`] tries `device.CreateRootSignature(0, bytecode)`
//! first (leaving native Windows untouched), and on failure parses the shader's
//! `#define RS "..."` (or the macro its first `[RootSignature(NAME)]` names) or
//! `[RootSignature("...")]` text, static samplers included, into a
//! `D3D12_VERSIONED_ROOT_SIGNATURE_DESC` (falling back to v1.0 if needed) and
//! serializes it explicitly.
//!
//! Controlled by `XIAOHU_ROOT_SIG_TEXT_FALLBACK` (alias
//! `VICTORY_ROOT_SIG_TEXT_FALLBACK`, `XIAOHU_` wins; default ON, `=0` disables
//! the fallback and returns the direct `CreateRootSignature` error).

use std::ffi::OsStr;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

const SWITCH_PRIMARY: &str = "XIAOHU_ROOT_SIG_TEXT_FALLBACK";
const SWITCH_ALIAS: &str = "VICTORY_ROOT_SIG_TEXT_FALLBACK";

fn fallback_enabled_in(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in(SWITCH_PRIMARY, primary, SWITCH_ALIAS, alias)
        .unwrap_or(true)
}

fn fallback_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = fallback_enabled_in(
            std::env::var_os(SWITCH_PRIMARY).as_deref(),
            std::env::var_os(SWITCH_ALIAS).as_deref(),
        );
        tracing::info!(
            enabled,
            "root signature text fallback (XIAOHU_ROOT_SIG_TEXT_FALLBACK)"
        );
        enabled
    })
}

/// Creates a root signature from compiled shader `bytecode`, falling back to
/// parsing the HLSL root-signature text from `hlsl_source` when `bytecode` has
/// no embedded `RTS0` root signature (for example under Wine/Proton's
/// `vkd3d-shader`).
pub(crate) fn create_root_signature_or_text(
    device: &ID3D12Device,
    bytecode: &[u8],
    hlsl_source: &str,
) -> windows::core::Result<ID3D12RootSignature> {
    // SAFETY: `device` is a live D3D12 device and `bytecode` is a valid slice.
    let direct: windows::core::Result<ID3D12RootSignature> =
        unsafe { device.CreateRootSignature(0, bytecode) };
    let first_err = match direct {
        Ok(root) => return Ok(root),
        Err(e) => e,
    };

    if !fallback_enabled() {
        return Err(first_err);
    }

    let Some(rs_text) = extract_rs_text(hlsl_source) else {
        tracing::warn!(
            error = %first_err,
            "root signature text fallback: no root signature text found in HLSL source"
        );
        return Err(first_err);
    };

    let parsed = match parse_root_signature_text(&rs_text) {
        Ok(p) => p,
        Err(why) => {
            tracing::warn!(
                error = %first_err,
                parse_error = %why,
                rs_text = %rs_text,
                "root signature text fallback: could not parse root signature text"
            );
            return Err(first_err);
        }
    };

    match serialize_and_create(device, &parsed) {
        Ok(root) => {
            tracing::info!(
                params = parsed.params.len(),
                static_samplers = parsed.samplers.len(),
                "root signature text fallback: built root signature from HLSL text"
            );
            Ok(root)
        }
        Err(e) => {
            tracing::warn!(
                direct_error = %first_err,
                fallback_error = %e,
                "root signature text fallback: CreateRootSignature failed"
            );
            Err(first_err)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ParsedRootSig {
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
    params: Vec<ParsedParam>,
    samplers: Vec<D3D12_STATIC_SAMPLER_DESC>,
}

impl ParsedRootSig {
    /// The static samplers as a description takes them: null where there are none.
    fn sampler_pointer(&self) -> *const D3D12_STATIC_SAMPLER_DESC {
        if self.samplers.is_empty() {
            std::ptr::null()
        } else {
            self.samplers.as_ptr()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedParam {
    Constants {
        shader_register: u32,
        register_space: u32,
        num_32bit_values: u32,
        visibility: D3D12_SHADER_VISIBILITY,
    },
    Descriptor {
        param_type: D3D12_ROOT_PARAMETER_TYPE,
        shader_register: u32,
        register_space: u32,
        flags: D3D12_ROOT_DESCRIPTOR_FLAGS,
        visibility: D3D12_SHADER_VISIBILITY,
    },
    Table {
        ranges: Vec<ParsedRange>,
        visibility: D3D12_SHADER_VISIBILITY,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedRange {
    range_type: D3D12_DESCRIPTOR_RANGE_TYPE,
    num_descriptors: u32,
    base_shader_register: u32,
    register_space: u32,
    flags: D3D12_DESCRIPTOR_RANGE_FLAGS,
    offset_in_descriptors: u32,
}

fn blob_bytes(blob: Option<ID3DBlob>) -> windows::core::Result<Vec<u8>> {
    let blob = blob.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes, copied while it lives.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

fn serialize_and_create(
    device: &ID3D12Device,
    parsed: &ParsedRootSig,
) -> windows::core::Result<ID3D12RootSignature> {
    let create = |bytes: Vec<u8>| -> windows::core::Result<ID3D12RootSignature> {
        // SAFETY: a live device and the bytes of a serialized root signature.
        unsafe { device.CreateRootSignature(0, &bytes) }
    };
    // Version 1.0 if 1.1's serialization or creation is rejected.
    serialize_1_1(parsed)
        .and_then(create)
        .or_else(|_| serialize_1_0(parsed).and_then(create))
}

fn serialize_1_1(parsed: &ParsedRootSig) -> windows::core::Result<Vec<u8>> {
    let table_ranges_1_1: Vec<Vec<D3D12_DESCRIPTOR_RANGE1>> = parsed
        .params
        .iter()
        .map(|p| match p {
            ParsedParam::Table { ranges, .. } => ranges
                .iter()
                .map(|r| D3D12_DESCRIPTOR_RANGE1 {
                    RangeType: r.range_type,
                    NumDescriptors: r.num_descriptors,
                    BaseShaderRegister: r.base_shader_register,
                    RegisterSpace: r.register_space,
                    Flags: r.flags,
                    OffsetInDescriptorsFromTableStart: r.offset_in_descriptors,
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect();

    let params_1_1: Vec<D3D12_ROOT_PARAMETER1> = parsed
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| match *p {
            ParsedParam::Constants {
                shader_register,
                register_space,
                num_32bit_values,
                visibility,
            } => D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: shader_register,
                        RegisterSpace: register_space,
                        Num32BitValues: num_32bit_values,
                    },
                },
                ShaderVisibility: visibility,
            },
            ParsedParam::Descriptor {
                param_type,
                shader_register,
                register_space,
                flags,
                visibility,
            } => D3D12_ROOT_PARAMETER1 {
                ParameterType: param_type,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: shader_register,
                        RegisterSpace: register_space,
                        Flags: flags,
                    },
                },
                ShaderVisibility: visibility,
            },
            ParsedParam::Table { visibility, .. } => {
                let slice = &table_ranges_1_1[i];
                D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                            NumDescriptorRanges: slice.len() as u32,
                            pDescriptorRanges: if slice.is_empty() {
                                std::ptr::null()
                            } else {
                                slice.as_ptr()
                            },
                        },
                    },
                    ShaderVisibility: visibility,
                }
            }
        })
        .collect();

    let desc_1_1 = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params_1_1.len() as u32,
                pParameters: if params_1_1.is_empty() {
                    std::ptr::null()
                } else {
                    params_1_1.as_ptr()
                },
                NumStaticSamplers: parsed.samplers.len() as u32,
                pStaticSamplers: parsed.sampler_pointer(),
                Flags: parsed.flags,
            },
        },
    };

    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    // SAFETY: `desc_1_1` points at `params_1_1`, `table_ranges_1_1` and `parsed`'s
    // samplers, which live through the call; the out pointers are ours.
    unsafe { D3D12SerializeVersionedRootSignature(&desc_1_1, &mut blob, Some(&mut error))? };
    blob_bytes(blob)
}

fn serialize_1_0(parsed: &ParsedRootSig) -> windows::core::Result<Vec<u8>> {
    let table_ranges_1_0: Vec<Vec<D3D12_DESCRIPTOR_RANGE>> = parsed
        .params
        .iter()
        .map(|p| match p {
            ParsedParam::Table { ranges, .. } => ranges
                .iter()
                .map(|r| D3D12_DESCRIPTOR_RANGE {
                    RangeType: r.range_type,
                    NumDescriptors: r.num_descriptors,
                    BaseShaderRegister: r.base_shader_register,
                    RegisterSpace: r.register_space,
                    OffsetInDescriptorsFromTableStart: r.offset_in_descriptors,
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect();

    let params_1_0: Vec<D3D12_ROOT_PARAMETER> = parsed
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| match *p {
            ParsedParam::Constants {
                shader_register,
                register_space,
                num_32bit_values,
                visibility,
            } => D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: shader_register,
                        RegisterSpace: register_space,
                        Num32BitValues: num_32bit_values,
                    },
                },
                ShaderVisibility: visibility,
            },
            ParsedParam::Descriptor {
                param_type,
                shader_register,
                register_space,
                visibility,
                ..
            } => D3D12_ROOT_PARAMETER {
                ParameterType: param_type,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: shader_register,
                        RegisterSpace: register_space,
                    },
                },
                ShaderVisibility: visibility,
            },
            ParsedParam::Table { visibility, .. } => {
                let slice = &table_ranges_1_0[i];
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                            NumDescriptorRanges: slice.len() as u32,
                            pDescriptorRanges: if slice.is_empty() {
                                std::ptr::null()
                            } else {
                                slice.as_ptr()
                            },
                        },
                    },
                    ShaderVisibility: visibility,
                }
            }
        })
        .collect();

    let desc_1_0 = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params_1_0.len() as u32,
        pParameters: if params_1_0.is_empty() {
            std::ptr::null()
        } else {
            params_1_0.as_ptr()
        },
        NumStaticSamplers: parsed.samplers.len() as u32,
        pStaticSamplers: parsed.sampler_pointer(),
        Flags: parsed.flags,
    };

    let mut blob: Option<ID3DBlob> = None;
    // SAFETY: `desc_1_0` points at `params_1_0`, `table_ranges_1_0` and `parsed`'s
    // samplers, which live through the call; the out pointer is ours.
    unsafe {
        D3D12SerializeRootSignature(&desc_1_0, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?
    };
    blob_bytes(blob)
}

/// Extracts the HLSL root-signature text from `#define RS "..."` (with optional
/// adjacent string literals or `\` line continuations), from the macro of another
/// name the first `[RootSignature(NAME)]` asks for, or from an inline
/// `[RootSignature("...")]` attribute.
fn extract_rs_text(hlsl: &str) -> Option<String> {
    extract_define(hlsl, "RS")
        .or_else(|| extract_define(hlsl, macro_named(hlsl)?))
        .or_else(|| extract_inline_attr(hlsl))
}

/// The macro the first `[RootSignature(NAME)]` names; none where it holds the text itself.
fn macro_named(hlsl: &str) -> Option<&str> {
    let (_, rest) = hlsl.split_once("[RootSignature(")?;
    let (name, _) = rest.split_once(')')?;
    let name = name.trim();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    (!name.is_empty() && name.bytes().all(word)).then_some(name)
}

fn extract_define(hlsl: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = hlsl.lines().collect();
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim_start();
        let Some(after_hash) = trimmed.strip_prefix('#') else {
            continue;
        };
        let after_hash = after_hash.trim_start();
        let Some(after_define) = after_hash.strip_prefix("define") else {
            continue;
        };
        if !after_define
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_whitespace)
        {
            continue;
        }
        let after_define = after_define.trim_start();
        let Some(after_rs) = after_define.strip_prefix(name) else {
            continue;
        };
        if !after_rs
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_whitespace)
        {
            continue;
        }
        let mut combined = String::new();
        let mut cur_idx = idx;
        let mut chunk = after_rs.trim();
        loop {
            if let Some(body) = chunk.strip_suffix('\\') {
                combined.push_str(body.trim_end());
                combined.push(' ');
                cur_idx += 1;
                if let Some(next_line) = lines.get(cur_idx) {
                    chunk = next_line.trim();
                    continue;
                }
            } else {
                combined.push_str(chunk);
            }
            break;
        }
        if let Some(unquoted) = parse_c_string_literals(&combined) {
            return Some(unquoted);
        }
    }
    None
}

fn extract_inline_attr(hlsl: &str) -> Option<String> {
    let marker = "[RootSignature(";
    let start = hlsl.find(marker)? + marker.len();
    let rest = &hlsl[start..];
    let end = rest.find(")]")?;
    let inner = rest[..end].trim();
    parse_c_string_literals(inner)
}

/// Concatenates one or more adjacent C/HLSL double-quoted string literals.
fn parse_c_string_literals(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut out = String::new();
    let mut saw_string = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            return None;
        }
        saw_string = true;
        i += 1;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' {
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                match bytes[i] {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    other => out.push(other as char),
                }
                i += 1;
            } else if b == b'"' {
                i += 1;
                break;
            } else {
                let ch = input[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    saw_string.then_some(out)
}

/// Splits `text` on top-level commas (outside nested parentheses).
fn split_top_level(text: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut depth = 0u32;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return Err("unexpected ')'".to_owned());
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                let piece = text[start..idx].trim();
                if !piece.is_empty() {
                    parts.push(piece);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("unclosed '('".to_owned());
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    Ok(parts)
}

fn split_call(clause: &str) -> Result<(&str, &str), String> {
    let open = clause
        .find('(')
        .ok_or_else(|| format!("expected '(' in clause `{clause}`"))?;
    let close = clause
        .rfind(')')
        .ok_or_else(|| format!("expected ')' in clause `{clause}`"))?;
    if close <= open || !clause[close + 1..].trim().is_empty() {
        return Err(format!("malformed clause `{clause}`"));
    }
    Ok((clause[..open].trim(), clause[open + 1..close].trim()))
}

fn parse_register(token: &str, prefix: char) -> Result<u32, String> {
    let trimmed = token.trim();
    let mut chars = trimmed.chars();
    let first = chars
        .next()
        .ok_or_else(|| format!("empty register token, expected `{prefix}<N>`"))?;
    if !first.eq_ignore_ascii_case(&prefix) {
        return Err(format!(
            "expected register starting with `{prefix}`, got `{trimmed}`"
        ));
    }
    chars
        .as_str()
        .parse::<u32>()
        .map_err(|_| format!("invalid register index `{trimmed}`"))
}

fn parse_u32_field(val: &str, name: &str) -> Result<u32, String> {
    let v = val.trim();
    if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|_| format!("invalid hex integer for `{name}`: `{v}`"))
    } else {
        v.parse::<u32>()
            .map_err(|_| format!("invalid integer for `{name}`: `{v}`"))
    }
}

fn parse_visibility(val: &str) -> Result<D3D12_SHADER_VISIBILITY, String> {
    match val.trim() {
        "SHADER_VISIBILITY_ALL" => Ok(D3D12_SHADER_VISIBILITY_ALL),
        "SHADER_VISIBILITY_VERTEX" => Ok(D3D12_SHADER_VISIBILITY_VERTEX),
        "SHADER_VISIBILITY_HULL" => Ok(D3D12_SHADER_VISIBILITY_HULL),
        "SHADER_VISIBILITY_DOMAIN" => Ok(D3D12_SHADER_VISIBILITY_DOMAIN),
        "SHADER_VISIBILITY_GEOMETRY" => Ok(D3D12_SHADER_VISIBILITY_GEOMETRY),
        "SHADER_VISIBILITY_PIXEL" => Ok(D3D12_SHADER_VISIBILITY_PIXEL),
        "SHADER_VISIBILITY_AMPLIFICATION" => Ok(D3D12_SHADER_VISIBILITY_AMPLIFICATION),
        "SHADER_VISIBILITY_MESH" => Ok(D3D12_SHADER_VISIBILITY_MESH),
        other => Err(format!("unknown shader visibility `{other}`")),
    }
}

fn parse_root_flags(args: &str) -> Result<D3D12_ROOT_SIGNATURE_FLAGS, String> {
    let mut out = D3D12_ROOT_SIGNATURE_FLAG_NONE;
    for raw in args.split('|') {
        let tok = raw.trim();
        if tok.is_empty() || tok == "0" || tok == "NONE" {
            continue;
        }
        let bit = match tok {
            "ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT" => {
                D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
            }
            "DENY_VERTEX_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
            }
            "DENY_HULL_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
            }
            "DENY_DOMAIN_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
            }
            "DENY_GEOMETRY_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS
            }
            "DENY_PIXEL_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
            }
            "ALLOW_STREAM_OUTPUT" => D3D12_ROOT_SIGNATURE_FLAG_ALLOW_STREAM_OUTPUT,
            "LOCAL_ROOT_SIGNATURE" => D3D12_ROOT_SIGNATURE_FLAG_LOCAL_ROOT_SIGNATURE,
            "DENY_AMPLIFICATION_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS
            }
            "DENY_MESH_SHADER_ROOT_ACCESS" => {
                D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
            }
            "CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED" => {
                D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
            }
            "SAMPLER_HEAP_DIRECTLY_INDEXED" => {
                D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
            }
            other => return Err(format!("unknown RootFlags value `{other}`")),
        };
        out |= bit;
    }
    Ok(out)
}

fn parse_range_flags(val: &str) -> Result<D3D12_DESCRIPTOR_RANGE_FLAGS, String> {
    let mut out = D3D12_DESCRIPTOR_RANGE_FLAG_NONE;
    for raw in val.split('|') {
        let tok = raw.trim();
        if tok.is_empty() || tok == "0" || tok == "NONE" {
            continue;
        }
        let bit = match tok {
            "DESCRIPTORS_VOLATILE" => D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE,
            "DATA_VOLATILE" => D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            "DATA_STATIC_WHILE_SET_AT_EXECUTE" => {
                D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
            }
            "DATA_STATIC" => D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC,
            "DESCRIPTORS_STATIC_KEEPING_BUFFER_BOUNDS_CHECKS" => {
                D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_STATIC_KEEPING_BUFFER_BOUNDS_CHECKS
            }
            other => return Err(format!("unknown descriptor range flag `{other}`")),
        };
        out |= bit;
    }
    Ok(out)
}

fn parse_root_descriptor_flags(val: &str) -> Result<D3D12_ROOT_DESCRIPTOR_FLAGS, String> {
    let mut out = D3D12_ROOT_DESCRIPTOR_FLAG_NONE;
    for raw in val.split('|') {
        let tok = raw.trim();
        if tok.is_empty() || tok == "0" || tok == "NONE" {
            continue;
        }
        let bit = match tok {
            "DATA_VOLATILE" => D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            "DATA_STATIC_WHILE_SET_AT_EXECUTE" => {
                D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
            }
            "DATA_STATIC" => D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC,
            other => return Err(format!("unknown root descriptor flag `{other}`")),
        };
        out |= bit;
    }
    Ok(out)
}

fn parse_root_constants(args: &str) -> Result<ParsedParam, String> {
    let mut num_32bit_values: Option<u32> = None;
    let mut shader_register: Option<u32> = None;
    let mut register_space = 0u32;
    let mut visibility = D3D12_SHADER_VISIBILITY_ALL;
    for part in split_top_level(args)? {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "num32BitConstants" => {
                    num_32bit_values = Some(parse_u32_field(v, "num32BitConstants")?)
                }
                "space" => register_space = parse_u32_field(v, "space")?,
                "visibility" => visibility = parse_visibility(v)?,
                other => return Err(format!("unknown RootConstants key `{other}`")),
            }
        } else {
            shader_register = Some(parse_register(part, 'b')?);
        }
    }
    Ok(ParsedParam::Constants {
        shader_register: shader_register
            .ok_or_else(|| "RootConstants missing register `b<N>`".to_owned())?,
        register_space,
        num_32bit_values: num_32bit_values
            .ok_or_else(|| "RootConstants missing `num32BitConstants`".to_owned())?,
        visibility,
    })
}

fn parse_root_descriptor(
    param_type: D3D12_ROOT_PARAMETER_TYPE,
    prefix: char,
    args: &str,
) -> Result<ParsedParam, String> {
    let mut shader_register: Option<u32> = None;
    let mut register_space = 0u32;
    let mut flags = D3D12_ROOT_DESCRIPTOR_FLAG_NONE;
    let mut visibility = D3D12_SHADER_VISIBILITY_ALL;
    for part in split_top_level(args)? {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "space" => register_space = parse_u32_field(v, "space")?,
                "flags" => flags = parse_root_descriptor_flags(v)?,
                "visibility" => visibility = parse_visibility(v)?,
                other => return Err(format!("unknown root descriptor key `{other}`")),
            }
        } else {
            shader_register = Some(parse_register(part, prefix)?);
        }
    }
    Ok(ParsedParam::Descriptor {
        param_type,
        shader_register: shader_register
            .ok_or_else(|| format!("root descriptor missing register `{prefix}<N>`"))?,
        register_space,
        flags,
        visibility,
    })
}

fn parse_descriptor_range(clause: &str) -> Result<ParsedRange, String> {
    let (kind, args) = split_call(clause)?;
    let (range_type, prefix) = match kind {
        "CBV" => (D3D12_DESCRIPTOR_RANGE_TYPE_CBV, 'b'),
        "SRV" => (D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 't'),
        "UAV" => (D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 'u'),
        "Sampler" => (D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, 's'),
        other => return Err(format!("unknown DescriptorTable entry `{other}`")),
    };
    let mut base_shader_register: Option<u32> = None;
    let mut num_descriptors = 1u32;
    let mut register_space = 0u32;
    let mut flags = D3D12_DESCRIPTOR_RANGE_FLAG_NONE;
    let mut offset_in_descriptors = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;
    for part in split_top_level(args)? {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "numDescriptors" => {
                    let vt = v.trim();
                    num_descriptors = if vt.eq_ignore_ascii_case("unbounded") {
                        u32::MAX
                    } else {
                        parse_u32_field(vt, "numDescriptors")?
                    };
                }
                "space" => register_space = parse_u32_field(v, "space")?,
                "offset" => {
                    let vt = v.trim();
                    offset_in_descriptors = if vt == "DESCRIPTOR_RANGE_OFFSET_APPEND" {
                        D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND
                    } else {
                        parse_u32_field(vt, "offset")?
                    };
                }
                "flags" => flags = parse_range_flags(v)?,
                other => return Err(format!("unknown descriptor range key `{other}`")),
            }
        } else {
            base_shader_register = Some(parse_register(part, prefix)?);
        }
    }
    Ok(ParsedRange {
        range_type,
        num_descriptors,
        base_shader_register: base_shader_register
            .ok_or_else(|| format!("descriptor range `{kind}` missing register `{prefix}<N>`"))?,
        register_space,
        flags,
        offset_in_descriptors,
    })
}

fn parse_descriptor_table(args: &str) -> Result<ParsedParam, String> {
    let mut ranges = Vec::new();
    let mut visibility = D3D12_SHADER_VISIBILITY_ALL;
    for part in split_top_level(args)? {
        if let Some((k, v)) = part.split_once('=')
            && !part.contains('(')
        {
            match k.trim() {
                "visibility" => visibility = parse_visibility(v)?,
                other => return Err(format!("unknown DescriptorTable key `{other}`")),
            }
        } else {
            ranges.push(parse_descriptor_range(part)?);
        }
    }
    Ok(ParsedParam::Table { ranges, visibility })
}

fn parse_filter(val: &str) -> Result<D3D12_FILTER, String> {
    Ok(match val.trim() {
        "FILTER_MIN_MAG_MIP_POINT" => D3D12_FILTER_MIN_MAG_MIP_POINT,
        "FILTER_MIN_MAG_POINT_MIP_LINEAR" => D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR,
        "FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT" => D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT,
        "FILTER_MIN_POINT_MAG_MIP_LINEAR" => D3D12_FILTER_MIN_POINT_MAG_MIP_LINEAR,
        "FILTER_MIN_LINEAR_MAG_MIP_POINT" => D3D12_FILTER_MIN_LINEAR_MAG_MIP_POINT,
        "FILTER_MIN_LINEAR_MAG_POINT_MIP_LINEAR" => D3D12_FILTER_MIN_LINEAR_MAG_POINT_MIP_LINEAR,
        "FILTER_MIN_MAG_LINEAR_MIP_POINT" => D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT,
        "FILTER_MIN_MAG_MIP_LINEAR" => D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        "FILTER_ANISOTROPIC" => D3D12_FILTER_ANISOTROPIC,
        "FILTER_COMPARISON_MIN_MAG_MIP_POINT" => D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT,
        "FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT" => {
            D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT
        }
        "FILTER_COMPARISON_MIN_MAG_MIP_LINEAR" => D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR,
        "FILTER_COMPARISON_ANISOTROPIC" => D3D12_FILTER_COMPARISON_ANISOTROPIC,
        other => return Err(format!("unknown sampler filter `{other}`")),
    })
}

fn parse_address(val: &str) -> Result<D3D12_TEXTURE_ADDRESS_MODE, String> {
    Ok(match val.trim() {
        "TEXTURE_ADDRESS_WRAP" => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        "TEXTURE_ADDRESS_MIRROR" => D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
        "TEXTURE_ADDRESS_CLAMP" => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        "TEXTURE_ADDRESS_BORDER" => D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        "TEXTURE_ADDRESS_MIRROR_ONCE" => D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
        other => return Err(format!("unknown texture address mode `{other}`")),
    })
}

fn parse_comparison(val: &str) -> Result<D3D12_COMPARISON_FUNC, String> {
    Ok(match val.trim() {
        "COMPARISON_NEVER" => D3D12_COMPARISON_FUNC_NEVER,
        "COMPARISON_LESS" => D3D12_COMPARISON_FUNC_LESS,
        "COMPARISON_EQUAL" => D3D12_COMPARISON_FUNC_EQUAL,
        "COMPARISON_LESS_EQUAL" => D3D12_COMPARISON_FUNC_LESS_EQUAL,
        "COMPARISON_GREATER" => D3D12_COMPARISON_FUNC_GREATER,
        "COMPARISON_NOT_EQUAL" => D3D12_COMPARISON_FUNC_NOT_EQUAL,
        "COMPARISON_GREATER_EQUAL" => D3D12_COMPARISON_FUNC_GREATER_EQUAL,
        "COMPARISON_ALWAYS" => D3D12_COMPARISON_FUNC_ALWAYS,
        other => return Err(format!("unknown sampler comparison `{other}`")),
    })
}

fn parse_border(val: &str) -> Result<D3D12_STATIC_BORDER_COLOR, String> {
    Ok(match val.trim() {
        "STATIC_BORDER_COLOR_TRANSPARENT_BLACK" => D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        "STATIC_BORDER_COLOR_OPAQUE_BLACK" => D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK,
        "STATIC_BORDER_COLOR_OPAQUE_WHITE" => D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
        other => return Err(format!("unknown sampler border colour `{other}`")),
    })
}

fn parse_f32_field(val: &str, name: &str) -> Result<f32, String> {
    let v = val.trim();
    v.strip_suffix(['f', 'F'])
        .unwrap_or(v)
        .parse::<f32>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("invalid number for `{name}`: `{v}`"))
}

/// `StaticSampler(s0, ...)`: what is left out has the value HLSL's grammar gives it.
fn parse_static_sampler(args: &str) -> Result<D3D12_STATIC_SAMPLER_DESC, String> {
    let mut sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_ANISOTROPIC,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MipLODBias: 0.0,
        MaxAnisotropy: 16,
        ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
        BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
        MinLOD: 0.0,
        MaxLOD: D3D12_FLOAT32_MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let mut named = false;
    for part in split_top_level(args)? {
        let Some((k, v)) = part.split_once('=') else {
            sampler.ShaderRegister = parse_register(part, 's')?;
            named = true;
            continue;
        };
        match k.trim() {
            "filter" => sampler.Filter = parse_filter(v)?,
            "addressU" => sampler.AddressU = parse_address(v)?,
            "addressV" => sampler.AddressV = parse_address(v)?,
            "addressW" => sampler.AddressW = parse_address(v)?,
            "mipLODBias" => sampler.MipLODBias = parse_f32_field(v, "mipLODBias")?,
            "maxAnisotropy" => sampler.MaxAnisotropy = parse_u32_field(v, "maxAnisotropy")?,
            "comparisonFunc" => sampler.ComparisonFunc = parse_comparison(v)?,
            "borderColor" => sampler.BorderColor = parse_border(v)?,
            "minLOD" => sampler.MinLOD = parse_f32_field(v, "minLOD")?,
            "maxLOD" => sampler.MaxLOD = parse_f32_field(v, "maxLOD")?,
            "space" => sampler.RegisterSpace = parse_u32_field(v, "space")?,
            "visibility" => sampler.ShaderVisibility = parse_visibility(v)?,
            other => return Err(format!("unknown StaticSampler key `{other}`")),
        }
    }
    if named {
        Ok(sampler)
    } else {
        Err("StaticSampler missing register `s<N>`".to_owned())
    }
}

fn parse_root_signature_text(text: &str) -> Result<ParsedRootSig, String> {
    let mut flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;
    let mut params = Vec::new();
    let mut samplers = Vec::new();
    for clause in split_top_level(text)? {
        let (kind, args) = split_call(clause)?;
        match kind {
            "RootFlags" => flags |= parse_root_flags(args)?,
            "RootConstants" => params.push(parse_root_constants(args)?),
            "CBV" => params.push(parse_root_descriptor(
                D3D12_ROOT_PARAMETER_TYPE_CBV,
                'b',
                args,
            )?),
            "SRV" => params.push(parse_root_descriptor(
                D3D12_ROOT_PARAMETER_TYPE_SRV,
                't',
                args,
            )?),
            "UAV" => params.push(parse_root_descriptor(
                D3D12_ROOT_PARAMETER_TYPE_UAV,
                'u',
                args,
            )?),
            "DescriptorTable" => params.push(parse_descriptor_table(args)?),
            "StaticSampler" => samplers.push(parse_static_sampler(args)?),
            other => return Err(format!("unsupported root signature clause `{other}`")),
        }
    }
    Ok(ParsedRootSig {
        flags,
        params,
        samplers,
    })
}

/// For the tests of the passes that make their root signature here: asserts that
/// what this file makes of `hlsl`'s text is, field by field, what Microsoft's
/// compiler wrote into `code`, the same shader compiled.
#[cfg(test)]
pub(crate) fn assert_as_compiled(code: &[u8], hlsl: &str) {
    use windows::Win32::Graphics::Direct3D::Fxc::{D3D_BLOB_ROOT_SIGNATURE, D3DGetBlobPart};

    let text = extract_rs_text(hlsl).expect("the root signature's text is found");
    let parsed = parse_root_signature_text(&text).expect("the root signature's text is read");
    // SAFETY: the shader's bytes and their length.
    let part =
        unsafe { D3DGetBlobPart(code.as_ptr().cast(), code.len(), D3D_BLOB_ROOT_SIGNATURE, 0) }
            .expect("the compiler wrote a root signature");
    let (version, compiled) =
        read_back(&blob_bytes(Some(part)).expect("the root signature's bytes"));
    let newer = serialize_1_1(&parsed).expect("serializes as version 1.1");
    let older = serialize_1_0(&parsed).expect("serializes as version 1.0");
    // Read as 1.1, one written as 1.0 has 1.0's flags: compared with the like.
    let ours = if version == D3D_ROOT_SIGNATURE_VERSION_1_0 {
        &older
    } else {
        &newer
    };
    assert_eq!(read_back(ours).1, compiled, "{text}");
    for form in [&older, &newer] {
        assert_eq!(read_back(form).1.samplers, compiled.samplers, "{text}");
    }
}

/// A serialized root signature as this file describes one, and the version it was written as.
#[cfg(test)]
fn read_back(bytes: &[u8]) -> (D3D_ROOT_SIGNATURE_VERSION, ParsedRootSig) {
    use windows::core::Interface;

    /// The `n` things at `p`, which may be null where there are none.
    fn all<T: Copy>(p: *const T, n: u32) -> Vec<T> {
        if n == 0 {
            return Vec::new();
        }
        // SAFETY: the reader's own array of `n`, copied while the reader lives.
        unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
    }

    let mut raw = std::ptr::null_mut();
    // SAFETY: the bytes and their length; the out pointer is ours.
    let made = unsafe {
        D3D12CreateVersionedRootSignatureDeserializer(
            bytes.as_ptr().cast(),
            bytes.len(),
            &ID3D12VersionedRootSignatureDeserializer::IID,
            &mut raw,
        )
    };
    made.expect("a serialized root signature");
    // SAFETY: the interface asked for, with the reference the call gave it.
    let reader = unsafe { ID3D12VersionedRootSignatureDeserializer::from_raw(raw) };
    // SAFETY: the descriptions live as long as `reader`; version 1.1 is asked for, so that arm of
    // the union is the one filled, and each parameter's is by its type.
    unsafe {
        let version = (*reader.GetUnconvertedRootSignatureDesc()).Version;
        let desc = reader
            .GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1)
            .expect("read as version 1.1");
        let desc = (*desc).Anonymous.Desc_1_1;
        let params = all(desc.pParameters, desc.NumParameters)
            .into_iter()
            .map(|p| match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => ParsedParam::Constants {
                    shader_register: p.Anonymous.Constants.ShaderRegister,
                    register_space: p.Anonymous.Constants.RegisterSpace,
                    num_32bit_values: p.Anonymous.Constants.Num32BitValues,
                    visibility: p.ShaderVisibility,
                },
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                    let table = p.Anonymous.DescriptorTable;
                    ParsedParam::Table {
                        ranges: all(table.pDescriptorRanges, table.NumDescriptorRanges)
                            .into_iter()
                            .map(|r| ParsedRange {
                                range_type: r.RangeType,
                                num_descriptors: r.NumDescriptors,
                                base_shader_register: r.BaseShaderRegister,
                                register_space: r.RegisterSpace,
                                flags: r.Flags,
                                offset_in_descriptors: r.OffsetInDescriptorsFromTableStart,
                            })
                            .collect(),
                        visibility: p.ShaderVisibility,
                    }
                }
                param_type => ParsedParam::Descriptor {
                    param_type,
                    shader_register: p.Anonymous.Descriptor.ShaderRegister,
                    register_space: p.Anonymous.Descriptor.RegisterSpace,
                    flags: p.Anonymous.Descriptor.Flags,
                    visibility: p.ShaderVisibility,
                },
            })
            .collect();
        let samplers = all(desc.pStaticSamplers, desc.NumStaticSamplers);
        (
            version,
            ParsedRootSig {
                flags: desc.Flags,
                params,
                samplers,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_defaults_on_and_primary_beats_alias() {
        assert!(fallback_enabled_in(None, None));
        assert!(!fallback_enabled_in(Some(OsStr::new("0")), None));
        assert!(!fallback_enabled_in(None, Some(OsStr::new("0"))));
        assert!(fallback_enabled_in(
            Some(OsStr::new("1")),
            Some(OsStr::new("0"))
        ));
        assert!(!fallback_enabled_in(
            Some(OsStr::new("0")),
            Some(OsStr::new("1"))
        ));
        assert!(!fallback_enabled_in(
            Some(OsStr::new("")),
            Some(OsStr::new("0"))
        ));
    }

    #[test]
    fn parses_all_five_layer_shader_root_signatures() {
        // 1. ambient.rs main compute pass
        let ambient_src = r#"
#define RS "RootConstants(num32BitConstants=13, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
[RootSignature(RS)]
void keep() {}
"#;
        let rs = extract_rs_text(ambient_src).expect("ambient RS extracted");
        let parsed = parse_root_signature_text(&rs).expect("ambient RS parsed");
        assert_eq!(parsed.flags, D3D12_ROOT_SIGNATURE_FLAG_NONE);
        assert_eq!(parsed.params.len(), 5);
        assert_eq!(
            parsed.params[0],
            ParsedParam::Constants {
                shader_register: 0,
                register_space: 0,
                num_32bit_values: 13,
                visibility: D3D12_SHADER_VISIBILITY_ALL,
            }
        );
        assert_eq!(
            parsed.params[1],
            ParsedParam::Table {
                ranges: vec![ParsedRange {
                    range_type: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    num_descriptors: 1,
                    base_shader_register: 0,
                    register_space: 0,
                    flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE,
                    offset_in_descriptors: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                }],
                visibility: D3D12_SHADER_VISIBILITY_ALL,
            }
        );
        assert_eq!(
            parsed.params[2],
            ParsedParam::Table {
                ranges: vec![ParsedRange {
                    range_type: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    num_descriptors: 1,
                    base_shader_register: 0,
                    register_space: 0,
                    flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
                    offset_in_descriptors: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                }],
                visibility: D3D12_SHADER_VISIBILITY_ALL,
            }
        );
        assert_eq!(
            parsed.params[3],
            ParsedParam::Descriptor {
                param_type: D3D12_ROOT_PARAMETER_TYPE_UAV,
                shader_register: 1,
                register_space: 0,
                flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                visibility: D3D12_SHADER_VISIBILITY_ALL,
            }
        );
        assert_eq!(
            parsed.params[4],
            ParsedParam::Descriptor {
                param_type: D3D12_ROOT_PARAMETER_TYPE_UAV,
                shader_register: 2,
                register_space: 0,
                flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                visibility: D3D12_SHADER_VISIBILITY_ALL,
            }
        );

        // 2. ambient.rs neutral pass
        let neutral_src = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(UAV(u0))"
[RootSignature(RS)]
void neutral() {}
"#;
        let neutral = parse_root_signature_text(&extract_rs_text(neutral_src).unwrap()).unwrap();
        assert_eq!(neutral.params.len(), 2);

        // 3. overlay.rs translucent menu blitter
        let overlay_src = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=1), visibility=SHADER_VISIBILITY_PIXEL), RootConstants(num32BitConstants=2, b0, visibility=SHADER_VISIBILITY_PIXEL)"
[RootSignature(RS)]
float4 ps() : SV_Target { return 0; }
"#;
        let overlay = parse_root_signature_text(&extract_rs_text(overlay_src).unwrap()).unwrap();
        assert_eq!(overlay.params.len(), 2);
        assert_eq!(
            overlay.params[0],
            ParsedParam::Table {
                ranges: vec![ParsedRange {
                    range_type: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    num_descriptors: 1,
                    base_shader_register: 0,
                    register_space: 0,
                    flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
                    offset_in_descriptors: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                }],
                visibility: D3D12_SHADER_VISIBILITY_PIXEL,
            }
        );
        assert_eq!(
            overlay.params[1],
            ParsedParam::Constants {
                shader_register: 0,
                register_space: 0,
                num_32bit_values: 2,
                visibility: D3D12_SHADER_VISIBILITY_PIXEL,
            }
        );

        // 4. reflect_fast.rs compute clear/clamp
        let reflect_src = r#"
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0)), UAV(u1)"
[RootSignature(RS)]
void room_clear() {}
"#;
        let reflect = parse_root_signature_text(&extract_rs_text(reflect_src).unwrap()).unwrap();
        assert_eq!(reflect.params.len(), 3);

        // 5. mesh_rest.rs empty inline attribute
        let mesh_rest_src = r#"
[RootSignature("")]
float4 vs(uint id : SV_VertexID) : SV_Position { return float4(2, 2, 2, 1); }
"#;
        let mesh_rest =
            parse_root_signature_text(&extract_rs_text(mesh_rest_src).unwrap()).unwrap();
        assert_eq!(mesh_rest.flags, D3D12_ROOT_SIGNATURE_FLAG_NONE);
        assert!(mesh_rest.params.is_empty());
    }

    #[test]
    fn handles_multiline_define_and_rejects_unknown_clauses() {
        let multi = "#define RS \"RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), \" \\\n    \"CBV(b1, space=2, flags=DATA_VOLATILE)\"\n";
        let rs = extract_rs_text(multi).expect("multiline RS extracted");
        let parsed = parse_root_signature_text(&rs).expect("multiline RS parsed");
        assert_eq!(
            parsed.flags,
            D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
        );
        assert_eq!(
            parsed.params,
            vec![ParsedParam::Descriptor {
                param_type: D3D12_ROOT_PARAMETER_TYPE_CBV,
                shader_register: 1,
                register_space: 2,
                flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                visibility: D3D12_SHADER_VISIBILITY_ALL,
            }]
        );

        assert!(parse_root_signature_text("UnknownClause(foo)").is_err());
        assert!(parse_root_signature_text("RootConstants(b0").is_err());
    }

    /// A sampler that says all, one that says nothing, and a macro with a name of its
    /// own, each against what Microsoft's compiler makes of the same text.
    #[test]
    fn a_static_sampler_is_described_as_the_compiler_writes_it() {
        const BODY: &str = r#"
Texture2D<float4> t : register(t0);
SamplerState s : register(s3, space1);
RWTexture2D<float4> u : register(u0);
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) { u[id.xy] = t.SampleLevel(s, float2(id.xy), 0); }
"#;
        let little = "StaticSampler(s3, space=1)";
        let much = "StaticSampler(s3, filter=FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT, \
                    addressU=TEXTURE_ADDRESS_MIRROR, addressV=TEXTURE_ADDRESS_BORDER, \
                    addressW=TEXTURE_ADDRESS_CLAMP, mipLODBias=-0.5f, maxAnisotropy=4, \
                    comparisonFunc=COMPARISON_GREATER, borderColor=STATIC_BORDER_COLOR_OPAQUE_BLACK, \
                    minLOD=1.0, maxLOD=7.5f, space=1, visibility=SHADER_VISIBILITY_ALL)";
        for (name, sampler) in [("RS", little), ("OTHER_RS", much)] {
            let source = format!(
                "#define {name} \"DescriptorTable(SRV(t0), UAV(u0)), {sampler}\"\n{}",
                BODY.replace(
                    "[numthreads",
                    &format!("[RootSignature({name})]\n[numthreads")
                )
            );
            let code = crate::host::compile(
                &source,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
            .expect("compiles");
            assert_as_compiled(&code, &source);
        }
        for wrong in [
            "",
            "filter=FILTER_ANISOTROPIC",
            "t0",
            "s0, filter=LINEAR",
            "s0, minLOD=x",
            "s0, colour=1",
        ] {
            assert!(parse_static_sampler(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn the_macro_an_attribute_names_is_the_one_read() {
        let source = "#define OTHER \"CBV(b0)\"\n#define MY_RS \"UAV(u1)\"\n[RootSignature(MY_RS)]\nvoid main() {}";
        assert_eq!(extract_rs_text(source).as_deref(), Some("UAV(u1)"));
        assert_eq!(macro_named("[RootSignature(\"CBV(b0)\")]"), None);
        assert_eq!(macro_named("[RootSignature(\"\")]"), None);
        assert_eq!(
            extract_rs_text("[RootSignature(GONE)] void main() {}"),
            None
        );
    }
}
