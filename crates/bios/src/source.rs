//! Where the raw settings variable comes from. READ ONLY.
//!
//! There is deliberately no write method on `VarSource` and no firmware-variable write call
//! anywhere in this crate (a test scans the sources for one). The Windows and Linux sources
//! need elevated rights and real hardware; only `FileSource` and `MemSource` are exercised by
//! the tests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum SourceError {
    NotFound(String),
    PermissionDenied(String),
    Unsupported(String),
    Io(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::NotFound(s) => write!(f, "not found: {s}"),
            SourceError::PermissionDenied(s) => write!(f, "permission denied: {s}"),
            SourceError::Unsupported(s) => write!(f, "unsupported: {s}"),
            SourceError::Io(s) => write!(f, "i/o error: {s}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// Read-only access to an EFI variable's data (no attribute header).
pub trait VarSource {
    fn describe(&self) -> String;
    fn read(&self, name: &str, guid: &str) -> Result<Vec<u8>, SourceError>;
}

// ---------------------------------------------------------------- file (tests, saved dumps)

/// A saved variable: either one exact file, or a directory of dumps named like
/// `VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin` (the newest by name wins).
#[derive(Debug, Clone)]
pub enum FileSource {
    File(PathBuf),
    Dir(PathBuf),
}

impl FileSource {
    pub fn file(p: impl Into<PathBuf>) -> Self {
        FileSource::File(p.into())
    }
    pub fn dir(p: impl Into<PathBuf>) -> Self {
        FileSource::Dir(p.into())
    }
}

impl VarSource for FileSource {
    fn describe(&self) -> String {
        match self {
            FileSource::File(p) => format!("file {}", p.display()),
            FileSource::Dir(p) => format!("saved dumps in {}", p.display()),
        }
    }

    fn read(&self, name: &str, _guid: &str) -> Result<Vec<u8>, SourceError> {
        let path = match self {
            FileSource::File(p) => p.clone(),
            FileSource::Dir(d) => newest_dump(d, name)?,
        };
        std::fs::read(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => SourceError::NotFound(path.display().to_string()),
            std::io::ErrorKind::PermissionDenied => SourceError::PermissionDenied(path.display().to_string()),
            _ => SourceError::Io(format!("{}: {e}", path.display())),
        })
    }
}

fn newest_dump(dir: &Path, name: &str) -> Result<PathBuf, SourceError> {
    let rd = std::fs::read_dir(dir).map_err(|e| SourceError::Io(format!("{}: {e}", dir.display())))?;
    let mut best: Option<String> = None;
    for ent in rd.flatten() {
        let fname = ent.file_name().to_string_lossy().to_string();
        let ok = fname.ends_with(".bin") && (fname.starts_with(&format!("{name}-")) || fname == format!("{name}.bin"));
        if ok && best.as_ref().is_none_or(|b| fname > *b) {
            best = Some(fname);
        }
    }
    best.map(|f| dir.join(f)).ok_or_else(|| SourceError::NotFound(format!("no {name}*.bin in {}", dir.display())))
}

// ---------------------------------------------------------------- in memory

/// Test double: variables held in memory, keyed by name.
#[derive(Debug, Default, Clone)]
pub struct MemSource(pub HashMap<String, Vec<u8>>);

impl VarSource for MemSource {
    fn describe(&self) -> String {
        "memory".into()
    }
    fn read(&self, name: &str, _guid: &str) -> Result<Vec<u8>, SourceError> {
        self.0.get(name).cloned().ok_or_else(|| SourceError::NotFound(name.to_string()))
    }
}

// ---------------------------------------------------------------- Linux efivarfs

/// `/sys/firmware/efi/efivars/<Name>-<guid>`: the first 4 bytes are the variable attributes
/// and are stripped. Reading needs no special rights on most distributions, but the OCMR
/// variable may be root-only.
#[derive(Debug, Clone)]
pub struct LinuxSource {
    root: PathBuf,
}

impl Default for LinuxSource {
    fn default() -> Self {
        LinuxSource { root: PathBuf::from("/sys/firmware/efi/efivars") }
    }
}

impl LinuxSource {
    /// Use a different directory (tests point this at a temp dir).
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        LinuxSource { root: root.into() }
    }
}

