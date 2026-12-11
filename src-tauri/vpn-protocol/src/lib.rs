//! What HuginnDB and its VPN agent say to each other.
//!
//! The agent (`huginndb-vpn`) keeps one OpenVPN session and publishes local
//! forwards into it. The app starts one agent per VPN and talks to it over the
//! agent's standard input and output, one JSON object per line:
//!
//! * The first line the app writes is always a [`Start`]. The process *is* the
//!   session: there is no command to connect again or to switch profile.
//! * Every later line the app writes is a [`Command`].
//! * Every line the agent writes is an [`Event`]. Its diagnostics go to
//!   standard error, never to standard output.
//! * When the agent's standard input closes, the app is gone: the agent closes
//!   the tunnel and exits. The operating system closes that pipe even when the
//!   app is killed, so an agent can never outlive it.
//!
//! The configuration and every secret travel over standard input, never as an
//! argument or an environment variable, which other processes on the machine
//! can read.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{self, BufRead, Write};
use std::net::Ipv4Addr;
use zeroize::Zeroizing;

/// The protocol version this crate speaks. [`Start::version`] carries the
/// app's; an agent that speaks another refuses with [`DownReason::Unsupported`]
/// instead of guessing.
pub const PROTOCOL_VERSION: u32 = 1;

/// A secret: wiped from memory when dropped, and never printed by `Debug`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The secret itself, for the one place that has to hand it on.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The first line the app writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub version: u32,
    /// The `.ovpn` profile's text. A secret: a profile may embed its keys.
    pub ovpn: Secret,
    /// For a profile with `auth-user-pass`. A one-time code is not here: it is
    /// asked for when it is needed ([`VpnState::NeedsResponse`]), because it
    /// expires.
    pub user_pass: Option<UserPass>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPass {
    pub username: String,
    pub password: Secret,
}

/// Every line the app writes after [`Start`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Publish `127.0.0.1:<port>` forwarding to `host:port` inside the VPN.
    /// A host name is resolved through the DNS servers the VPN pushed. The
    /// answer is [`Event::Forwarding`] or [`Event::ForwardFailed`] with the
    /// same `id`, which the app chooses.
    Forward { id: u32, host: String, port: u16 },
    /// Stop accepting on forward `id` and close its connections.
    CloseForward { id: u32 },
    /// The answer to [`VpnState::NeedsResponse`] with this `challenge_id`. An
    /// answer to any other id is stale (the prompt was replaced) and refused.
    Answer { challenge_id: u32, response: Secret },
    /// Close the tunnel and exit, after [`VpnState::Down`].
    Stop,
}

