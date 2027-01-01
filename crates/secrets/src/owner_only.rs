//! Files only the current user can open: the access list names the current user, full control,
//! and nobody else, with nothing inherited from the folder, from the moment the file exists.
//! Every secret file is made this way, and the player (with the claude.ai relay inside it) and
//! `prestissimo connect` check files with the same rule.

/// Whether an SDDL access list (`D:` part) lets exactly one account do everything, with nothing
/// inherited, and `is_me` says that account is the current user. Windows writes some accounts as
/// an alias instead of a SID (`LA` for the built-in Administrator), so `is_me` gets the trustee
/// as written.
pub fn owner_only(sddl: &str, is_me: &dyn Fn(&str) -> bool) -> bool {
    let Some(rest) = sddl.strip_prefix("D:") else { return false };
    let (flags, aces) = rest.split_at(rest.find('(').unwrap_or(rest.len()));
    let Some(trustee) = aces.strip_prefix("(A;;FA;;;").and_then(|a| a.strip_suffix(')')) else { return false };
    flags.contains('P') && !trustee.is_empty() && !trustee.contains(['(', ')', ';']) && is_me(trustee)
}

#[cfg(windows)]
pub use windows_impl::*;

#[cfg(windows)]
mod windows_impl {
    use std::ffi::{c_void, OsStr};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;

