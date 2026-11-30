//! Parser for IFRExtractor-RS (verbose) text output.
//!
//! The text is one record per IFR opcode: `0x55498: <tabs>Op Key: value, ... { hex bytes }`.
//! Help strings may span several lines, so a record runs until the next line that starts with
//! `0x<hex>: `. Opcodes this parser does not model are skipped (tolerated), never an error.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarStore {
    pub id: u16,
    pub guid: String,
    pub name: String,
    pub size: u32,
    /// `VarStoreEfi` (backed directly by a named EFI variable) rather than a buffer store.
    pub efi: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    OneOf,
    Numeric,
    CheckBox,
    String,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::OneOf => "oneof",
            Kind::Numeric => "numeric",
            Kind::CheckBox => "checkbox",
            Kind::String => "string",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfrOption {
    pub text: String,
    pub value: u64,
    pub default: bool,
}

#[derive(Debug, Clone)]
pub struct Question {
    pub kind: Kind,
    pub prompt: String,
    pub help: String,
    pub id: u16,
    pub varstore_id: u16,
    /// VarOffset (OneOf/Numeric/CheckBox) or VarStoreInfo (String): byte offset in the variable.
    pub offset: u32,
    /// Storage width in bits for OneOf/Numeric (8/16/32/64). CheckBox is 8. String: 0.
    pub size_bits: u32,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub step: Option<u64>,
    /// String questions: capacity in UTF-16 code units (MaxSize).
    pub max_chars: u32,
    pub options: Vec<IfrOption>,
    /// Index into `IfrDoc::forms`.
    pub form: usize,
    /// IFR file address of the opcode (for audit trails only).
    pub addr: u64,
}

