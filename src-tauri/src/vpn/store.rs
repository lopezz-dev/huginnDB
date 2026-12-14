//! The VPN profiles this machine has imported: `vpn_profiles.json`.
//!
//! A real `.ovpn` carries its private key and its `tls-crypt` key inline, so
//! the profile is a secret as a whole, and at 5–10 KB it does not fit the
//! Windows Credential Manager (about 1,280 characters through `keyring`). Each
//! profile is therefore sealed (`crate::crypto`, AES-256-GCM) under a random
//! key of its own, and only that key goes to the keychain, under
//! `vpn::{id}::key`. Deleting a profile deletes its key, which leaves the
//! sealed text unreadable even in an old backup of the file. The password,
//! when the profile signs in with one, is under `vpn::{id}::password`. Both
//! go through `keychain::{get,set,delete}_password`, so with the app lock on
//! they live in the vault (ADR #118). Why this shape: ADR #148.
//!
//! The file holds, in clear, only what the interface shows: a name, the
//! server, whether it asks for a username and the text of its challenge, and
//! the username itself, which is no more secret here than in
//! `profiles.json`.
//!
//! A file that exists and does not parse is a hard error, as with
//! `profiles.json`: an empty list in its place would make every connection
//! that uses a VPN fail with "not found" and no reason, and the next save
//! would make it true.
//!
//! The **name** is what a connection will refer to, and what travels in a
//! shared origin (each machine imports its own profile under that name), so it
//! is unique on this machine, compared without case.

use super::ovpn::{Challenge, Imported};
use super::Secrets;
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use zeroize::Zeroizing;

/// The file's name in the config directory.
pub const FILE: &str = "vpn_profiles.json";

/// The format this build writes. A newer file is refused rather than guessed
/// at and then overwritten.
const VERSION: u32 = 1;

/// The longest name accepted.
const MAX_NAME: usize = 64;

/// Serialises every read-modify-write of the file within this process.
static WRITE: Mutex<()> = Mutex::new(());

/// One imported profile, as stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VpnProfile {
    pub id: String,
    pub name: String,
    /// The first server the profile tries, for display.
    pub remote: String,
    pub needs_user_pass: bool,
    pub challenge: Option<Challenge>,
    pub username: Option<String>,
    pub imported_at: String,
    sealed: Sealed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Sealed {
    nonce: String,
    ciphertext: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct VpnFile {
    version: u32,
    profiles: Vec<VpnProfile>,
}

/// A profile opened for a session.
pub struct Unsealed {
    pub ovpn: Zeroizing<String>,
    /// The username and the stored password, when the profile signs in with
    /// them and both are known. `None` means ask.
    pub user_pass: Option<(String, Zeroizing<String>)>,
}

fn key_account(id: &str) -> String {
    format!("vpn::{id}::key")
}

fn password_account(id: &str) -> String {
    format!("vpn::{id}::password")
}

/// Binds a profile's ciphertext to its id, so a sealed blob copied onto
/// another record does not open.
fn aad(id: &str) -> Vec<u8> {
    format!("huginndb-vpn/v{VERSION}/{id}").into_bytes()
}

/// The store, over a file and a place for secrets. The app uses
/// [`crate::vpn::with_store`]; tests give a temporary file and a map.
pub struct VpnStore<'a> {
    path: &'a Path,
    secrets: &'a dyn Secrets,
}

impl<'a> VpnStore<'a> {
    pub fn new(path: &'a Path, secrets: &'a dyn Secrets) -> Self {
        Self { path, secrets }
    }

    pub fn list(&self) -> AppResult<Vec<VpnProfile>> {
        Ok(self.load()?.profiles)
    }

