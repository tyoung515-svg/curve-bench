//! Tests that need no firmware fixtures: they use the committed layouts and hand-built
//! variable buffers (test code writing bytes into a Vec; nothing touches firmware).

mod common;
use cb_bios::layout::{generate, Field, GenError, GenOptions, Layout};
use cb_bios::{decode_with, DecodeOptions, IfrDoc, LayoutSet, DECODER_FORM};
use cb_types::{BiosTune, CellState};
use common::repo_file;

fn layout(ver: &str) -> Layout {
    let text = std::fs::read_to_string(repo_file(&format!("layouts/asus-ocmr-{ver}.json"))).unwrap();
    Layout::from_json(&text).unwrap()
}

fn l1804() -> Layout {
    layout("1804")
}

fn blank(l: &Layout) -> Vec<u8> {
    vec![0u8; l.var.size as usize]
}

fn put(buf: &mut [u8], f: &Field, v: u64) {
    for i in 0..f.bytes as usize {
        buf[f.offset as usize + i] = (v >> (8 * i)) as u8;
    }
}

fn put_text(buf: &mut [u8], f: &Field, s: &str) {
    let t = f.text.as_ref().expect("field has a text twin");
    for (i, u) in s.encode_utf16().enumerate() {
        buf[t.offset as usize + 2 * i] = u as u8;
        buf[t.offset as usize + 2 * i + 1] = (u >> 8) as u8;
    }
}

fn opt(f: &Field, text: &str) -> u64 {
    f.options.iter().find(|o| o.text == text).unwrap_or_else(|| panic!("no option '{text}' on {}", f.prompt)).value
}

fn dec(l: &Layout, buf: &[u8], cores: Option<usize>) -> BiosTune {
    decode_with(l, buf, &DecodeOptions { read_at: Some("2026-12-01T00:00:00+07:00".into()), cores, settings: true })
}

fn notes(t: &BiosTune) -> Vec<String> {
    t.settings.iter().filter(|s| s.form == DECODER_FORM).map(|s| format!("{}: {}", s.prompt, s.text)).collect()
}

fn has_note(t: &BiosTune, needle: &str) -> bool {
    notes(t).iter().any(|n| n.contains(needle))
}

/// A buffer in Per Core mode with a known pattern: core i = -(i+1), except core 3 = +7.
fn per_core_buf(l: &Layout) -> Vec<u8> {
    let mut b = blank(l);
    let co = l.co.as_ref().unwrap();
    put(&mut b, &co.mode, opt(&co.mode, "Per Core"));
    for (i, sm) in co.cores.iter().enumerate().take(16) {
        let (sign, mag) = if i == 3 { ("Positive", 7) } else { ("Negative", i as u64 + 1) };
        put(&mut b, &sm.sign, opt(&sm.sign, sign));
        put(&mut b, &sm.magnitude, mag);
    }
    b
}

// ------------------------------------------------------------------ layouts

#[test]
fn committed_layout_offsets_match_the_contract() {
    let l = l1804();
    assert_eq!(l.id, "asus-ocmr/1804");
    assert_eq!((l.var.name.as_str(), l.var.guid.as_str(), l.var.size), ("VARSTORE_OCMR_SETTINGS_NAME", "A3A3B874-7636-4182-BA1E-F52C584494E3", 0x2813));
    assert_eq!(l.shaper.as_ref().unwrap().cells[0].enable.offset, 0x78A);
    assert_eq!(l.pbo.as_ref().unwrap().ppt.as_ref().unwrap().offset, 0x46F);
    let co = l.co.as_ref().unwrap();
    assert_eq!((co.cores[0].sign.offset, co.cores[0].magnitude.offset), (0x6BF, 0x6FF));
    assert_eq!(co.cores.len(), 64);
    assert_eq!(co.ccds.len(), 2);

    let l = layout("2604");
    assert_eq!(l.id, "asus-ocmr/2604");
    assert_eq!(l.var.size, 0x289E);
    assert_eq!(l.shaper.as_ref().unwrap().cells[0].enable.offset, 0x78B);
    assert_eq!(l.pbo.as_ref().unwrap().ppt.as_ref().unwrap().offset, 0x470);
    assert!(l.warnings.is_empty());
}

