//! Turn the raw settings variable into a `BiosTune`, using a layout.
//!
//! Rules: numbers are little-endian; Curve Optimizer / Curve Shaper signs and the enable byte are
//! read through the option names the layout carries (not hardcoded values); a value that is out of
//! range, past the end of the data, or in a mode where the BIOS does not store it becomes `None`
//! with a reason entry in `settings` (form `"(decoder)"`). Nothing is guessed.

use crate::layout::{Field, Layout, Opt, SignMag, TextField};
use cb_types::{BiosSetting, BiosTune, CellState, Pbo, ShaperCell, ShaperGrid};

/// `settings[].form` of entries that explain why a value was not decoded.
pub const DECODER_FORM: &str = "(decoder)";

#[derive(Debug, Clone)]
pub struct DecodeOptions {
    /// RFC 3339 timestamp for `BiosTune.read_at`. None = now (UTC).
    pub read_at: Option<String>,
    /// Number of CPU cores. The BIOS lists far more per-core Curve Optimizer slots (64 on
    /// 1804) than any CPU has cores, and the core count is not in this variable, so the caller
    /// (from `system.info`) must say. None = `co` is not decoded.
    pub cores: Option<usize>,
    /// Include the generic all-settings list. The decoder's reason entries are always included.
    pub settings: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions { read_at: None, cores: None, settings: true }
    }
}

/// Decode with default options (current time, core count unknown, all settings).
pub fn decode(layout: &Layout, data: &[u8]) -> BiosTune {
    decode_with(layout, data, &DecodeOptions::default())
}

pub fn decode_with(layout: &Layout, data: &[u8], opts: &DecodeOptions) -> BiosTune {
    let mut d = Dec { l: layout, d: data, issues: Vec::new() };
    if data.len() != layout.var.size as usize {
        d.note_plain(
            &format!("variable is {} bytes, layout {} expects {}", data.len(), layout.id, layout.var.size),
            0,
        );
    }
    let (co_mode, co) = d.co(opts.cores);
    let pbo = d.pbo();
    let shaper = d.shaper();
    let mut settings = std::mem::take(&mut d.issues);
    if opts.settings {
        settings.extend(d.settings(opts.cores));
    }
    BiosTune {
        read_at: opts.read_at.clone().unwrap_or_else(crate::ts::now_rfc3339),
        bios_version: layout.bios_version.clone(),
        var: layout.var.name.clone(),
        guid: layout.var.guid.clone(),
        layout: layout.id.clone(),
        co_mode,
        co,
        pbo,
        shaper,
        settings,
    }
}

struct Dec<'a> {
    l: &'a Layout,
    d: &'a [u8],
    issues: Vec<BiosSetting>,
}

fn opt_text(f: &Field, raw: u64) -> Option<&str> {
    f.options.iter().find(|o: &&Opt| o.value == raw).map(|o| o.text.as_str())
}

fn has(text: &str, word: &str) -> bool {
    text.to_ascii_lowercase().contains(word)
}

impl<'a> Dec<'a> {
    fn raw(&self, f: &Field) -> Result<u64, String> {
        let (o, n) = (f.offset as usize, f.bytes as usize);
        if n == 0 || n > 8 {
            return Err(format!("field width {n} bytes is not 1..8"));
        }
        let bytes = self.d.get(o..o + n).ok_or_else(|| format!("offset 0x{o:X}+{n} is past the end of the data ({} bytes)", self.d.len()))?;
        let mut v = 0u64;
        for (i, b) in bytes.iter().enumerate() {
            v |= (*b as u64) << (8 * i);
        }
        Ok(v)
    }

    /// Typed text. `Ok(None)` when the layout has no twin for this field.
    fn text(&self, t: &Option<TextField>) -> Result<Option<String>, String> {
        let t = match t {
            Some(t) => t,
            None => return Ok(None),
        };
        let (o, n) = (t.offset as usize, t.max_chars as usize * 2);
        let bytes = self.d.get(o..o + n).ok_or_else(|| format!("text at 0x{o:X}+{n} is past the end of the data"))?;
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
        String::from_utf16(&units).map(Some).map_err(|_| format!("text at 0x{o:X} is not valid UTF-16"))
    }

