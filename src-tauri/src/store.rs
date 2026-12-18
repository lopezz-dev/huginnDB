//! On-disk persistence for connection profile metadata.
//!
//! Profiles live in a single JSON file inside the platform config
//! directory:
//!
//! * Windows — `%APPDATA%\HuginnDB\profiles.json`
//! * Linux   — `$XDG_CONFIG_HOME/HuginnDB/profiles.json`
//!   (or `~/.config/HuginnDB/profiles.json`)
//! * macOS   — `~/Library/Application Support/HuginnDB/profiles.json`
//!
//! **Passwords are never written here** — see [`crate::keychain`].
//!
//! # A file that cannot be read is never written over
//!
//! Unlike preferences, a profiles file that exists but cannot be read — it does
//! not parse, or the OS refuses to open it (permissions, an antivirus or a sync
//! client holding it) — must not be replaced. Every saved connection is in it,
//! and the keychain entries, JSON-Schema bindings and shared-origin links are
//! keyed on its ids. The app used to start with an empty list in that case and
//! the next save made the loss real on disk.
//!
//! [`ProfilesFile`] is therefore the only way to write the file, and it refuses
//! to while it cannot read what is there: from a failed startup load until a
//! retry ([`ProfilesFile::recover`], run by `list_profiles`) reads it, and also
//! when a save finds the file has become unreadable since. Nothing is copied or
//! moved aside: the file stays exactly as it was until the user fixes or
//! restores it. A rolling `.bak` was considered and rejected — it would keep a
//! copy of what the credentials sweep strips out of this file (a MongoDB
//! password embedded in a connection string, `crate::credentials`), and of
//! every `mcp_write` the user has since lowered.

use std::path::{Path, PathBuf};

use parking_lot::{Mutex, RwLock};

use crate::error::{AppError, AppResult};
use crate::state::ConnectionProfile;

/// File name used for the persisted profile list.
const PROFILES_FILE: &str = "profiles.json";

/// Read the profile list from disk, for a caller that only reads it — the MCP
/// connector, the bridge and the managed policy, which re-read it per request.
/// Returns an empty list if the file does not yet exist, and
/// [`AppError::ProfilesUnreadable`] if it exists but cannot be read or parsed.
///
/// Deliberately *not* `state_file::load_or_default`: see the module doc. Anything
/// that writes goes through [`ProfilesFile`] instead.
pub fn load_profiles() -> AppResult<Vec<ConnectionProfile>> {
    read_at(&crate::state_file::path(PROFILES_FILE)?).map_err(AppError::ProfilesUnreadable)
}

/// The profiles at `path`: an empty list when there is no file, otherwise its
/// parsed contents, or a sentence naming the file and what went wrong.
fn read_at(path: &Path) -> Result<Vec<ConnectionProfile>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    serde_json::from_slice(&bytes).map_err(|e| format!("{} is not valid: {e}", path.display()))
}

/// Profiles that should reach disk — everything except ephemeral (session-only)
/// ones. Pulled out of [`ProfilesFile::save`] so the filtering rule is
/// unit-testable without touching the filesystem.
fn persistable(profiles: &[ConnectionProfile]) -> Vec<&ConnectionProfile> {
    profiles.iter().filter(|p| !p.ephemeral).collect()
}

/// The error every refused save and failed retry returns: what is wrong, that
/// nothing was changed, and what the user can do about it.
fn refusal(reason: &str) -> AppError {
    AppError::ProfilesUnreadable(format!(
        "{reason}. HuginnDB has left the file as it is and will not save connections until it \
         can read it: fix the file or restore it from a backup, then retry"
    ))
}

/// Where the file is. Production always resolves it under the config directory
/// (canary isolation included, ADR #26); tests point at a temporary one.
enum Location {
    ConfigDir,
    #[cfg(test)]
    At(PathBuf),
}

