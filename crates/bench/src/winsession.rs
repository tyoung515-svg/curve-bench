//! Windows: start an external tool in the logged-in user's desktop session, as that user, NOT elevated.
//!
//! Why: benchd runs as a service (LocalSystem, session 0). A process it starts directly has no visible window and
//! runs as SYSTEM, and tools like CoreCycler and Cinebench need the user's desktop, profile and normal rights.
//!
//! Steps (all need SYSTEM / SeTcbPrivilege, so this can only be exercised by the installed service):
//! 1. `WTSGetActiveConsoleSessionId` -> the session of whoever is at the console (none = refuse).
//! 2. `WTSQueryUserToken` -> that user's token. With UAC this is the full (elevated) token of an administrator, so
//!    if `TokenElevationType` is Full we take the LINKED token (the limited one) instead.
//! 3. `DuplicateTokenEx` -> a primary token; then check `TokenIsElevated == 0`. If it is still elevated (UAC off,
//!    administrator account) we REFUSE instead of starting an elevated tool.
//! 4. `CreateEnvironmentBlock` for that user, then overlay the recipe's `env`.
//! 5. `CreateProcessAsUserW` on `winsta0\default`, suspended; place it in a kill-on-close job; resume.
//!
//! NOT RUN by the automated tests (it needs SYSTEM). The pure helpers (`quote_arg`, `command_line`,
//! `merge_env_block`) are unit-tested.

use crate::backends::{ChildProcess, Spawner};
use crate::spawn::Job;
use cb_types::Launch;
use std::collections::BTreeMap;
use std::io;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, TokenElevation, TokenElevationType, TokenElevationTypeFull,
    TokenLinkedToken, TokenPrimary, TOKEN_ALL_ACCESS, TOKEN_ELEVATION, TOKEN_LINKED_TOKEN,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetExitCodeProcess, ResumeThread, WaitForSingleObject, CREATE_NEW_CONSOLE, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};

pub struct UserSessionSpawner;

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct WinChild {
    process: Handle,
    pid: u32,
    job: Job,
}
unsafe impl Send for WinChild {}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Quote one argument the way the MSVC runtime (CommandLineToArgvW) expects.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"')) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in a.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

pub fn command_line(exe: &str, args: &[String]) -> String {
    let mut s = quote_arg(exe);
    for a in args {
        s.push(' ');
        s.push_str(&quote_arg(a));
    }
    s
}

/// Read a UTF-16 environment block (`A=1\0B=2\0\0`), overlay `overrides` (names compare case-insensitively, as on
/// Windows) and return a new block sorted by name, ready for `CREATE_UNICODE_ENVIRONMENT`.
pub fn merge_env_block(block: &[u16], overrides: &BTreeMap<String, String>) -> Vec<u16> {
    let mut vars: BTreeMap<String, (String, String)> = BTreeMap::new(); // upper(name) -> (name, value)
    for entry in block.split(|&c| c == 0) {
        if entry.is_empty() {
            break;
        }
        let s = String::from_utf16_lossy(entry);
        // a leading '=' belongs to the name (hidden per-drive variables like =C:)
        let skip = if s.starts_with('=') { 1 } else { 0 };
        if let Some(rel) = s[skip..].find('=') {
            let (k, v) = s.split_at(skip + rel);
            vars.insert(k.to_uppercase(), (k.to_string(), v[1..].to_string()));
        }
    }
    for (k, v) in overrides {
        vars.insert(k.to_uppercase(), (k.clone(), v.clone()));
    }
    let mut out: Vec<u16> = Vec::new();
    for (_, (k, v)) in vars {
        out.extend(format!("{k}={v}").encode_utf16());
        out.push(0);
    }
    out.push(0);
    if out.len() == 1 {
        out.push(0);
    }
    out
}

unsafe fn limited_primary_token(user_token: Handle) -> io::Result<Handle> {
    let mut ret = 0u32;
    let mut et: i32 = 0;
    if GetTokenInformation(user_token.0, TokenElevationType, &mut et as *mut _ as *mut _, 4, &mut ret) == 0 {
        return Err(io::Error::last_os_error());
    }
    let source = if et == TokenElevationTypeFull {
        let mut linked = TOKEN_LINKED_TOKEN { LinkedToken: std::ptr::null_mut() };
        if GetTokenInformation(user_token.0, TokenLinkedToken, &mut linked as *mut _ as *mut _, std::mem::size_of::<TOKEN_LINKED_TOKEN>() as u32, &mut ret) == 0 {
            return Err(io::Error::last_os_error());
        }
        Handle(linked.LinkedToken)
    } else {
        user_token
    };
    let mut dup: HANDLE = std::ptr::null_mut();
    if DuplicateTokenEx(source.0, TOKEN_ALL_ACCESS, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut dup) == 0 {
        return Err(io::Error::last_os_error());
    }
    let dup = Handle(dup);
    let mut elev = TOKEN_ELEVATION { TokenIsElevated: 1 };
    if GetTokenInformation(dup.0, TokenElevation, &mut elev as *mut _ as *mut _, std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut ret) == 0 {
        return Err(io::Error::last_os_error());
    }
    if elev.TokenIsElevated != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the logged-in user's token is elevated and no limited token is available; refusing to start an external tool elevated",
        ));
    }
    Ok(dup)
}