    fn note_plain(&mut self, msg: &str, offset: u32) {
        self.issues.push(BiosSetting {
            form: DECODER_FORM.into(),
            prompt: "variable".into(),
            text: msg.to_string(),
            raw: None,
            offset,
            verified: false,
        });
    }

    fn note(&mut self, what: &str, f: &Field, msg: String) {
        self.issues.push(BiosSetting {
            form: DECODER_FORM.into(),
            prompt: what.to_string(),
            text: msg,
            raw: None,
            offset: f.offset,
            verified: false,
        });
    }

    /// Read a selector and return (raw, option text).
    fn selector(&mut self, what: &str, f: &Field) -> Option<(u64, String)> {
        match self.raw(f) {
            Err(e) => {
                self.note(what, f, e);
                None
            }
            Ok(raw) => match opt_text(f, raw) {
                Some(t) => Some((raw, t.to_string())),
                None => {
                    self.note(what, f, format!("value {raw} is not one of the BIOS options"));
                    None
                }
            },
        }
    }

    fn signed(&mut self, what: &str, sm: &SignMag) -> Option<i32> {
        let (_, sign_text) = self.selector(&format!("{what} sign"), &sm.sign)?;
        let neg = if has(&sign_text, "neg") {
            true
        } else if has(&sign_text, "pos") {
            false
        } else {
            self.note(&format!("{what} sign"), &sm.sign, format!("sign option '{sign_text}' is neither positive nor negative"));
            return None;
        };
        let mag = match self.raw(&sm.magnitude) {
            Ok(m) => m,
            Err(e) => {
                self.note(&format!("{what} magnitude"), &sm.magnitude, e);
                return None;
            }
        };
        if let Some(max) = sm.magnitude.max {
            if mag > max {
                self.note(&format!("{what} magnitude"), &sm.magnitude, format!("magnitude {mag} is above the BIOS maximum {max}"));
                return None;
            }
        }
        let m = mag as i32;
        Some(if neg { -m } else { m })
    }

    // ---------- Curve Optimizer
    fn co(&mut self, cores: Option<usize>) -> (Option<String>, Option<Vec<i32>>) {
        let l = self.l;
        let co = match &l.co {
            Some(c) => c,
            None => return (None, None),
        };
        let (_, mode) = match self.selector("Curve Optimizer mode", &co.mode) {
            Some(m) => m,
            None => return (None, None),
        };
        let n = match cores {
            Some(n) if n > 0 => n,
            _ => {
                self.note("Curve Optimizer", &co.mode, "CPU core count not supplied, per-core values not decoded".into());
                return (Some(mode), None);
            }
        };
        let lower = mode.to_ascii_lowercase();
        if lower == "auto" {
            self.note("Curve Optimizer", &co.mode, "mode is Auto: the BIOS stores no offset to read".into());
            return (Some(mode), None);
        }
        if lower.contains("per core") {
            if n > co.cores.len() {
                self.note("Curve Optimizer", &co.mode, format!("layout has {} core slots but {n} cores were requested", co.cores.len()));
                return (Some(mode), None);
            }
            let mut out = Vec::with_capacity(n);
            for (i, sm) in co.cores.iter().take(n).enumerate() {
                match self.signed(&format!("Core {i} Curve Optimizer"), sm) {
                    Some(v) => out.push(v),
                    None => return (Some(mode), None),
                }
            }
            return (Some(mode), Some(out));
        }
        if lower.contains("all core") {
            return match self.signed("All Core Curve Optimizer", &co.all_core) {
                Some(v) => (Some(mode), Some(vec![v; n])),
                None => (Some(mode), None),
            };
        }
        // Per CCD (or anything new): which cores belong to which CCD is not in this variable.
        self.note("Curve Optimizer", &co.mode, format!("mode '{mode}' not expanded to per-core values (core-to-CCD mapping is not in this variable)"));
        (Some(mode), None)
    }