#[test]
fn shaper_cells_are_tier_major_with_the_expected_names() {
    let l = l1804();
    let sh = l.shaper.unwrap();
    assert_eq!(sh.cells.len(), 15);
    let names: Vec<String> = sh.cells.iter().map(|c| format!("{}/{}", c.tier, c.temp)).collect();
    assert_eq!(names[0], "Min/Low");
    assert_eq!(names[2], "Min/High");
    assert_eq!(names[3], "Low/Low");
    assert_eq!(names[14], "Max/High");
    // 3 bytes per cell (enable, sign, magnitude), contiguous
    for (i, c) in sh.cells.iter().enumerate() {
        assert_eq!(c.enable.offset, 0x78A + 3 * i as u32);
        assert_eq!(c.sign.offset, c.enable.offset + 1);
        assert_eq!(c.magnitude.offset, c.enable.offset + 2);
    }
}

#[test]
fn layout_json_round_trips() {
    let l = l1804();
    let again = Layout::from_json(&l.to_json()).unwrap();
    assert_eq!(l, again);
}

#[test]
fn thermal_limit_levels_question_is_not_used_for_tctl() {
    // "Thermal Limit" (Level 1/2/3 = 90/80/70 C) is hidden by the BIOS outside one PBO mode and
    // disagrees with the 95 C platform limit; it must stay out of pbo.tctl_max_c.
    let l = l1804();
    let p = l.pbo.as_ref().unwrap();
    assert_eq!(p.thermal_c.as_ref().unwrap().prompt.trim(), "Platform Thermal Throttle Limit");
    assert_eq!(p.thermal_level.as_ref().unwrap().prompt.trim(), "Thermal Limit");
    let mut b = blank(&l);
    put(&mut b, &p.mode, opt(&p.mode, "Manual"));
    put(&mut b, p.thermal_mode.as_ref().unwrap(), 1);
    put(&mut b, p.thermal_c.as_ref().unwrap(), 88);
    put(&mut b, p.thermal_level.as_ref().unwrap(), 1); // Level 1 (90 C)
    assert_eq!(dec(&l, &b, Some(16)).pbo.unwrap().tctl_max_c, Some(88.0));
}

// ------------------------------------------------------------------ selection

#[test]
fn layout_selection_is_exact() {
    let set = LayoutSet::embedded().unwrap();
    let asus = "ASUSTeK COMPUTER INC.";
    let board = "ROG STRIX X870-F GAMING WIFI";
    assert_eq!(set.select(asus, board, "1804").map(|l| l.id.as_str()), Some("asus-ocmr/1804"));
    assert_eq!(set.select(asus, board, "2604").map(|l| l.id.as_str()), Some("asus-ocmr/2604"));
    // tolerant of case and spacing in the SMBIOS strings
    assert!(set.select("ASUSTeK Computer Inc.", "  rog strix  x870-f gaming wifi ", " 1804 ").is_some());
    // unknown BIOS version: no layout (caps.ifr_layout = null), never the nearest one
    assert!(set.select(asus, board, "1805").is_none());
    assert!(set.select(asus, board, "").is_none());
    // another model or vendor never matches
    assert!(set.select(asus, "ROG STRIX X870E-E GAMING WIFI", "1804").is_none());
    assert!(set.select("Gigabyte Technology Co., Ltd.", board, "1804").is_none());
}

// ------------------------------------------------------------------ Curve Optimizer

#[test]
fn per_core_values_signs_and_core_count() {
    let l = l1804();
    let b = per_core_buf(&l);
    let t = dec(&l, &b, Some(8));
    assert_eq!(t.co_mode.as_deref(), Some("Per Core"));
    assert_eq!(t.co, Some(vec![-1, -2, -3, 7, -5, -6, -7, -8]));
    assert!(!notes(&t).iter().any(|n| n.contains("Curve Optimizer")), "{:?}", notes(&t));
    // a different core count decodes a different number of cores, not a guess
    assert_eq!(dec(&l, &b, Some(16)).co.unwrap().len(), 16);
    // slots beyond the core count are not listed as settings
    let with = dec(&l, &b, Some(8)).settings.len();
    let without = dec(&l, &b, None).settings.len();
    assert!(without > with);
    assert!(!dec(&l, &b, Some(8)).settings.iter().any(|s| s.prompt == "Core 9 Curve Optimizer Magnitude"));
    assert!(dec(&l, &b, Some(16)).settings.iter().any(|s| s.prompt == "Core 9 Curve Optimizer Magnitude"));
}

