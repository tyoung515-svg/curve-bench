//! Golden tests: the values CONTRACTS.md says the BIOS reader must reproduce from the BIOS 1804
//! setup IFR and the live variable dump taken on the bench PC. Skipped without CB_FIXTURES.

mod common;
use cb_bios::layout::{generate, GenOptions, Layout};
use cb_bios::{decode_with, DecodeOptions, IfrDoc};
use cb_types::{BiosSetting, BiosTune, CellState};
use common::*;

fn generated_1804() -> Option<(Layout, Vec<u8>)> {
    let ifr = fixture(IFR_1804)?;
    let bin = fixture(NVRAM_1804)?;
    let doc = IfrDoc::parse(&std::fs::read_to_string(ifr).unwrap());
    let mut o = GenOptions::asus("1804");
    o.boards = vec![BOARD.to_string()];
    Some((generate(&doc, &o).unwrap(), std::fs::read(bin).unwrap()))
}

fn setting<'a>(t: &'a BiosTune, form: &str, prompt: &str) -> &'a BiosSetting {
    let hits: Vec<_> = t.settings.iter().filter(|s| s.form == form && s.prompt == prompt).collect();
    assert_eq!(hits.len(), 1, "{form} / {prompt}: expected exactly one entry, got {}", hits.len());
    hits[0]
}

fn decode16(l: &Layout, bin: &[u8]) -> BiosTune {
    decode_with(l, bin, &DecodeOptions { read_at: Some("2026-11-30T22:25:33+07:00".into()), cores: Some(16), settings: true })
}

#[test]
fn golden_1804_from_generated_layout() {
    let Some((layout, bin)) = generated_1804() else { return };
    assert!(layout.warnings.is_empty(), "generator warnings: {:?}", layout.warnings);
    let t = decode16(&layout, &bin);

    assert_eq!(t.bios_version, "1804");
    assert_eq!(t.var, "VARSTORE_OCMR_SETTINGS_NAME");
    assert_eq!(t.guid, "A3A3B874-7636-4182-BA1E-F52C584494E3");
    assert_eq!(t.layout, "asus-ocmr/1804");
    assert_eq!(t.co_mode.as_deref(), Some("Per Core"));
    assert_eq!(t.co.as_deref(), Some(&[-26, -26, -26, -26, -25, -25, -25, -25, -21, -22, -22, -21, -24, -24, -21, -21][..]));

    // Curve Shaper: rows Min..Max, columns low/med/high temperature
    let want: [[i32; 3]; 5] = [[20, 20, 10], [20, 20, 5], [20, 5, 3], [18, 0, -2], [18, -2, -4]];
    let grid = t.shaper.as_ref().expect("shaper decoded");
    for (r, row) in want.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            assert_eq!(grid[r][c].state, CellState::Enabled, "cell {r},{c}");
            assert_eq!(grid[r][c].value, Some(*v), "cell {r},{c}");
        }
    }

    // PBO: limits come from the typed text (the number field holds typed + 1)
    let pbo = t.pbo.as_ref().expect("pbo decoded");
    assert_eq!(pbo.ppt_w, Some(225.0));
    assert_eq!(pbo.tdc_a, Some(195.0));
    assert_eq!(pbo.edc_a, Some(220.0));
    assert_eq!(pbo.scalar, Some(7.0));
    assert_eq!(pbo.tctl_max_c, Some(95.0));
    assert_eq!(pbo.boost_override_mhz, Some(0));

    // typed text of the generic settings
    let pbo_form = "Precision Boost Overdrive";
    for (p, text, raw) in [("PPT Limit", "225", 226), ("TDC Limit", "195", 196), ("EDC Limit", "220", 221)] {
        let s = setting(&t, pbo_form, p);
        assert_eq!((s.text.as_str(), s.raw), (text, Some(raw)), "{p}");
    }
    assert_eq!(setting(&t, pbo_form, "Customized Precision Boost Overdrive Scalar").text, "7X");
    let mem = "Advanced Memory Voltages";
    assert_eq!(setting(&t, mem, "Memory VDD Voltage").text, "1.25000");
    assert_eq!(setting(&t, mem, "Memory VDDQ Voltage").text, "1.25000");
    let tim = "DRAM Timing Control";
    for (p, text) in [("Tcl", "40"), ("Trcd", "40"), ("Trp", "40"), ("Tras", "80"), ("Refresh Interval", "Auto")] {
        assert_eq!(setting(&t, tim, p).text, text, "{p}");
    }

    // nothing was silently dropped: no decoder reason entries on the golden data
    let reasons: Vec<_> = t.settings.iter().filter(|s| s.form == cb_bios::DECODER_FORM).collect();
    assert!(reasons.is_empty(), "unexpected decoder notes: {reasons:?}");
}

#[test]
fn golden_layout_offsets_1804() {
    let Some((layout, _)) = generated_1804() else { return };
    let sh = layout.shaper.as_ref().unwrap();
    assert_eq!(sh.cells[0].enable.offset, 0x78A);
    assert_eq!(layout.pbo.as_ref().unwrap().ppt.as_ref().unwrap().offset, 0x46F);
    let co = layout.co.as_ref().unwrap();
    assert_eq!(co.cores[0].sign.offset, 0x6BF);
    assert_eq!(co.cores[0].magnitude.offset, 0x6FF);
}