    // ---------- Curve Shaper
    fn shaper(&mut self) -> Option<ShaperGrid> {
        let l = self.l;
        let sh = l.shaper.as_ref()?;
        if sh.cells.len() != 15 {
            self.note_plain(&format!("Curve Shaper layout has {} cells, expected 15", sh.cells.len()), 0);
            return None;
        }
        let mut cells: Vec<ShaperCell> = Vec::with_capacity(15);
        for c in &sh.cells {
            let what = format!("Curve Shaper {} frequency, {} temperature", c.tier, c.temp);
            let (_, en) = self.selector(&format!("{what} enable"), &c.enable)?;
            let state = if has(&en, "auto") {
                CellState::Auto
            } else if has(&en, "disable") {
                CellState::Disabled
            } else if has(&en, "enable") {
                CellState::Enabled
            } else {
                self.note(&format!("{what} enable"), &c.enable, format!("option '{en}' is not auto/enable/disable"));
                return None;
            };
            let value = if state == CellState::Enabled {
                Some(self.signed(&what, &SignMag { sign: c.sign.clone(), magnitude: c.magnitude.clone() })?)
            } else {
                None
            };
            cells.push(ShaperCell { state, value });
        }
        let mut it = cells.into_iter();
        Some(std::array::from_fn(|_| std::array::from_fn(|_| it.next().expect("15 cells"))))
    }

    // ---------- Precision Boost Overdrive
    fn limit(&mut self, what: &str, f: &Option<Field>) -> Option<f64> {
        let f = f.as_ref()?;
        match self.text(&f.text) {
            Err(e) => {
                self.note(what, f, e);
                None
            }
            // No typed-text twin for this field: on the boards seen so far the number field is
            // not the value the user typed (it is one higher), so it is not reported as the limit.
            Ok(None) => {
                match self.raw(f) {
                    Ok(v) => self.note(what, f, format!("no typed-text field in this layout; the raw number field is {v} but it is not trusted as the limit")),
                    Err(e) => self.note(what, f, e),
                }
                None
            }
            Ok(Some(t)) => {
                let t = t.trim();
                if t.is_empty() {
                    self.note(what, f, "typed text is empty".into());
                    None
                } else if t.eq_ignore_ascii_case("auto") {
                    self.note(what, f, "typed text is Auto".into());
                    None
                } else {
                    match t.parse::<f64>() {
                        Ok(v) if v.is_finite() && v >= 0.0 => Some(v),
                        _ => {
                            self.note(what, f, format!("typed text '{t}' is not a number"));
                            None
                        }
                    }
                }
            }
        }
    }