#[test]
fn core_count_is_required_for_co() {
    let l = l1804();
    let t = dec(&l, &per_core_buf(&l), None);
    assert_eq!(t.co_mode.as_deref(), Some("Per Core"));
    assert!(t.co.is_none());
    assert!(has_note(&t, "core count not supplied"));
    // asking for more cores than the layout has slots is refused, not padded
    let t = dec(&l, &per_core_buf(&l), Some(65));
    assert!(t.co.is_none());
    assert!(has_note(&t, "65 cores"));
}

#[test]
fn out_of_range_and_unknown_sign_give_none_with_a_reason() {
    let l = l1804();
    let co = l.co.as_ref().unwrap();
    let mut b = per_core_buf(&l);
    put(&mut b, &co.cores[5].magnitude, 61); // BIOS max is 60
    let t = dec(&l, &b, Some(16));
    assert!(t.co.is_none());
    assert!(has_note(&t, "Core 5 Curve Optimizer magnitude: magnitude 61 is above the BIOS maximum 60"), "{:?}", notes(&t));

    let mut b = per_core_buf(&l);
    put(&mut b, &co.cores[2].sign, 2); // neither Positive (0) nor Negative (1)
    let t = dec(&l, &b, Some(16));
    assert!(t.co.is_none());
    assert!(has_note(&t, "Core 2 Curve Optimizer sign: value 2 is not one of the BIOS options"), "{:?}", notes(&t));
}

#[test]
fn co_boundary_values() {
    let l = l1804();
    let co = l.co.as_ref().unwrap();
    let mut b = per_core_buf(&l);
    put(&mut b, &co.cores[0].sign, 1);
    put(&mut b, &co.cores[0].magnitude, 60); // allowed maximum
    put(&mut b, &co.cores[1].sign, 0);
    put(&mut b, &co.cores[1].magnitude, 60);
    put(&mut b, &co.cores[2].sign, 1);
    put(&mut b, &co.cores[2].magnitude, 0); // negative zero is zero
    let v = dec(&l, &b, Some(3)).co.unwrap();
    assert_eq!(v, vec![-60, 60, 0]);
}

#[test]
fn all_cores_mode_repeats_the_all_core_value() {
    let l = l1804();
    let co = l.co.as_ref().unwrap();
    let mut b = blank(&l);
    put(&mut b, &co.mode, opt(&co.mode, "All Cores"));
    put(&mut b, &co.all_core.sign, opt(&co.all_core.sign, "Negative"));
    put(&mut b, &co.all_core.magnitude, 12);
    let t = dec(&l, &b, Some(6));
    assert_eq!(t.co_mode.as_deref(), Some("All Cores"));
    assert_eq!(t.co, Some(vec![-12; 6]));
}

#[test]
fn auto_and_per_ccd_modes_are_not_expanded() {
    let l = l1804();
    let co = l.co.as_ref().unwrap();
    let mut b = blank(&l);
    put(&mut b, &co.mode, opt(&co.mode, "Auto"));
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.co_mode.as_deref(), Some("Auto"));
    assert!(t.co.is_none());
    assert!(has_note(&t, "mode is Auto"));

    put(&mut b, &co.mode, opt(&co.mode, "Per CCD"));
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.co_mode.as_deref(), Some("Per CCD"));
    assert!(t.co.is_none());
    assert!(has_note(&t, "core-to-CCD mapping"));

    put(&mut b, &co.mode, 9); // not an option
    let t = dec(&l, &b, Some(16));
    assert!(t.co_mode.is_none() && t.co.is_none());
    assert!(has_note(&t, "Curve Optimizer mode: value 9 is not one of the BIOS options"));
}

// ------------------------------------------------------------------ Curve Shaper

#[test]
fn shaper_auto_disabled_and_negative_cells() {
    let l = l1804();
    let sh = l.shaper.as_ref().unwrap();
    let mut b = blank(&l);
    for c in &sh.cells {
        put(&mut b, &c.enable, opt(&c.enable, "Auto"));
    }
    let c0 = &sh.cells[0];
    put(&mut b, &c0.enable, opt(&c0.enable, "Enable"));
    put(&mut b, &c0.sign, 1);
    put(&mut b, &c0.magnitude, 100);
    let c1 = &sh.cells[1];
    put(&mut b, &c1.enable, opt(&c1.enable, "Disable"));
    put(&mut b, &c1.magnitude, 9); // ignored while disabled
    let g = dec(&l, &b, Some(16)).shaper.unwrap();
    assert_eq!((g[0][0].state, g[0][0].value), (CellState::Enabled, Some(-100)));
    assert_eq!((g[0][1].state, g[0][1].value), (CellState::Disabled, None));
    assert_eq!((g[0][2].state, g[0][2].value), (CellState::Auto, None));
    assert_eq!((g[4][2].state, g[4][2].value), (CellState::Auto, None));
}