impl VarSource for LinuxSource {
    fn describe(&self) -> String {
        format!("efivarfs {}", self.root.display())
    }

    fn read(&self, name: &str, guid: &str) -> Result<Vec<u8>, SourceError> {
        let guid = guid.trim_matches(|c| c == '{' || c == '}');
        let candidates = [self.root.join(format!("{name}-{}", guid.to_ascii_lowercase())), self.root.join(format!("{name}-{guid}"))];
        let mut last_err = None;
        for p in &candidates {
            match std::fs::read(p) {
                Ok(mut b) => {
                    if b.len() < 4 {
                        return Err(SourceError::Io(format!("{} is shorter than the 4-byte attribute header", p.display())));
                    }
                    b.drain(..4);
                    return Ok(b);
                }
                Err(e) => last_err = Some((p.clone(), e)),
            }
        }
        let (p, e) = last_err.expect("two candidates");
        Err(match e.kind() {
            std::io::ErrorKind::NotFound => SourceError::NotFound(p.display().to_string()),
            std::io::ErrorKind::PermissionDenied => SourceError::PermissionDenied(p.display().to_string()),
            _ => SourceError::Io(format!("{}: {e}", p.display())),
        })
    }
}

// ---------------------------------------------------------------- Windows firmware API

/// GetFirmwareEnvironmentVariableExW after enabling SeSystemEnvironmentPrivilege on the
/// current process token. Needs an elevated process and UEFI firmware. Written for benchd;
/// NOT exercised by this crate's tests. Read only: the only firmware API imported is the getter.
#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsSource;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    pub type Handle = *mut c_void;

    #[repr(C)]
    pub struct Luid {
        pub low: u32,
        pub high: i32,
    }

    #[repr(C)]
    pub struct LuidAndAttributes {
        pub luid: Luid,
        pub attributes: u32,
    }

    #[repr(C)]
    pub struct TokenPrivileges {
        pub count: u32,
        pub privileges: [LuidAndAttributes; 1],
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> Handle;
        pub fn CloseHandle(h: Handle) -> i32;
        pub fn GetLastError() -> u32;
        pub fn GetFirmwareEnvironmentVariableExW(name: *const u16, guid: *const u16, buf: *mut c_void, size: u32, attrs: *mut u32) -> u32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
        pub fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
        pub fn AdjustTokenPrivileges(
            token: Handle,
            disable_all: i32,
            new_state: *const TokenPrivileges,
            buf_len: u32,
            prev: *mut TokenPrivileges,
            ret_len: *mut u32,
        ) -> i32;
    }

    pub const TOKEN_ADJUST_PRIVILEGES: u32 = 0x20;
    pub const TOKEN_QUERY: u32 = 0x8;
    pub const SE_PRIVILEGE_ENABLED: u32 = 2;
    pub const ERROR_INVALID_FUNCTION: u32 = 1;
    pub const ERROR_ENVVAR_NOT_FOUND: u32 = 203;
    pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    pub const ERROR_PRIVILEGE_NOT_HELD: u32 = 1314;
    pub const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;
    pub const ERROR_ACCESS_DENIED: u32 = 5;
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
impl WindowsSource {
    fn enable_privilege() -> Result<(), SourceError> {
        use win::*;
        // SAFETY: plain Win32 calls on this process's own token; every pointer is to a live local.
        unsafe {
            let mut token: Handle = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
                return Err(SourceError::PermissionDenied(format!("OpenProcessToken failed (error {})", GetLastError())));
            }
            let name = wide("SeSystemEnvironmentPrivilege");
            let mut luid = Luid { low: 0, high: 0 };
            if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
                let e = GetLastError();
                CloseHandle(token);
                return Err(SourceError::Io(format!("LookupPrivilegeValueW failed (error {e})")));
            }
            let tp = TokenPrivileges { count: 1, privileges: [LuidAndAttributes { luid, attributes: SE_PRIVILEGE_ENABLED }] };
            let ok = AdjustTokenPrivileges(token, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
            let err = GetLastError();
            CloseHandle(token);
            if ok == 0 || err == ERROR_NOT_ALL_ASSIGNED {
                return Err(SourceError::PermissionDenied("SeSystemEnvironmentPrivilege is not available: run elevated".into()));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl VarSource for WindowsSource {
    fn describe(&self) -> String {
        "Windows firmware variables (GetFirmwareEnvironmentVariableExW)".into()
    }

    fn read(&self, name: &str, guid: &str) -> Result<Vec<u8>, SourceError> {
        use win::*;
        Self::enable_privilege()?;
        let wname = wide(name);
        let guid = guid.trim_matches(|c| c == '{' || c == '}');
        let wguid = wide(&format!("{{{guid}}}"));
        let mut size: usize = 0x4000;
        loop {
            let mut buf = vec![0u8; size];
            let mut attrs: u32 = 0;
            // SAFETY: buf is `size` writable bytes; name/guid are NUL-terminated UTF-16.
            let n = unsafe { GetFirmwareEnvironmentVariableExW(wname.as_ptr(), wguid.as_ptr(), buf.as_mut_ptr().cast(), size as u32, &mut attrs) };
            if n > 0 {
                buf.truncate(n as usize);
                return Ok(buf);
            }
            let err = unsafe { GetLastError() };
            match err {
                ERROR_INSUFFICIENT_BUFFER if size < (1 << 20) => size *= 2,
                ERROR_ENVVAR_NOT_FOUND => return Err(SourceError::NotFound(format!("{name} {{{guid}}}"))),
                ERROR_PRIVILEGE_NOT_HELD | ERROR_ACCESS_DENIED => return Err(SourceError::PermissionDenied(format!("error {err}: run elevated"))),
                ERROR_INVALID_FUNCTION => return Err(SourceError::Unsupported("this system has no UEFI firmware variable access (legacy BIOS boot?)".into())),
                other => return Err(SourceError::Io(format!("GetFirmwareEnvironmentVariableExW failed (error {other})"))),
            }
        }
    }
}

/// The source for the current OS: efivarfs on Linux, the firmware API on Windows.
pub fn native_source() -> Option<Box<dyn VarSource>> {
    #[cfg(windows)]
    {
        Some(Box::new(WindowsSource))
    }
    #[cfg(all(unix, not(windows)))]
    {
        Some(Box::new(LinuxSource::default()))
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cb-bios-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn file_and_dir_sources() {
        let d = tmp("file");
        std::fs::write(d.join("VAR-20261130-100000.bin"), [1, 2, 3]).unwrap();
        std::fs::write(d.join("VAR-20261130-222533.bin"), [9, 9]).unwrap();
        std::fs::write(d.join("OTHER-20270101-000000.bin"), [7]).unwrap();
        assert_eq!(FileSource::dir(&d).read("VAR", "x").unwrap(), vec![9, 9]);
        assert_eq!(FileSource::file(d.join("VAR-20261130-100000.bin")).read("VAR", "x").unwrap(), vec![1, 2, 3]);
        assert!(matches!(FileSource::dir(&d).read("MISSING", "x"), Err(SourceError::NotFound(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn linux_source_strips_attribute_header() {
        let d = tmp("linux");
        let g = "A3A3B874-7636-4182-BA1E-F52C584494E3";
        let mut data = vec![7u8, 0, 0, 0]; // attributes
        data.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        std::fs::write(d.join(format!("VARSTORE_OCMR_SETTINGS_NAME-{}", g.to_ascii_lowercase())), &data).unwrap();
        let s = LinuxSource::with_root(&d);
        assert_eq!(s.read("VARSTORE_OCMR_SETTINGS_NAME", g).unwrap(), vec![0xAA, 0xBB, 0xCC]);
        assert!(matches!(s.read("NOPE", g), Err(SourceError::NotFound(_))));
        std::fs::write(d.join(format!("SHORT-{}", g.to_ascii_lowercase())), [1, 2]).unwrap();
        assert!(matches!(s.read("SHORT", g), Err(SourceError::Io(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_firmware_write_call_anywhere_in_the_crate() {
        // Build the forbidden name at run time so this test file does not contain it itself.
        let needle = ["SetFirmware", "EnvironmentVariable"].concat();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![root];
        let mut checked = 0;
        while let Some(dir) = stack.pop() {
            for ent in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = ent.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    assert!(!text.contains(&needle), "{} mentions a firmware write API", p.display());
                    checked += 1;
                }
            }
        }
        assert!(checked >= 5, "scanned only {checked} source files");
    }
}