    fn pbo(&mut self) -> Option<Pbo> {
        let l = self.l;
        let p = l.pbo.as_ref()?;
        let mut out = Pbo { ppt_w: None, tdc_a: None, edc_a: None, scalar: None, tctl_max_c: None, boost_override_mhz: None };

        // The PPT/TDC/EDC fields are only shown (and only meaningful) when PBO is Manual.
        if let Some((_, mode)) = self.selector("Precision Boost Overdrive mode", &p.mode) {
            if has(&mode, "manual") {
                out.ppt_w = self.limit("PPT Limit", &p.ppt);
                out.tdc_a = self.limit("TDC Limit", &p.tdc);
                out.edc_a = self.limit("EDC Limit", &p.edc);
            } else {
                self.note("PPT/TDC/EDC", &p.mode, format!("Precision Boost Overdrive is '{mode}', not Manual: no limits are set in the BIOS"));
            }
        }

        // Scalar: stored x100, valid only when its own selector is Manual.
        if let Some(sc) = &p.scalar {
            let manual = match &p.scalar_mode {
                Some(m) => match self.selector("PBO scalar mode", m) {
                    Some((_, t)) if has(&t, "manual") => true,
                    Some((_, t)) => {
                        self.note("PBO scalar", m, format!("scalar mode is '{t}', not Manual"));
                        false
                    }
                    None => false,
                },
                None => true,
            };
            if manual {
                match self.raw(sc) {
                    Ok(v) if sc.min.is_none_or(|m| v >= m) && sc.max.is_none_or(|m| v <= m) => out.scalar = Some(v as f64 / 100.0),
                    Ok(v) => self.note("PBO scalar", sc, format!("value {v} is outside the BIOS range")),
                    Err(e) => self.note("PBO scalar", sc, e),
                }
            }
        }

        // Boost override: Auto/Disabled = no override (0); Positive/Negative add the typed MHz.
        if let Some(m) = &p.boost_override_mode {
            if let Some((_, t)) = self.selector("CPU Boost Clock Override", m) {
                let lower = t.to_ascii_lowercase();
                if lower == "auto" || lower == "disabled" {
                    out.boost_override_mhz = Some(0);
                } else if lower.contains("positive") {
                    out.boost_override_mhz = self.mhz("Max CPU Boost Clock Override(+)", &p.boost_plus_mhz).map(|v| v as i32);
                } else if lower.contains("negative") {
                    out.boost_override_mhz = self.mhz("Max CPU Boost Clock Override(-)", &p.boost_minus_mhz).map(|v| -(v as i32));
                } else {
                    self.note("CPU Boost Clock Override", m, format!("option '{t}' not understood"));
                }
            }
        }

        // Tctl max: the "Platform Thermal Throttle Limit" (Auto/Manual + degrees). The separate
        // "Thermal Limit" Level 1/2/3 question is hidden in the other PBO modes and is not used.
        if let (Some(m), Some(c)) = (&p.thermal_mode, &p.thermal_c) {
            if let Some((_, t)) = self.selector("Platform Thermal Throttle Limit", m) {
                if has(&t, "manual") {
                    match self.raw(c) {
                        Ok(v) if c.max.is_none_or(|mx| v <= mx) => out.tctl_max_c = Some(v as f64),
                        Ok(v) => self.note("Platform Thermal Throttle Limit", c, format!("value {v} is outside the BIOS range")),
                        Err(e) => self.note("Platform Thermal Throttle Limit", c, e),
                    }
                } else {
                    self.note("Platform Thermal Throttle Limit", m, format!("mode is '{t}': the platform default applies and is not stored here"));
                }
            }
        }
        Some(out)
    }

    fn mhz(&mut self, what: &str, f: &Option<Field>) -> Option<u64> {
        let f = f.as_ref()?;
        match self.raw(f) {
            Ok(v) if f.max.is_none_or(|m| v <= m) => Some(v),
            Ok(v) => {
                self.note(what, f, format!("value {v} is outside the BIOS range"));
                None
            }
            Err(e) => {
                self.note(what, f, e);
                None
            }
        }
    }

    // ---------- generic list
    fn settings(&mut self, cores: Option<usize>) -> Vec<BiosSetting> {
        let l = self.l;
        let hidden = match cores {
            Some(n) => l.hidden_co_offsets(n),
            None => Default::default(),
        };
        let mut out = Vec::with_capacity(l.questions.len());
        for q in &l.questions {
            if hidden.contains(&q.field.offset) {
                continue;
            }
            let f = &q.field;
            let verified = l.setting_verified(&q.form, f.prompt.trim());
            let (text, raw) = match q.kind.as_str() {
                "string" => match self.text(&Some(TextField { offset: f.offset, max_chars: f.bytes as u32 / 2 })) {
                    Ok(t) => (t.unwrap_or_default().trim().to_string(), None),
                    Err(e) => (format!("unreadable: {e}"), None),
                },
                _ => match self.raw(f) {
                    Err(e) => (format!("unreadable: {e}"), None),
                    Ok(v) => {
                        let rawv = i64::try_from(v).ok();
                        let typed = match self.text(&f.text) {
                            Ok(Some(t)) if !t.trim().is_empty() => Some(t.trim().to_string()),
                            _ => None,
                        };
                        let text = typed.unwrap_or_else(|| match q.kind.as_str() {
                            "oneof" => opt_text(f, v).map(str::to_string).unwrap_or_else(|| format!("unknown option ({v})")),
                            "checkbox" => match v {
                                0 => "Disabled".into(),
                                1 => "Enabled".into(),
                                _ => v.to_string(),
                            },
                            _ => v.to_string(),
                        });
                        (text, rawv)
                    }
                },
            };
            out.push(BiosSetting { form: q.form.clone(), prompt: f.prompt.trim().to_string(), text, raw, offset: f.offset, verified });
        }
        out
    }
}
