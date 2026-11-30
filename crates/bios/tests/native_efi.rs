//! The native `.efi` reader must produce the same IFR as IFRExtractor's text output.
//! Skipped without CB_FIXTURES.

mod common;
use cb_bios::efi::{find_package_lists, parse_efi, parse_efi_for_var};
use cb_bios::layout::{generate, GenOptions, Layout};
use cb_bios::{IfrDoc, LayoutSet};
use common::*;

fn norm(s: &str) -> String {
    s.replace('\r', "")
}

fn both(efi_rel: &str, ifr_rel: &str) -> Option<(IfrDoc, IfrDoc, Vec<u8>)> {
    let efi = fixture(efi_rel)?;
    let ifr = fixture(ifr_rel)?;
    let bytes = std::fs::read(efi).unwrap();
    let native = parse_efi_for_var(&bytes, "en-US", "VARSTORE_OCMR_SETTINGS_NAME").unwrap();
    let text = IfrDoc::parse(&std::fs::read_to_string(ifr).unwrap());
    Some((native, text, bytes))
}

fn same_ifr(native: &IfrDoc, text: &IfrDoc) {
    assert_eq!(native.varstores, text.varstores, "varstores");
    assert_eq!(native.forms.len(), text.forms.len(), "form count");
    for (a, b) in native.forms.iter().zip(&text.forms) {
        assert_eq!((a.id, &a.title, &a.path), (b.id, &b.title, &b.path), "form {}", b.title);
    }
    assert_eq!(native.questions.len(), text.questions.len(), "question count");
    for (a, b) in native.questions.iter().zip(&text.questions) {
        let ctx = format!("question '{}' at 0x{:X}", b.prompt, b.addr);
        assert_eq!(a.addr, b.addr, "{ctx}: opcode address");
        assert_eq!((a.kind, a.id, a.varstore_id, a.offset, a.size_bits), (b.kind, b.id, b.varstore_id, b.offset, b.size_bits), "{ctx}");
        assert_eq!((a.min, a.max, a.step, a.max_chars, a.form), (b.min, b.max, b.step, b.max_chars, b.form), "{ctx}");
        assert_eq!(norm(&a.prompt), norm(&b.prompt), "{ctx}: prompt");
        assert_eq!(norm(&a.help), norm(&b.help), "{ctx}: help");
        assert_eq!(a.options, b.options, "{ctx}: options");
    }
}

#[test]
fn native_reader_matches_ifrextractor_text_1804() {
    let Some((native, text, bytes)) = both(EFI_1804, IFR_1804) else { return };
    same_ifr(&native, &text);
    assert_eq!(find_package_lists(&bytes).len(), 1);
    eprintln!("1804: {} questions, {} forms identical", text.questions.len(), text.forms.len());
}

#[test]
fn native_reader_matches_ifrextractor_text_2604() {
    let Some((native, text, _)) = both(EFI_2604, IFR_2604) else { return };
    same_ifr(&native, &text);
    eprintln!("2604: {} questions, {} forms identical", text.questions.len(), text.forms.len());
}

#[test]
fn native_reader_generates_the_committed_layouts() {
    for (ver, efi_rel, file) in [("1804", EFI_1804, "layouts/asus-ocmr-1804.json"), ("2604", EFI_2604, "layouts/asus-ocmr-2604.json")] {
        let Some(efi) = fixture(efi_rel) else { return };
        let bytes = std::fs::read(efi).unwrap();
        let doc = parse_efi_for_var(&bytes, "en-US", "VARSTORE_OCMR_SETTINGS_NAME").unwrap();
        let mut o = GenOptions::asus(ver);
        o.boards = vec![BOARD.to_string()];
        let mut fresh = generate(&doc, &o).unwrap();
        let committed = Layout::from_json(&std::fs::read_to_string(repo_file(file)).unwrap()).unwrap();
        fresh.verified = committed.verified.clone();
        fresh.source = committed.source.clone(); // provenance text differs by design
        assert_eq!(fresh, committed, "{file}: native-reader layout differs from the IFRExtractor-text layout");
    }
}

#[test]
fn garbage_and_truncated_input_is_an_error_not_a_panic() {
    assert!(parse_efi(&[], "en-US").is_err());
    assert!(parse_efi(&[0x4D, 0x5A, 0, 0, 0, 0, 0, 0], "en-US").is_err());
    let pseudo: Vec<u8> = (0..100_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    assert!(parse_efi(&pseudo, "en-US").is_err());
    let Some(efi) = fixture(EFI_1804) else { return };
    let bytes = std::fs::read(efi).unwrap();
    // cut the module in the middle of the forms package: the list no longer validates
    assert!(parse_efi(&bytes[..0x60000], "en-US").is_err());
    let _ = LayoutSet::default();
}

/// Every other module in the 1804 extraction (network, USB, ...) must parse or fail cleanly.
#[test]
fn other_modules_in_the_fixture_dir_never_panic() {
    let Some(dir) = fixtures_dir() else { return };
    let dir = dir.join("ifr-1804");
    let mut seen = 0;
    for ent in std::fs::read_dir(&dir).unwrap().flatten() {
        let p = ent.path();
        if p.extension().is_some_and(|e| e == "efi") {
            let bytes = std::fs::read(&p).unwrap();
            let r = parse_efi(&bytes, "en-US");
            eprintln!("{}: {}", p.file_name().unwrap().to_string_lossy(), match &r {
                Ok(d) => format!("{} forms package(s), {} questions", d.len(), d.iter().map(|x| x.questions.len()).sum::<usize>()),
                Err(e) => format!("error: {e}"),
            });
            seen += 1;
        }
    }
    assert!(seen >= 3, "found only {seen} modules");
}
