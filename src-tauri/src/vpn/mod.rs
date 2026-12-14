//! VPN profiles: what this machine has imported to reach servers through a
//! VPN (issue #373, ADR #147).
//!
//! * [`ovpn`] reads an `.ovpn` at import: a summary to show, what to refuse,
//!   and the files it names folded inline.
//! * [`store`] keeps the profiles, each sealed under a key of its own in the
//!   keychain.
//!
//! The session itself runs in the `huginndb-vpn` agent; starting it and
//! routing connections through it come next, on top of [`store::VpnStore::unseal`].

pub mod ovpn;
pub mod store;

use crate::error::AppResult;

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