/// `profiles.json`, and the one way to write it.
///
/// Owns the rule in the module doc: it remembers why the file could not be
/// read, refuses every [`save`](Self::save) while it cannot, and clears that
/// only when [`recover`](Self::recover) reads the file again. The in-memory
/// list stays in `AppState::profiles`; this type only guards its way to disk.
///
/// **Lock order:** callers save while holding `AppState::profiles` for writing,
/// so the profiles lock is always taken *before* [`Self::unreadable`] — which
/// is why [`recover`](Self::recover) takes them in that order too.
pub struct ProfilesFile {
    location: Location,
    /// Why the file could not be read, while it cannot. `Some` refuses every
    /// save; only a successful [`recover`](Self::recover) clears it.
    unreadable: Mutex<Option<String>>,
}

impl ProfilesFile {
    /// Load the profiles at startup. An unreadable file yields an empty list
    /// *and* a `ProfilesFile` that refuses to write until it can read it again.
    pub fn load() -> (Self, Vec<ConnectionProfile>) {
        Self::load_from(Location::ConfigDir)
    }

    #[cfg(test)]
    fn load_at(path: PathBuf) -> (Self, Vec<ConnectionProfile>) {
        Self::load_from(Location::At(path))
    }

    fn load_from(location: Location) -> (Self, Vec<ConnectionProfile>) {
        let file = Self {
            location,
            unreadable: Mutex::new(None),
        };
        let profiles = match file.read() {
            Ok(profiles) => profiles,
            Err(reason) => {
                eprintln!("[profiles] {reason}; not saving connections until it can be read");
                *file.unreadable.lock() = Some(reason);
                Vec::new()
            }
        };
        (file, profiles)
    }

    fn path(&self) -> AppResult<PathBuf> {
        match &self.location {
            Location::ConfigDir => crate::state_file::path(PROFILES_FILE),
            #[cfg(test)]
            Location::At(path) => Ok(path.clone()),
        }
    }

    fn read(&self) -> Result<Vec<ConnectionProfile>, String> {
        read_at(&self.path().map_err(|e| e.to_string())?)
    }

    /// Why the file cannot be read, if it cannot — `None` once it has been.
    #[cfg(test)]
    fn unreadable(&self) -> Option<String> {
        self.unreadable.lock().clone()
    }

    /// Write the profile list to disk, pretty-printed for human review —
    /// unless the file there cannot be read, in which case nothing is written
    /// and [`AppError::ProfilesUnreadable`] says why.
    ///
    /// The file is re-read first, so one that became unreadable while the app
    /// was running (edited by hand, truncated by another program) is not
    /// replaced either. It is a few kilobytes, and saves are user actions.
    ///
    /// Ephemeral profiles (CLI ad-hoc connections — see
    /// [`ConnectionProfile::ephemeral`]) are filtered out: they exist only in
    /// memory for the lifetime of the session and must never reach disk.
    pub fn save(&self, profiles: &[ConnectionProfile]) -> AppResult<()> {
        let mut unreadable = self.unreadable.lock();
        if let Some(reason) = unreadable.as_deref() {
            return Err(refusal(reason));
        }
        if let Err(reason) = self.read() {
            eprintln!("[profiles] {reason}; refusing to write over it");
            let error = refusal(&reason);
            *unreadable = Some(reason);
            return Err(error);
        }
        crate::state_file::write_atomic(
            &self.path()?,
            &serde_json::to_vec_pretty(&persistable(profiles))?,
        )
    }