/// Every line the agent writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    State {
        state: VpnState,
    },
    Forwarding {
        id: u32,
        local_port: u16,
    },
    ForwardFailed {
        id: u32,
        reason: String,
    },
    /// Diagnostics for the app's log. Never carries the configuration or a
    /// secret: the agent filters what the OpenVPN core logs before passing it on.
    Log {
        level: Level,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VpnState {
    Connecting,
    /// The tunnel is up with this address. Forwards work from here on.
    Up {
        ip: Ipv4Addr,
    },
    /// The session was lost and the core is bringing it back. Forwards stay
    /// published; connections through them fail until [`VpnState::Up`].
    Reconnecting {
        reason: String,
    },
    /// The server wants something only a person can give, usually a one-time
    /// code. Every prompt has a new id; answer with [`Command::Answer`].
    NeedsResponse {
        challenge_id: u32,
        prompt: String,
        /// Whether what is typed may be shown (`false` for a password).
        echo: bool,
    },
    /// The session is over. The agent exits right after writing this.
    Down {
        reason: DownReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DownReason {
    /// Asked to stop: [`Command::Stop`] or the app went away.
    Stopped,
    /// The server refused the credentials or the one-time code.
    AuthFailed { message: String },
    /// The profile cannot be used as written.
    InvalidProfile { message: String },
    /// The profile needs something the agent does not do (for example a
    /// certificate held in the Windows store), or the app speaks another
    /// protocol version.
    Unsupported { message: String },
    /// Anything else: network, TLS, a server that never answered.
    Failed { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

/// Write `message` as one line and flush, so the other side sees it now.
pub fn write_line<T: Serialize>(out: &mut impl Write, message: &T) -> io::Result<()> {
    serde_json::to_writer(&mut *out, message)?;
    out.write_all(b"\n")?;
    out.flush()
}

/// Read one line and parse it. `Ok(None)` at the end of the stream, which for
/// the agent means the app is gone.
pub fn read_line<T: for<'de> Deserialize<'de>>(input: &mut impl BufRead) -> io::Result<Option<T>> {
    // Zeroizing: the line holding `Start` holds the profile and its secrets.
    let mut line = Zeroizing::new(String::new());
    if input.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    serde_json::from_str(line.trim_end())
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T>(value: T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let mut buf = Vec::new();
        write_line(&mut buf, &value).unwrap();
        assert_eq!(buf.iter().filter(|b| **b == b'\n').count(), 1);
        read_line(&mut buf.as_slice()).unwrap().unwrap()
    }

    #[test]
    fn every_message_survives_one_line() {
        let start = Start {
            version: PROTOCOL_VERSION,
            ovpn: Secret::new("client\nremote vpn.example 1194\n"),
            user_pass: Some(UserPass {
                username: "u".into(),
                password: Secret::new("p"),
            }),
        };
        assert_eq!(roundtrip(start.clone()), start);

        for command in [
            Command::Forward {
                id: 1,
                host: "db.internal".into(),
                port: 5432,
            },
            Command::CloseForward { id: 1 },
            Command::Answer {
                challenge_id: 7,
                response: Secret::new("123456"),
            },
            Command::Stop,
        ] {
            assert_eq!(roundtrip(command.clone()), command);
        }

        for event in [
            Event::State {
                state: VpnState::Up {
                    ip: Ipv4Addr::new(10, 8, 0, 2),
                },
            },
            Event::State {
                state: VpnState::NeedsResponse {
                    challenge_id: 7,
                    prompt: "Code".into(),
                    echo: true,
                },
            },
            Event::State {
                state: VpnState::Down {
                    reason: DownReason::AuthFailed {
                        message: "bad code".into(),
                    },
                },
            },
            Event::Forwarding {
                id: 1,
                local_port: 50123,
            },
            Event::Log {
                level: Level::Info,
                text: "hello".into(),
            },
        ] {
            assert_eq!(roundtrip(event.clone()), event);
        }
    }

    #[test]
    fn the_end_of_input_is_not_an_error() {
        let read: Option<Command> = read_line(&mut &b""[..]).unwrap();
        assert!(read.is_none());
    }

    #[test]
    fn a_secret_never_reaches_debug_output() {
        let start = Start {
            version: PROTOCOL_VERSION,
            ovpn: Secret::new("<key>PRIVATE</key>"),
            user_pass: Some(UserPass {
                username: "u".into(),
                password: Secret::new("hunter2"),
            }),
        };
        let printed = format!("{start:?}");
        assert!(!printed.contains("PRIVATE"));
        assert!(!printed.contains("hunter2"));
        let answer = format!(
            "{:?}",
            Command::Answer {
                challenge_id: 1,
                response: Secret::new("654321"),
            }
        );
        assert!(!answer.contains("654321"));
    }

    #[test]
    fn the_wire_format_is_tagged_and_readable() {
        let mut buf = Vec::new();
        write_line(
            &mut buf,
            &Command::Forward {
                id: 3,
                host: "10.0.0.5".into(),
                port: 1433,
            },
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "{\"type\":\"forward\",\"id\":3,\"host\":\"10.0.0.5\",\"port\":1433}\n"
        );
    }
}
