//! VPN profiles: what this machine has imported to reach servers through a
//! VPN (issue #373, ADR #147).
//!
//! * [`ovpn`] reads an `.ovpn` at import: a summary to show, what to refuse,
//!   and the files it names folded inline.
//! * [`store`] keeps the profiles, each sealed under a key of its own in the
//!   keychain.
//!
//! * [`registry`] keeps one session per VPN up while connections use it, and
//!   hands each a local port (ADR #149).
//! * [`agent`] starts the `huginndb-vpn` process a session runs in.

pub mod agent;
pub mod ovpn;
pub mod registry;
pub mod store;

#[cfg(test)]
mod live_tests;

use crate::error::{AppError, AppResult};
use huginndb_vpn_protocol::{Secret, Start, UserPass, PROTOCOL_VERSION};

/// The registry's [`registry::Profiles`]: the store on disk and the keychain.
pub struct StoredProfiles;

impl registry::Profiles for StoredProfiles {
    fn start(&self, name: &str) -> AppResult<Start> {
        with_store(|store| {
            let profile = store.find_by_name(name)?;
            let unsealed = store.unseal(&profile.id)?;
            if profile.needs_user_pass && unsealed.user_pass.is_none() {
                return Err(AppError::Vpn(format!(
                    "the VPN \"{}\" signs in with a username and password, and none is saved \
                     for it on this machine",
                    profile.name
                )));
            }
            Ok(Start {
                version: PROTOCOL_VERSION,
                ovpn: Secret::new(unsealed.ovpn.as_str()),
                user_pass: unsealed.user_pass.map(|(username, password)| UserPass {
                    username,
                    password: Secret::new(password.as_str()),
                }),
            })
        })
    }
}

/// Where a profile's key and password are kept. The app passes
/// [`Keychain`]; tests pass a map.
pub trait Secrets: Send + Sync {
    fn get(&self, account: &str) -> AppResult<Option<String>>;
    fn set(&self, account: &str, secret: &str) -> AppResult<()>;
    fn delete(&self, account: &str) -> AppResult<()>;
}

/// The keychain, through `crate::keychain`: the vault while the app lock is
/// on (ADR #118), refused while the app is locked.
pub struct Keychain;

impl Secrets for Keychain {
    fn get(&self, account: &str) -> AppResult<Option<String>> {
        crate::keychain::get_password(account)
    }
    fn set(&self, account: &str, secret: &str) -> AppResult<()> {
        crate::keychain::set_password(account, secret)
    }
    fn delete(&self, account: &str) -> AppResult<()> {
        crate::keychain::delete_password(account)
    }
}

/// The store this app uses: `vpn_profiles.json` in the config directory and
/// the keychain. Runs `f` with it.
pub fn with_store<T>(f: impl FnOnce(&store::VpnStore<'_>) -> AppResult<T>) -> AppResult<T> {
    let path = crate::state_file::path(store::FILE)?;
    f(&store::VpnStore::new(&path, &Keychain))
}

#[cfg(test)]
#[derive(Default)]
pub struct MemorySecrets(std::sync::Mutex<std::collections::HashMap<String, String>>);

#[cfg(test)]
impl Secrets for MemorySecrets {
    fn get(&self, account: &str) -> AppResult<Option<String>> {
        Ok(self.0.lock().unwrap().get(account).cloned())
    }
    fn set(&self, account: &str, secret: &str) -> AppResult<()> {
        self.0.lock().unwrap().insert(account.into(), secret.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> AppResult<()> {
        self.0.lock().unwrap().remove(account);
        Ok(())
    }
}
