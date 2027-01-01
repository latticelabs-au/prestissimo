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
//! A plain file from an earlier release (the secret as it is) is still read, and rewritten
//! encrypted as it is read, whoever could open it, so nobody has to sign in again and no secret
//! stays in plain text. When other accounts could open that plain file, its secret may have been
//! seen already: that is written down first, in a note beside it (`<name>.exposed`), which
//! [`may_have_been_seen`] reads, so the program that uses the secret can act on it (the claude.ai
//! relay in the player refuses such a relay.json until `prestissimo connect claude-web` makes new
//! secrets). Saving a new
//! secret removes the note, before the new file takes the old one's place: a save that fails leaves
//! the old secret and its note as they were, and one that is reported saved has no note beside it.
//!
//! A plain file is replaced only while it still holds what was read, checked just before the
//! rename: a secret saved meanwhile by this program is never replaced (its writes take turns), and
//! one saved by another program is replaced only if it lands in the instant between that check and
//! the rename.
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
use std::sync::{Mutex, MutexGuard};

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

/// Why a secret file could not be read. No form ever holds the secret.
#[derive(Debug)]
pub enum Error {
    /// The file is encrypted, but not for this Windows account on this PC: another account, or
    /// this account on another PC, encrypted it (or it is damaged). Only a new secret helps.
    NotThisAccount(PathBuf),
    /// The file is there, but this account cannot read it, and that does not pass by itself: it
    /// may not open it (a profile moved or restored with another account's access lists, say), or
    /// something that is not a file is in its place. Only a new secret, saved over it, helps.
    Unreadable(PathBuf, io::Error),
    /// The file could not be read just now (another program holding it without sharing it, the
    /// disk not ready, the system short of memory), or not decrypted just now (Windows' data
    /// protection failing for a moment: no memory, its service not answering, a profile not loaded
    /// yet at sign-in). Reading it again may work.
    Io(PathBuf, io::Error),
}

impl Error {
    /// Whether this account can never read the file (see [`Error::NotThisAccount`]).
    pub fn is_not_this_account(&self) -> bool {
        matches!(self, Error::NotThisAccount(_))
    }

