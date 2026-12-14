//! The VPN sessions this app has up: one `huginndb-vpn` agent per VPN, shared
//! by every connection that goes through it (ADR #149).
//!
//! A connection asks for a [`VpnForward`] to `host:port`. The first one for a
//! VPN starts its agent and waits for the tunnel; a one-time code, if the
//! server wants one, is asked of the person through the [`Notifier`] and comes
//! back as [`VpnRegistry::answer`]. Later connections ride the session that is
//! up, so the code is asked once per session, not once per connection.
//!
//! A forward closes when it is dropped, which happens when the route holding
//! it goes (`net::route`). When the last one for a VPN goes, the session stays
//! up for [`GRACE`], so reconnecting or opening a database view a moment later
//! does not ask for a new code, and then the agent is stopped.
//!
//! The registry knows nothing of Tauri: it starts agents through a
//! [`Launcher`], reads profiles through [`Profiles`] and reports through a
//! [`Notifier`], so its tests run against a fake agent.

use crate::error::{AppError, AppResult};
use huginndb_vpn_protocol::{Command, DownReason, Event, Level, Secret, Start, VpnState};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

/// How long a VPN nobody uses stays up.
pub const GRACE: Duration = Duration::from_secs(120);

/// The two directions of one agent's standard streams.
pub struct Transport {
    pub commands: mpsc::UnboundedSender<Command>,
    /// Closes when the agent is gone.
    pub events: mpsc::UnboundedReceiver<Event>,
}

/// Starts an agent and hands it its first line.
pub trait Launcher: Send + Sync {
    fn launch(&self, start: Start) -> AppResult<Transport>;
}

/// The profile and credentials a session starts with, by the name a
/// connection gives.
pub trait Profiles: Send + Sync {
    fn start(&self, name: &str) -> AppResult<Start>;
}

/// Where a session's state and diagnostics go.
pub trait Notifier: Send + Sync {
    fn state(&self, info: &VpnSessionInfo);
    fn log(&self, name: &str, level: Level, text: &str);
}

/// What the interface shows of a session.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VpnSessionInfo {
    /// The profile's name, as the connection that started it spelled it.
    pub name: String,
    #[serde(flatten)]
    pub state: VpnState,
}

pub struct VpnRegistry {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    launcher: Box<dyn Launcher>,
    profiles: Box<dyn Profiles>,
    notifier: Arc<dyn Notifier>,
    grace: Duration,
    /// Where the grace timer runs: a forward can be dropped on a thread that
    /// is not inside the runtime.
    runtime: tokio::runtime::Handle,
}

struct Session {
    name: String,
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Sender<VpnState>,
    pending: Mutex<HashMap<u32, oneshot::Sender<Result<u16, String>>>>,
    next_forward: AtomicU32,
    users: Mutex<Users>,
}

#[derive(Default)]
struct Users {
    count: usize,
    /// Bumped every time the count reaches zero, so a grace timer started
    /// before the session was used again does not stop it.
    idle_epoch: u64,
}

impl VpnRegistry {
    pub fn new(
        launcher: Box<dyn Launcher>,
        profiles: Box<dyn Profiles>,
        notifier: Arc<dyn Notifier>,
        runtime: tokio::runtime::Handle,
    ) -> Arc<Self> {
        Self::with_grace(launcher, profiles, notifier, runtime, GRACE)
    }

