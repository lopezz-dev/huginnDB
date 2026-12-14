//! The VPN profiles this machine has imported (issue #373, ADR #147): list,
//! import, rename, delete, and the credentials a profile signs in with; and
//! the sessions running from them (ADR #149): their state, the one-time code
//! a server asks for, and stopping one.
//!
//! None of them touches a database, so `guard::HUMAN_POLICY` classifies them
//! as `none`; a connection that goes through a VPN is bound by the policy
//! exactly as one that does not. They are not open while the app is locked
//! (`app_lock::OPEN_WHILE_LOCKED`): every one of them reads or writes the
//! keychain, which is the vault while the lock is on.
//!
//! The profile's text never crosses to the frontend. Import takes a path, the
//! backend reads it and the files it names, and what comes back is the
//! summary [`VpnProfileInfo`] carries.

use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::vpn::ovpn::{self, Challenge};
use crate::vpn::registry::{Notifier, VpnSessionInfo};
use crate::vpn::store::VpnProfile;
use crate::vpn::with_store;
use huginndb_vpn_protocol::Level;
use serde::Serialize;
use std::path::Path;
use tauri::State;

/// What the interface shows of a profile.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VpnProfileInfo {
    pub id: String,
    pub name: String,
    pub remote: String,
    pub needs_user_pass: bool,
    pub challenge: Option<Challenge>,
    pub username: Option<String>,
    /// Whether the keychain holds a password for the profile. Without one, a
    /// profile that signs in with a username asks for it at connect.
    pub has_password: bool,
    pub imported_at: String,
}

fn info(store: &crate::vpn::store::VpnStore<'_>, profile: VpnProfile) -> AppResult<VpnProfileInfo> {
    let has_password = profile.needs_user_pass && store.has_password(&profile.id)?;
    Ok(VpnProfileInfo {
        has_password,
        id: profile.id,
        name: profile.name,
        remote: profile.remote,
        needs_user_pass: profile.needs_user_pass,
        challenge: profile.challenge,
        username: profile.username,
        imported_at: profile.imported_at,
    })
}

#[tauri::command]
pub fn list_vpn_profiles() -> AppResult<Vec<VpnProfileInfo>> {
    with_store(|store| store.list()?.into_iter().map(|p| info(store, p)).collect())
}

/// Reads the `.ovpn` at `path`, folds in the files it names (relative to its
/// own folder), and stores it sealed under `name`. A username and password
/// file named by `auth-user-pass` goes to the keychain, not into the profile.
#[tauri::command]
pub fn import_vpn_profile(path: String, name: String) -> AppResult<VpnProfileInfo> {
    let path = Path::new(&path);
    let bytes = read_bounded(path)?;
    let text =
        zeroize::Zeroizing::new(String::from_utf8(bytes).map_err(|_| {
            AppError::InvalidInput(format!("{} is not a text file", path.display()))
        })?);
    let imported =
        ovpn::import(&text, path.parent(), &|p| std::fs::read(p)).map_err(AppError::Vpn)?;
    with_store(|store| {
        let profile = store.import(&name, imported)?;
        info(store, profile)
    })
}

#[tauri::command]
pub fn rename_vpn_profile(id: String, name: String) -> AppResult<VpnProfileInfo> {
    with_store(|store| {
        let profile = store.rename(&id, &name)?;
        info(store, profile)
    })
}

#[tauri::command]
pub fn delete_vpn_profile(id: String) -> AppResult<()> {
    with_store(|store| store.delete(&id))
}

/// Sets the username the profile signs in with and, when `password` is given,
/// stores it. Without a password the one already stored (if any) is kept.
#[tauri::command]
pub fn set_vpn_credentials(
    id: String,
    username: String,
    password: Option<String>,
) -> AppResult<VpnProfileInfo> {
    let password = password.map(zeroize::Zeroizing::new);
    with_store(|store| {
        store.set_credentials(&id, &username, password.as_deref().map(String::as_str))?;
        let profile = store.get(&id)?;
        info(store, profile)
    })
}

/// Forgets the stored password; the next connect asks for it.
#[tauri::command]
pub fn forget_vpn_password(id: String) -> AppResult<VpnProfileInfo> {
    with_store(|store| {
        store.forget_password(&id)?;
        let profile = store.get(&id)?;
        info(store, profile)
    })
}

/// Reads at most [`ovpn::MAX_BYTES`] (+1 to tell a file that is exactly the
/// limit from one over it), so picking a huge file by mistake fails at once
/// instead of loading it whole.
fn read_bounded(path: &Path) -> AppResult<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)
        .map_err(|e| AppError::InvalidInput(format!("cannot open {}: {e}", path.display())))?;
    let mut bytes = Vec::new();
    file.take(ovpn::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > ovpn::MAX_BYTES {
        return Err(AppError::InvalidInput(format!(
            "{} is larger than an OpenVPN profile can be ({} KiB)",
            path.display(),
            ovpn::MAX_BYTES / 1024
        )));
    }
    Ok(bytes)
}

/// The event a session's state rides on: a [`VpnSessionInfo`] each time it
/// changes, including `needsResponse` when the server asks for a one-time
/// code, which the interface answers with [`answer_vpn_challenge`].
pub const VPN_STATE_EVENT: &str = "huginndb://vpn-state";

/// The registry's [`Notifier`]: every window hears a session's state, and its
/// diagnostics go to the app's log.
pub struct TauriNotifier(pub tauri::AppHandle);

impl Notifier for TauriNotifier {
    fn state(&self, info: &VpnSessionInfo) {
        use tauri::Emitter;
        let _ = self.0.emit(VPN_STATE_EVENT, info);
    }
    fn log(&self, name: &str, level: Level, text: &str) {
        eprintln!("[vpn {name}] {level:?}: {text}");
    }
}

fn registry(state: &AppState) -> AppResult<&std::sync::Arc<crate::vpn::registry::VpnRegistry>> {
    state
        .vpn
        .get()
        .ok_or_else(|| AppError::Vpn("VPN sessions are not available in this process".into()))
}

/// The VPN sessions that are up or on their way, for a window that opens
/// after they started.
#[tauri::command]
pub fn vpn_status(state: State<'_, AppState>) -> AppResult<Vec<VpnSessionInfo>> {
    Ok(registry(&state)?.status())
}

/// The one-time code (or other answer) the VPN `name` asked for with
/// `challenge_id`. A stale id is refused by the agent, not here.
#[tauri::command]
pub fn answer_vpn_challenge(
    state: State<'_, AppState>,
    name: String,
    challenge_id: u32,
    response: String,
) -> AppResult<()> {
    registry(&state)?.answer(&name, challenge_id, response)
}

/// Stops the VPN `name`. Also how a person declines a one-time code: the
/// connection waiting on it fails with "was stopped".
#[tauri::command]
pub fn stop_vpn(state: State<'_, AppState>, name: String) -> AppResult<()> {
    registry(&state)?.stop(&name)
}
