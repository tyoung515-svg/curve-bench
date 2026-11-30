//! Shared helpers for the integration tests. Hardware-derived fixtures stay out of the repo and
//! are read from CB_FIXTURES; tests that need them skip (not fail) when they are missing.
#![allow(dead_code)]

use std::path::PathBuf;

pub fn fixtures_dir() -> Option<PathBuf> {
    let Some(dir) = std::env::var_os("CB_FIXTURES").map(PathBuf::from) else {
        eprintln!("SKIP: CB_FIXTURES is not set");
        return None;
    };
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("SKIP: CB_FIXTURES directory {} not found", dir.display());
        None
    }
}

/// A fixture file under CB_FIXTURES, or None (with a SKIP line) when it is not there.
pub fn fixture(rel: &str) -> Option<PathBuf> {
    let p = fixtures_dir()?.join(rel);
    if p.is_file() {
        Some(p)
    } else {
        eprintln!("SKIP: fixture {} not found", p.display());
        None
    }
}

pub const IFR_1804: &str = r"ifr-1804\899407D7.efi.0.0.en-US.uefi.ifr.txt";
pub const IFR_2604: &str = r"ifr-2604\body_1.efi.0.0.en-US.uefi.ifr.txt";
pub const EFI_1804: &str = r"ifr-1804\899407D7.efi";
pub const EFI_2604: &str = r"ifr-2604\body_1.efi";
pub const NVRAM_1804: &str = r"nvram\VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin";
pub const BOARD: &str = "ROG STRIX X870-F GAMING WIFI";

pub fn repo_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}