    fn with_grace(
        launcher: Box<dyn Launcher>,
        profiles: Box<dyn Profiles>,
        notifier: Arc<dyn Notifier>,
        runtime: tokio::runtime::Handle,
        grace: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(HashMap::new()),
            launcher,
            profiles,
            notifier,
            grace,
            runtime,
        })
    }

    /// A local port leading to `host:port` inside the VPN `name`, starting
    /// the VPN if it is not up. Waits for as long as the tunnel takes,
    /// including a person typing a one-time code; [`Self::stop`] ends the wait.
    pub async fn forward(
        self: &Arc<Self>,
        name: &str,
        host: &str,
        port: u16,
    ) -> AppResult<VpnForward> {
        let session = self.session(name)?;
        let lease = Lease::take(self, &session);
        wait_up(&session).await?;

        let id = session.next_forward.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        session.pending.lock().insert(id, tx);
        let sent = session.commands.send(Command::Forward {
            id,
            host: host.to_string(),
            port,
        });
        if sent.is_err() {
            session.pending.lock().remove(&id);
            return Err(ended(&session));
        }
        match rx.await {
            Ok(Ok(local_port)) => Ok(VpnForward {
                id,
                local_port,
                session,
                _lease: lease,
            }),
            Ok(Err(reason)) => Err(AppError::Vpn(format!(
                "the VPN \"{}\" could not reach {host}:{port}: {reason}",
                session.name
            ))),
            Err(_) => Err(ended(&session)),
        }
    }

    /// The answer to the one-time code the session `name` asked for.
    pub fn answer(&self, name: &str, challenge_id: u32, response: String) -> AppResult<()> {
        let session = self.live(name)?;
        session
            .commands
            .send(Command::Answer {
                challenge_id,
                response: Secret::new(response),
            })
            .map_err(|_| ended(&session))
    }

    /// Stops the session `name`: also how a person declines to give a code.
    /// Connections through it fail.
    pub fn stop(&self, name: &str) -> AppResult<()> {
        let session = self.live(name)?;
        let _ = session.commands.send(Command::Stop);
        Ok(())
    }

    /// Every session that is not down.
    pub fn status(&self) -> Vec<VpnSessionInfo> {
        let mut sessions: Vec<_> = self.sessions.lock().values().map(|s| s.info()).collect();
        sessions.sort_by(|a, b| a.name.cmp(&b.name));
        sessions
    }

    fn live(&self, name: &str) -> AppResult<Arc<Session>> {
        self.sessions
            .lock()
            .get(&super::store::name_key(name))
            .cloned()
            .ok_or_else(|| {
                AppError::NotFound(format!("the VPN \"{}\" is not running", name.trim()))
            })
    }

    /// The session for `name`, started if there is none.
    fn session(self: &Arc<Self>, name: &str) -> AppResult<Arc<Session>> {
        let key = super::store::name_key(name);
        let mut sessions = self.sessions.lock();
        if let Some(session) = sessions.get(&key) {
            if !matches!(*session.state.borrow(), VpnState::Down { .. }) {
                return Ok(session.clone());
            }
        }
        let start = self.profiles.start(name)?;
        let transport = self.launcher.launch(start)?;
        let session = Arc::new(Session {
            name: name.trim().to_string(),
            commands: transport.commands,
            state: watch::Sender::new(VpnState::Connecting),
            pending: Mutex::new(HashMap::new()),
            next_forward: AtomicU32::new(1),
            users: Mutex::new(Users::default()),
        });
        sessions.insert(key.clone(), session.clone());
        drop(sessions);
        self.notifier.state(&session.info());
        self.runtime.spawn(read_events(
            self.clone(),
            key,
            session.clone(),
            transport.events,
        ));
        Ok(session)
    }

    /// Forgets `session` if it is still the one registered under `key`.
    fn forget(&self, key: &str, session: &Arc<Session>) {
        let mut sessions = self.sessions.lock();
        if sessions.get(key).is_some_and(|s| Arc::ptr_eq(s, session)) {
            sessions.remove(key);
        }
    }

    fn release(self: &Arc<Self>, session: &Arc<Session>) {
        let epoch = {
            let mut users = session.users.lock();
            users.count -= 1;
            if users.count > 0 {
                return;
            }
            users.idle_epoch += 1;
            users.idle_epoch
        };
        let registry = self.clone();
        let session = session.clone();
        let grace = self.grace;
        self.runtime.spawn(async move {
            tokio::time::sleep(grace).await;
            let users = session.users.lock();
            if users.count == 0 && users.idle_epoch == epoch {
                drop(users);
                registry.notifier.log(
                    &session.name,
                    Level::Info,
                    "unused for the grace period; stopping",
                );
                let _ = session.commands.send(Command::Stop);
            }
        });
    }
}

impl Session {
    fn info(&self) -> VpnSessionInfo {
        VpnSessionInfo {
            name: self.name.clone(),
            state: self.state.borrow().clone(),
        }
    }
}

