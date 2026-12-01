//! The real [`BiosReader`]: `cb-bios` layouts plus a read-only variable source.
//!
//! * Layout: chosen from board vendor + model + BIOS version (exact, never the nearest version). No layout means
//!   `caps.ifr_layout = null` and every read says `Unsupported`; nothing is guessed or faked.
//! * Variable: `VARSTORE_OCMR_SETTINGS_NAME`, read through the Windows firmware API (needs an elevated process) or
//!   Linux efivarfs. `--nvram-file` swaps in a saved dump, which is also what the tests use.
//! * `caps.nvram_read` is true only after a read really succeeded (probed, cached for [`PROBE_TTL`]).
//! * The decoder gets the CPU core count from `system.info` (the variable does not hold it).
//!
//! Where the layouts come from, in this order (the first place that exists wins; a place that exists but cannot be
//! loaded is an error, not a reason to try the next one):
//! 1. `--layouts-dir PATH`
//! 2. `<folder of benchd.exe>\layouts\` (what the installer ships)
//! 3. development checkout: a `layouts\` folder next to a `Cargo.toml` in a parent of the exe folder (`target\debug\..\..`)
//! 4. the copies compiled into `cb-bios` (logged as a warning: the installer should have shipped the folder)

use crate::backends::*;
use crate::util;
use cb_bios::layout::Layout;
use cb_bios::{DecodeOptions, LayoutSet, SourceError, VarSource};
use cb_types::{BiosTune, BoardInfo};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A variable source that can be shared between threads (`cb_bios::VarSource` itself makes no promise).
pub type NvramSource = Box<dyn VarSource + Send + Sync>;
/// Where the board facts come from. A function so tests can say "this is a 9999 BIOS".
pub type BoardProvider = Box<dyn Fn() -> Option<BoardInfo> + Send + Sync>;

/// How long the outcome of an NVRAM read counts as the answer to "can we read NVRAM". `system.info` is cached by the
/// daemon once complete; this only keeps an incomplete one (bridge not up yet) from reading firmware on every call.
pub const PROBE_TTL: Duration = Duration::from_secs(30);

// ====================================================================================================
// Finding the layouts
// ====================================================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutsLocation {
    /// `--layouts-dir`.
    Explicit(PathBuf),
    /// `<benchd folder>\layouts`.
    NextToExe(PathBuf),
    /// A source checkout's `layouts\`.
    DevCheckout(PathBuf),
    /// Nothing on disk: use the copies compiled into cb-bios.
    Embedded,
}

impl LayoutsLocation {
    pub fn describe(&self) -> String {
        match self {
            LayoutsLocation::Explicit(p) => format!("{} (--layouts-dir)", p.display()),
            LayoutsLocation::NextToExe(p) => format!("{} (next to benchd)", p.display()),
            LayoutsLocation::DevCheckout(p) => format!("{} (development checkout)", p.display()),
            LayoutsLocation::Embedded => "the layouts compiled into cb-bios".to_string(),
        }
    }
}

/// Pure search: `exe_dir` is the folder holding benchd. How many parents are searched for a checkout.
pub fn find_layouts(explicit: Option<&Path>, exe_dir: Option<&Path>) -> LayoutsLocation {
    if let Some(p) = explicit {
        return LayoutsLocation::Explicit(p.to_path_buf());
    }
    if let Some(dir) = exe_dir {
        let beside = dir.join("layouts");
        if beside.is_dir() {
            return LayoutsLocation::NextToExe(beside);
        }
        for up in dir.ancestors().take(6) {
            let cand = up.join("layouts");
            if cand.is_dir() && up.join("Cargo.toml").is_file() {
                return LayoutsLocation::DevCheckout(cand);
            }
        }
    }
    LayoutsLocation::Embedded
}

pub fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Load the layouts from where [`find_layouts`] says. The text is what the log and the "not mapped" message show.
pub fn load_layouts(loc: &LayoutsLocation) -> Result<LayoutSet, String> {
    match loc {
        LayoutsLocation::Explicit(p) | LayoutsLocation::NextToExe(p) | LayoutsLocation::DevCheckout(p) => LayoutSet::from_dir(p),
        LayoutsLocation::Embedded => LayoutSet::embedded(),
    }
}

// ====================================================================================================
// Board facts
// ====================================================================================================

