//! Native reader for the IFR inside a raw `.efi` setup module (no IFRExtractor needed at run time).
//!
//! The module carries UEFI HII package lists: a 20-byte header (GUID + total length) followed by
//! packages (3-byte length + 1-byte type + body) up to an End package (0xDF). A Forms package
//! (type 2) holds the IFR opcodes; a Strings package (type 4) holds the text for each language.
//! Lists are found by validating the package chain, not by trusting any file offset.
//!
//! Only the opcodes `ifr.rs` models are decoded; everything else is skipped by length. The
//! result is the same `IfrDoc` the text parser produces (tests compare the two).

use crate::ifr::{Form, IfrDoc, IfrOption, Kind, Question, VarStore};

const PKG_FORMS: u8 = 0x02;
const PKG_STRINGS: u8 = 0x04;
const PKG_END: u8 = 0xDF;

#[derive(Debug)]
pub enum EfiError {
    NoPackageLists,
    NoFormPackage,
    BadOpcodeStream(usize),
}

impl std::fmt::Display for EfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EfiError::NoPackageLists => write!(f, "no HII package list found in the module"),
            EfiError::NoFormPackage => write!(f, "no HII forms package found in the module"),
            EfiError::BadOpcodeStream(at) => write!(f, "malformed IFR opcode stream at file offset 0x{at:X}"),
        }
    }
}

impl std::error::Error for EfiError {}

#[derive(Debug, Clone)]
pub struct Package {
    pub offset: usize,
    pub len: usize,
    pub kind: u8,
}

/// One validated HII package list.
#[derive(Debug, Clone)]
pub struct PackageList {
    pub offset: usize,
    pub len: usize,
    pub packages: Vec<Package>,
}

fn u16le(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?))
}

fn u32le(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?))
}

fn u24le(d: &[u8], i: usize) -> Option<usize> {
    let b = d.get(i..i + 3)?;
    Some(b[0] as usize | (b[1] as usize) << 8 | (b[2] as usize) << 16)
}

/// Walk the package chain at `start`; Some(packages) only when it ends with an End package
/// exactly at `end`.
fn walk_chain(d: &[u8], start: usize, end: usize) -> Option<Vec<Package>> {
    let mut pos = start;
    let mut out = Vec::new();
    while pos + 4 <= end {
        let len = u24le(d, pos)?;
        let kind = *d.get(pos + 3)?;
        if len < 4 || pos + len > end {
            return None;
        }
        out.push(Package { offset: pos, len, kind });
        pos += len;
        if kind == PKG_END {
            return if pos == end { Some(out) } else { None };
        }
    }
    None
}

/// Find every validated package list that contains at least one Forms package.
pub fn find_package_lists(d: &[u8]) -> Vec<PackageList> {
    let mut lists = Vec::new();
    let mut h = 0usize;
    while h + 24 <= d.len() {
        // cheap pre-check: first package must have a plausible type (forms/strings/etc.)
        let first_kind = d[h + 20 + 3];
        if matches!(first_kind, 1..=9 | 0xDF) {
            if let (Some(total), Some(first_len)) = (u32le(d, h + 16), u24le(d, h + 20)) {
                let total = total as usize;
                if total >= 24 && h + total <= d.len() && first_len >= 4 && first_len + 20 <= total {
                    if let Some(packages) = walk_chain(d, h + 20, h + total) {
                        if packages.iter().any(|p| p.kind == PKG_FORMS) {
                            lists.push(PackageList { offset: h, len: total, packages });
                            h += total; // do not look for lists inside this one
                            continue;
                        }
                    }
                }
            }
        }
        h += 1;
    }
    lists
}