/// Runs for the life of one agent: applies what it says, and when it is gone
/// marks the session down and fails whatever was waiting on it.
async fn read_events(
    registry: Arc<VpnRegistry>,
    key: String,
    session: Arc<Session>,
    mut events: mpsc::UnboundedReceiver<Event>,
) {
    while let Some(event) = events.recv().await {
        match event {
            Event::State { state } => {
                let down = matches!(state, VpnState::Down { .. });
                session.state.send_replace(state);
                registry.notifier.state(&session.info());
                if down {
                    break;
                }
            }
            Event::Forwarding { id, local_port } => {
                if let Some(tx) = session.pending.lock().remove(&id) {
                    let _ = tx.send(Ok(local_port));
                }
            }
            Event::ForwardFailed { id, reason } => {
                if let Some(tx) = session.pending.lock().remove(&id) {
                    let _ = tx.send(Err(reason));
                }
            }
            Event::Log { level, text } => registry.notifier.log(&session.name, level, &text),
        }
    }
    if !matches!(*session.state.borrow(), VpnState::Down { .. }) {
        session.state.send_replace(VpnState::Down {
            reason: DownReason::Failed {
                message: "the VPN agent exited".into(),
            },
        });
        registry.notifier.state(&session.info());
    }
    // Dropping the senders fails every forward still waiting for an answer.
    session.pending.lock().clear();
    registry.forget(&key, &session);
}

async fn wait_up(session: &Session) -> AppResult<()> {
    let mut state = session.state.subscribe();
    loop {
        match &*state.borrow_and_update() {
            VpnState::Up { .. } => return Ok(()),
            VpnState::Down { reason } => return Err(down_error(&session.name, reason)),
            _ => {}
        }
        if state.changed().await.is_err() {
            return Err(ended(session));
        }
    }
}

fn down_error(name: &str, reason: &DownReason) -> AppError {
    AppError::Vpn(match reason {
        DownReason::Stopped => format!("the VPN \"{name}\" was stopped"),
        DownReason::AuthFailed { message } => {
            format!("the VPN \"{name}\": {message}; check its username, password and one-time code")
        }
        DownReason::InvalidProfile { message }
        | DownReason::Unsupported { message }
        | DownReason::Failed { message } => format!("the VPN \"{name}\": {message}"),
    })
}

fn ended(session: &Session) -> AppError {
    match &*session.state.borrow() {
        VpnState::Down { reason } => down_error(&session.name, reason),
        _ => AppError::Vpn(format!("the VPN \"{}\" session ended", session.name)),
    }
}

/// One user of a session, counted from the moment a connection asks for it,
/// so the grace timer cannot stop a VPN while a connection waits for it.
struct Lease {
    registry: Arc<VpnRegistry>,
    session: Arc<Session>,
}