impl Spawner for UserSessionSpawner {
    fn spawn(&self, launch: &Launch) -> io::Result<Box<dyn ChildProcess>> {
        unsafe {
            let session = WTSGetActiveConsoleSessionId();
            if session == 0xFFFF_FFFF {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "no user is logged in at the console"));
            }
            let mut raw: HANDLE = std::ptr::null_mut();
            if WTSQueryUserToken(session, &mut raw) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = limited_primary_token(Handle(raw))?;

            let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
            if CreateEnvironmentBlock(&mut env, token.0, 0) == 0 {
                return Err(io::Error::last_os_error());
            }
            // measure the block (ends at an empty string), copy, free the system's copy
            let p = env as *const u16;
            let mut n = 0usize;
            while !(*p.add(n) == 0 && *p.add(n + 1) == 0) {
                n += 1;
            }
            let base = std::slice::from_raw_parts(p, n + 2).to_vec();
            DestroyEnvironmentBlock(env);
            let env_block = merge_env_block(&base, &launch.env);

            let mut cmdline = wide(&command_line(&launch.exe, &launch.args));
            let cwd = if launch.cwd.is_empty() { None } else { Some(wide(&launch.cwd)) };
            let mut desktop = wide("winsta0\\default");
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.lpDesktop = desktop.as_mut_ptr();
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

            let job = Job::new_kill_on_close()?;
            let ok = CreateProcessAsUserW(
                token.0,
                std::ptr::null(),
                cmdline.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_UNICODE_ENVIRONMENT | CREATE_NEW_CONSOLE | CREATE_SUSPENDED,
                env_block.as_ptr() as *const _,
                cwd.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
                &si,
                &mut pi,
            );
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let process = Handle(pi.hProcess);
            let thread = Handle(pi.hThread);
            // never let the tool run outside the job: if assignment fails, kill it
            if let Err(e) = job.assign(process.0) {
                windows_sys::Win32::System::Threading::TerminateProcess(process.0, 1);
                return Err(e);
            }
            if ResumeThread(thread.0) == u32::MAX {
                let e = io::Error::last_os_error();
                job.terminate();
                return Err(e);
            }
            Ok(Box::new(WinChild { process, pid: pi.dwProcessId, job }))
        }
    }
}

impl ChildProcess for WinChild {
    fn id(&self) -> u32 {
        self.pid
    }

    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        unsafe {
            match WaitForSingleObject(self.process.0, 0) {
                WAIT_OBJECT_0 => {
                    let mut code = 0u32;
                    if GetExitCodeProcess(self.process.0, &mut code) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(code as i32))
                }
                0x102 => Ok(None), // WAIT_TIMEOUT
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    fn kill_tree(&mut self) -> io::Result<()> {
        self.job.terminate();
        unsafe {
            WaitForSingleObject(self.process.0, 5000);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_follows_the_crt_rules() {
        assert_eq!(quote_arg("simple"), "simple");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg(r"C:\Program Files\x"), r#""C:\Program Files\x""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        // trailing backslashes are doubled before the closing quote
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(r"C:\nospace\"), r"C:\nospace\");
        assert_eq!(
            command_line("powershell.exe", &["-NoProfile".into(), "-File".into(), r"C:\a b\s.ps1".into()]),
            r#"powershell.exe -NoProfile -File "C:\a b\s.ps1""#
        );
    }

    fn block(vars: &[&str]) -> Vec<u16> {
        let mut v = Vec::new();
        for s in vars {
            v.extend(s.encode_utf16());
            v.push(0);
        }
        v.push(0);
        v
    }

    #[test]
    fn env_block_merge_overrides_case_insensitively_and_sorts() {
        let base = block(&["=C:=C:\\work", "Path=C:\\Windows", "TEMP=C:\\Users\\u\\Temp", "ALPHA=1"]);
        let mut o = BTreeMap::new();
        o.insert("PATH".to_string(), "C:\\Windows;C:\\tools".to_string());
        o.insert("DOTNET_ROLL_FORWARD".to_string(), "Major".to_string());
        let out = merge_env_block(&base, &o);
        assert_eq!(out[out.len() - 2..], [0, 0]);
        let entries: Vec<String> = out.split(|&c| c == 0).take_while(|e| !e.is_empty()).map(String::from_utf16_lossy).collect();
        assert_eq!(
            entries,
            vec!["=C:=C:\\work", "ALPHA=1", "DOTNET_ROLL_FORWARD=Major", "PATH=C:\\Windows;C:\\tools", "TEMP=C:\\Users\\u\\Temp"]
        );
    }

    #[test]
    fn empty_block_still_ends_with_two_nuls() {
        let out = merge_env_block(&[0, 0], &BTreeMap::new());
        assert_eq!(out, vec![0, 0]);
    }
}