impl Question {
    /// Bytes this question occupies in its variable.
    pub fn byte_len(&self) -> u32 {
        match self.kind {
            Kind::String => self.max_chars * 2,
            _ => (self.size_bits / 8).max(1),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Form {
    pub id: u16,
    pub title: String,
    /// Titles from the root form down to this one, found by following `Ref` opcodes.
    /// Just `[title]` when no reference path was found.
    pub path: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct IfrDoc {
    /// The `Program version: ..., SHA256: ...` header line, if present.
    pub header: Option<String>,
    pub varstores: Vec<VarStore>,
    pub forms: Vec<Form>,
    pub questions: Vec<Question>,
    /// Records whose opcode this parser skipped, by opcode name (diagnostics only).
    pub skipped_ops: HashMap<String, usize>,
}

struct Record {
    addr: u64,
    indent: usize,
    body: String,
}

fn split_records(text: &str) -> (Option<String>, Vec<Record>) {
    let mut header = None;
    let mut recs: Vec<Record> = Vec::new();
    for line in text.lines() {
        if let Some((addr, rest)) = record_start(line) {
            let indent = rest.bytes().take_while(|b| *b == b'\t').count();
            recs.push(Record { addr, indent, body: rest[indent..].to_string() });
        } else if let Some(last) = recs.last_mut() {
            last.body.push('\n');
            last.body.push_str(line);
        } else if line.starts_with("Program version") {
            header = Some(line.trim().to_string());
        }
    }
    (header, recs)
}

fn record_start(line: &str) -> Option<(u64, &str)> {
    let rest = line.strip_prefix("0x")?;
    let end = rest.find(": ")?;
    if end == 0 || end > 16 || !rest[..end].bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let addr = u64::from_str_radix(&rest[..end], 16).ok()?;
    Some((addr, &rest[end + 2..]))
}

fn parse_num(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

/// Value of `key: value` in a `, `-separated list (value ends at the next `, `).
fn kv<'a>(fields: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}: ");
    let mut from = 0;
    while let Some(p) = fields[from..].find(&needle) {
        let at = from + p;
        let at_boundary = at == 0 || fields[..at].ends_with(", ") || fields[..at].ends_with(' ');
        if at_boundary {
            let v = &fields[at + needle.len()..];
            let end = v.find(", ").unwrap_or(v.len());
            return Some(v[..end].trim());
        }
        from = at + needle.len();
    }
    None
}

/// Split `Op rest { hex }` into (op, fields-without-hex).
fn split_op(body: &str) -> (&str, &str) {
    let op_end = body.find([' ', '{']).unwrap_or(body.len());
    let op = &body[..op_end];
    let mut rest = body[op_end..].trim_start_matches(' ');
    // strip the trailing raw-bytes block
    if rest.trim_end().ends_with('}') {
        if let Some(i) = rest.rfind("{ ") {
            if i == 0 || rest[..i].ends_with(' ') {
                rest = rest[..i].trim_end();
            }
        }
    }
    (op, rest)
}

struct QuotedHead<'a> {
    prompt: &'a str,
    help: &'a str,
    tail: &'a str,
}

/// `Prompt: "p", Help: "h", Key: v, ...` where p and h may contain quotes and newlines.
fn quoted_head(fields: &str) -> Option<QuotedHead<'_>> {
    let p0 = fields.find("Prompt: \"")? + "Prompt: \"".len();
    let help_sep = p0 + fields[p0..].find("\", Help: \"")?;
    let h0 = help_sep + "\", Help: \"".len();
    let qf = fields.rfind("\", QuestionFlags: ")?;
    if qf < h0 {
        return None;
    }
    Some(QuotedHead {
        prompt: &fields[p0..help_sep],
        help: &fields[h0..qf],
        tail: &fields[qf + 3..],
    })
}

fn parse_question(kind: Kind, fields: &str, form: usize, addr: u64) -> Option<Question> {
    let head = quoted_head(fields)?;
    let t = head.tail;
    let id = parse_num(kv(t, "QuestionId")?)? as u16;
    let varstore_id = parse_num(kv(t, "VarStoreId")?)? as u16;
    let offset_key = if kind == Kind::String { "VarStoreInfo" } else { "VarOffset" };
    let offset = parse_num(kv(t, offset_key)?)? as u32;
    let size_bits = match kind {
        Kind::String => 0,
        Kind::CheckBox => 8,
        _ => parse_num(kv(t, "Size")?)? as u32,
    };
    Some(Question {
        kind,
        prompt: head.prompt.to_string(),
        help: head.help.to_string(),
        id,
        varstore_id,
        offset,
        size_bits,
        min: kv(t, "Min").and_then(parse_num),
        max: kv(t, "Max").and_then(parse_num),
        step: kv(t, "Step").and_then(parse_num),
        max_chars: if kind == Kind::String { kv(t, "MaxSize").and_then(parse_num).unwrap_or(0) as u32 } else { 0 },
        options: Vec::new(),
        form,
        addr,
    })
}

fn parse_option(fields: &str) -> Option<IfrOption> {
    let o0 = fields.find("Option: \"")? + "Option: \"".len();
    let sep = fields.rfind("\" Value: ")?;
    if sep < o0 {
        return None;
    }
    let vrest = &fields[sep + "\" Value: ".len()..];
    let vend = vrest.find(',').unwrap_or(vrest.len());
    let value = parse_num(&vrest[..vend])?;
    Some(IfrOption { text: fields[o0..sep].to_string(), value, default: vrest.split(',').any(|t| t.trim() == "Default") })
}

fn parse_varstore(fields: &str, efi: bool) -> Option<VarStore> {
    let guid = kv(fields, "Guid")?.to_string();
    let id = parse_num(kv(fields, "VarStoreId")?)? as u16;
    let size = parse_num(kv(fields, "Size")?)? as u32;
    let n0 = fields.find("Name: \"")? + "Name: \"".len();
    let name = fields[n0..].trim_end().trim_end_matches('"').to_string();
    Some(VarStore { id, guid, name, size, efi })
}

fn parse_form(fields: &str) -> Option<(u16, String)> {
    let id = parse_num(kv(fields, "FormId")?)? as u16;
    let t0 = fields.find("Title: \"")? + "Title: \"".len();
    let title = fields[t0..].trim_end().trim_end_matches('"').to_string();
    Some((id, title))
}

impl IfrDoc {
    pub fn parse(text: &str) -> IfrDoc {
        let (header, recs) = split_records(text);
        let mut doc = IfrDoc { header, ..Default::default() };
        // (from form index, target FormId)
        let mut refs: Vec<(usize, u16)> = Vec::new();
        // The OneOf that currently collects options, with its indent.
        let mut cur_oneof: Option<(usize, usize)> = None;
        let mut cur_form: Option<usize> = None;

        for r in &recs {
            let (op, fields) = split_op(&r.body);
            match op {
                "VarStore" | "VarStoreEfi" => {
                    if let Some(v) = parse_varstore(fields, op == "VarStoreEfi") {
                        doc.varstores.push(v);
                    }
                }
                "Form" => {
                    cur_oneof = None;
                    if let Some((id, title)) = parse_form(fields) {
                        doc.forms.push(Form { id, path: vec![title.clone()], title });
                        cur_form = Some(doc.forms.len() - 1);
                    }
                }
                "OneOf" | "Numeric" | "CheckBox" | "String" => {
                    cur_oneof = None;
                    let kind = match op {
                        "OneOf" => Kind::OneOf,
                        "Numeric" => Kind::Numeric,
                        "CheckBox" => Kind::CheckBox,
                        _ => Kind::String,
                    };
                    let form = match cur_form {
                        Some(f) => f,
                        None => continue,
                    };
                    match parse_question(kind, fields, form, r.addr) {
                        Some(q) => {
                            doc.questions.push(q);
                            if kind == Kind::OneOf {
                                cur_oneof = Some((doc.questions.len() - 1, r.indent));
                            }
                        }
                        None => *doc.skipped_ops.entry(format!("{op}(unparsed)")).or_default() += 1,
                    }
                }
                "OneOfOption" => {
                    if let Some((qi, indent)) = cur_oneof {
                        if r.indent > indent {
                            if let Some(o) = parse_option(fields) {
                                doc.questions[qi].options.push(o);
                            }
                        }
                    }
                }
                "Ref" => {
                    cur_oneof = None;
                    if let (Some(f), Some(target)) = (cur_form, kv(fields, "FormId").and_then(parse_num)) {
                        if target != 0 {
                            refs.push((f, target as u16));
                        }
                    }
                }
                // expression/structure opcodes and display-only items: nothing to keep
                "End" | "SuppressIf" | "GrayOutIf" | "DisableIf" | "EqIdVal" | "EqIdValList" | "EqIdId" | "Not"
                | "And" | "Or" | "True" | "False" | "Equal" | "NotEqual" | "LessThan" | "LessEqual"
                | "GreaterEqual" | "GreaterThan" | "QuestionRef1" | "Uint8" | "Uint16" | "Uint32" | "Uint64"
                | "BitwiseAnd" | "BitwiseOr" | "Default" | "DefaultStore" | "Subtitle" | "Text" | "Guid"
                | "FormSet" | "Value" => {}
                other => *doc.skipped_ops.entry(other.to_string()).or_default() += 1,
            }
        }
        doc.compute_form_paths(&refs);
        doc
    }

    /// Breadth-first from the first form over `Ref` edges; shortest path wins.
    pub(crate) fn compute_form_paths(&mut self, refs: &[(usize, u16)]) {
        if self.forms.is_empty() {
            return;
        }
        let by_id: HashMap<u16, Vec<usize>> = {
            let mut m: HashMap<u16, Vec<usize>> = HashMap::new();
            for (i, f) in self.forms.iter().enumerate() {
                m.entry(f.id).or_default().push(i);
            }
            m
        };
        let mut seen = vec![false; self.forms.len()];
        let mut queue = std::collections::VecDeque::new();
        seen[0] = true;
        queue.push_back(0usize);
        while let Some(cur) = queue.pop_front() {
            for (from, target) in refs {
                if *from != cur {
                    continue;
                }
                if let Some(cands) = by_id.get(target) {
                    // duplicate FormIds (same id twice) are ambiguous: take the first definition
                    let t = cands[0];
                    if !seen[t] {
                        seen[t] = true;
                        let mut p = self.forms[cur].path.clone();
                        p.push(self.forms[t].title.clone());
                        self.forms[t].path = p;
                        queue.push_back(t);
                    }
                }
            }
        }
    }

    pub fn varstore_by_name(&self, name: &str) -> Option<&VarStore> {
        self.varstores.iter().find(|v| v.name == name)
    }

    pub fn form_title(&self, q: &Question) -> &str {
        &self.forms[q.form].title
    }

    /// Typed-text twins: ASUS puts a `String` question directly before the number/enum question
    /// that shows the same value, same form, same variable, same prompt. Returns
    /// `(question index of the number/enum, question index of the String)`.
    pub fn text_twins(&self) -> HashMap<usize, usize> {
        let mut out = HashMap::new();
        let mut pending: Option<usize> = None;
        for (i, q) in self.questions.iter().enumerate() {
            if q.kind == Kind::String {
                pending = Some(i);
                continue;
            }
            if let Some(s) = pending.take() {
                let sq = &self.questions[s];
                let comparable = matches!(q.kind, Kind::Numeric | Kind::OneOf);
                if comparable && sq.form == q.form && sq.varstore_id == q.varstore_id && sq.prompt == q.prompt {
                    out.insert(i, s);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Program version: 1.6.1, Extraction mode: UEFI, SHA256: abc\n\
0x1: FormSet Guid: 7B59104A-C00D-4158-87FF-F04D6396A915, Title: \"Setup\", Help: \"Setup\" { 0E }\n\
0x2: \tVarStore Guid: A3A3B874-7636-4182-BA1E-F52C584494E3, VarStoreId: 0x26, Size: 0x2813, Name: \"VARSTORE_OCMR_SETTINGS_NAME\" { 24 }\n\
0x3: \tForm FormId: 0x1, Title: \"Root\" { 01 }\n\
0x4: \t\tRef Prompt: \"Sub\", Help: \"Sub\", QuestionFlags: 0x0, QuestionId: 0x1, VarStoreId: 0x0, VarStoreInfo: 0xFFFF, FormId: 0x2 { 0F }\n\
0x5: \tForm FormId: 0x2, Title: \"Sub\" { 01 }\n\
0x6: \t\tString Prompt: \"PPT Limit\", Help: \"PPT \"limit\" [W]\nsecond line\", QuestionFlags: 0x14, QuestionId: 0x2C8A, VarStoreId: 0x26, VarStoreInfo: 0xC6B, MinSize: 0x0, MaxSize: 0x14, Flags: 0x0 { 1C }\n\
0x7: \t\tNumeric Prompt: \"PPT Limit\", Help: \"PPT \"limit\" [W]\nsecond line\", QuestionFlags: 0x0, QuestionId: 0x7C, VarStoreId: 0x26, VarOffset: 0x46F, Flags: 0x12, Size: 32, Min: 0x0, Max: 0xFFFF, Step: 0x1 { 07 }\n\
0x8: \t\tOneOf Prompt: \"Mode\", Help: \"\", QuestionFlags: 0x10, QuestionId: 0x9, VarStoreId: 0x26, VarOffset: 0x10, Flags: 0x10, Size: 8, Min: 0x0, Max: 0x1, Step: 0x0 { 05 }\n\
0x9: \t\t\tOneOfOption Option: \"Auto\" Value: 255, Default { 09 }\n\
0xA: \t\t\tSuppressIf  { 0A 82 }\n\
0xB: \t\t\t\tOneOfOption Option: \"Say \"hi\"\" Value: 1 { 09 }\n\
0xC: \t\t\tEnd  { 29 02 }\n\
0xD: \t\tSomethingNew Foo: bar { 99 }\n";

    #[test]
    fn parses_varstores_forms_questions() {
        let d = IfrDoc::parse(SAMPLE);
        assert!(d.header.as_deref().unwrap().contains("1.6.1"));
        assert_eq!(d.varstores.len(), 1);
        assert_eq!(d.varstores[0].id, 0x26);
        assert_eq!(d.varstores[0].size, 0x2813);
        assert_eq!(d.forms.len(), 2);
        assert_eq!(d.forms[1].path, vec!["Root".to_string(), "Sub".to_string()]);
        assert_eq!(d.questions.len(), 3);
        let s = &d.questions[0];
        assert_eq!((s.kind, s.offset, s.max_chars), (Kind::String, 0xC6B, 0x14));
        assert_eq!(s.help, "PPT \"limit\" [W]\nsecond line");
        let n = &d.questions[1];
        assert_eq!((n.kind, n.offset, n.size_bits, n.max), (Kind::Numeric, 0x46F, 32, Some(0xFFFF)));
        let o = &d.questions[2];
        assert_eq!(o.options.len(), 2);
        assert_eq!(o.options[0], IfrOption { text: "Auto".into(), value: 255, default: true });
        assert_eq!(o.options[1].text, "Say \"hi\"");
        assert_eq!(d.skipped_ops.get("SomethingNew"), Some(&1));
    }

    #[test]
    fn twin_pairing() {
        let d = IfrDoc::parse(SAMPLE);
        let t = d.text_twins();
        assert_eq!(t.get(&1), Some(&0));
        assert_eq!(t.len(), 1);
    }
}