impl Lease {
    fn take(registry: &Arc<VpnRegistry>, session: &Arc<Session>) -> Self {
        session.users.lock().count += 1;
        Self {
            registry: registry.clone(),
            session: session.clone(),
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.registry.release(&self.session);
    }
}

/// A local port into the VPN. Dropping it closes the port and, if it was the
/// last one, starts the session's grace period.
pub struct VpnForward {
    id: u32,
    local_port: u16,
    session: Arc<Session>,
    _lease: Lease,
}

impl VpnForward {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

impl Drop for VpnForward {
    fn drop(&mut self) {
        let _ = self
            .session
            .commands
            .send(Command::CloseForward { id: self.id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huginndb_vpn_protocol::PROTOCOL_VERSION;
    use std::net::Ipv4Addr;

    /// What a fake agent does with its first line.
    #[derive(Clone, Copy)]
    enum Script {
        /// Comes up at once.
        Up,
        /// Asks for a code; comes up with `123456`, refuses anything else.
        Code,
        /// Refuses the credentials.
        Refuse,
    }

    #[derive(Default)]
    struct Seen {
        launches: usize,
        commands: Vec<Command>,
    }

    struct FakeLauncher {
        script: Script,
        seen: Arc<Mutex<Seen>>,
    }

    impl Launcher for FakeLauncher {
        fn launch(&self, start: Start) -> AppResult<Transport> {
            assert_eq!(start.version, PROTOCOL_VERSION);
            self.seen.lock().launches += 1;
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Command>();
            let (ev_tx, ev_rx) = mpsc::unbounded_channel();
            let script = self.script;
            let seen = self.seen.clone();
            tokio::spawn(async move {
                let up = Event::State {
                    state: VpnState::Up {
                        ip: Ipv4Addr::new(10, 8, 0, 2),
                    },
                };
                let down = |reason| Event::State {
                    state: VpnState::Down { reason },
                };
                let _ = ev_tx.send(Event::State {
                    state: VpnState::Connecting,
                });
                match script {
                    Script::Up => {
                        let _ = ev_tx.send(up.clone());
                    }
                    Script::Code => {
                        let _ = ev_tx.send(Event::State {
                            state: VpnState::NeedsResponse {
                                challenge_id: 1,
                                prompt: "Code".into(),
                                echo: true,
                            },
                        });
                    }
                    Script::Refuse => {
                        let _ = ev_tx.send(down(DownReason::AuthFailed {
                            message: "bad password".into(),
                        }));
                        return;
                    }
                }
                while let Some(command) = cmd_rx.recv().await {
                    seen.lock().commands.push(command.clone());
                    match command {
                        Command::Forward { id, port, .. } => {
                            let _ = ev_tx.send(Event::Forwarding {
                                id,
                                local_port: 40000 + port % 1000,
                            });
                        }
                        Command::Answer { response, .. } if response.expose() == "123456" => {
                            let _ = ev_tx.send(up.clone());
                        }
                        Command::Answer { .. } => {
                            let _ = ev_tx.send(down(DownReason::AuthFailed {
                                message: "wrong code".into(),
                            }));
                            return;
                        }
                        Command::CloseForward { .. } => {}
                        Command::Stop => {
                            let _ = ev_tx.send(down(DownReason::Stopped));
                            return;
                        }
                    }
                }
            });
            Ok(Transport {
                commands: cmd_tx,
                events: ev_rx,
            })
        }
    }

    struct FakeProfiles;
    impl Profiles for FakeProfiles {
        fn start(&self, name: &str) -> AppResult<Start> {
            if name.trim().eq_ignore_ascii_case("missing") {
                return Err(AppError::NotFound("not imported".into()));
            }
            Ok(Start {
                version: PROTOCOL_VERSION,
                ovpn: Secret::new("client\n"),
                user_pass: None,
            })
        }
    }

    #[derive(Default)]
    struct Recorder(Mutex<Vec<VpnSessionInfo>>);
    impl Notifier for Recorder {
        fn state(&self, info: &VpnSessionInfo) {
            self.0.lock().push(info.clone());
        }
        fn log(&self, _: &str, _: Level, _: &str) {}
    }

    fn registry(
        script: Script,
        grace: Duration,
    ) -> (Arc<VpnRegistry>, Arc<Mutex<Seen>>, Arc<Recorder>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let notes = Arc::new(Recorder::default());
        let registry = VpnRegistry::with_grace(
            Box::new(FakeLauncher {
                script,
                seen: seen.clone(),
            }),
            Box::new(FakeProfiles),
            notes.clone(),
            tokio::runtime::Handle::current(),
            grace,
        );
        (registry, seen, notes)
    }

    /// Lets the spawned tasks run until nothing is ready.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn connections_through_one_vpn_share_one_agent() {
        let (registry, seen, _) = registry(Script::Up, GRACE);
        let a = registry.forward("Office", "10.0.0.5", 5432).await.unwrap();
        let b = registry
            .forward(" office ", "10.0.0.6", 3306)
            .await
            .unwrap();
        assert_eq!(seen.lock().launches, 1);
        assert_eq!((a.local_port(), b.local_port()), (40432, 40306));
        assert_ne!(a.id, b.id);
        assert_eq!(registry.status().len(), 1);
    }

    #[tokio::test]
    async fn dropping_a_forward_closes_its_port() {
        let (registry, seen, _) = registry(Script::Up, GRACE);
        let forward = registry.forward("Office", "db", 1433).await.unwrap();
        let id = forward.id;
        drop(forward);
        settle().await;
        assert!(seen.lock().commands.contains(&Command::CloseForward { id }));
    }

    // Real time, scaled down: tokio's paused clock needs its `test-util`
    // feature, which the app does not otherwise build. The margins are wide
    // on purpose, so a slow CI runner cannot reorder the steps.
    const SHORT_GRACE: Duration = Duration::from_millis(1500);

    async fn wait(ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        settle().await;
    }

    #[tokio::test]
    async fn an_unused_vpn_stops_after_the_grace_period_and_not_before() {
        let (registry, seen, _) = registry(Script::Up, SHORT_GRACE);
        drop(registry.forward("Office", "db", 1433).await.unwrap());
        wait(300).await;
        assert!(!seen.lock().commands.contains(&Command::Stop));
        assert_eq!(registry.status().len(), 1);

        wait(2000).await;
        assert!(seen.lock().commands.contains(&Command::Stop));
        assert!(registry.status().is_empty());
    }

    #[tokio::test]
    async fn using_the_vpn_again_during_the_grace_period_keeps_it_up() {
        let (registry, seen, _) = registry(Script::Up, SHORT_GRACE);
        drop(registry.forward("Office", "db", 1433).await.unwrap());
        wait(300).await;
        let again = registry.forward("Office", "db", 1433).await.unwrap();
        // The first timer fires in here and must find the session in use.
        wait(2000).await;
        assert!(!seen.lock().commands.contains(&Command::Stop));
        assert_eq!(seen.lock().launches, 1);

        drop(again);
        wait(2500).await;
        assert!(seen.lock().commands.contains(&Command::Stop));
    }

    #[tokio::test]
    async fn a_one_time_code_is_asked_once_and_answered() {
        let (registry, _, notes) = registry(Script::Code, GRACE);
        let waiting = {
            let registry = registry.clone();
            tokio::spawn(async move { registry.forward("Office", "db", 1433).await })
        };
        settle().await;
        let asked = notes.0.lock().iter().any(|i| {
            matches!(
                i.state,
                VpnState::NeedsResponse {
                    challenge_id: 1,
                    ..
                }
            )
        });
        assert!(asked, "the person was asked for the code");
        registry.answer("office", 1, "123456".into()).unwrap();
        let forward = waiting.await.unwrap().unwrap();
        assert_eq!(forward.local_port(), 40433);
    }

    #[tokio::test]
    async fn declining_the_code_fails_the_connection_and_frees_the_name() {
        let (registry, seen, _) = registry(Script::Code, GRACE);
        let waiting = {
            let registry = registry.clone();
            tokio::spawn(async move { registry.forward("Office", "db", 1433).await })
        };
        settle().await;
        registry.stop("Office").unwrap();
        let err = waiting.await.unwrap().err().unwrap().to_string();
        assert!(err.contains("was stopped"), "{err}");
        settle().await;
        assert!(registry.status().is_empty());

        // The next connection starts a new session rather than riding the dead one.
        let _again = tokio::spawn({
            let registry = registry.clone();
            async move { registry.forward("Office", "db", 1433).await }
        });
        settle().await;
        assert_eq!(seen.lock().launches, 2);
    }

    #[tokio::test]
    async fn a_refused_sign_in_says_why() {
        let (registry, _, _) = registry(Script::Refuse, GRACE);
        let err = registry
            .forward("Office", "db", 1433)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(
            err.contains("\"Office\": bad password; check its username"),
            "{err}"
        );
        settle().await;
        assert!(registry.status().is_empty());
    }

    #[tokio::test]
    async fn a_vpn_not_imported_here_starts_nothing() {
        let (registry, seen, _) = registry(Script::Up, GRACE);
        assert!(registry.forward("missing", "db", 1433).await.is_err());
        assert_eq!(seen.lock().launches, 0);
        assert!(registry.status().is_empty());
    }

    #[tokio::test]
    async fn an_agent_that_dies_fails_what_waits_on_it() {
        struct Dies;
        impl Launcher for Dies {
            fn launch(&self, _: Start) -> AppResult<Transport> {
                let (commands, _rx) = mpsc::unbounded_channel();
                let (_tx, events) = mpsc::unbounded_channel();
                Ok(Transport { commands, events })
            }
        }
        let registry = VpnRegistry::with_grace(
            Box::new(Dies),
            Box::new(FakeProfiles),
            Arc::new(Recorder::default()),
            tokio::runtime::Handle::current(),
            GRACE,
        );
        let err = registry
            .forward("Office", "db", 1433)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("agent exited"), "{err}");
    }
}
