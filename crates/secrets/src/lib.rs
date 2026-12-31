//! Prestissimo's secrets at rest: the Apple Music user token (`user-token.txt`), the claude.ai
//! relay's `relay.json` (and `relay-setup.json` while a setup is unfinished) and each plugin's
//! `secrets.json`. Every one of them is read and written here, and nowhere else.
//!
//! A secret file holds the secret encrypted to the user with Windows' data protection (DPAPI:
//! `CryptProtectData` with the current user's key, never a prompt), so a copy of the file is of
//! no use to another Windows account or on another PC. It is written to a new file that only the
//! user's account can open from the moment it exists ([`owner_only`]), flushed, then renamed over
//! the old one, so it is never left half written.
//!
//! A plain file from an earlier release (the secret as it is) is still read. When only the user's
//! account can open it, it is rewritten encrypted as it is read, so nobody has to sign in again.
//! One that other accounts can open is read but left as it is, since its secret may have been seen
//! already: the program that reads it says so where it can, and saving a new secret replaces it.
//!
//! The file is DPAPI's own blob with nothing added, so PowerShell reads one with
//! `[System.Security.Cryptography.ProtectedData]::Unprotect($bytes, $entropy, 'CurrentUser')`, where
//! `$entropy` holds [`ENTROPY`]'s bytes.
//!
//! No secret is ever logged, and neither a Debug form nor an error shows one.

mod dpapi;
pub mod owner_only;

pub use dpapi::{decrypt, encrypt, ENTROPY};

use std::fmt;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// The 20 bytes every DPAPI blob starts with: version 1, then the provider's GUID
/// {df9d8cd0-1501-11d1-8c7a-00c04fc297eb}. A plain token or JSON file never starts with them.
pub const HEADER: [u8; 20] = [
    0x01, 0x00, 0x00, 0x00, 0xd0, 0x8c, 0x9d, 0xdf, 0x01, 0x15, 0xd1, 0x11, 0x8c, 0x7a, 0x00, 0xc0, 0x4f, 0xc2, 0x97, 0xeb,
];

/// Whether `bytes` are an encrypted secret (rather than a plain file from an earlier release).
pub fn is_encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(&HEADER)
}

/// A secret in memory: its Debug form shows only its length, and its bytes are overwritten when
/// it goes away.
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The secret as text, or None when it is not UTF-8 (its bytes are overwritten then too).
    pub fn into_string(mut self) -> Option<String> {
        match String::from_utf8(std::mem::take(&mut self.0)) {
            Ok(text) => Some(text),
            Err(e) => {
                zero(&mut e.into_bytes());
                None
            }
        }
    }
}

impl From<Vec<u8>> for SecretBytes {
    /// Takes `bytes` over, to be overwritten when they go away.
    fn from(bytes: Vec<u8>) -> SecretBytes {
        SecretBytes(bytes)
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        zero(&mut self.0);
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretBytes({} bytes)", self.0.len())
    }
}