/// UCS-2 / SCSU string table of one Strings package, indexed by StringId (0 = empty).
fn parse_strings(d: &[u8], p: &Package) -> Option<(String, Vec<Option<String>>)> {
    let base = p.offset;
    let end = p.offset + p.len;
    let hdr_size = u32le(d, base + 4)? as usize;
    let info_off = u32le(d, base + 8)? as usize;
    // language name: ASCII, NUL terminated, right after the 16-entry language window
    let lang_at = base + 46;
    if lang_at >= end || hdr_size > p.len || info_off > p.len {
        return None;
    }
    let lang_end = d[lang_at..end].iter().position(|b| *b == 0)? + lang_at;
    let lang = String::from_utf8_lossy(&d[lang_at..lang_end]).to_string();

    let mut strings: Vec<Option<String>> = vec![Some(String::new())]; // id 0 is "no string"
    let mut i = base + info_off;
    let ucs2 = |i: &mut usize| -> Option<String> {
        let mut units = Vec::new();
        loop {
            let u = u16le(d, *i)?;
            *i += 2;
            if u == 0 {
                break;
            }
            units.push(u);
        }
        Some(String::from_utf16_lossy(&units))
    };
    let scsu = |i: &mut usize| -> Option<String> {
        let mut bytes = Vec::new();
        loop {
            let b = *d.get(*i)?;
            *i += 1;
            if b == 0 {
                break;
            }
            bytes.push(b);
        }
        Some(bytes.iter().map(|b| *b as char).collect())
    };
    while i < end {
        let block = d[i];
        i += 1;
        match block {
            0x00 => break, // end
            0x10 => strings.push(Some(scsu(&mut i)?)),
            0x11 => {
                i += 1; // font id
                strings.push(Some(scsu(&mut i)?))
            }
            0x12 | 0x13 => {
                if block == 0x13 {
                    i += 1;
                }
                let n = u16le(d, i)? as usize;
                i += 2;
                for _ in 0..n {
                    strings.push(Some(scsu(&mut i)?));
                }
            }
            0x14 => strings.push(Some(ucs2(&mut i)?)),
            0x15 => {
                i += 1;
                strings.push(Some(ucs2(&mut i)?))
            }
            0x16 | 0x17 => {
                if block == 0x17 {
                    i += 1;
                }
                let n = u16le(d, i)? as usize;
                i += 2;
                for _ in 0..n {
                    strings.push(Some(ucs2(&mut i)?));
                }
            }
            0x20 => {
                // duplicate of another string id
                let src = u16le(d, i)? as usize;
                i += 2;
                let dup = strings.get(src).cloned().flatten();
                strings.push(dup);
            }
            0x21 => {
                let n = u16le(d, i)? as usize;
                i += 2;
                strings.extend(std::iter::repeat_n(None, n));
            }
            0x22 => {
                let n = *d.get(i)? as usize;
                i += 1;
                strings.extend(std::iter::repeat_n(None, n));
            }
            // extension blocks (fonts, images): skip by their own length, they carry no string id
            0x30 => {
                let len = *d.get(i + 1)? as usize;
                i = i - 1 + len;
            }
            0x31 => {
                let len = u16le(d, i + 1)? as usize;
                i = i - 1 + len;
            }
            0x32 => {
                let len = u32le(d, i + 1)? as usize;
                i = i - 1 + len;
            }
            _ => return None,
        }
    }
    Some((lang, strings))
}

struct Ops<'a> {
    strings: &'a [Option<String>],
}

impl Ops<'_> {
    /// String id -> text. Id 0 is "no string"; an id the package does not define reads as
    /// "InvalidId", which is what IFRExtractor prints too.
    fn s(&self, id: u16) -> String {
        match self.strings.get(id as usize) {
            Some(Some(t)) => t.clone(),
            _ if id == 0 => String::new(),
            _ => "InvalidId".to_string(),
        }
    }
}

fn read_var(d: &[u8], at: usize, bytes: usize) -> Option<u64> {
    let b = d.get(at..at + bytes)?;
    Some(b.iter().enumerate().fold(0u64, |v, (i, x)| v | (*x as u64) << (8 * i)))
}

fn guid_string(g: &[u8]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
        u16::from_le_bytes([g[4], g[5]]),
        u16::from_le_bytes([g[6], g[7]]),
        g[8],
        g[9],
        g[10],
        g[11],
        g[12],
        g[13],
        g[14],
        g[15]
    )
}

fn cstr(d: &[u8], at: usize, end: usize) -> String {
    let n = d[at..end].iter().position(|b| *b == 0).unwrap_or(end - at);
    String::from_utf8_lossy(&d[at..at + n]).to_string()
}