#[test]
fn shaper_unknown_enable_byte_or_magnitude_gives_none() {
    let l = l1804();
    let sh = l.shaper.as_ref().unwrap();
    let mut b = blank(&l);
    put(&mut b, &sh.cells[7].enable, 7);
    let t = dec(&l, &b, Some(16));
    assert!(t.shaper.is_none());
    assert!(has_note(&t, "Curve Shaper Low frequency, Med temperature enable") || has_note(&t, "Curve Shaper Med frequency, Med temperature enable"), "{:?}", notes(&t));

    let mut b = blank(&l);
    put(&mut b, &sh.cells[0].enable, opt(&sh.cells[0].enable, "Enable"));
    put(&mut b, &sh.cells[0].magnitude, 101); // BIOS max is 100
    let t = dec(&l, &b, Some(16));
    assert!(t.shaper.is_none());
    assert!(has_note(&t, "magnitude 101 is above the BIOS maximum 100"));
}

// ------------------------------------------------------------------ PBO

fn pbo_manual_buf(l: &Layout) -> Vec<u8> {
    let p = l.pbo.as_ref().unwrap();
    let mut b = blank(l);
    put(&mut b, &p.mode, opt(&p.mode, "Manual"));
    for (f, text, raw) in [(&p.ppt, "142", 143), (&p.tdc, "110", 111), (&p.edc, "170", 171)] {
        let f = f.as_ref().unwrap();
        put(&mut b, f, raw);
        put_text(&mut b, f, text);
    }
    b
}

#[test]
fn pbo_limits_use_the_typed_text() {
    let l = l1804();
    let t = dec(&l, &pbo_manual_buf(&l), Some(16));
    let p = t.pbo.unwrap();
    assert_eq!((p.ppt_w, p.tdc_a, p.edc_a), (Some(142.0), Some(110.0), Some(170.0)));
}

#[test]
fn pbo_limit_without_a_typed_text_twin_is_not_reported() {
    let original = l1804();
    let buf = pbo_manual_buf(&original);
    let mut l = original;
    l.pbo.as_mut().unwrap().ppt.as_mut().unwrap().text = None;
    let t = dec(&l, &buf, Some(16));
    let p = t.pbo.as_ref().unwrap();
    assert_eq!(p.ppt_w, None);
    assert_eq!(p.tdc_a, Some(110.0)); // the others still have their twin
    assert!(has_note(&t, "PPT Limit: no typed-text field in this layout; the raw number field is 143"));
}

#[test]
fn pbo_not_manual_means_no_limits() {
    let l = l1804();
    let pl = l.pbo.as_ref().unwrap();
    let mut b = pbo_manual_buf(&l);
    put(&mut b, &pl.mode, opt(&pl.mode, "Auto"));
    let t = dec(&l, &b, Some(16));
    let p = t.pbo.as_ref().unwrap();
    assert_eq!((p.ppt_w, p.tdc_a, p.edc_a), (None, None, None));
    assert!(has_note(&t, "Precision Boost Overdrive is 'Auto', not Manual"));
}

#[test]
fn pbo_text_that_is_not_a_number_is_not_guessed() {
    let l = l1804();
    let pl = l.pbo.as_ref().unwrap();
    let mut b = pbo_manual_buf(&l);
    put_text(&mut b, pl.ppt.as_ref().unwrap(), "Auto");
    // 'Auto' with no digits left over
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.pbo.as_ref().unwrap().ppt_w, None);
    assert_eq!(t.pbo.as_ref().unwrap().tdc_a, Some(110.0));
    assert!(has_note(&t, "PPT Limit: typed text is Auto"));

    let mut b = pbo_manual_buf(&l);
    let f = pl.edc.as_ref().unwrap();
    let off = f.text.as_ref().unwrap().offset as usize;
    b[off..off + 40].fill(0);
    put_text(&mut b, f, "22O"); // letter O, not zero
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.pbo.as_ref().unwrap().edc_a, None);
    assert!(has_note(&t, "typed text '22O' is not a number"));

    let mut b = pbo_manual_buf(&l);
    let off = pl.tdc.as_ref().unwrap().text.as_ref().unwrap().offset as usize;
    b[off..off + 40].fill(0); // empty text
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.pbo.as_ref().unwrap().tdc_a, None);
    assert!(has_note(&t, "TDC Limit: typed text is empty"));
}