/// The board facts of this machine: Windows from the registry (`HKLM\HARDWARE\DESCRIPTION\System\BIOS`, what the firmware
/// reported to Windows), Linux from `/sys/class/dmi/id`. Both are plain reads, no hardware access.
pub fn system_board() -> Option<BoardInfo> {
    #[cfg(windows)]
    {
        crate::sysinfo::board_from_registry()
    }
    #[cfg(not(windows))]
    {
        board_from_dmi(Path::new("/sys/class/dmi/id"))
    }
}

/// Linux DMI files (`board_vendor`, `board_name`, `bios_version`, `bios_date`). Plain `std::fs`, so it is testable anywhere.
pub fn board_from_dmi(dir: &Path) -> Option<BoardInfo> {
    let get = |name: &str| std::fs::read_to_string(dir.join(name)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    Some(BoardInfo {
        vendor: get("board_vendor")?,
        model: get("board_name")?,
        bios_version: get("bios_version").unwrap_or_else(|| "unknown".into()),
        bios_date: get("bios_date").map(|d| crate::sysinfo::iso_bios_date(&d)),
    })
}

/// The firmware variable source for this OS (the API behind it is read-only; see cb-bios).
pub fn native_nvram_source() -> NvramSource {
    #[cfg(windows)]
    {
        Box::new(cb_bios::source::WindowsSource)
    }
    #[cfg(not(windows))]
    {
        Box::new(cb_bios::LinuxSource::default())
    }
}

// ====================================================================================================
// The reader
// ====================================================================================================

struct Probe {
    at: Instant,
    ok: bool,
}

pub struct CbBiosReader {
    layouts: Result<LayoutSet, String>,
    layouts_from: String,
    source: NvramSource,
    board: BoardProvider,
    probe: Mutex<Option<Probe>>,
    /// Why the last read of the settings variable failed (cleared by a read that worked). For the status lamp.
    last_error: Mutex<Option<String>>,
}

impl CbBiosReader {
    pub fn new(layouts: Result<LayoutSet, String>, layouts_from: String, source: NvramSource, board: BoardProvider) -> Self {
        CbBiosReader { layouts, layouts_from, source, board, probe: Mutex::new(None), last_error: Mutex::new(None) }
    }

    /// The production wiring: layouts found at runtime, this machine's board, the given variable source.
    pub fn for_this_machine(layouts_dir: Option<&Path>, source: NvramSource) -> Self {
        let loc = find_layouts(layouts_dir, current_exe_dir().as_deref());
        if loc == LayoutsLocation::Embedded {
            log_warn!("no layouts folder found next to benchd; using the layouts compiled into cb-bios");
        }
        let set = load_layouts(&loc);
        match &set {
            Ok(s) => log_info!("BIOS layouts: {} loaded from {}", s.all().len(), loc.describe()),
            Err(e) => log_error!("BIOS layouts from {} could not be loaded: {e}", loc.describe()),
        }
        CbBiosReader::new(set, loc.describe(), source, Box::new(system_board))
    }

    /// The layout for this board and BIOS, or why there is none.
    fn selected(&self) -> Result<&Layout, BackendError> {
        let set = self.layouts.as_ref().map_err(|e| BackendError::unsupported(format!("the BIOS layouts could not be loaded from {}: {e}", self.layouts_from)))?;
        let b = (self.board)().ok_or_else(|| {
            BackendError::unsupported("the board vendor, model and BIOS version could not be read, so no BIOS layout can be chosen")
        })?;
        set.select(&b.vendor, &b.model, &b.bios_version).ok_or_else(|| {
            BackendError::unsupported(format!(
                "BIOS not mapped yet: no layout for {} {} BIOS {} ({} layout(s) loaded from {})",
                b.vendor,
                b.model,
                b.bios_version,
                set.all().len(),
                self.layouts_from
            ))
        })
    }

    fn remember(&self, ok: bool) {
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(Probe { at: Instant::now(), ok });
    }

    fn remember_error(&self, why: Option<String>) {
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = why;
    }

    /// One read of the settings variable. Records whether it worked (that is what `caps.nvram_read` reports).
    fn read_var(&self, l: &Layout) -> Result<Vec<u8>, BackendError> {
        match self.source.read(&l.var.name, &l.var.guid) {
            Ok(bytes) if !bytes.is_empty() => {
                self.remember(true);
                self.remember_error(None);
                Ok(bytes)
            }
            Ok(_) => {
                self.remember(false);
                let msg = format!("{} is empty ({})", l.var.name, self.source.describe());
                self.remember_error(Some(msg.clone()));
                Err(BackendError::other(msg))
            }
            Err(e) => {
                self.remember(false);
                let msg = format!("cannot read {}: {e} ({})", l.var.name, self.source.describe());
                self.remember_error(Some(msg.clone()));
                Err(match e {
                    SourceError::NotFound(_) | SourceError::PermissionDenied(_) | SourceError::Unsupported(_) => BackendError::unsupported(msg),
                    SourceError::Io(_) => BackendError::other(msg),
                })
            }
        }
    }
}

impl BiosReader for CbBiosReader {
    fn caps(&self) -> BiosCaps {
        let Ok(layout) = self.selected() else {
            // No layout: the variable name is unknown, so nothing was tried and nothing can be claimed.
            return BiosCaps { nvram_read: false, ifr_layout: None };
        };
        let cached = {
            let p = self.probe.lock().unwrap_or_else(|e| e.into_inner());
            p.as_ref().filter(|p| p.at.elapsed() < PROBE_TTL).map(|p| p.ok)
        };
        let nvram_read = match cached {
            Some(ok) => ok,
            None => match self.read_var(layout) {
                Ok(_) => true,
                Err(e) => {
                    log_info!("NVRAM is not readable: {}", e.message);
                    false
                }
            },
        };
        BiosCaps { nvram_read, ifr_layout: Some(layout.id.clone()) }
    }

    fn board(&self) -> Option<BoardInfo> {
        (self.board)()
    }

    /// For the status lamp. With a layout this is `caps()` (the cached probe read). Without one, the variable name is unknown, so one read of
    /// the variable the loaded layouts use tells "no layout for this BIOS" (readable) from "no access at all" (not readable); cached like the probe.
    fn health(&self) -> BiosHealth {
        let bios_version = (self.board)().map(|b| b.bios_version);
        let problem = || self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match self.selected() {
            Ok(layout) => {
                let c = self.caps();
                BiosHealth {
                    layout: Some(layout.id.clone()),
                    nvram_readable: Some(c.nvram_read),
                    bios_version,
                    problem: if c.nvram_read { None } else { problem() },
                    shaper: c.nvram_read && layout.shaper.is_some(),
                }
            }
            Err(e) => {
                let cached = {
                    let p = self.probe.lock().unwrap_or_else(|e| e.into_inner());
                    p.as_ref().filter(|p| p.at.elapsed() < PROBE_TTL).map(|p| p.ok)
                };
                let readable = match (cached, self.layouts.as_ref().ok().and_then(|s| s.all().first())) {
                    (Some(ok), _) => Some(ok),
                    (None, Some(first)) => Some(self.read_var(first).is_ok()),
                    (None, None) => None,
                };
                BiosHealth { layout: None, nvram_readable: readable, bios_version, problem: Some(e.message), shaper: false }
            }
        }
    }

    fn read(&self) -> Result<BiosTune, BackendError> {
        self.read_with_cores(None)
    }

    fn read_with_cores(&self, cores: Option<u32>) -> Result<BiosTune, BackendError> {
        let layout = self.selected()?;
        let bytes = self.read_var(layout)?;
        let opts = DecodeOptions { read_at: Some(util::now_ts()), cores: cores.filter(|c| *c > 0).map(|c| c as usize), settings: true };
        Ok(cb_bios::decode_with(layout, &bytes, &opts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_bios::MemSource;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn repo_layouts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("layouts")
    }

    fn asus(bios: &str) -> Option<BoardInfo> {
        Some(BoardInfo { vendor: "ASUSTeK COMPUTER INC.".into(), model: "ROG STRIX X870-F GAMING WIFI".into(), bios_version: bios.into(), bios_date: None })
    }

    fn reader(bios: &'static str, source: NvramSource) -> CbBiosReader {
        let loc = LayoutsLocation::Explicit(repo_layouts());
        CbBiosReader::new(load_layouts(&loc), loc.describe(), source, Box::new(move || asus(bios)))
    }

    /// A source that counts reads and returns whatever it was given.
    struct Counting {
        reads: Arc<AtomicUsize>,
        answer: Result<Vec<u8>, fn() -> SourceError>,
    }
    impl VarSource for Counting {
        fn describe(&self) -> String {
            "counting test source".into()
        }
        fn read(&self, _name: &str, _guid: &str) -> Result<Vec<u8>, SourceError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            match &self.answer {
                Ok(b) => Ok(b.clone()),
                Err(f) => Err(f()),
            }
        }
    }

    #[test]
    fn layout_search_order() {
        let root = tempfile::tempdir().unwrap();
        let exe_dir = root.path().join("target").join("debug");
        std::fs::create_dir_all(&exe_dir).unwrap();
        // nothing anywhere: compiled-in copies
        assert_eq!(find_layouts(None, Some(&exe_dir)), LayoutsLocation::Embedded);
        assert_eq!(find_layouts(None, None), LayoutsLocation::Embedded);
        // a checkout: layouts\ next to a Cargo.toml, two folders above the exe
        std::fs::create_dir_all(root.path().join("layouts")).unwrap();
        assert_eq!(find_layouts(None, Some(&exe_dir)), LayoutsLocation::Embedded, "no Cargo.toml yet: a stray layouts folder is not a checkout");
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        assert_eq!(find_layouts(None, Some(&exe_dir)), LayoutsLocation::DevCheckout(root.path().join("layouts")));
        // next to the exe wins over the checkout
        std::fs::create_dir_all(exe_dir.join("layouts")).unwrap();
        assert_eq!(find_layouts(None, Some(&exe_dir)), LayoutsLocation::NextToExe(exe_dir.join("layouts")));
        // an explicit folder wins over everything, even one that does not exist (then loading fails loudly)
        let nowhere = root.path().join("nowhere");
        assert_eq!(find_layouts(Some(&nowhere), Some(&exe_dir)), LayoutsLocation::Explicit(nowhere.clone()));
        assert!(load_layouts(&LayoutsLocation::Explicit(nowhere)).is_err());
    }

    #[test]
    fn the_repo_layouts_and_the_embedded_copies_load() {
        let from_dir = load_layouts(&LayoutsLocation::Explicit(repo_layouts())).unwrap();
        let embedded = load_layouts(&LayoutsLocation::Embedded).unwrap();
        assert_eq!(from_dir.all().len(), 2);
        assert_eq!(embedded.all().len(), 2);
        assert!(from_dir.by_id("asus-ocmr/1804").is_some() && from_dir.by_id("asus-ocmr/2604").is_some());
    }

    #[test]
    fn selection_is_exact_and_an_unknown_bios_is_unsupported_with_no_data() {
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reader("9999", Box::new(Counting { reads: reads.clone(), answer: Ok(vec![1, 2, 3]) }));
        assert_eq!(r.caps(), BiosCaps { nvram_read: false, ifr_layout: None });
        let e = r.read_with_cores(Some(16)).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Unsupported);
        assert!(e.message.contains("not mapped") && e.message.contains("9999"), "{}", e.message);
        assert_eq!(reads.load(Ordering::SeqCst), 0, "without a layout the variable is not even asked for");
        assert!(r.board().unwrap().bios_version == "9999");
    }

    #[test]
    fn no_board_means_no_layout() {
        let loc = LayoutsLocation::Explicit(repo_layouts());
        let r = CbBiosReader::new(load_layouts(&loc), loc.describe(), Box::new(MemSource::default()), Box::new(|| None));
        assert_eq!(r.caps(), BiosCaps::default());
        let e = r.read().unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Unsupported);
        assert!(e.message.contains("could not be read"));
        assert!(r.board().is_none());
    }

    #[test]
    fn unloadable_layouts_are_reported_as_such() {
        let loc = LayoutsLocation::Explicit(PathBuf::from(r"Z:\no\such\layouts"));
        let r = CbBiosReader::new(load_layouts(&loc), loc.describe(), Box::new(MemSource::default()), Box::new(|| asus("1804")));
        assert_eq!(r.caps().ifr_layout, None);
        let e = r.read().unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Unsupported);
        assert!(e.message.contains("could not be loaded"), "{}", e.message);
    }

    #[test]
    fn nvram_read_is_true_only_when_a_read_succeeded() {
        // The layout is selected (ifr_layout set) but the variable cannot be read: not elevated, or no UEFI variable.
        for (answer, kind) in [
            (Err((|| SourceError::PermissionDenied("run elevated".into())) as fn() -> SourceError), BackendErrorKind::Unsupported),
            (Err((|| SourceError::NotFound("VARSTORE_OCMR_SETTINGS_NAME".into())) as fn() -> SourceError), BackendErrorKind::Unsupported),
            (Err((|| SourceError::Unsupported("legacy BIOS".into())) as fn() -> SourceError), BackendErrorKind::Unsupported),
            (Err((|| SourceError::Io("device not ready".into())) as fn() -> SourceError), BackendErrorKind::Other),
        ] {
            let r = reader("1804", Box::new(Counting { reads: Arc::new(AtomicUsize::new(0)), answer }));
            assert_eq!(r.caps(), BiosCaps { nvram_read: false, ifr_layout: Some("asus-ocmr/1804".into()) });
            let e = r.read_with_cores(Some(16)).unwrap_err();
            assert_eq!(e.kind, kind, "{}", e.message);
            assert!(e.message.contains("counting test source"), "the message names the source: {}", e.message);
        }
        // an empty variable is not a success either
        let r = reader("1804", Box::new(Counting { reads: Arc::new(AtomicUsize::new(0)), answer: Ok(vec![]) }));
        assert!(!r.caps().nvram_read);
    }

    #[test]
    fn health_tells_a_matched_layout_from_no_layout_and_a_failed_read_from_a_good_one() {
        // layout matched + readable: ok
        let r = reader("1804", Box::new(Counting { reads: Arc::new(AtomicUsize::new(0)), answer: Ok(vec![0u8; 16]) }));
        let h = r.health();
        assert_eq!((h.layout.as_deref(), h.nvram_readable, h.bios_version.as_deref(), h.problem.as_deref()), (Some("asus-ocmr/1804"), Some(true), Some("1804"), None));
        // layout matched, variable not readable: the layout stays, the reason is kept
        let r = reader("1804", Box::new(Counting { reads: Arc::new(AtomicUsize::new(0)), answer: Err(|| SourceError::PermissionDenied("run elevated".into())) }));
        let h = r.health();
        assert_eq!((h.layout.as_deref(), h.nvram_readable), (Some("asus-ocmr/1804"), Some(false)));
        assert!(h.problem.as_deref().is_some_and(|p| p.contains("cannot read VARSTORE_OCMR_SETTINGS_NAME") && p.contains("run elevated")), "{:?}", h.problem);
        // a BIOS nobody mapped but the variable reads: no layout, readable (the "BIOS update outran the layouts" case)
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reader("9999", Box::new(Counting { reads: reads.clone(), answer: Ok(vec![1, 2, 3]) }));
        let h = r.health();
        assert_eq!((h.layout, h.nvram_readable, h.bios_version.as_deref()), (None, Some(true), Some("9999")));
        assert!(h.problem.as_deref().is_some_and(|p| p.contains("not mapped") && p.contains("9999")), "{:?}", h.problem);
        r.health();
        assert_eq!(reads.load(Ordering::SeqCst), 1, "the one probe read is cached like the capability probe");
        // the same unmapped BIOS and nothing readable
        let r = reader("9999", Box::new(Counting { reads: Arc::new(AtomicUsize::new(0)), answer: Err(|| SourceError::NotFound("x".into())) }));
        let h = r.health();
        assert_eq!((h.layout, h.nvram_readable), (None, Some(false)));
    }

    #[test]
    fn the_probe_is_cached_and_a_real_read_updates_it() {
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reader("1804", Box::new(Counting { reads: reads.clone(), answer: Ok(vec![0u8; 16]) }));
        assert!(r.caps().nvram_read);
        assert!(r.caps().nvram_read);
        assert_eq!(reads.load(Ordering::SeqCst), 1, "the second caps() call used the cached probe");
        // a bad-size variable still decodes (with a decoder note) and counts as a read that worked
        let t = r.read_with_cores(Some(16)).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 2, "tune.bios always reads fresh");
        assert_eq!(t.layout, "asus-ocmr/1804");
        assert!(t.settings.iter().any(|s| s.form == cb_bios::DECODER_FORM && s.text.contains("expects")), "size mismatch is noted, not hidden");
    }

    #[test]
    fn dmi_board_files() {
        let d = tempfile::tempdir().unwrap();
        assert!(board_from_dmi(d.path()).is_none());
        std::fs::write(d.path().join("board_vendor"), "ASUSTeK COMPUTER INC.\n").unwrap();
        std::fs::write(d.path().join("board_name"), "ROG STRIX X870-F GAMING WIFI\n").unwrap();
        std::fs::write(d.path().join("bios_version"), "1804\n").unwrap();
        std::fs::write(d.path().join("bios_date"), "11/12/2025\n").unwrap();
        let b = board_from_dmi(d.path()).unwrap();
        assert_eq!((b.vendor.as_str(), b.model.as_str(), b.bios_version.as_str()), ("ASUSTeK COMPUTER INC.", "ROG STRIX X870-F GAMING WIFI", "1804"));
        assert_eq!(b.bios_date.as_deref(), Some("2025-11-12"));
        // the board facts select the layout
        let set = load_layouts(&LayoutsLocation::Embedded).unwrap();
        assert_eq!(set.select(&b.vendor, &b.model, &b.bios_version).map(|l| l.id.as_str()), Some("asus-ocmr/1804"));
    }
}