/// Decode the opcodes of one Forms package into an `IfrDoc`.
fn parse_forms(d: &[u8], pkg: &Package, strings: &[Option<String>]) -> Result<IfrDoc, EfiError> {
    let ops = Ops { strings };
    let mut doc = IfrDoc::default();
    let mut refs: Vec<(usize, u16)> = Vec::new();
    let mut cur_form: Option<usize> = None;
    let mut cur_oneof: Option<usize> = None;
    let end = pkg.offset + pkg.len;
    let mut i = pkg.offset + 4;
    while i < end {
        let op = d[i];
        let len = (*d.get(i + 1).ok_or(EfiError::BadOpcodeStream(i))? & 0x7F) as usize;
        if len < 2 || i + len > end {
            return Err(EfiError::BadOpcodeStream(i));
        }
        let bad = || EfiError::BadOpcodeStream(i);
        match op {
            0x24 | 0x26 => {
                // VarStore: guid(16) id size name | VarStoreEfi: id guid(16) attrs size name
                let vs = if op == 0x24 {
                    VarStore {
                        id: u16le(d, i + 18).ok_or_else(bad)?,
                        guid: guid_string(d.get(i + 2..i + 18).ok_or_else(bad)?),
                        size: u16le(d, i + 20).ok_or_else(bad)? as u32,
                        name: cstr(d, i + 22, i + len),
                        efi: false,
                    }
                } else {
                    VarStore {
                        id: u16le(d, i + 2).ok_or_else(bad)?,
                        guid: guid_string(d.get(i + 4..i + 20).ok_or_else(bad)?),
                        size: u16le(d, i + 24).ok_or_else(bad)? as u32,
                        name: cstr(d, i + 26, i + len),
                        efi: true,
                    }
                };
                doc.varstores.push(vs);
            }
            0x01 => {
                let id = u16le(d, i + 2).ok_or_else(bad)?;
                let title = ops.s(u16le(d, i + 4).ok_or_else(bad)?);
                doc.forms.push(Form { id, path: vec![title.clone()], title });
                cur_form = Some(doc.forms.len() - 1);
                cur_oneof = None;
            }
            0x05 | 0x07 | 0x06 | 0x1C => {
                cur_oneof = None;
                let kind = match op {
                    0x05 => Kind::OneOf,
                    0x07 => Kind::Numeric,
                    0x06 => Kind::CheckBox,
                    _ => Kind::String,
                };
                if let Some(form) = cur_form {
                    let prompt = ops.s(u16le(d, i + 2).ok_or_else(bad)?);
                    let help = ops.s(u16le(d, i + 4).ok_or_else(bad)?);
                    let mut q = Question {
                        kind,
                        prompt,
                        help,
                        id: u16le(d, i + 6).ok_or_else(bad)?,
                        varstore_id: u16le(d, i + 8).ok_or_else(bad)?,
                        offset: u16le(d, i + 10).ok_or_else(bad)? as u32,
                        size_bits: 0,
                        min: None,
                        max: None,
                        step: None,
                        max_chars: 0,
                        options: Vec::new(),
                        form,
                        addr: i as u64,
                    };
                    match kind {
                        Kind::OneOf | Kind::Numeric => {
                            let flags = *d.get(i + 13).ok_or_else(bad)?;
                            let bytes = 1usize << (flags & 3);
                            q.size_bits = bytes as u32 * 8;
                            q.min = Some(read_var(d, i + 14, bytes).ok_or_else(bad)?);
                            q.max = Some(read_var(d, i + 14 + bytes, bytes).ok_or_else(bad)?);
                            q.step = Some(read_var(d, i + 14 + 2 * bytes, bytes).ok_or_else(bad)?);
                        }
                        Kind::CheckBox => q.size_bits = 8,
                        Kind::String => q.max_chars = *d.get(i + 14).ok_or_else(bad)? as u32,
                    }
                    doc.questions.push(q);
                    if kind == Kind::OneOf {
                        cur_oneof = Some(doc.questions.len() - 1);
                    }
                }
            }
            0x09 => {
                if let Some(qi) = cur_oneof {
                    let flags = *d.get(i + 4).ok_or_else(bad)?;
                    let ty = *d.get(i + 5).ok_or_else(bad)?;
                    let bytes = match ty {
                        0x00 | 0x04 => 1,
                        0x01 => 2,
                        0x02 => 4,
                        0x03 => 8,
                        _ => 0,
                    };
                    if bytes > 0 {
                        let value = read_var(d, i + 6, bytes).ok_or_else(bad)?;
                        doc.questions[qi].options.push(IfrOption { text: ops.s(u16le(d, i + 2).ok_or_else(bad)?), value, default: flags & 0x10 != 0 });
                    }
                }
            }
            0x0F => {
                cur_oneof = None;
                if let (Some(f), Some(target)) = (cur_form, u16le(d, i + 13)) {
                    if target != 0 {
                        refs.push((f, target));
                    }
                }
            }
            _ => {}
        }
        i += len;
    }
    if i != end {
        return Err(EfiError::BadOpcodeStream(i));
    }
    doc.compute_form_paths(&refs);
    Ok(doc)
}

/// Every Forms package in the module as an `IfrDoc`, strings taken from `lang` (e.g. "en-US")
/// of the same package list, or the first language when `lang` is not present.
pub fn parse_efi(data: &[u8], lang: &str) -> Result<Vec<IfrDoc>, EfiError> {
    let lists = find_package_lists(data);
    if lists.is_empty() {
        return Err(EfiError::NoPackageLists);
    }
    let mut docs = Vec::new();
    for l in &lists {
        let tables: Vec<(String, Vec<Option<String>>)> = l.packages.iter().filter(|p| p.kind == PKG_STRINGS).filter_map(|p| parse_strings(data, p)).collect();
        let table = tables.iter().find(|(lg, _)| lg == lang).or_else(|| tables.first());
        let strings: &[Option<String>] = table.map(|t| t.1.as_slice()).unwrap_or(&[]);
        for p in l.packages.iter().filter(|p| p.kind == PKG_FORMS) {
            let mut doc = parse_forms(data, p, strings)?;
            doc.header = Some(format!("native .efi reader, package list at 0x{:X}, strings {}", l.offset, table.map(|t| t.0.as_str()).unwrap_or("none")));
            docs.push(doc);
        }
    }
    if docs.is_empty() {
        return Err(EfiError::NoFormPackage);
    }
    Ok(docs)
}

/// Convenience: the `IfrDoc` from `data` that holds a VarStore with this name.
pub fn parse_efi_for_var(data: &[u8], lang: &str, var_name: &str) -> Result<IfrDoc, EfiError> {
    parse_efi(data, lang)?.into_iter().find(|d| d.varstore_by_name(var_name).is_some()).ok_or(EfiError::NoFormPackage)
}