#[test]
fn pbo_scalar_boost_and_thermal_modes() {
    let l = l1804();
    let p = l.pbo.as_ref().unwrap();
    let mut b = blank(&l);
    // scalar: Manual 3x
    put(&mut b, p.scalar_mode.as_ref().unwrap(), 1);
    put(&mut b, p.scalar.as_ref().unwrap(), 300);
    // boost override: positive 75
    put(&mut b, p.boost_override_mode.as_ref().unwrap(), 1);
    put(&mut b, p.boost_plus_mhz.as_ref().unwrap(), 75);
    put(&mut b, p.boost_minus_mhz.as_ref().unwrap(), 20);
    // thermal: Auto
    put(&mut b, p.thermal_mode.as_ref().unwrap(), 0);
    put(&mut b, p.thermal_c.as_ref().unwrap(), 90);
    let t = dec(&l, &b, Some(16));
    let x = t.pbo.as_ref().unwrap();
    assert_eq!(x.scalar, Some(3.0));
    assert_eq!(x.boost_override_mhz, Some(75));
    assert_eq!(x.tctl_max_c, None);
    assert!(has_note(&t, "Platform Thermal Throttle Limit: mode is 'Auto'"));

    // negative override
    put(&mut b, p.boost_override_mode.as_ref().unwrap(), 2);
    assert_eq!(dec(&l, &b, Some(16)).pbo.unwrap().boost_override_mhz, Some(-20));
    // Disabled and Auto (255) both mean no override
    put(&mut b, p.boost_override_mode.as_ref().unwrap(), 0);
    assert_eq!(dec(&l, &b, Some(16)).pbo.unwrap().boost_override_mhz, Some(0));
    put(&mut b, p.boost_override_mode.as_ref().unwrap(), 255);
    assert_eq!(dec(&l, &b, Some(16)).pbo.unwrap().boost_override_mhz, Some(0));
    // an option value the BIOS does not offer is not guessed
    put(&mut b, p.boost_override_mode.as_ref().unwrap(), 9);
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.pbo.as_ref().unwrap().boost_override_mhz, None);
    assert!(has_note(&t, "CPU Boost Clock Override: value 9"));

    // scalar Auto -> none; scalar out of range (50 = 0.5x) -> none
    put(&mut b, p.scalar_mode.as_ref().unwrap(), 0);
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.pbo.as_ref().unwrap().scalar, None);
    assert!(has_note(&t, "scalar mode is 'Auto', not Manual"));
    put(&mut b, p.scalar_mode.as_ref().unwrap(), 1);
    put(&mut b, p.scalar.as_ref().unwrap(), 50);
    let t = dec(&l, &b, Some(16));
    assert_eq!(t.pbo.as_ref().unwrap().scalar, None);
    assert!(has_note(&t, "PBO scalar: value 50 is outside the BIOS range"));
}

// ------------------------------------------------------------------ robustness

#[test]
fn short_or_empty_data_never_panics_and_never_invents_values() {
    let l = l1804();
    let mut full = per_core_buf(&l);
    for c in &l.shaper.as_ref().unwrap().cells {
        put(&mut full, &c.enable, opt(&c.enable, "Enable"));
    }
    assert!(dec(&l, &full, Some(16)).shaper.is_some());
    for cut in [0usize, 1, 0x100, 0x6BF, 0x700, 0x78A, 0x790, 0x7B6, full.len() - 1] {
        let t = dec(&l, &full[..cut], Some(16));
        if cut < 0x6FF + 32 {
            assert!(t.co.is_none(), "cut {cut}");
        }
        if cut < 0x7B7 {
            assert!(t.shaper.is_none(), "cut {cut}");
        }
        assert!(has_note(&t, "variable is"), "cut {cut} should note the size mismatch");
    }
}

#[test]
fn random_data_never_panics_and_keeps_invariants() {
    let l = l1804();
    let mut x: u64 = 0x9E3779B97F4A7C15;
    for round in 0..200 {
        let mut b = blank(&l);
        for byte in b.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *byte = if round % 2 == 0 { (x & 0xFF) as u8 } else { [0u8, 1, 2, 0xFF][(x >> 8) as usize % 4] };
        }
        let t = dec(&l, &b, Some(16));
        if let Some(co) = &t.co {
            assert_eq!(co.len(), 16);
            assert!(co.iter().all(|v| v.abs() <= 60));
        }
        if let Some(g) = &t.shaper {
            for row in g {
                for c in row {
                    assert_eq!(c.value.is_some(), c.state == CellState::Enabled);
                    if let Some(v) = c.value {
                        assert!(v.abs() <= 100);
                    }
                }
            }
        }
        if let Some(p) = &t.pbo {
            if let Some(s) = p.scalar {
                assert!((1.0..=10.0).contains(&s));
            }
        }
    }
}

