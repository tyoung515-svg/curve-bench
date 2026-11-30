//! Access control for the named pipe and the data folder.
//!
//! * The pipe allows SYSTEM, Administrators and the user who ran the installer (SID in `owner.sid`). Nobody else.
//! * The data folder (`%ProgramData%\CurveBench`) allows SYSTEM and Administrators only, so a standard user cannot edit
//!   the recipe approvals, the stats or the owner file.
//!
//! The SDDL builders are plain string functions and are unit tested everywhere; applying them needs the Windows API.

/// A SID string like `S-1-5-21-1-2-3-1001`. Checked before it is put into SDDL text so a tampered `owner.sid` cannot inject ACEs.
pub fn valid_sid(s: &str) -> bool {
    let rest = match s.strip_prefix("S-1-") {
        Some(r) => r,
        None => return false,
    };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() >= 2 && parts.len() <= 15 && parts.iter().all(|p| !p.is_empty() && p.len() <= 12 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// SDDL for the pipe: protected DACL, SYSTEM and Administrators full control, the owner generic read/write.
/// The owner does not get full control: there is no reason for a user token to be able to change the pipe's security.
pub fn pipe_sddl(owner_sid: Option<&str>) -> Result<String, String> {
    let mut s = String::from("D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    if let Some(sid) = owner_sid {
        if !valid_sid(sid) {
            return Err(format!("not a valid SID: {sid:?}"));
        }
        s.push_str(&format!("(A;;GRGW;;;{sid})"));
    }
    Ok(s)
}

/// SDDL for the data folder: protected, inherited by children, SYSTEM and Administrators full control only.
/// `extra_full_access` exists for tests, which must be able to delete their temp folder.
pub fn data_dir_sddl(extra_full_access: Option<&str>) -> Result<String, String> {
    let mut s = String::from("D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;BA)");
    if let Some(sid) = extra_full_access {
        if !valid_sid(sid) {
            return Err(format!("not a valid SID: {sid:?}"));
        }
        s.push_str(&format!("(A;OICI;GA;;;{sid})"));
    }
    Ok(s)
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SE_KERNEL_OBJECT as SE_KERNEL_OBJECT_ID,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// SECURITY_ATTRIBUTES built from SDDL text; frees the descriptor on drop.
    pub struct SecurityAttrs {
        sa: SECURITY_ATTRIBUTES,
        sd: *mut c_void,
    }

    // SAFETY: the descriptor is immutable, owned by this struct and only freed in Drop.
    unsafe impl Send for SecurityAttrs {}
    unsafe impl Sync for SecurityAttrs {}

    impl SecurityAttrs {
        pub fn from_sddl(sddl: &str) -> io::Result<SecurityAttrs> {
            let w = wide(sddl);
            let mut sd: *mut c_void = std::ptr::null_mut();
            // SAFETY: `w` is NUL terminated; `sd` receives a LocalAlloc'ed descriptor that we free in Drop.
            let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(w.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(SecurityAttrs { sa: SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 }, sd })
        }

        /// Pointer for `ServerOptions::create_with_security_attributes_raw`. Valid while `self` lives.
        pub fn as_ptr(&self) -> *mut c_void {
            &self.sa as *const SECURITY_ATTRIBUTES as *mut c_void
        }
    }

    impl Drop for SecurityAttrs {
        fn drop(&mut self) {
            if !self.sd.is_null() {
                // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW with LocalAlloc.
                unsafe { LocalFree(self.sd) };
            }
        }
    }

    /// The SID string of the user this process runs as.
    pub fn current_user_sid() -> io::Result<String> {
        // SAFETY: standard token query; buffers are sized by the first call, `u64` storage keeps TOKEN_USER aligned.
        unsafe {
            let mut tok: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len: u32 = 0;
            GetTokenInformation(tok, TokenUser, std::ptr::null_mut(), 0, &mut len);
            if len == 0 {
                let e = io::Error::last_os_error();
                CloseHandle(tok);
                return Err(e);
            }
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            if GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut c_void, len, &mut len) == 0 {
                let e = io::Error::last_os_error();
                CloseHandle(tok);
                return Err(e);
            }
            CloseHandle(tok);
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut pstr: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut pstr) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut n = 0usize;
            while *pstr.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(pstr, n));
            LocalFree(pstr as *mut c_void);
            Ok(s)
        }
    }

    /// Replace the folder's DACL with `data_dir_sddl`: protected (no inheritance from the parent), SYSTEM and Administrators only.
    pub fn secure_dir(path: &Path, extra_full_access: Option<&str>) -> io::Result<()> {
        let sddl = super::data_dir_sddl(extra_full_access).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let attrs = SecurityAttrs::from_sddl(&sddl)?;
        // SAFETY: `attrs.sd` is a valid self-relative descriptor; the DACL pointer it yields stays valid while `attrs` lives.
        unsafe {
            let mut present = 0i32;
            let mut defaulted = 0i32;
            let mut dacl: *mut windows_sys::Win32::Security::ACL = std::ptr::null_mut();
            if GetSecurityDescriptorDacl(attrs.sd, &mut present, &mut dacl, &mut defaulted) == 0 || present == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut name = wide(&path.to_string_lossy());
            let rc = SetNamedSecurityInfoW(
                name.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            );
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
        }
        Ok(())
    }

    /// The DACL of an open handle as SDDL text (used by tests to prove the live pipe really carries our ACL).
    /// # Safety
    /// `h` must be a valid open handle for the duration of the call.
    pub unsafe fn dacl_sddl_of_handle(h: HANDLE) -> io::Result<String> {
        use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo};
        // SAFETY: GetSecurityInfo returns a LocalAlloc'ed descriptor that we free; the string is read up to its NUL.
        unsafe {
            let mut sd: *mut c_void = std::ptr::null_mut();
            let rc = GetSecurityInfo(h, SE_KERNEL_OBJECT_ID, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd);
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let mut pstr: *mut u16 = std::ptr::null_mut();
            let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut pstr, std::ptr::null_mut());
            if ok == 0 {
                let e = io::Error::last_os_error();
                LocalFree(sd);
                return Err(e);
            }
            let mut n = 0usize;
            while *pstr.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(pstr, n));
            LocalFree(pstr as *mut c_void);
            LocalFree(sd);
            Ok(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_validation() {
        for ok in ["S-1-5-18", "S-1-5-32-544", "S-1-5-21-1-2-3-512", "S-1-5-21-1-2-3-1001"] {
            assert!(valid_sid(ok), "{ok}");
        }
        for bad in ["", "S-1", "S-1-", "S-2-5-18", "S-1-5-18)(A;;GA;;;WD", "S-1-5-x", "S-1-5--18", "s-1-5-18", " S-1-5-18", "S-1-5-18\n", "WD", "S-1-5-1234567890123-1"] {
            assert!(!valid_sid(bad), "{bad:?}");
        }
    }

    #[test]
    fn pipe_acl_is_system_admins_and_owner_only() {
        let s = pipe_sddl(Some("S-1-5-21-1-2-3-1001")).unwrap();
        assert_eq!(s, "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;S-1-5-21-1-2-3-1001)");
        // protected DACL, no deny entries, nobody else: not Everyone (WD), not Users (BU), not Authenticated Users (AU), not Interactive (IU), not Anonymous (AN)
        for forbidden in ["WD", "BU", "AU", "IU", "AN", "NU", "D;;"] {
            assert!(!s.contains(&format!(";;;{forbidden})")), "{forbidden}");
        }
        assert!(s.starts_with("D:P("));
    }

    #[test]
    fn pipe_acl_without_owner_is_system_and_admins() {
        assert_eq!(pipe_sddl(None).unwrap(), "D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    }

    #[test]
    fn sddl_injection_via_owner_sid_is_refused() {
        assert!(pipe_sddl(Some("S-1-5-18)(A;;GA;;;WD")).is_err());
        assert!(data_dir_sddl(Some("S-1-5-18)(A;;GA;;;WD")).is_err());
    }

    #[test]
    fn data_dir_acl_is_admins_only() {
        let s = data_dir_sddl(None).unwrap();
        assert_eq!(s, "D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;BA)");
        assert!(!s.contains("BU") && !s.contains("WD") && !s.contains("AU"));
    }

    #[cfg(windows)]
    #[test]
    fn current_user_sid_is_a_valid_sid() {
        let sid = current_user_sid().unwrap();
        assert!(valid_sid(&sid), "{sid}");
    }

    #[cfg(windows)]
    #[test]
    fn security_attrs_accept_our_sddl() {
        let sid = current_user_sid().unwrap();
        let _ = SecurityAttrs::from_sddl(&pipe_sddl(Some(&sid)).unwrap()).unwrap();
        assert!(SecurityAttrs::from_sddl("not sddl").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn secure_dir_applies_the_acl_to_a_temp_folder() {
        // Applied to a fresh temp folder under the user's own temp, with the user kept in so the test can clean up.
        let sid = current_user_sid().unwrap();
        let dir = tempfile::tempdir().unwrap();
        secure_dir(dir.path(), Some(&sid)).unwrap();
        // still usable by us
        std::fs::write(dir.path().join("x"), b"1").unwrap();
    }
}
