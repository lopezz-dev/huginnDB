//! The session thread: parse the profile, sign in, run the core, and decide
//! after each attempt whether to try again or end the session.
//!
//! The core reconnects on its own after a lost connection; an attempt ends
//! only when the core gives up. Two endings are worth another attempt, and
//! both need the person: the server asked a question (a dynamic challenge), or
//! a session that was up was refused when it reconnected, which is what
//! happens when the server's auth token expires and the one-time code must be
//! typed again. A refusal before the tunnel ever came up is final: asking
//! again would retry a wrong password, and a directory that locks accounts
//! after a few failures would lock this one.

use crate::ffi::{self, Challenge, Shim};
use crate::shared::{Attempt, Core};
use huginndb_vpn_protocol::{DownReason, Level, Secret, Start, VpnState};
use std::sync::mpsc::Receiver;
use zeroize::Zeroizing;

/// What the control thread passes to the session.
pub enum SessionMsg {
    Answer { challenge_id: u32, response: Secret },
    Stop,
}

/// How many attempts in a row may end without the tunnel coming up before the
/// session gives up. Each one cost the person an answer.
const ROUNDS_WITHOUT_UP: u32 = 3;

pub fn run(core: &'static Core, start: Start, answers: Receiver<SessionMsg>) -> DownReason {
    let mut session = Session {
        core,
        start,
        answers,
        challenge_id: 0,
    };
    let reason = session.run();
    core.mark_finished();
    reason
}

struct Session {
    core: &'static Core,
    start: Start,
    answers: Receiver<SessionMsg>,
    challenge_id: u32,
}

/// What the session does after an attempt ended.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Down(DownReason),
    /// Answer the server's dynamic challenge, whose cookie this is.
    Answer(Zeroizing<String>),
    /// Sign in again from the start.
    SignInAgain,
}

impl Session {
    fn run(&mut self) -> DownReason {
        let mut cookie: Option<Zeroizing<String>> = None;
        let mut rounds = 0;
        loop {
            if self.core.stopping() {
                return DownReason::Stopped;
            }
            self.core.out.state(VpnState::Connecting);
            let result = match self.attempt(cookie.take()) {
                Ok(result) => result,
                Err(reason) => return reason,
            };
            let attempt = self.core.take_attempt();
            rounds = if attempt.was_up { 0 } else { rounds + 1 };
            match decide(self.core.stopping(), result, attempt, rounds) {
                Next::Down(reason) => return reason,
                Next::Answer(next) => cookie = Some(next),
                Next::SignInAgain => self.core.out.log(
                    Level::Info,
                    "the VPN server refused to resume the session; signing in again",
                ),
            }
        }
    }

    /// One attempt: a fresh core, credentials, and the session until it ends.
    /// `Err` ends the session before connecting.
    fn attempt(
        &mut self,
        cookie: Option<Zeroizing<String>>,
    ) -> Result<Result<(), String>, DownReason> {
        let (mut shim, eval) = Shim::new(self.start.ovpn.expose(), self.core.callbacks())
            .map_err(|message| DownReason::InvalidProfile { message })?;

        // A copy (wiped on drop like the original): asking below needs `self`.
        let user_pass = self.start.user_pass.clone();
        let user_pass = user_pass.as_ref();
        if !eval.autologin && user_pass.is_none() {
            return Err(DownReason::InvalidProfile {
                message: "the profile signs in with a username and password, and none were given"
                    .into(),
            });
        }

        let response = match (&cookie, &eval.static_challenge) {
            (Some(cookie), _) => {
                let challenge =
                    ffi::parse_dynamic_challenge(cookie).ok_or_else(|| DownReason::Failed {
                        message: "the VPN server asked a question the agent cannot read".into(),
                    })?;
                Some(self.ask(&challenge)?)
            }
            (None, Some(challenge)) => Some(self.ask(challenge)?),
            (None, None) => None,
        };
        if response.is_some() {
            self.core.out.state(VpnState::Connecting);
        }

        shim.provide_creds(
            user_pass.map(|u| u.username.as_str()),
            user_pass.map(|u| u.password.expose()),
            response.as_ref().map(Secret::expose),
            cookie.as_deref().map(String::as_str),
        )
        .map_err(|message| DownReason::InvalidProfile { message })?;

        self.core.begin_attempt();
        self.core.remote.set(shim.remote());
        // A stop asked for between the check at the top of the loop and this
        // point found no shim to stop; the control thread keeps asking until
        // the session ends, so the core still hears it.
        let result = if self.core.stopping() {
            Ok(())
        } else {
            shim.connect()
        };
        self.core.remote.clear();
        drop(shim);
        Ok(result)
    }