// ------------------------------------------------------------------ generator on synthetic IFR

const IFR_HEAD: &str = "Program version: 1.6.1, Extraction mode: UEFI, SHA256: test\n\
0x1: FormSet Guid: 7B59104A-C00D-4158-87FF-F04D6396A915, Title: \"Setup\", Help: \"Setup\" { 0E }\n\
0x2: \tVarStore Guid: A3A3B874-7636-4182-BA1E-F52C584494E3, VarStoreId: 0x26, Size: 0x20, Name: \"VARSTORE_OCMR_SETTINGS_NAME\" { 24 }\n";

#[test]
fn generator_reports_missing_and_ambiguous_fields_instead_of_guessing() {
    let ifr = format!(
        "{IFR_HEAD}\
0x3: \tForm FormId: 0x1, Title: \"Precision Boost Overdrive\" {{ 01 }}\n\
0x4: \t\tOneOf Prompt: \"Precision Boost Overdrive\", Help: \"\", QuestionFlags: 0x10, QuestionId: 0x1, VarStoreId: 0x26, VarOffset: 0x4, Flags: 0x10, Size: 8, Min: 0x0, Max: 0xFF, Step: 0x0 {{ 05 }}\n\
0x5: \t\t\tOneOfOption Option: \"Manual\" Value: 2 {{ 09 }}\n\
0x6: \t\tNumeric Prompt: \"PPT Limit\", Help: \"\", QuestionFlags: 0x0, QuestionId: 0x2, VarStoreId: 0x26, VarOffset: 0x8, Flags: 0x12, Size: 32, Min: 0x0, Max: 0xFFFF, Step: 0x1 {{ 07 }}\n\
0x7: \t\tNumeric Prompt: \"PPT Limit\", Help: \"\", QuestionFlags: 0x0, QuestionId: 0x3, VarStoreId: 0x26, VarOffset: 0xC, Flags: 0x12, Size: 32, Min: 0x0, Max: 0xFFFF, Step: 0x1 {{ 07 }}\n\
0x8: \t\tNumeric Prompt: \"TDC Limit\", Help: \"\", QuestionFlags: 0x0, QuestionId: 0x4, VarStoreId: 0x26, VarOffset: 0x1E, Flags: 0x12, Size: 32, Min: 0x0, Max: 0xFFFF, Step: 0x1 {{ 07 }}\n"
    );
    let doc = IfrDoc::parse(&ifr);
    let l = generate(&doc, &GenOptions::asus("TEST")).unwrap();
    let p = l.pbo.as_ref().expect("the PBO mode exists");
    assert!(p.ppt.is_none(), "two PPT Limit questions at different offsets must not be picked between");
    assert!(l.warnings.iter().any(|w| w.starts_with("ambiguous: Precision Boost Overdrive / PPT Limit")), "{:?}", l.warnings);
    assert!(l.warnings.iter().any(|w| w.contains("not found: Precision Boost Overdrive / EDC Limit")));
    assert!(l.co.is_none() && l.shaper.is_none());
    assert!(l.warnings.iter().any(|w| w.contains("Curve Optimizer")));
    // TDC at 0x1E + 4 bytes is past the 0x20-byte variable
    assert!(l.warnings.iter().any(|w| w.contains("past the variable size")), "{:?}", l.warnings);
    // a layout with holes still decodes: missing parts are None
    let t = dec(&l, &[0u8; 0x20], Some(16));
    assert!(t.co.is_none() && t.shaper.is_none());
}

#[test]
fn generator_needs_the_ocmr_varstore() {
    let doc = IfrDoc::parse("0x1: \tVarStore Guid: EC87D643-EBA4-4BB5-A1E5-3F3E36B20DA9, VarStoreId: 0xF101, Size: 0x163, Name: \"Setup\" { 24 }\n");
    match generate(&doc, &GenOptions::asus("x")) {
        Err(GenError::NoVarStore(n)) => assert_eq!(n, "VARSTORE_OCMR_SETTINGS_NAME"),
        other => panic!("expected NoVarStore, got {other:?}"),
    }
}