    /// Whether reading the file again may work ([`Error::Io`]). When not, only a new secret helps:
    /// the file was encrypted for another account, or this account cannot read it.
    pub fn may_pass(&self) -> bool {
        matches!(self, Error::Io(..))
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
            Error::Unreadable(path, e) | Error::Io(path, e) => write!(f, "could not read {}: {e}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::NotThisAccount(_) => None,
            Error::Unreadable(_, e) | Error::Io(_, e) => Some(e),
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
/// earlier release is read as it is, and rewritten encrypted, whoever could open it (should that
/// fail, it is tried again at the next read); when other accounts could open it, the note
/// [`may_have_been_seen`] reads is written first. A file this account cannot decrypt is
/// [`Error::NotThisAccount`], one it cannot read for good [`Error::Unreadable`], and one it cannot
/// read or decrypt just now [`Error::Io`].
pub fn read(path: &Path) -> Result<Option<SecretBytes>, Error> {
    read_with(path, &Dpapi)
}

/// Saves `secret` at `path`, encrypted to the current user, in a file only this account can
/// open: a new file beside it (from its creation on), flushed, then renamed over the old one. The
/// folder is made when it is missing. A new secret has been seen by nobody: the note beside an
/// earlier one that may have been is removed just before the rename, and put back should the
/// rename fail. An Err means nothing was saved: the old secret, and its note, are as they were.
pub fn write(path: &Path, secret: &[u8]) -> io::Result<()> {
    write_with(path, secret, &Dpapi)
}

/// Encrypts the file at `path` when it is a plain one from an earlier release, as [`read`] does,
/// for a secret nothing else reads at a start (a plugin turned off, say). An encrypted file is
/// left as it is after its first bytes are read: nothing is decrypted. No file is nothing to do.
pub fn encrypt_if_plain(path: &Path) -> Result<(), Error> {
    encrypt_if_plain_with(path, &Dpapi)
}

/// Whether the secret at `path` may have been seen by other accounts: it was kept in plain text
/// that they could open (see [`read`]), and no new secret has been saved since.
pub fn may_have_been_seen(path: &Path) -> bool {
    fs::symlink_metadata(seen_note(path)).is_ok()
}

/// Deletes the secret file at `path`, then the note beside it, if any. Whether there was a file;
/// an Err means it is still there. A note that cannot go now is left: beside no file it says
/// nothing, and the next [`write`] removes it before its secret is in place.
pub fn remove(path: &Path) -> io::Result<bool> {
    let _turn = turn();
    let had = match fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    let _ = forget_seen(path);
    Ok(had)
}

/// Whether the file at `path` is encrypted (rather than a plain file from an earlier release).
/// Only its first bytes are read.
pub fn is_encrypted_file(path: &Path) -> io::Result<bool> {
    let mut head = Vec::with_capacity(HEADER.len());
    fs::File::open(path)?.take(HEADER.len() as u64).read_to_end(&mut head)?;
    Ok(is_encrypted(&head))
}

/// What Windows' data protection answers for a blob this account cannot decrypt: a master key it
/// does not hold, another account's or this account's on another PC (NTE_BAD_KEY_STATE), or data
/// not made for it, or damaged (ERROR_INVALID_DATA, NTE_BAD_DATA). Any other failure may pass.
const NOT_FOR_THIS_ACCOUNT: [i32; 3] = [0x8009_000B_u32 as i32, 13, 0x8009_0005_u32 as i32];

fn not_for_this_account(e: &io::Error) -> bool {
    e.raw_os_error().is_some_and(|code| NOT_FOR_THIS_ACCOUNT.contains(&code))
}

/// What Windows answers for a file it cannot read just now: another program has it open and shares
/// it with nobody, or has locked a part of it (a scan or a backup, say: ERROR_SHARING_VIOLATION,
/// ERROR_LOCK_VIOLATION), the disk is not ready (ERROR_NOT_READY), the network to a redirected
/// AppData failed (ERROR_UNEXP_NET_ERR, ERROR_NETNAME_DELETED), or the system is short of resources
/// (ERROR_NO_SYSTEM_RESOURCES and the four quotas after it).
const READ_MAY_PASS: [i32; 10] = [32, 33, 21, 59, 64, 1450, 1451, 1452, 1453, 1454];

/// Whether a failure to read a secret file may pass by itself: [`READ_MAY_PASS`] on Windows, or a
/// kind that means the same anywhere (no memory, interrupted, timed out, busy, the network down).
/// Any other lasts, access denied first of all: a file whose access list names another account
/// (a profile moved with its access lists) stays that way until a new secret replaces it.
fn read_may_pass(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(e.kind(), OutOfMemory | Interrupted | TimedOut | WouldBlock | ResourceBusy | NetworkDown | NetworkUnreachable | HostUnreachable)
        || (cfg!(windows) && e.raw_os_error().is_some_and(|code| READ_MAY_PASS.contains(&code)))
}

/// The error for a secret file at `path` that could not be read (other than not being there).
fn read_failed(path: &Path, e: io::Error) -> Error {
    if read_may_pass(&e) {
        Error::Io(path.to_path_buf(), e)
    } else {
        Error::Unreadable(path.to_path_buf(), e)
    }
}

fn read_with(path: &Path, cipher: &dyn Cipher) -> Result<Option<SecretBytes>, Error> {
    let bytes = match fs::read(path) {
        Ok(bytes) => SecretBytes(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(read_failed(path, e)),
    };
    if is_encrypted(bytes.as_bytes()) {
        return match cipher.decrypt(bytes.as_bytes()) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if not_for_this_account(&e) => Err(Error::NotThisAccount(path.to_path_buf())),
            Err(e) => Err(Error::Io(path.to_path_buf(), e)),
        };
    }
    // Best effort: the secret is read either way, and a plain file left is tried again next time.
    let _ = encrypt_plain(path, bytes.as_bytes(), cipher);
    Ok(Some(bytes))
}

fn encrypt_if_plain_with(path: &Path, cipher: &dyn Cipher) -> Result<(), Error> {
    match is_encrypted_file(path) {
        Ok(true) => Ok(()),
        Ok(false) => read_with(path, cipher).map(drop),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(read_failed(path, e)),
    }
}

/// Rewrites the plain file at `path`, which held `plain` when it was read, encrypted and owner-only,
/// whoever could open it. When others could, the note that its secret may have been seen goes
/// beside it first; when only this account could, a note left from before is removed (see
/// [`put`]). Nothing is replaced if the file changed since it was read.
fn encrypt_plain(path: &Path, plain: &[u8], cipher: &dyn Cipher) -> io::Result<()> {
    let shared = !owner_only::is_owner_only(path).unwrap_or(false);
    let blob = cipher.encrypt(plain)?;
    let _turn = turn();
    put(path, &blob, shared, || {
        if SecretBytes(fs::read(path)?).as_bytes() != plain {
            return Err(io::Error::other(format!("{} changed while it was being encrypted", path.display())));
        }
        Ok(())
    })
}

fn write_with(path: &Path, secret: &[u8], cipher: &dyn Cipher) -> io::Result<()> {
    let blob = cipher.encrypt(secret)?;
    let _turn = turn();
    put(path, &blob, false, || Ok(()))
}

/// Puts `blob` at `path` once `ready` agrees (see [`replace`]), with the note beside it saying what
/// is known of the secret there afterwards: `seen` writes it, otherwise one left from an earlier
/// secret is removed. Both happen just before the rename, so nothing can fail once the new file is
/// in place: an Err leaves the old file and its note as they were (a note removed for a rename that
/// then failed is put back).
fn put(path: &Path, blob: &[u8], seen: bool, ready: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut forgot = false;
    let done = replace(path, blob, || {
        ready()?;
        if seen {
            note_seen(path)
        } else {
            forgot = forget_seen(path)?;
            Ok(())
        }
    });
    if done.is_err() && forgot {
        let _ = note_seen(path);
    }
    done
}

/// This program's changes to secret files, one at a time: a plain file encrypted on one thread
/// never replaces a secret another thread saved meanwhile.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The note beside `path` that says its secret may have been seen: `<name>.exposed`.
fn seen_note(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".exposed");
    path.with_file_name(name)
}

fn note_seen(path: &Path) -> io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    fs::write(
        seen_note(path),
        format!(
            "{name} was kept in plain text that other accounts on this PC could open, so its secret may have been seen. \
             Prestissimo has encrypted it. Saving a new one removes this note.\r\n"
        ),
    )
}

/// Removes the note beside `path`: whether there was one. The error names the note.
fn forget_seen(path: &Path) -> io::Result<bool> {
    let note = seen_note(path);
    match fs::remove_file(&note) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io::Error::new(e.kind(), format!("could not remove {}: {e}", note.display()))),
    }
}