    /// Ask the person and wait for the answer, or for a stop.
    fn ask(&mut self, challenge: &Challenge) -> Result<Secret, DownReason> {
        self.challenge_id += 1;
        let id = self.challenge_id;
        self.core.out.state(VpnState::NeedsResponse {
            challenge_id: id,
            prompt: challenge.prompt.clone(),
            echo: challenge.echo,
        });
        loop {
            match self.answers.recv() {
                Ok(SessionMsg::Answer {
                    challenge_id,
                    response,
                }) if challenge_id == id => return Ok(response),
                Ok(SessionMsg::Answer { challenge_id, .. }) => self.core.out.log(
                    Level::Warn,
                    format!(
                        "ignored an answer to challenge {challenge_id}; the current one is {id}"
                    ),
                ),
                Ok(SessionMsg::Stop) | Err(_) => return Err(DownReason::Stopped),
            }
        }
    }
}

/// After an attempt ended: end the session or try again, and how.
/// `rounds` counts the attempts in a row, this one included, that never got
/// the tunnel up.
fn decide(stopping: bool, result: Result<(), String>, attempt: Attempt, rounds: u32) -> Next {
    if stopping {
        return Next::Down(DownReason::Stopped);
    }
    if let Some(message) = attempt.unsupported {
        return Next::Down(DownReason::Unsupported { message });
    }
    if let Some(cookie) = attempt.dynamic_cookie {
        return if rounds >= ROUNDS_WITHOUT_UP {
            Next::Down(DownReason::Failed {
                message: format!("the VPN server kept asking questions; gave up after {ROUNDS_WITHOUT_UP} answers"),
            })
        } else {
            Next::Answer(cookie)
        };
    }
    if let Some(message) = attempt.auth_failed {
        return if attempt.was_up {
            Next::SignInAgain
        } else {
            Next::Down(DownReason::AuthFailed { message })
        };
    }
    let message = match result {
        Err(error) if !error.is_empty() => error,
        _ => attempt
            .fatal
            .unwrap_or_else(|| "the VPN server ended the session".into()),
    };
    Next::Down(DownReason::Failed { message })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(attempt: Attempt) -> Next {
        decide(false, Err("connection failed".into()), attempt, 1)
    }

    #[test]
    fn a_stop_wins_over_whatever_else_the_attempt_said() {
        let attempt = Attempt {
            auth_failed: Some("no".into()),
            ..Attempt::default()
        };
        assert_eq!(
            decide(true, Ok(()), attempt, 1),
            Next::Down(DownReason::Stopped)
        );
    }

    #[test]
    fn a_refusal_before_the_tunnel_came_up_is_final() {
        let next = ended(Attempt {
            auth_failed: Some("the VPN server refused the sign-in".into()),
            ..Attempt::default()
        });
        assert_eq!(
            next,
            Next::Down(DownReason::AuthFailed {
                message: "the VPN server refused the sign-in".into()
            })
        );
    }

    #[test]
    fn a_refusal_after_the_tunnel_was_up_signs_in_again() {
        let next = ended(Attempt {
            was_up: true,
            auth_failed: Some("token expired".into()),
            ..Attempt::default()
        });
        assert_eq!(next, Next::SignInAgain);
    }

    #[test]
    fn a_dynamic_challenge_is_answered_until_the_rounds_run_out() {
        let attempt = || Attempt {
            dynamic_cookie: Some(Zeroizing::new("CRV1:R,E:abc:dXNlcg==:Code".into())),
            ..Attempt::default()
        };
        assert!(matches!(
            decide(false, Err(String::new()), attempt(), 1),
            Next::Answer(_)
        ));
        assert!(matches!(
            decide(false, Err(String::new()), attempt(), ROUNDS_WITHOUT_UP),
            Next::Down(DownReason::Failed { .. })
        ));
    }

    #[test]
    fn a_profile_the_agent_cannot_serve_is_unsupported() {
        let next = ended(Attempt {
            unsupported: Some("web sign-in".into()),
            ..Attempt::default()
        });
        assert_eq!(
            next,
            Next::Down(DownReason::Unsupported {
                message: "web sign-in".into()
            })
        );
    }

    #[test]
    fn any_other_end_is_a_failure_with_the_cores_words() {
        assert_eq!(
            ended(Attempt::default()),
            Next::Down(DownReason::Failed {
                message: "connection failed".into()
            })
        );
        let next = decide(
            false,
            Ok(()),
            Attempt {
                fatal: Some("CONNECTION_TIMEOUT".into()),
                ..Attempt::default()
            },
            1,
        );
        assert_eq!(
            next,
            Next::Down(DownReason::Failed {
                message: "CONNECTION_TIMEOUT".into()
            })
        );
    }
}