    /// While the file cannot be read, try again; once it can, its profiles
    /// replace the saved ones in `profiles` and saving is allowed again.
    ///
    /// A no-op while the file is readable. Session-only (ephemeral) profiles
    /// are kept: they were never on disk, so the file cannot speak for them.
    /// What was saved in memory while the file was unreadable is dropped — the
    /// save that tried to write it was refused and said so.
    pub fn recover(&self, profiles: &RwLock<Vec<ConnectionProfile>>) -> AppResult<()> {
        if self.unreadable.lock().is_none() {
            return Ok(());
        }
        // Profiles first, then `unreadable`: the order every save takes them in.
        let mut list = profiles.write();
        let mut unreadable = self.unreadable.lock();
        if unreadable.is_none() {
            return Ok(());
        }
        match self.read() {
            Ok(from_disk) => {
                let ephemeral: Vec<ConnectionProfile> =
                    list.drain(..).filter(|p| p.ephemeral).collect();
                *list = from_disk.into_iter().chain(ephemeral).collect();
                *unreadable = None;
                Ok(())
            }
            Err(reason) => {
                let error = refusal(&reason);
                *unreadable = Some(reason);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, ephemeral: bool) -> ConnectionProfile {
        ConnectionProfile {
            ephemeral,
            ..crate::testkit::profile(id)
        }
    }

    /// A fresh directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("huginndb-profiles-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join(PROFILES_FILE)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ids(profiles: &[ConnectionProfile]) -> Vec<&str> {
        profiles.iter().map(|p| p.id.as_str()).collect()
    }

    fn write_profiles(path: &Path, profiles: &[ConnectionProfile]) {
        std::fs::write(path, serde_json::to_vec_pretty(profiles).unwrap()).unwrap();
    }

    #[test]
    fn persistable_drops_ephemeral_profiles() {
        let profiles = vec![
            profile("saved-1", false),
            profile("cli-temp", true),
            profile("saved-2", false),
        ];
        let kept: Vec<&str> = persistable(&profiles)
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(kept, ["saved-1", "saved-2"]);
    }

    #[test]
    fn a_missing_file_is_an_empty_list_that_can_be_saved() {
        let dir = Scratch::new();
        let (file, profiles) = ProfilesFile::load_at(dir.file());
        assert!(profiles.is_empty());
        assert_eq!(file.unreadable(), None);

        file.save(&[profile("a", false)]).unwrap();
        assert_eq!(ids(&read_at(&dir.file()).unwrap()), ["a"]);
    }

    #[test]
    fn a_readable_file_loads_and_saves() {
        let dir = Scratch::new();
        write_profiles(&dir.file(), &[profile("a", false), profile("b", false)]);
        let (file, profiles) = ProfilesFile::load_at(dir.file());
        assert_eq!(ids(&profiles), ["a", "b"]);

        file.save(&[profile("a", false)]).unwrap();
        assert_eq!(ids(&read_at(&dir.file()).unwrap()), ["a"]);
    }

    /// The reported bug: a corrupt file used to load as an empty list, and the
    /// next save replaced it with that list.
    #[test]
    fn a_corrupt_file_is_never_written_over() {
        let dir = Scratch::new();
        let corrupt = b"[{\"id\": \"a\", \"name\": ";
        std::fs::write(dir.file(), corrupt).unwrap();

        let (file, profiles) = ProfilesFile::load_at(dir.file());
        assert!(profiles.is_empty());
        let reason = file.unreadable().expect("a corrupt file is unreadable");
        assert!(reason.contains("is not valid"), "{reason}");

        let err = file.save(&[profile("new", false)]).unwrap_err();
        assert!(matches!(err, AppError::ProfilesUnreadable(_)), "{err}");
        assert!(err.to_string().contains("left the file as it is"), "{err}");
        assert_eq!(std::fs::read(dir.file()).unwrap(), corrupt);
        // No temp file or copy left beside it either.
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    /// Fixing the file and retrying is the way out, and it brings the
    /// connections back.
    #[test]
    fn recover_reloads_the_file_once_it_is_fixed() {
        let dir = Scratch::new();
        std::fs::write(dir.file(), b"not json").unwrap();
        let (file, profiles) = ProfilesFile::load_at(dir.file());
        let list = RwLock::new(profiles);
        // A CLI ad-hoc connection opened meanwhile, and a save that was refused.
        list.write().push(profile("cli", true));
        list.write().push(profile("refused", false));

        assert!(matches!(
            file.recover(&list),
            Err(AppError::ProfilesUnreadable(_))
        ));
        assert!(file.unreadable().is_some());

        write_profiles(&dir.file(), &[profile("a", false), profile("b", false)]);
        file.recover(&list).unwrap();
        assert_eq!(file.unreadable(), None);
        assert_eq!(ids(&list.read()), ["a", "b", "cli"]);

        file.save(&list.read()).unwrap();
        assert_eq!(ids(&read_at(&dir.file()).unwrap()), ["a", "b"]);
    }

    #[test]
    fn recover_is_a_no_op_while_the_file_is_readable() {
        let dir = Scratch::new();
        write_profiles(&dir.file(), &[profile("on-disk", false)]);
        let (file, _) = ProfilesFile::load_at(dir.file());
        let list = RwLock::new(vec![profile("in-memory", false)]);
        file.recover(&list).unwrap();
        assert_eq!(ids(&list.read()), ["in-memory"]);
    }

    /// A file that becomes unreadable while the app runs is not replaced by the
    /// next save, and saving stays refused until a retry reads it.
    #[test]
    fn a_file_corrupted_after_startup_is_not_written_over() {
        let dir = Scratch::new();
        write_profiles(&dir.file(), &[profile("a", false)]);
        let (file, _) = ProfilesFile::load_at(dir.file());

        std::fs::write(dir.file(), b"{ half an edit").unwrap();
        assert!(file.save(&[profile("a", false)]).is_err());
        assert_eq!(std::fs::read(dir.file()).unwrap(), b"{ half an edit");

        // Fixed underneath, but only a retry re-enables saving: the in-memory
        // list may no longer be what is on disk.
        write_profiles(&dir.file(), &[profile("a", false), profile("b", false)]);
        assert!(file.save(&[profile("a", false)]).is_err());
        let list = RwLock::new(Vec::new());
        file.recover(&list).unwrap();
        assert_eq!(ids(&list.read()), ["a", "b"]);
    }

    /// The other half of "unreadable": the file is fine, but the OS will not
    /// open it. On Windows the realistic cause is another program holding it
    /// with no sharing (an antivirus scan, a sync client), reproduced here by
    /// opening it exclusively; it must not be mistaken for an absent file.
    #[cfg(windows)]
    #[test]
    fn a_file_the_os_refuses_to_open_is_never_written_over() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = Scratch::new();
        write_profiles(&dir.file(), &[profile("a", false)]);
        let before = std::fs::read(dir.file()).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.file())
            .unwrap();

        let (file, profiles) = ProfilesFile::load_at(dir.file());
        assert!(profiles.is_empty());
        let reason = file.unreadable().expect("a locked file is unreadable");
        assert!(reason.contains("cannot read"), "{reason}");
        assert!(file.save(&[profile("new", false)]).is_err());

        drop(held);
        assert_eq!(std::fs::read(dir.file()).unwrap(), before);
        let list = RwLock::new(Vec::new());
        file.recover(&list).unwrap();
        assert_eq!(ids(&list.read()), ["a"]);
    }

    /// Same case on Unix: no read permission. Skipped when the process can read
    /// it anyway (running as root), where there is nothing to test.
    #[cfg(unix)]
    #[test]
    fn a_file_without_read_permission_is_never_written_over() {
        use std::os::unix::fs::PermissionsExt;

        let dir = Scratch::new();
        write_profiles(&dir.file(), &[profile("a", false)]);
        std::fs::set_permissions(dir.file(), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(dir.file()).is_ok() {
            eprintln!("skipping: this process can read a mode-000 file (root?)");
            return;
        }

        let (file, profiles) = ProfilesFile::load_at(dir.file());
        assert!(profiles.is_empty());
        assert!(file.unreadable().unwrap().contains("cannot read"));
        assert!(file.save(&[profile("new", false)]).is_err());

        std::fs::set_permissions(dir.file(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(ids(&read_at(&dir.file()).unwrap()), ["a"]);
        let list = RwLock::new(Vec::new());
        file.recover(&list).unwrap();
        assert_eq!(ids(&list.read()), ["a"]);
    }
}
