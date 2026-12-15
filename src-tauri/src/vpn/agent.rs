//! Starting the `huginndb-vpn` agent as a child process (ADR #147).
//!
//! The first line on its standard input is the [`Start`], which carries the
//! profile and its secrets; nothing secret goes on its command line or in its
//! environment. Its standard output is the protocol, its standard error the
//! diagnostics of the process itself. When the registry drops the session, the
//! command channel closes, the writer drops standard input, and the agent
//! stops on its own; the app being killed closes that pipe too.

use super::registry::{Launcher, Transport};
use crate::error::{AppError, AppResult};
use huginndb_vpn_protocol::{Command, Event, Start};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

/// The agent's file name, next to the app's executable once installed.
const AGENT: &str = if cfg!(windows) {
    "huginndb-vpn.exe"
} else {
    "huginndb-vpn"
};

/// Overrides where the agent is, for a development build: the installer puts
/// it next to the app, a `cargo` build of the app does not.
const PATH_VAR: &str = "HUGINNDB_VPN_PATH";

/// Starts agents from [`agent_path`].
pub struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    fn launch(&self, start: Start) -> AppResult<Transport> {
        let path = agent_path()?;
        let mut command = tokio::process::Command::new(&path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(crate::updater::process::CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|e| {
            AppError::Vpn(format!(
                "cannot start the VPN agent {}: {e}",
                path.display()
            ))
        })?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(AppError::Vpn(
                "the VPN agent's standard streams are not available".into(),
            ));
        };

        let (commands, mut command_rx) = mpsc::unbounded_channel::<Command>();
        let (event_tx, events) = mpsc::unbounded_channel::<Event>();

        // The first line holds the profile and its secrets: built in a buffer
        // that is wiped when it is dropped.
        let first = Zeroizing::new(line(&start)?);
        drop(start);
        tokio::spawn(async move {
            if stdin.write_all(&first).await.is_err() || stdin.flush().await.is_err() {
                return;
            }
            drop(first);
            while let Some(command) = command_rx.recv().await {
                let Ok(bytes) = line(&command).map(Zeroizing::new) else {
                    continue;
                };
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    return;
                }
            }
            // The session was dropped: closing standard input stops the agent.
        });

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(text)) = lines.next_line().await {
                match serde_json::from_str::<Event>(&text) {
                    Ok(event) => {
                        if event_tx.send(event).is_err() {
                            return;
                        }
                    }
                    Err(e) => eprintln!("[vpn] the agent wrote a line that is not an event: {e}"),
                }
            }
            // Dropping `event_tx` tells the registry the agent is gone.
        });

        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(text)) = lines.next_line().await {
                eprintln!("[vpn agent] {text}");
            }
        });

        tokio::spawn(async move {
            match child.wait().await {
                Ok(status) if !status.success() => {
                    eprintln!("[vpn] the agent exited with {status}")
                }
                Err(e) => eprintln!("[vpn] waiting for the agent failed: {e}"),
                Ok(_) => {}
            }
        });

        Ok(Transport { commands, events })
    }
}

fn line<T: serde::Serialize>(message: &T) -> AppResult<Vec<u8>> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Where the agent is: [`PATH_VAR`] when set, else next to the running
/// executable, where the installer puts it.
fn agent_path() -> AppResult<PathBuf> {
    if let Some(path) = std::env::var_os(PATH_VAR).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe()?;
    let path = exe
        .parent()
        .map(|dir| dir.join(AGENT))
        .ok_or_else(|| AppError::Vpn("cannot tell where HuginnDB is installed".into()))?;
    if !path.is_file() {
        return Err(AppError::Vpn(format!(
            "the VPN agent is not installed: {} does not exist",
            path.display()
        )));
    }
    // A development build carries the empty placeholder `build.rs` creates
    // (ADR #150): name the way out instead of the operating system's "not a
    // valid application".
    if path.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        return Err(AppError::Vpn(format!(
            "{} is the empty placeholder of a development build; build the agent \
             (src-tauri/vpn-agent) and point {PATH_VAR} at it",
            path.display()
        )));
    }
    Ok(path)
}