/// Overwrites `bytes` in a way the compiler does not leave out.
fn zero(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: a valid, aligned byte of a live slice.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

/// Why a secret file could not be read. Neither form ever holds the secret.
#[derive(Debug)]
pub enum Error {
    /// The file is encrypted, but not for this Windows account on this PC: another account, or
    /// this account on another PC, encrypted it (or it is damaged). Only a new secret helps.
    NotThisAccount(PathBuf),
    /// The file could not be read.
    Io(PathBuf, io::Error),
}

impl Error {
    /// Whether this account can never read the file (see [`Error::NotThisAccount`]).
    pub fn is_not_this_account(&self) -> bool {
        matches!(self, Error::NotThisAccount(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotThisAccount(path) => write!(
                f,
                "{} was encrypted by another Windows account or on another PC, so this account cannot read it",
                path.display()
            ),
            Error::Io(path, e) => write!(f, "could not read {}: {e}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::NotThisAccount(_) => None,
            Error::Io(_, e) => Some(e),
        }
    }
}

/// Encrypting and decrypting: DPAPI, or a stand-in in this crate's own tests.
trait Cipher {
    fn encrypt(&self, secret: &[u8]) -> io::Result<Vec<u8>>;
    fn decrypt(&self, blob: &[u8]) -> io::Result<SecretBytes>;
}

struct Dpapi;

impl Cipher for Dpapi {
    fn encrypt(&self, secret: &[u8]) -> io::Result<Vec<u8>> {
        dpapi::encrypt(secret)
    }

    fn decrypt(&self, blob: &[u8]) -> io::Result<SecretBytes> {
        dpapi::decrypt(blob)
    }
}

/// The secret in the file at `path`, decrypted; None when there is no file. A plain file from an
/// earlier release is read as it is, and rewritten encrypted when only this account can open it
/// (should that fail, it is tried again at the next read). A file this account cannot decrypt is
/// [`Error::NotThisAccount`].
pub fn read(path: &Path) -> Result<Option<SecretBytes>, Error> {
    read_with(path, &Dpapi)
}

/// Saves `secret` at `path`, encrypted to the current user, in a file only this account can
/// open: a new file beside it (from its creation on), flushed, then renamed over the old one. The
/// folder is made when it is missing.
pub fn write(path: &Path, secret: &[u8]) -> io::Result<()> {
    write_with(path, secret, &Dpapi)
}

/// Whether the file at `path` is encrypted (rather than a plain file from an earlier release).
/// Only its first bytes are read.
pub fn is_encrypted_file(path: &Path) -> io::Result<bool> {
    let mut head = Vec::with_capacity(HEADER.len());
    fs::File::open(path)?.take(HEADER.len() as u64).read_to_end(&mut head)?;
    Ok(is_encrypted(&head))
}

fn read_with(path: &Path, cipher: &dyn Cipher) -> Result<Option<SecretBytes>, Error> {
    let bytes = match fs::read(path) {
        Ok(bytes) => SecretBytes(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Io(path.to_path_buf(), e)),
    };
    if is_encrypted(bytes.as_bytes()) {
        return match cipher.decrypt(bytes.as_bytes()) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => Err(Error::Io(path.to_path_buf(), e)),
            Err(_) => Err(Error::NotThisAccount(path.to_path_buf())),
        };
    }
    if owner_only::is_owner_only(path).unwrap_or(false) {
        // Best effort: the secret is read either way.
        let _ = cipher.encrypt(bytes.as_bytes()).and_then(|blob| replace(path, &blob, Some(bytes.as_bytes())));
    }
    Ok(Some(bytes))
}

fn write_with(path: &Path, secret: &[u8], cipher: &dyn Cipher) -> io::Result<()> {
    let blob = cipher.encrypt(secret)?;
    replace(path, &blob, None)
}

/// A not-yet-existing name next to `path` for a file that is about to replace it.
fn temp_sibling(path: &Path) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{}-{}.prestissimo-tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// Puts `bytes` at `path`: a new owner-only file beside it, flushed, renamed over it. With
/// `only_if`, only while `path` still holds exactly those bytes, so a plain file rewritten
/// encrypted never replaces a secret another program saved in the meantime.
fn replace(path: &Path, bytes: &[u8], only_if: Option<&[u8]>) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} has no folder", path.display())))?;
    fs::create_dir_all(dir)?;
    let tmp = temp_sibling(path);
    let written = (|| -> io::Result<()> {
        let mut f = owner_only::create_new(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Some(before) = only_if {
            if SecretBytes(fs::read(path)?).as_bytes() != before {
                return Err(io::Error::other(format!("{} changed while it was being encrypted", path.display())));
            }
        }
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"made-up-secret-9f8e7d";

    /// Encryption for one account, `account`, standing in for DPAPI where the tests run: HEADER,
    /// the account, then the bytes turned over. Another account's blob does not decrypt.
    struct StandIn {
        account: u8,
    }

    impl Cipher for StandIn {
        fn encrypt(&self, secret: &[u8]) -> io::Result<Vec<u8>> {
            Ok(HEADER.iter().copied().chain([self.account]).chain(secret.iter().map(|b| b ^ 0xa5)).collect())
        }

        fn decrypt(&self, blob: &[u8]) -> io::Result<SecretBytes> {
            match blob.strip_prefix(&HEADER) {
                Some([account, rest @ ..]) if *account == self.account => Ok(SecretBytes(rest.iter().map(|b| b ^ 0xa5).collect())),
                _ => Err(io::Error::other("not this account's key")),
            }
        }
    }

    const ME: StandIn = StandIn { account: 1 };
    const SOMEONE_ELSE: StandIn = StandIn { account: 2 };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("prestissimo-secrets-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn holds(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// A plain file as an earlier release wrote it: only this account can open it.
    fn plain_owner_only(path: &Path, bytes: &[u8]) {
        let mut f = owner_only::create_new(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn a_secret_round_trips_and_is_never_on_disk_as_it_is() {
        let dir = TempDir::new("round-trip");
        let path = dir.0.join("deeper").join("secrets.json");
        write_with(&path, SECRET, &ME).unwrap();
        let on_disk = fs::read(&path).unwrap();
        assert!(is_encrypted(&on_disk) && is_encrypted_file(&path).unwrap());
        assert!(!holds(&on_disk, SECRET), "the file does not hold the secret as it is");
        assert!(owner_only::is_owner_only(&path).unwrap());
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        // Replaced: the new one, still owner-only, and nothing left beside it.
        write_with(&path, b"another-made-up-secret", &ME).unwrap();
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), b"another-made-up-secret");
        assert!(owner_only::is_owner_only(&path).unwrap());
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        // No file: no secret, and nothing is made.
        assert!(read_with(&dir.0.join("missing.txt"), &ME).unwrap().is_none());
        assert!(!dir.0.join("missing.txt").exists());
    }

    #[test]
    fn a_plain_file_only_this_account_can_open_is_encrypted_as_it_is_read() {
        let dir = TempDir::new("migrate");
        let path = dir.0.join("user-token.txt");
        plain_owner_only(&path, SECRET);
        assert!(!is_encrypted_file(&path).unwrap());
        // Read as it was: nothing lost, no new sign-in.
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        let on_disk = fs::read(&path).unwrap();
        assert!(is_encrypted(&on_disk), "rewritten encrypted");
        assert!(!holds(&on_disk, SECRET));
        assert!(owner_only::is_owner_only(&path).unwrap(), "and still only this account can open it");
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        assert_eq!(dir.names(), ["user-token.txt"], "nothing left beside it");
    }

    #[test]
    fn a_plain_file_other_accounts_can_open_is_read_and_left_as_it_is() {
        let dir = TempDir::new("shared");
        let path = dir.0.join("relay.json");
        fs::write(&path, SECRET).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert!(!owner_only::is_owner_only(&path).unwrap());
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        assert_eq!(fs::read(&path).unwrap(), SECRET, "its secret may have been seen: a new one replaces it, not this");
    }

    #[test]
    fn a_file_another_account_encrypted_is_refused_with_a_plain_message() {
        let dir = TempDir::new("other-account");
        let path = dir.0.join("user-token.txt");
        write_with(&path, SECRET, &SOMEONE_ELSE).unwrap();
        let before = fs::read(&path).unwrap();
        let e = read_with(&path, &ME).unwrap_err();
        assert!(e.is_not_this_account(), "{e:?}");
        let said = e.to_string();
        assert_eq!(said, format!("{} was encrypted by another Windows account or on another PC, so this account cannot read it", path.display()));
        assert!(!holds(said.as_bytes(), SECRET) && !holds(format!("{e:?}").as_bytes(), SECRET));
        assert_eq!(fs::read(&path).unwrap(), before, "left as it is");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_naming_it() {
        let dir = TempDir::new("unreadable");
        let path = dir.0.join("secrets.json");
        fs::create_dir_all(&path).unwrap();
        let e = read_with(&path, &ME).unwrap_err();
        assert!(!e.is_not_this_account() && e.to_string().starts_with(&format!("could not read {}", path.display())), "{e}");
        // Saving over a folder fails, and leaves no temporary file behind.
        assert!(write_with(&path, SECRET, &ME).is_err());
        assert_eq!(dir.names(), ["secrets.json"]);
    }

    #[test]
    fn a_secret_saved_while_a_plain_one_was_being_encrypted_is_kept() {
        let dir = TempDir::new("meanwhile");
        let path = dir.0.join("user-token.txt");
        // The plain token was read; then a sign-in saved a new one before the rewrite.
        write_with(&path, b"the-new-sign-in", &ME).unwrap();
        let blob = ME.encrypt(SECRET).unwrap();
        assert!(replace(&path, &blob, Some(SECRET)).is_err());
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), b"the-new-sign-in");
        assert_eq!(dir.names(), ["user-token.txt"]);
    }

    #[test]
    fn nothing_shows_a_secret() {
        let secret = SecretBytes(SECRET.to_vec());
        assert_eq!(format!("{secret:?}"), format!("SecretBytes({} bytes)", SECRET.len()));
        assert_eq!(secret.into_string().as_deref(), std::str::from_utf8(SECRET).ok());
        assert_eq!(SecretBytes(vec![0xff, 0xfe]).into_string(), None);
        let e = Error::Io(PathBuf::from("x"), io::Error::other("denied"));
        assert_eq!(e.to_string(), "could not read x: denied");
    }

    /// The real thing, on Windows: DPAPI with this account's key.
    #[cfg(windows)]
    mod dpapi_files {
        use super::*;

        #[test]
        fn a_secret_saved_here_reads_back_here_and_its_file_is_encrypted_and_owner_only() {
            let dir = TempDir::new("dpapi-round-trip");
            let path = dir.0.join("secrets.json");
            write(&path, SECRET).unwrap();
            let on_disk = fs::read(&path).unwrap();
            assert!(is_encrypted(&on_disk) && !holds(&on_disk, SECRET));
            assert!(owner_only::is_owner_only(&path).unwrap());
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
            assert_eq!(decrypt(&on_disk).unwrap().as_bytes(), SECRET, "the file is DPAPI's blob with nothing added");
        }

        #[test]
        fn a_plain_file_from_an_earlier_release_is_encrypted_as_it_is_read() {
            let dir = TempDir::new("dpapi-migrate");
            let path = dir.0.join("user-token.txt");
            plain_owner_only(&path, SECRET);
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
            assert!(is_encrypted_file(&path).unwrap());
            assert!(!holds(&fs::read(&path).unwrap(), SECRET));
            assert!(owner_only::is_owner_only(&path).unwrap());
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
            assert_eq!(dir.names(), ["user-token.txt"]);
        }

        #[test]
        fn a_file_another_account_encrypted_is_refused() {
            // A blob names the master key that encrypted it (16 bytes from byte 24). Another
            // account's or another PC's key is one this account does not have: a GUID of no key
            // here stands in for it.
            let dir = TempDir::new("dpapi-other-account");
            let path = dir.0.join("user-token.txt");
            let mut blob = encrypt(SECRET).unwrap();
            for b in &mut blob[24..40] {
                *b ^= 0x5a;
            }
            fs::write(&path, &blob).unwrap();
            let e = read(&path).unwrap_err();
            assert!(e.is_not_this_account(), "{e:?}");
            assert!(e.to_string().contains("another Windows account or on another PC"), "{e}");
            assert_eq!(fs::read(&path).unwrap(), blob, "left as it is");
        }
    }
}
