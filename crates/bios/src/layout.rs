//! A layout is our own derived map of one board's BIOS settings variable: where each
//! semantic setting (Curve Optimizer, Curve Shaper, PBO limits, ...) lives, plus a generic list
//! of every question in the variable. It is generated from the IFR text, never typed by hand.
//! It holds prompts and option names (needed to show settings) but no firmware code and no help text.

use crate::ifr::{IfrDoc, Kind, Question};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA: u32 = 1;
pub const OCMR_VAR: &str = "VARSTORE_OCMR_SETTINGS_NAME";
pub const FORM_CO: &str = "Curve Optimizer";
pub const FORM_SHAPER: &str = "Curve Shaper";
pub const FORM_PBO: &str = "Precision Boost Overdrive";
pub const SHAPER_TIERS: [&str; 5] = ["Min", "Low", "Med", "High", "Max"];
pub const SHAPER_TEMPS: [&str; 3] = ["Low", "Med", "High"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opt {
    pub text: String,
    pub value: u64,
}

/// Where a typed-text twin (an ASUS UTF-16 `String` question) lives in the variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextField {
    pub offset: u32,
    /// Capacity in UTF-16 code units; the field occupies `2 * max_chars` bytes.
    pub max_chars: u32,
}

/// One value in the variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub qid: u16,
    pub prompt: String,
    pub offset: u32,
    /// Width in bytes (1, 2, 4 or 8), little-endian.
    pub bytes: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<Opt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignMag {
    pub sign: Field,
    pub magnitude: Field,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoLayout {
    pub mode: Field,
    pub all_core: SignMag,
    /// Index = core number. The BIOS offers more slots than any CPU has cores; the caller
    /// passes the real core count to the decoder.
    pub cores: Vec<SignMag>,
    pub ccds: Vec<SignMag>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaperCell {
    pub tier: String,
    pub temp: String,
    pub enable: Field,
    pub sign: Field,
    pub magnitude: Field,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaperLayout {
    /// Tier-major: Min/Low, Min/Med, Min/High, Low/Low, ... Max/High (15 cells).
    pub cells: Vec<ShaperCell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PboLayout {
    pub mode: Field,
    pub ppt: Option<Field>,
    pub tdc: Option<Field>,
    pub edc: Option<Field>,
    pub soc_tdc: Option<Field>,
    pub soc_edc: Option<Field>,
    pub scalar_mode: Option<Field>,
    /// Scalar stored x100 (700 = 7.0x).
    pub scalar: Option<Field>,
    pub boost_override_mode: Option<Field>,
    pub boost_plus_mhz: Option<Field>,
    pub boost_minus_mhz: Option<Field>,
    /// "Platform Thermal Throttle Limit" Auto/Manual selector and its degrees C value.
    pub thermal_mode: Option<Field>,
    pub thermal_c: Option<Field>,
    /// The separate "Thermal Limit" Level 1/2/3 (90/80/70 C) question. Hidden by the BIOS
    /// outside one PBO mode; kept for the generic list only, never used for `tctl_max_c`.
    pub thermal_level: Option<Field>,
}

/// One entry of the generic "all BIOS settings" list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Qdef {
    pub form: String,
    /// "oneof" | "numeric" | "checkbox" | "string"
    pub kind: String,
    #[serde(flatten)]
    pub field: Field,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VarRef {
    pub name: String,
    pub guid: String,
    /// IFR VarStoreId (differs between BIOS versions: 0x26 on 1804, 0x27 on 2604).
    pub id: u16,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ifr_header: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verified {
    /// Semantic features checked against a live SMU read / the BIOS screen: "co", "shaper", ...
    pub features: Vec<String>,
    /// (form, prompt) pairs of generic settings checked against a BIOS photo for this version.
    pub settings: Vec<(String, String)>,
    /// Where those claims come from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub schema: u32,
    /// e.g. "asus-ocmr/1804"; this is what `caps.ifr_layout` reports.
    pub id: String,
    pub vendor: String,
    pub boards: Vec<String>,
    pub bios_version: String,
    pub source: Source,
    pub var: VarRef,
    pub co: Option<CoLayout>,
    pub shaper: Option<ShaperLayout>,
    pub pbo: Option<PboLayout>,
    #[serde(default)]
    pub verified: Verified,
    /// Things the generator could not find or that look odd. Empty on a clean generation.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Menu path of each form that holds a setting, e.g. "Curve Shaper" -> [Setup, Ai Tweaker, ...].
    pub form_paths: BTreeMap<String, Vec<String>>,
    pub questions: Vec<Qdef>,
}

#[derive(Debug, Clone)]
pub struct GenOptions {
    pub bios_version: String,
    pub vendor: String,
    pub boards: Vec<String>,
    /// Layout family, "asus-ocmr" for the ASUS OC settings variable.
    pub family: String,
    pub var_name: String,
}

impl GenOptions {
    pub fn asus(bios_version: &str) -> Self {
        GenOptions {
            bios_version: bios_version.to_string(),
            vendor: "ASUSTeK COMPUTER INC.".to_string(),
            boards: Vec::new(),
            family: "asus-ocmr".to_string(),
            var_name: OCMR_VAR.to_string(),
        }
    }
}

#[derive(Debug)]
pub enum GenError {
    NoVarStore(String),
}

impl std::fmt::Display for GenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GenError::NoVarStore(n) => write!(f, "the IFR has no VarStore named {n}"),
        }
    }
}

impl std::error::Error for GenError {}

fn field_of(q: &Question, twin: Option<&Question>) -> Field {
    Field {
        qid: q.id,
        prompt: q.prompt.clone(),
        offset: q.offset,
        bytes: q.byte_len().min(255) as u8,
        min: q.min,
        max: q.max,
        options: q.options.iter().map(|o| Opt { text: o.text.clone(), value: o.value }).collect(),
        text: twin.map(|s| TextField { offset: s.offset, max_chars: s.max_chars }),
    }
}

struct Finder<'a> {
    doc: &'a IfrDoc,
    qs: Vec<(usize, &'a Question)>,
    twins: std::collections::HashMap<usize, usize>,
    warnings: Vec<String>,
}

impl<'a> Finder<'a> {
    /// The single question with this form title, trimmed prompt and kind. Ambiguity (two
    /// different offsets) is an error: never pick one by luck.
    fn lookup(&self, form: &str, prompt: &str, kind: Kind) -> Result<Field, String> {
        let hits: Vec<&(usize, &Question)> = self
            .qs
            .iter()
            .filter(|(_, q)| q.kind == kind && q.prompt.trim() == prompt && self.doc.form_title(q) == form)
            .collect();
        let first = match hits.first() {
            Some(h) => *h,
            None => return Err(format!("not found: {form} / {prompt} ({})", kind.as_str())),
        };
        if hits.iter().any(|h| h.1.offset != first.1.offset) {
            let offs: Vec<String> = hits.iter().map(|h| format!("0x{:X}", h.1.offset)).collect();
            return Err(format!("ambiguous: {form} / {prompt} ({}) at {}", kind.as_str(), offs.join(", ")));
        }
        let twin = self.twins.get(&first.0).map(|s| &self.doc.questions[*s]);
        Ok(field_of(first.1, twin))
    }

    fn find(&mut self, form: &str, prompt: &str, kind: Kind) -> Option<Field> {
        match self.lookup(form, prompt, kind) {
            Ok(f) => Some(f),
            Err(e) => {
                self.warnings.push(e);
                None
            }
        }
    }

    fn signmag(&mut self, form: &str, base: &str) -> Option<SignMag> {
        let sign = self.find(form, &format!("{base} Sign"), Kind::OneOf);
        let magnitude = self.find(form, &format!("{base} Magnitude"), Kind::Numeric);
        Some(SignMag { sign: sign?, magnitude: magnitude? })
    }

    /// Like `signmag` but silent: used to probe how many numbered slots exist.
    fn signmag_quiet(&self, form: &str, base: &str) -> Option<SignMag> {
        let sign = self.lookup(form, &format!("{base} Sign"), Kind::OneOf).ok()?;
        let magnitude = self.lookup(form, &format!("{base} Magnitude"), Kind::Numeric).ok()?;
        Some(SignMag { sign, magnitude })
    }
}

pub fn generate(doc: &IfrDoc, o: &GenOptions) -> Result<Layout, GenError> {
    let vs = doc.varstore_by_name(&o.var_name).ok_or_else(|| GenError::NoVarStore(o.var_name.clone()))?;
    let qs: Vec<(usize, &Question)> = doc.questions.iter().enumerate().filter(|(_, q)| q.varstore_id == vs.id).collect();
    let mut f = Finder { doc, qs, twins: doc.text_twins(), warnings: Vec::new() };

    // ---- Curve Optimizer
    let co = (|| {
        let mode = f.find(FORM_CO, "Curve Optimizer", Kind::OneOf)?;
        let all_core = f.signmag(FORM_CO, "All Core Curve Optimizer")?;
        let mut cores = Vec::new();
        for n in 0.. {
            match f.signmag_quiet(FORM_CO, &format!("Core {n} Curve Optimizer")) {
                Some(sm) => cores.push(sm),
                None => break,
            }
        }
        if cores.is_empty() {
            f.warnings.push("Curve Optimizer: no per-core sign/magnitude questions found".into());
            return None;
        }
        let mut ccds = Vec::new();
        for n in 0.. {
            match f.signmag_quiet(FORM_CO, &format!("CCD {n} Curve Optimizer")) {
                Some(sm) => ccds.push(sm),
                None => break,
            }
        }
        Some(CoLayout { mode, all_core, cores, ccds })
    })();

    // ---- Curve Shaper
    let shaper = (|| {
        let mut cells = Vec::new();
        for tier in SHAPER_TIERS {
            for temp in SHAPER_TEMPS {
                let base = format!("{tier} Frequency - {temp} Temperature");
                let enable = f.find(FORM_SHAPER, &base, Kind::OneOf);
                let sm = f.signmag(FORM_SHAPER, &base);
                match (enable, sm) {
                    (Some(enable), Some(sm)) => cells.push(ShaperCell {
                        tier: tier.to_string(),
                        temp: temp.to_string(),
                        enable,
                        sign: sm.sign,
                        magnitude: sm.magnitude,
                    }),
                    _ => return None,
                }
            }
        }
        Some(ShaperLayout { cells })
    })();

    // ---- Precision Boost Overdrive
    let pbo = (|| {
        let mode = f.find(FORM_PBO, "Precision Boost Overdrive", Kind::OneOf)?;
        Some(PboLayout {
            mode,
            ppt: f.find(FORM_PBO, "PPT Limit", Kind::Numeric),
            tdc: f.find(FORM_PBO, "TDC Limit", Kind::Numeric),
            edc: f.find(FORM_PBO, "EDC Limit", Kind::Numeric),
            soc_tdc: f.find(FORM_PBO, "SOC TDC Limit", Kind::Numeric),
            soc_edc: f.find(FORM_PBO, "SOC EDC Limit", Kind::Numeric),
            scalar_mode: f.find(FORM_PBO, "Precision Boost Overdrive Scalar", Kind::OneOf),
            scalar: f.find(FORM_PBO, "Customized Precision Boost Overdrive Scalar", Kind::OneOf),
            boost_override_mode: f.find(FORM_PBO, "CPU Boost Clock Override", Kind::OneOf),
            boost_plus_mhz: f.find(FORM_PBO, "Max CPU Boost Clock Override(+)", Kind::Numeric),
            boost_minus_mhz: f.find(FORM_PBO, "Max CPU Boost Clock Override(-)", Kind::Numeric),
            thermal_mode: f.find(FORM_PBO, "Platform Thermal Throttle Limit", Kind::OneOf),
            thermal_c: f.find(FORM_PBO, "Platform Thermal Throttle Limit", Kind::Numeric),
            thermal_level: f.find(FORM_PBO, "Thermal Limit", Kind::OneOf),
        })
    })();

    // ---- generic list: every named question in the variable
    let mut questions = Vec::new();
    let mut form_paths = BTreeMap::new();
    let twin_strings: std::collections::HashSet<usize> = f.twins.values().copied().collect();
    for (i, q) in &f.qs {
        if twin_strings.contains(i) || q.prompt.trim().is_empty() {
            continue; // typed-text twins ride on their number; empty prompts are hidden helper fields
        }
        let title = doc.form_title(q).to_string();
        form_paths.entry(title.clone()).or_insert_with(|| doc.forms[q.form].path.clone());
        let twin = f.twins.get(i).map(|s| &doc.questions[*s]);
        questions.push(Qdef { form: title, kind: q.kind.as_str().to_string(), field: field_of(q, twin) });
    }

    let mut warnings = std::mem::take(&mut f.warnings);
    // every offset must sit inside the variable
    for q in &questions {
        let end = q.field.offset as u64 + q.field.bytes as u64;
        if end > vs.size as u64 {
            warnings.push(format!("{} / {}: offset 0x{:X}+{} is past the variable size 0x{:X}", q.form, q.field.prompt, q.field.offset, q.field.bytes, vs.size));
        }
    }

    Ok(Layout {
        schema: SCHEMA,
        id: format!("{}/{}", o.family, o.bios_version),
        vendor: o.vendor.clone(),
        boards: o.boards.clone(),
        bios_version: o.bios_version.clone(),
        source: Source { tool: format!("cb-bios {}", env!("CARGO_PKG_VERSION")), ifr_header: doc.header.clone() },
        var: VarRef { name: vs.name.clone(), guid: vs.guid.clone(), id: vs.id, size: vs.size },
        co,
        shaper,
        pbo,
        verified: Verified::default(),
        warnings,
        form_paths,
        questions,
    })
}

impl Layout {
    pub fn from_json(s: &str) -> Result<Layout, serde_json::Error> {
        serde_json::from_str(s)
    }

    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("layout serializes");
        s.push('\n');
        s
    }

    pub fn is_verified(&self, feature: &str) -> bool {
        self.verified.features.iter().any(|f| f == feature)
    }

    pub fn setting_verified(&self, form: &str, prompt: &str) -> bool {
        self.verified.settings.iter().any(|(f, p)| f == form && p == prompt)
    }

    /// Offsets of per-core CO slots at or beyond `cores` (hidden by the BIOS for this CPU).
    pub fn hidden_co_offsets(&self, cores: usize) -> std::collections::HashSet<u32> {
        let mut s = std::collections::HashSet::new();
        if let Some(co) = &self.co {
            for sm in co.cores.iter().skip(cores) {
                s.insert(sm.sign.offset);
                s.insert(sm.magnitude.offset);
            }
        }
        s
    }
}