    type Handle = *mut c_void;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const SecurityAttributes,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
        fn GetTokenInformation(token: Handle, class: u32, info: *mut c_void, length: u32, returned: *mut u32) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
        fn ConvertStringSidToSidW(text: *const u16, sid: *mut *mut c_void) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor: *mut c_void,
            revision: u32,
            info: u32,
            text: *mut *mut u16,
            length: *mut u32,
        ) -> i32;
        fn GetFileSecurityW(name: *const u16, info: u32, descriptor: *mut c_void, length: u32, needed: *mut u32) -> i32;
    }

    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_NEW: u32 = 1;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x4;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    /// Copies a LocalAlloc'd, NUL-terminated UTF-16 string and frees it.
    ///
    /// # Safety
    /// `p` is such a string, owned by the caller.
    unsafe fn take_wide(p: *mut u16) -> String {
        // SAFETY: the caller hands over a valid NUL-terminated string it owns.
        unsafe {
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            LocalFree(p.cast());
            s
        }
    }

    /// The current user's SID as text (S-1-5-21-...).
    pub fn user_sid() -> io::Result<String> {
        // SAFETY: out pointers to locals; the token handle and the SID string are released here.
        unsafe {
            let mut token: Handle = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut needed = 0u32;
            GetTokenInformation(token, TOKEN_USER, std::ptr::null_mut(), 0, &mut needed);
            // u64 cells: TOKEN_USER holds pointers and must be aligned for them.
            let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(4)];
            let ok = GetTokenInformation(token, TOKEN_USER, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed);
            let err = io::Error::last_os_error();
            CloseHandle(token);
            if ok == 0 {
                return Err(err);
            }
            // TOKEN_USER starts with SID_AND_ATTRIBUTES, whose first field is the SID pointer.
            let sid = *(buf.as_ptr() as *const *mut c_void);
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(take_wide(text))
        }
    }

    /// The access list of a secret file: the current user, full control, and nobody else;
    /// nothing inherited from the folder (P).
    pub fn owner_only_sddl() -> io::Result<String> {
        Ok(format!("D:P(A;;FA;;;{})", user_sid()?))
    }

    /// Creates a new file (an error if it exists) with the access list `sddl` from the moment it
    /// exists.
    pub fn create_with_sddl(path: &Path, sddl: &str) -> io::Result<File> {
        let sddl = wide(OsStr::new(sddl));
        let name = wide(path.as_os_str());
        // SAFETY: NUL-terminated strings and a descriptor that outlive the calls; the descriptor
        // is freed here and the handle is owned by the returned File.
        unsafe {
            let mut sd: *mut c_void = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
                return Err(io::Error::last_os_error());
            }
            let sa = SecurityAttributes { length: std::mem::size_of::<SecurityAttributes>() as u32, descriptor: sd, inherit: 0 };
            let h = CreateFileW(name.as_ptr(), GENERIC_WRITE, 0, &sa, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
            let err = io::Error::last_os_error();
            LocalFree(sd);
            if h as isize == -1 {
                return Err(err);
            }
            Ok(File::from_raw_handle(h))
        }
    }

    /// Creates a new file (an error if it exists) that only the current user can open, from the
    /// moment it exists.
    pub fn create_new(path: &Path) -> io::Result<File> {
        create_with_sddl(path, &owner_only_sddl()?)
    }

    /// A file's access list as SDDL, for example `D:P(A;;FA;;;S-1-5-21-...)`.
    pub fn dacl_sddl(path: &Path) -> io::Result<String> {
        let name = wide(path.as_os_str());
        // SAFETY: out pointers to locals and a buffer of the size asked for; the string is freed.
        unsafe {
            let mut needed = 0u32;
            GetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
            if GetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSecurityDescriptorToStringSecurityDescriptorW(
                buf.as_mut_ptr().cast(),
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(take_wide(text))
        }
    }

    /// A SID written in SDDL, as S-1-... text or as an alias such as `SY` or `LA` (the built-in
    /// Administrator), in S-1-... form.
    pub fn canonical_sid(text: &str) -> io::Result<String> {
        let name = wide(OsStr::new(text));
        // SAFETY: a NUL-terminated string and out pointers to locals; both allocations are freed.
        unsafe {
            let mut sid: *mut c_void = std::ptr::null_mut();
            if ConvertStringSidToSidW(name.as_ptr(), &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut out: *mut u16 = std::ptr::null_mut();
            let ok = ConvertSidToStringSidW(sid, &mut out);
            let err = io::Error::last_os_error();
            LocalFree(sid);
            if ok == 0 {
                return Err(err);
            }
            Ok(take_wide(out))
        }
    }

    /// Whether an SDDL trustee (a SID or an alias) is the account `me` (S-1-... text).
    pub fn is_sid(trustee: &str, me: &str) -> bool {
        trustee == me || canonical_sid(trustee).is_ok_and(|s| s == me)
    }

    /// Whether only the current user can open the file.
    pub fn is_owner_only(path: &Path) -> io::Result<bool> {
        let me = user_sid()?;
        Ok(super::owner_only(&dacl_sddl(path)?, &|trustee| is_sid(trustee, &me)))
    }
}

#[cfg(unix)]
pub use unix_impl::*;

/// Mode 0600 stands in for the access list where tests run off Windows.
#[cfg(unix)]
mod unix_impl {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    /// The user's name, where Windows would give the SID.
    pub fn user_sid() -> io::Result<String> {
        Ok(std::env::var("USER").unwrap_or_else(|_| "user".into()))
    }

    pub fn create_new(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
    }

    pub fn is_owner_only(path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_protected_single_full_control_entry_for_me_counts() {
        let me = |t: &str| t == "S-1-5-21-1-2-3-1001";
        assert!(owner_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1001)", &me));
        assert!(owner_only("D:PAI(A;;FA;;;S-1-5-21-1-2-3-1001)", &me));
        assert!(!owner_only("D:(A;;FA;;;S-1-5-21-1-2-3-1001)", &me), "inherited entries may follow");
        assert!(!owner_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1001)(A;;FR;;;WD)", &me), "Everyone can read");
        assert!(!owner_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1001)(A;;FA;;;SY)", &me), "a second account");
        assert!(!owner_only("D:P(A;;FA;;;SY)(A;;FA;;;S-1-5-21-1-2-3-1001)", &me));
        assert!(!owner_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1002)", &me), "someone else");
        assert!(!owner_only("D:P(A;;FR;;;S-1-5-21-1-2-3-1001)", &me), "not full control");
        assert!(!owner_only("D:NO_ACCESS_CONTROL", &me));
        assert!(!owner_only("D:P", &me));
        assert!(!owner_only("", &me));
        assert!(owner_only("D:P(A;;FA;;;LA)", &|t| t == "LA"), "an alias is handed to is_me as written");
    }

    #[test]
    fn a_new_file_is_owner_only_and_an_ordinary_one_is_not() {
        let dir = std::env::temp_dir().join(format!("prestissimo-secrets-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mine = dir.join("mine.json");
        drop(create_new(&mine).unwrap());
        assert!(is_owner_only(&mine).unwrap());
        assert!(create_new(&mine).is_err(), "an existing file is never opened again");
        let plain = dir.join("plain.json");
        std::fs::write(&plain, "{}").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&plain, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert!(!is_owner_only(&plain).unwrap(), "a plain file takes its folder's access list");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_shared_access_list_is_told_from_an_owner_only_one() {
        let dir = std::env::temp_dir().join(format!("prestissimo-secrets-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = dir.join("shared.json");
        drop(create_with_sddl(&shared, &format!("D:P(A;;FA;;;{})(A;;FR;;;BU)", user_sid().unwrap())).unwrap());
        assert!(!is_owner_only(&shared).unwrap(), "Users can read it");
        let me = user_sid().unwrap();
        assert!(me.starts_with("S-1-"), "{me}");
        assert_eq!(canonical_sid("SY").unwrap(), "S-1-5-18");
        assert!(is_sid(&me, &me) && !is_sid("not a SID", &me));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
