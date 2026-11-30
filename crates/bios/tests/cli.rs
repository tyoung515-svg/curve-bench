//! The `cb-bios` command line, run as a subprocess.

mod common;
use cb_types::BiosTune;
use common::*;
use std::process::Command;

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_cb-bios")).args(args).output().expect("run cb-bios");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

#[test]
fn layouts_and_select_use_the_embedded_layouts() {
    let (ok, out, _) = run(&["layouts"]);
    assert!(ok);
    assert!(out.contains("asus-ocmr/1804") && out.contains("asus-ocmr/2604"), "{out}");
    let (_, out, _) = run(&["select", "--vendor", "ASUSTeK COMPUTER INC.", "--board", BOARD, "--bios", "1804"]);
    assert_eq!(out.trim(), "asus-ocmr/1804");
    let (ok, out, _) = run(&["select", "--vendor", "ASUSTeK COMPUTER INC.", "--board", BOARD, "--bios", "9999"]);
    assert!(ok);
    assert_eq!(out.trim(), "not mapped");
}

#[test]
fn unknown_command_and_missing_args_fail() {
    assert!(!run(&["frobnicate"]).0);
    assert!(!run(&["decode"]).0);
    assert!(!run(&["gen-layout"]).0);
    let (ok, out, _) = run(&["--help"]);
    assert!(ok && out.contains("gen-layout"));
}

#[test]
fn decode_prints_the_golden_biostune() {
    let Some(bin) = fixture(NVRAM_1804) else { return };
    let layout = repo_file("layouts/asus-ocmr-1804.json");
    let (ok, out, err) = run(&["decode", layout.to_str().unwrap(), bin.to_str().unwrap(), "--cores", "16", "--compact"]);
    assert!(ok, "{err}");
    let t: BiosTune = serde_json::from_str(&out).unwrap();
    assert_eq!(t.co.as_deref(), Some(&[-26, -26, -26, -26, -25, -25, -25, -25, -21, -22, -22, -21, -24, -24, -21, -21][..]));
    assert_eq!(t.pbo.unwrap().ppt_w, Some(225.0));
    // without --cores the per-core list is not guessed
    let (_, out, _) = run(&["decode", layout.to_str().unwrap(), bin.to_str().unwrap(), "--no-settings", "--compact"]);
    let t: BiosTune = serde_json::from_str(&out).unwrap();
    assert!(t.co.is_none());
    assert_eq!(t.co_mode.as_deref(), Some("Per Core"));
    assert!(t.settings.iter().any(|s| s.text.contains("core count not supplied")));
}

#[test]
fn gen_layout_from_text_and_from_efi_agree() {
    let (Some(ifr), Some(efi)) = (fixture(IFR_1804), fixture(EFI_1804)) else { return };
    let (ok1, a, e1) = run(&["gen-layout", ifr.to_str().unwrap(), "--bios-version", "1804", "--board", BOARD]);
    let (ok2, b, e2) = run(&["gen-layout", efi.to_str().unwrap(), "--bios-version", "1804", "--board", BOARD]);
    assert!(ok1 && ok2, "{e1}{e2}");
    let (mut a, mut b): (serde_json::Value, serde_json::Value) = (serde_json::from_str(&a).unwrap(), serde_json::from_str(&b).unwrap());
    a["source"] = serde_json::Value::Null; // provenance text differs by design
    b["source"] = serde_json::Value::Null;
    assert_eq!(a, b);
    assert!(e1.contains("0 warning(s)") && e2.contains("0 warning(s)"), "{e1}{e2}");
}
