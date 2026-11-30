//! Curve Bench BIOS reader.
//!
//! * `ifr`: parse IFRExtractor-RS text output.
//! * `efi`: read the IFR straight from a raw `.efi` setup module (no IFRExtractor needed).
//! * `layout`: generate / load a per-BIOS settings map (`layouts/*.json`).
//! * `decode`: raw settings variable + layout -> `cb_types::BiosTune`.
//! * `source`: read-only variable sources (file, Linux efivarfs, Windows firmware API).
//! * `select`: layout choice by board vendor + model + BIOS version.
//!
//! Read only by construction: nothing in this crate can write a firmware variable.

pub mod decode;
pub mod efi;
pub mod ifr;
pub mod layout;
pub mod select;
pub mod source;
pub mod ts;

pub use decode::{decode, decode_with, DecodeOptions, DECODER_FORM};
pub use ifr::IfrDoc;
pub use layout::{generate, GenOptions, Layout};
pub use select::LayoutSet;
pub use source::{FileSource, LinuxSource, MemSource, SourceError, VarSource};