/// A not-yet-existing name next to `path` for a file that is about to replace it.
fn temp_sibling(path: &Path) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{}-{}.prestissimo-tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// Puts `bytes` at `path`: a new owner-only file beside it, flushed, then renamed over it once
/// `ready` agrees, just before the rename (an Err from it leaves `path` as it was).
fn replace(path: &Path, bytes: &[u8], ready: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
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
        ready()?;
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
                // As DPAPI answers for a master key this account does not hold.
                _ => Err(io::Error::from_raw_os_error(NTE_BAD_KEY_STATE)),
            }
        }
    }

    const ME: StandIn = StandIn { account: 1 };
    const SOMEONE_ELSE: StandIn = StandIn { account: 2 };
    const NTE_BAD_KEY_STATE: i32 = 0x8009_000B_u32 as i32;

    /// This account's encryption, whose decryption fails with Windows error `code`.
    struct Failing(i32);

    impl Cipher for Failing {
        fn encrypt(&self, secret: &[u8]) -> io::Result<Vec<u8>> {
            ME.encrypt(secret)
        }

        fn decrypt(&self, _blob: &[u8]) -> io::Result<SecretBytes> {
            Err(io::Error::from_raw_os_error(self.0))
        }
    }

    /// This account's encryption, which must never be asked to decrypt.
    struct NeverDecrypts;

    impl Cipher for NeverDecrypts {
        fn encrypt(&self, secret: &[u8]) -> io::Result<Vec<u8>> {
            ME.encrypt(secret)
        }

        fn decrypt(&self, _blob: &[u8]) -> io::Result<SecretBytes> {
            panic!("nothing is decrypted here")
        }
    }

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

    /// A plain file other accounts can open: one saved by hand, or restored from a backup, takes
    /// its folder's access list.
    fn plain_shared(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        #[cfg(unix)]
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert!(!owner_only::is_owner_only(path).unwrap());
    }

    /// A file holding `bytes` that this account may not open: on Windows an access list that names
    /// only SYSTEM, as a profile moved or restored with another account's access lists keeps;
    /// elsewhere mode 000. False where nothing is denied to this account (root, say).
    fn denied(path: &Path, bytes: &[u8]) -> bool {
        #[cfg(windows)]
        owner_only::create_with_sddl(path, "D:P(A;;FA;;;SY)").unwrap().write_all(bytes).unwrap();
        #[cfg(unix)]
        {
            fs::write(path, bytes).unwrap();
            fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        }
        fs::File::open(path).is_err()
    }

    /// Makes the note beside `path` one that cannot be removed: a folder with a file in it.
    fn stuck_note(path: &Path) {
        let note = seen_note(path);
        let _ = fs::remove_file(&note);
        fs::create_dir_all(&note).unwrap();
        fs::write(note.join("held"), b"").unwrap();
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
        assert!(!may_have_been_seen(&path), "nobody else could have seen it");
    }

    #[test]
    fn a_plain_file_other_accounts_can_open_is_encrypted_too_and_noted_as_maybe_seen() {
        let dir = TempDir::new("shared");
        let path = dir.0.join("relay.json");
        plain_shared(&path, SECRET);
        assert!(!may_have_been_seen(&path));
        // Read as it was, and in plain text no more after this one read.
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        let on_disk = fs::read(&path).unwrap();
        assert!(is_encrypted(&on_disk) && !holds(&on_disk, SECRET), "rewritten encrypted");
        assert!(owner_only::is_owner_only(&path).unwrap(), "and only this account can open it now");
        // Its secret may have been seen before that: the note beside it says so, without it.
        assert!(may_have_been_seen(&path));
        assert_eq!(dir.names(), ["relay.json", "relay.json.exposed"]);
        let note = fs::read(dir.0.join("relay.json.exposed")).unwrap();
        assert!(note.starts_with(b"relay.json was kept in plain text that other accounts") && !holds(&note, SECRET));
        // Read again: the same secret, still noted.
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        assert!(may_have_been_seen(&path));
        // A new secret has been seen by nobody.
        write_with(&path, b"a-new-made-up-secret", &ME).unwrap();
        assert!(!may_have_been_seen(&path));
        assert_eq!(dir.names(), ["relay.json"]);
    }

    #[test]
    fn a_note_left_from_before_goes_when_a_plain_file_only_this_account_could_open_is_encrypted() {
        let dir = TempDir::new("stale-note");
        let path = dir.0.join("user-token.txt");
        plain_shared(&path, b"an-earlier-made-up-secret");
        read_with(&path, &ME).unwrap();
        assert!(may_have_been_seen(&path));
        // An earlier release saved a new token since, plain and owner-only.
        fs::remove_file(&path).unwrap();
        plain_owner_only(&path, SECRET);
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        assert!(is_encrypted_file(&path).unwrap() && !may_have_been_seen(&path));
        assert_eq!(dir.names(), ["user-token.txt"]);
        // Removing a secret removes its note too.
        plain_shared(&dir.0.join("relay.json"), SECRET);
        read_with(&dir.0.join("relay.json"), &ME).unwrap();
        assert!(remove(&dir.0.join("relay.json")).unwrap());
        assert!(remove(&path).unwrap());
        assert!(!remove(&path).unwrap(), "nothing there is not an error");
        assert!(dir.names().is_empty(), "{:?}", dir.names());
    }

    #[test]
    fn only_a_plain_file_is_encrypted_ahead_and_nothing_is_decrypted_for_it() {
        let dir = TempDir::new("ahead");
        let path = dir.0.join("secrets.json");
        // No file: nothing to do, and nothing is made.
        encrypt_if_plain_with(&path, &NeverDecrypts).unwrap();
        assert!(dir.names().is_empty());
        plain_shared(&path, SECRET);
        encrypt_if_plain_with(&path, &NeverDecrypts).unwrap();
        assert!(is_encrypted_file(&path).unwrap() && may_have_been_seen(&path));
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        // Encrypted already: left as it is, and never decrypted.
        let before = fs::read(&path).unwrap();
        encrypt_if_plain_with(&path, &NeverDecrypts).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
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
    fn only_a_key_or_data_not_for_this_account_counts_as_another_accounts_file() {
        let dir = TempDir::new("failures");
        let path = dir.0.join("secrets.json");
        write_with(&path, SECRET, &ME).unwrap();
        let before = fs::read(&path).unwrap();
        // A master key this account does not hold, or data not made for it (or damaged).
        for code in [NTE_BAD_KEY_STATE, 13, 0x8009_0005_u32 as i32] {
            assert!(read_with(&path, &Failing(code)).unwrap_err().is_not_this_account(), "{code:#x}");
        }
        // No memory, the security service not answering, a profile not loaded yet: it may pass,
        // so it is tried again rather than taken for another account's file.
        for code in [8, 14, 1722, 1726, 0x8007_000E_u32 as i32] {
            let e = read_with(&path, &Failing(code)).unwrap_err();
            assert!(matches!(e, Error::Io(..)), "{code:#x}: {e:?}");
            assert!(e.to_string().starts_with(&format!("could not read {}", path.display())), "{e}");
        }
        assert_eq!(fs::read(&path).unwrap(), before, "left as it is");
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET, "and read once it passes");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_naming_it() {
        let dir = TempDir::new("unreadable");
        let path = dir.0.join("secrets.json");
        fs::create_dir_all(&path).unwrap();
        let e = read_with(&path, &ME).unwrap_err();
        assert!(!e.is_not_this_account() && e.to_string().starts_with(&format!("could not read {}", path.display())), "{e}");
        // A folder in its place stays there: reading again does not help.
        assert!(matches!(e, Error::Unreadable(..)) && !e.may_pass(), "{e:?}");
        assert!(matches!(encrypt_if_plain_with(&path, &NeverDecrypts), Err(Error::Unreadable(..))));
        // Saving over a folder fails, and leaves no temporary file behind.
        assert!(write_with(&path, SECRET, &ME).is_err());
        assert_eq!(dir.names(), ["secrets.json"]);
    }

    #[test]
    fn a_file_this_account_may_not_open_is_unreadable_for_good_and_a_new_secret_replaces_it() {
        let dir = TempDir::new("denied");
        let path = dir.0.join("user-token.txt");
        if !denied(&path, &ME.encrypt(b"the-old-account's-made-up-secret").unwrap()) {
            return;
        }
        let e = read_with(&path, &ME).unwrap_err();
        assert!(matches!(e, Error::Unreadable(..)) && !e.may_pass() && !e.is_not_this_account(), "{e:?}");
        assert!(e.to_string().starts_with(&format!("could not read {}: ", path.display())), "{e}");
        assert!(matches!(encrypt_if_plain_with(&path, &NeverDecrypts), Err(Error::Unreadable(..))));
        // The sign-in's save goes over it.
        write_with(&path, SECRET, &ME).unwrap();
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        assert!(owner_only::is_owner_only(&path).unwrap());
        assert_eq!(dir.names(), ["user-token.txt"]);
    }

    #[test]
    fn only_a_moments_failure_to_read_may_pass() {
        use io::ErrorKind::*;
        for kind in [OutOfMemory, Interrupted, TimedOut, WouldBlock, ResourceBusy, NetworkDown, NetworkUnreachable, HostUnreachable] {
            assert!(read_may_pass(&io::Error::from(kind)), "{kind:?}");
            assert!(read_failed(Path::new("x"), io::Error::from(kind)).may_pass(), "{kind:?}");
        }
        for kind in [PermissionDenied, IsADirectory, NotADirectory, InvalidFilename, InvalidData, Unsupported, Other] {
            assert!(!read_may_pass(&io::Error::from(kind)), "{kind:?}");
            assert!(!read_failed(Path::new("x"), io::Error::from(kind)).may_pass(), "{kind:?}");
        }
        // Windows' own: held by a program that shares it with nobody, a part locked, the disk not
        // ready, the network to a redirected AppData failing, no resources. Access denied lasts.
        #[cfg(windows)]
        {
            for code in [32, 33, 21, 59, 64, 1450, 1454] {
                assert!(read_may_pass(&io::Error::from_raw_os_error(code)), "{code}");
            }
            for code in [5, 1920, 123] {
                assert!(!read_may_pass(&io::Error::from_raw_os_error(code)), "{code}");
            }
        }
    }

    #[test]
    fn a_note_that_cannot_be_removed_means_nothing_is_saved_and_the_old_secret_and_note_stay() {
        let dir = TempDir::new("stuck-note");
        let path = dir.0.join("relay.json");
        plain_shared(&path, SECRET);
        read_with(&path, &ME).unwrap();
        let before = fs::read(&path).unwrap();
        stuck_note(&path);
        let e = write_with(&path, b"a-new-made-up-secret", &ME).unwrap_err();
        assert!(e.to_string().starts_with(&format!("could not remove {}", seen_note(&path).display())), "{e}");
        // Not saved: the old secret, still noted as maybe seen, and nothing left beside it.
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), SECRET);
        assert!(may_have_been_seen(&path));
        assert_eq!(dir.names(), ["relay.json", "relay.json.exposed"]);
        // Once it can go, the save goes through, and a saved secret has no note beside it.
        fs::remove_dir_all(seen_note(&path)).unwrap();
        note_seen(&path).unwrap();
        write_with(&path, b"a-new-made-up-secret", &ME).unwrap();
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), b"a-new-made-up-secret");
        assert!(!may_have_been_seen(&path));
        assert_eq!(dir.names(), ["relay.json"]);
    }

    #[test]
    fn a_note_removed_for_a_save_that_then_fails_is_put_back() {
        let dir = TempDir::new("put-back");
        let path = dir.0.join("secrets.json");
        // Nothing can be renamed over a folder: the save fails after the note went.
        fs::create_dir_all(&path).unwrap();
        note_seen(&path).unwrap();
        assert!(write_with(&path, SECRET, &ME).is_err());
        assert!(may_have_been_seen(&path), "what was known stays");
        assert_eq!(dir.names(), ["secrets.json", "secrets.json.exposed"]);
        // Nor is the note lost when a plain file only this account can open is not encrypted.
        let token = dir.0.join("user-token.txt");
        plain_owner_only(&token, SECRET);
        note_seen(&token).unwrap();
        assert!(encrypt_plain(&token, b"changed-since", &ME).is_err());
        assert!(may_have_been_seen(&token) && !is_encrypted_file(&token).unwrap());
    }

    #[test]
    fn a_secret_removed_is_removed_even_when_its_note_cannot_be() {
        let dir = TempDir::new("remove-stuck");
        let path = dir.0.join("relay.json");
        write_with(&path, SECRET, &ME).unwrap();
        stuck_note(&path);
        assert!(remove(&path).unwrap(), "the file is gone, and that is what is reported");
        assert!(!path.exists());
        assert!(read_with(&path, &ME).unwrap().is_none());
        // The note left beside no file is removed before the next secret is in place, or that
        // save is not made.
        assert!(write_with(&path, SECRET, &ME).is_err());
        assert!(!path.exists());
        fs::remove_dir_all(seen_note(&path)).unwrap();
        note_seen(&path).unwrap();
        write_with(&path, SECRET, &ME).unwrap();
        assert!(!may_have_been_seen(&path));
        assert_eq!(dir.names(), ["relay.json"]);
    }

    #[test]
    fn a_secret_saved_while_a_plain_one_was_being_encrypted_is_kept() {
        let dir = TempDir::new("meanwhile");
        let path = dir.0.join("user-token.txt");
        // The plain token was read; then a sign-in saved a new one before the rewrite.
        write_with(&path, b"the-new-sign-in", &ME).unwrap();
        assert!(encrypt_plain(&path, SECRET, &ME).is_err());
        assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), b"the-new-sign-in");
        assert_eq!(dir.names(), ["user-token.txt"]);
        // Nor is a plain file that changed since it was read replaced, or noted as maybe seen.
        plain_shared(&dir.0.join("relay.json"), b"changed-since");
        assert!(encrypt_plain(&dir.0.join("relay.json"), SECRET, &ME).is_err());
        assert_eq!(fs::read(dir.0.join("relay.json")).unwrap(), b"changed-since");
        assert!(!may_have_been_seen(&dir.0.join("relay.json")));
        assert_eq!(dir.names(), ["relay.json", "user-token.txt"]);
    }

    #[test]
    fn plain_files_encrypted_on_many_threads_while_secrets_are_saved_keep_every_saved_secret() {
        let dir = TempDir::new("threads");
        for round in 0..50 {
            let path = dir.0.join(format!("secrets-{round}.json"));
            plain_shared(&path, SECRET);
            let saved = format!("saved-in-round-{round}");
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        let _ = read_with(&path, &ME);
                    });
                }
                s.spawn(|| write_with(&path, saved.as_bytes(), &ME).unwrap());
            });
            // Whichever came first, a secret saved is never replaced by the old one, and a
            // secret saved is noted as seen by nobody.
            assert_eq!(read_with(&path, &ME).unwrap().unwrap().as_bytes(), saved.as_bytes(), "round {round}");
            assert!(!may_have_been_seen(&path), "round {round}");
        }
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
            assert!(!may_have_been_seen(&path));
        }

        #[test]
        fn a_plain_file_with_its_folders_access_list_is_encrypted_as_it_is_read_and_noted() {
            // Saved by hand, or restored from a backup: the temporary folder's access list, which
            // other accounts are on.
            let dir = TempDir::new("dpapi-shared");
            let path = dir.0.join("user-token.txt");
            plain_shared(&path, SECRET);
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
            assert!(is_encrypted_file(&path).unwrap() && !holds(&fs::read(&path).unwrap(), SECRET));
            assert!(owner_only::is_owner_only(&path).unwrap());
            assert!(may_have_been_seen(&path));
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
            write(&path, SECRET).unwrap();
            assert!(!may_have_been_seen(&path));
            assert_eq!(dir.names(), ["user-token.txt"]);
        }

        #[test]
        fn a_file_held_open_by_another_program_may_pass_and_reads_once_it_is_let_go() {
            use std::os::windows::fs::OpenOptionsExt;
            let dir = TempDir::new("dpapi-held");
            let path = dir.0.join("secrets.json");
            write(&path, SECRET).unwrap();
            // A scanner or a backup holding it and sharing it with nobody.
            let held = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
            let e = read(&path).unwrap_err();
            assert!(matches!(&e, Error::Io(_, why) if why.raw_os_error() == Some(32)) && e.may_pass(), "{e:?}");
            assert!(encrypt_if_plain(&path).unwrap_err().may_pass());
            drop(held);
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
        }

        #[test]
        fn a_file_another_accounts_access_list_keeps_from_this_one_is_unreadable_and_replaced_by_a_save() {
            let dir = TempDir::new("dpapi-denied");
            let path = dir.0.join("user-token.txt");
            assert!(denied(&path, &encrypt(b"the-old-account's-made-up-secret").unwrap()));
            let e = read(&path).unwrap_err();
            assert!(matches!(&e, Error::Unreadable(_, why) if why.kind() == io::ErrorKind::PermissionDenied) && !e.may_pass(), "{e:?}");
            write(&path, SECRET).unwrap();
            assert_eq!(read(&path).unwrap().unwrap().as_bytes(), SECRET);
            assert!(owner_only::is_owner_only(&path).unwrap());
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