#[test]
fn golden_layout_offsets_2604() {
    let Some(ifr) = fixture(IFR_2604) else { return };
    let doc = IfrDoc::parse(&std::fs::read_to_string(ifr).unwrap());
    let mut o = GenOptions::asus("2604");
    o.boards = vec![BOARD.to_string()];
    let layout = generate(&doc, &o).unwrap();
    assert!(layout.warnings.is_empty(), "generator warnings: {:?}", layout.warnings);
    assert_eq!(layout.shaper.as_ref().unwrap().cells[0].enable.offset, 0x78B);
    assert_eq!(layout.pbo.as_ref().unwrap().ppt.as_ref().unwrap().offset, 0x470);
    assert_eq!(layout.var.size, 0x289E);
}

#[test]
fn committed_layouts_are_what_the_generator_makes() {
    for (ver, ifr_rel, file) in [("1804", IFR_1804, "layouts/asus-ocmr-1804.json"), ("2604", IFR_2604, "layouts/asus-ocmr-2604.json")] {
        let Some(ifr) = fixture(ifr_rel) else { return };
        let doc = IfrDoc::parse(&std::fs::read_to_string(ifr).unwrap());
        let mut o = GenOptions::asus(ver);
        o.boards = vec![BOARD.to_string()];
        let mut fresh = generate(&doc, &o).unwrap();
        let committed = Layout::from_json(&std::fs::read_to_string(repo_file(file)).unwrap()).unwrap();
        // the verified-by-a-human claims are added by hand when the layout is committed
        fresh.verified = committed.verified.clone();
        // the generator stamps its own version; a version bump alone does not make a layout stale
        fresh.source.tool = committed.source.tool.clone();
        assert_eq!(fresh, committed, "{file} is stale: regenerate with cb-bios gen-layout");
    }
}

#[test]
fn committed_layout_decodes_like_generated_layout() {
    let Some((generated, bin)) = generated_1804() else { return };
    let committed = Layout::from_json(&std::fs::read_to_string(repo_file("layouts/asus-ocmr-1804.json")).unwrap()).unwrap();
    let a = serde_json::to_value(decode16(&generated, &bin)).unwrap();
    let b = serde_json::to_value(decode16(&committed, &bin)).unwrap();
    // the committed layout carries the human-verified flags, the fresh one does not
    for k in ["co_mode", "co", "pbo", "shaper"] {
        assert_eq!(a[k], b[k], "{k}");
    }
}

/// The decoder's co/pbo/shaper must match fixtures/json/bios_tune.json (CONTRACTS.md example).
#[test]
fn round_trip_matches_contract_fixture_json() {
    let Some((layout, bin)) = generated_1804() else { return };
    let ours = decode16(&layout, &bin);
    let fixture: BiosTune = serde_json::from_str(&std::fs::read_to_string(repo_file("fixtures/json/bios_tune.json")).unwrap()).unwrap();
    assert_eq!(ours.bios_version, fixture.bios_version);
    assert_eq!(ours.var, fixture.var);
    assert_eq!(ours.guid, fixture.guid);
    assert_eq!(ours.layout, fixture.layout);
    assert_eq!(ours.co_mode, fixture.co_mode);
    assert_eq!(ours.co, fixture.co);
    assert_eq!(serde_json::to_value(&ours.pbo).unwrap(), serde_json::to_value(&fixture.pbo).unwrap());
    assert_eq!(serde_json::to_value(&ours.shaper).unwrap(), serde_json::to_value(&fixture.shaper).unwrap());
    // and our own JSON parses back into the same type
    let json = serde_json::to_string(&ours).unwrap();
    let back: BiosTune = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&ours).unwrap());
}

/// Every `settings` entry in the contract fixture must agree with ours on offset and raw value,
/// and on text everywhere except one entry where the fixture shows the plain number instead of
/// the ASUS typed text.
#[test]
fn contract_fixture_settings_agree() {
    let Some((layout, bin)) = generated_1804() else { return };
    let ours = decode16(&layout, &bin);
    let fixture: BiosTune = serde_json::from_str(&std::fs::read_to_string(repo_file("fixtures/json/bios_tune.json")).unwrap()).unwrap();
    for f in &fixture.settings {
        let s = setting(&ours, &f.form, &f.prompt);
        assert_eq!(s.offset, f.offset, "{} offset", f.prompt);
        assert_eq!(s.raw, f.raw, "{} raw", f.prompt);
        if f.prompt != "Mem Over Clock Fail Count" {
            assert_eq!(s.text, f.text, "{} text", f.prompt);
        }
    }
}

#[test]
fn shifts_between_1804_and_2604_are_exactly_one_for_the_decoded_block() {
    let (Some(a), Some(b)) = (fixture(IFR_1804), fixture(IFR_2604)) else { return };
    let mk = |p: std::path::PathBuf, v: &str| {
        let doc = IfrDoc::parse(&std::fs::read_to_string(p).unwrap());
        generate(&doc, &GenOptions::asus(v)).unwrap()
    };
    let (l18, l26) = (mk(a, "1804"), mk(b, "2604"));
    let (c18, c26) = (l18.co.as_ref().unwrap(), l26.co.as_ref().unwrap());
    assert_eq!(c18.cores.len(), c26.cores.len());
    for (x, y) in c18.cores.iter().zip(&c26.cores) {
        assert_eq!(y.sign.offset, x.sign.offset + 1);
        assert_eq!(y.magnitude.offset, x.magnitude.offset + 1);
    }
    for (x, y) in l18.shaper.as_ref().unwrap().cells.iter().zip(&l26.shaper.as_ref().unwrap().cells) {
        assert_eq!(y.enable.offset, x.enable.offset + 1);
        assert_eq!(y.sign.offset, x.sign.offset + 1);
        assert_eq!(y.magnitude.offset, x.magnitude.offset + 1);
    }
}