    pub fn get(&self, id: &str) -> AppResult<VpnProfile> {
        self.load()?
            .profiles
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| AppError::NotFound(format!("VPN profile {id}")))
    }

    /// The profile a connection names, compared as names are kept unique:
    /// trimmed, without case. A connection from a shared origin names a VPN
    /// each machine imports itself, so "not found" says so.
    pub fn find_by_name(&self, name: &str) -> AppResult<VpnProfile> {
        let key = name_key(name);
        self.load()?
            .profiles
            .into_iter()
            .find(|p| name_key(&p.name) == key)
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "the VPN \"{}\" is not imported on this machine; import its profile under \
                     that name",
                    name.trim()
                ))
            })
    }

    /// Whether a password is stored for the profile.
    pub fn has_password(&self, id: &str) -> AppResult<bool> {
        Ok(self.secrets.get(&password_account(id))?.is_some())
    }

    /// Seals and stores an imported profile under `name`.
    pub fn import(&self, name: &str, imported: Imported) -> AppResult<VpnProfile> {
        let _write = lock();
        let mut file = self.load()?;
        let name = valid_name(name, &file.profiles, None)?;
        let id = uuid::Uuid::new_v4().to_string();

        let key = crate::crypto::new_key();
        let (nonce, ciphertext) = crate::crypto::seal(&key, &aad(&id), imported.text.as_bytes())
            .map_err(AppError::Vpn)?;
        let profile = VpnProfile {
            id: id.clone(),
            name,
            remote: imported.summary.remote,
            needs_user_pass: imported.summary.needs_user_pass,
            challenge: imported.summary.challenge,
            username: imported.credentials.as_ref().map(|c| c.username.clone()),
            imported_at: chrono::Utc::now().to_rfc3339(),
            sealed: Sealed { nonce, ciphertext },
        };

        // The key first: a record without its key could never open, while a
        // key without its record is only an orphan in the keychain.
        let encoded = Zeroizing::new(crate::crypto::encode(key.as_ref()));
        self.secrets.set(&key_account(&id), &encoded)?;
        if let Some(credentials) = &imported.credentials {
            if let Err(e) = self
                .secrets
                .set(&password_account(&id), &credentials.password)
            {
                self.forget_secrets(&id);
                return Err(e);
            }
        }
        file.profiles.push(profile.clone());
        if let Err(e) = self.save(&file) {
            self.forget_secrets(&id);
            return Err(e);
        }
        Ok(profile)
    }

    pub fn rename(&self, id: &str, name: &str) -> AppResult<VpnProfile> {
        let _write = lock();
        let mut file = self.load()?;
        let name = valid_name(name, &file.profiles, Some(id))?;
        let profile = file
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| AppError::NotFound(format!("VPN profile {id}")))?;
        profile.name = name;
        let renamed = profile.clone();
        self.save(&file)?;
        Ok(renamed)
    }

    /// Sets the username, and the password when one is given.
    pub fn set_credentials(
        &self,
        id: &str,
        username: &str,
        password: Option<&str>,
    ) -> AppResult<()> {
        let username = username.trim();
        if username.is_empty() {
            return Err(AppError::InvalidInput("the VPN username is empty".into()));
        }
        let _write = lock();
        let mut file = self.load()?;
        let profile = file
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| AppError::NotFound(format!("VPN profile {id}")))?;
        if !profile.needs_user_pass {
            return Err(AppError::InvalidInput(format!(
                "VPN profile \"{}\" does not sign in with a username",
                profile.name
            )));
        }
        if let Some(password) = password {
            self.secrets.set(&password_account(id), password)?;
        }
        profile.username = Some(username.to_string());
        self.save(&file)
    }

    pub fn forget_password(&self, id: &str) -> AppResult<()> {
        self.get(id)?;
        self.secrets.delete(&password_account(id))
    }

    /// Removes the profile, then its secrets.
    pub fn delete(&self, id: &str) -> AppResult<()> {
        let _write = lock();
        let mut file = self.load()?;
        let before = file.profiles.len();
        file.profiles.retain(|p| p.id != id);
        if file.profiles.len() == before {
            return Err(AppError::NotFound(format!("VPN profile {id}")));
        }
        self.save(&file)?;
        self.forget_secrets(id);
        Ok(())
    }

    /// The profile's text and credentials, for one session.
    pub fn unseal(&self, id: &str) -> AppResult<Unsealed> {
        let profile = self.get(id)?;
        let encoded = self
            .secrets
            .get(&key_account(id))?
            .ok_or_else(|| {
                AppError::Vpn(format!(
                    "the key of VPN profile \"{}\" is missing from the keychain; import the \
                     profile again",
                    profile.name
                ))
            })
            .map(Zeroizing::new)?;
        let key_bytes =
            Zeroizing::new(crate::crypto::decode("key", &encoded).map_err(AppError::Vpn)?);
        let key: Zeroizing<[u8; 32]> = Zeroizing::new(
            key_bytes
                .as_slice()
                .try_into()
                .map_err(|_| AppError::Vpn("a VPN profile key is not 32 bytes".into()))?,
        );
        let opened = crate::crypto::open(
            &key,
            &aad(id),
            &profile.sealed.nonce,
            &profile.sealed.ciphertext,
        )
        .map_err(|e| AppError::Vpn(format!("{FILE}: {e}")))?
        .ok_or_else(|| {
            AppError::Vpn(format!(
                "VPN profile \"{}\" does not open with its key; import it again",
                profile.name
            ))
        })?;
        let ovpn = Zeroizing::new(
            String::from_utf8(opened.to_vec())
                .map_err(|_| AppError::Vpn("a VPN profile is not text".into()))?,
        );
        let user_pass = match (profile.needs_user_pass, &profile.username) {
            (true, Some(username)) => self
                .secrets
                .get(&password_account(id))?
                .map(|password| (username.clone(), Zeroizing::new(password))),
            _ => None,
        };
        Ok(Unsealed { ovpn, user_pass })
    }

    fn forget_secrets(&self, id: &str) {
        for account in [key_account(id), password_account(id)] {
            if let Err(e) = self.secrets.delete(&account) {
                eprintln!("[vpn] could not remove {account} from the keychain: {e}");
            }
        }
    }

    fn load(&self) -> AppResult<VpnFile> {
        if !self.path.exists() {
            return Ok(VpnFile {
                version: VERSION,
                profiles: Vec::new(),
            });
        }
        let bytes = std::fs::read(self.path)?;
        let file: VpnFile = serde_json::from_slice(&bytes)?;
        if file.version > VERSION {
            return Err(AppError::Vpn(format!(
                "{FILE} was written by a newer HuginnDB (format {}); update HuginnDB to read it",
                file.version
            )));
        }
        Ok(file)
    }

    fn save(&self, file: &VpnFile) -> AppResult<()> {
        let bytes = serde_json::to_vec_pretty(&VpnFile {
            version: VERSION,
            profiles: file.profiles.clone(),
        })?;
        crate::state_file::write_atomic(self.path, &bytes)
    }
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `name` trimmed, if it is usable and no other profile (`except` aside)
/// already has it.
/// What makes two names the same profile: trimmed, without case.
pub fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn valid_name(name: &str, profiles: &[VpnProfile], except: Option<&str>) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::InvalidInput("a VPN profile needs a name".into()));
    }
    if name.chars().count() > MAX_NAME {
        return Err(AppError::InvalidInput(format!(
            "a VPN profile name is at most {MAX_NAME} characters"
        )));
    }
    if profiles
        .iter()
        .any(|p| Some(p.id.as_str()) != except && name_key(&p.name) == name_key(name))
    {
        return Err(AppError::InvalidInput(format!(
            "there is already a VPN profile named \"{name}\""
        )));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpn::ovpn;
    use crate::vpn::MemorySecrets;

    struct Fixture {
        dir: std::path::PathBuf,
        path: std::path::PathBuf,
        secrets: MemorySecrets,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture() -> Fixture {
        let dir = std::env::temp_dir().join(format!("huginndb-vpn-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        Fixture {
            dir,
            path,
            secrets: MemorySecrets::default(),
        }
    }

    impl Fixture {
        fn store(&self) -> VpnStore<'_> {
            VpnStore::new(&self.path, &self.secrets)
        }
    }

    fn imported(text: &str) -> Imported {
        ovpn::import(text, None, &|_| Err(std::io::ErrorKind::NotFound.into())).unwrap()
    }

    const PROFILE: &str = "remote vpn.example 1194\n<key>\nPRIVATE-KEY-MATERIAL\n</key>\n";

    #[test]
    fn a_profile_is_sealed_on_disk_and_opens_with_its_key() {
        let f = fixture();
        let p = f.store().import("Office", imported(PROFILE)).unwrap();
        let on_disk = std::fs::read_to_string(&f.path).unwrap();
        assert!(!on_disk.contains("PRIVATE-KEY-MATERIAL"), "{on_disk}");
        assert!(on_disk.contains("vpn.example:1194"));
        assert_eq!(f.store().unseal(&p.id).unwrap().ovpn.as_str(), PROFILE);
    }

    #[test]
    fn a_blob_copied_onto_another_record_does_not_open() {
        let f = fixture();
        let a = f.store().import("A", imported(PROFILE)).unwrap();
        let b = f.store().import("B", imported(PROFILE)).unwrap();
        let mut file: VpnFile = serde_json::from_slice(&std::fs::read(&f.path).unwrap()).unwrap();
        let sealed_a = file.profiles[0].sealed.clone();
        file.profiles[1].sealed = sealed_a;
        // Same key under B's account too, so only the associated data differs.
        let key_a = f.secrets.get(&key_account(&a.id)).unwrap().unwrap();
        f.secrets.set(&key_account(&b.id), &key_a).unwrap();
        std::fs::write(&f.path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(f.store().unseal(&b.id).is_err());
    }

    #[test]
    fn names_are_unique_without_case_and_trimmed() {
        let f = fixture();
        let p = f.store().import("  Office  ", imported(PROFILE)).unwrap();
        assert_eq!(p.name, "Office");
        assert!(f.store().import("office", imported(PROFILE)).is_err());
        assert!(f.store().import("   ", imported(PROFILE)).is_err());
        let other = f.store().import("Home", imported(PROFILE)).unwrap();
        assert!(f.store().rename(&other.id, "OFFICE").is_err());
        // Renaming to its own name in another case is fine.
        assert_eq!(f.store().rename(&p.id, "OFFICE").unwrap().name, "OFFICE");
    }

    #[test]
    fn deleting_a_profile_deletes_its_secrets() {
        let f = fixture();
        let read = |_: &Path| Ok(b"alice\npw\n".to_vec());
        let with_creds = ovpn::import("remote v\nauth-user-pass c.txt\n", None, &read).unwrap();
        let p = f.store().import("Office", with_creds).unwrap();
        assert!(f.store().has_password(&p.id).unwrap());
        f.store().delete(&p.id).unwrap();
        assert!(f.store().list().unwrap().is_empty());
        assert!(f.secrets.get(&key_account(&p.id)).unwrap().is_none());
        assert!(f.secrets.get(&password_account(&p.id)).unwrap().is_none());
    }

    #[test]
    fn credentials_from_the_profile_come_back_when_unsealed() {
        let f = fixture();
        let read = |_: &Path| Ok(b"alice\npw\n".to_vec());
        let p = f
            .store()
            .import(
                "Office",
                ovpn::import("remote v\nauth-user-pass c.txt\n", None, &read).unwrap(),
            )
            .unwrap();
        assert_eq!(p.username.as_deref(), Some("alice"));
        let (user, pass) = f.store().unseal(&p.id).unwrap().user_pass.unwrap();
        assert_eq!((user.as_str(), pass.as_str()), ("alice", "pw"));

        f.store()
            .set_credentials(&p.id, "bob", Some("new"))
            .unwrap();
        let (user, pass) = f.store().unseal(&p.id).unwrap().user_pass.unwrap();
        assert_eq!((user.as_str(), pass.as_str()), ("bob", "new"));

        f.store().forget_password(&p.id).unwrap();
        assert!(f.store().unseal(&p.id).unwrap().user_pass.is_none());
    }

    #[test]
    fn a_missing_key_is_said_plainly() {
        let f = fixture();
        let p = f.store().import("Office", imported(PROFILE)).unwrap();
        f.secrets.delete(&key_account(&p.id)).unwrap();
        let e = f.store().unseal(&p.id).err().unwrap().to_string();
        assert!(e.contains("import the profile again"), "{e}");
    }

    #[test]
    fn a_file_that_does_not_parse_is_an_error_not_an_empty_list() {
        let f = fixture();
        std::fs::write(&f.path, b"{ not json").unwrap();
        assert!(f.store().list().is_err());
        std::fs::write(&f.path, br#"{"version": 99, "profiles": []}"#).unwrap();
        assert!(f.store().list().is_err());
    }
}
