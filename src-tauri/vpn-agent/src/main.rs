//! `huginndb-vpn`: one OpenVPN session, published as local TCP forwards, with
//! no network adapter, no administrator rights and no change to the machine's
//! routes. HuginnDB starts it as a child process and speaks to it over its
//! standard input and output (crate `huginndb-vpn-protocol`).
//!
//! Four threads:
//! * **main** takes standard output for the protocol, reads [`Start`], then
//!   runs the engine (smoltcp and the forwards) until the session ends, and
//!   writes the final [`VpnState::Down`].
//! * **session** parses the profile, asks for what only a person can give,
//!   and runs the OpenVPN core, whose callbacks fire on it.
//! * **control** reads the app's commands and routes them.
//! * **stopper**, once a stop is asked for, repeats it until the session ends.

mod engine;
mod ffi;
mod output;
mod redact;
mod session;
mod shared;

use crate::shared::Core;
use engine::EngineMsg;
use huginndb_vpn_protocol::{
    read_line, Command, DownReason, Level, Start, VpnState, PROTOCOL_VERSION,
};
use output::Output;
use session::SessionMsg;
use std::io::{self, BufRead, BufReader};
use std::sync::mpsc::{channel, Sender};
use std::thread;
use std::time::Duration;

fn main() {
    let out = match Output::take_stdout() {
        Ok(out) => out,
        Err(e) => {
            eprintln!("huginndb-vpn: cannot take standard output: {e}");
            std::process::exit(1);
        }
    };
    let mut input = BufReader::new(io::stdin());

    let start: Start = match read_line(&mut input) {
        Ok(Some(start)) => start,
        // The app went away before saying anything.
        Ok(None) => return,
        Err(e) => {
            down(
                &out,
                DownReason::Unsupported {
                    message: format!("the first line is not a start this agent understands: {e}"),
                },
            );
            return;
        }
    };
    if start.version != PROTOCOL_VERSION {
        down(
            &out,
            DownReason::Unsupported {
                message: format!(
                    "the app speaks protocol {} and this agent speaks {PROTOCOL_VERSION}",
                    start.version
                ),
            },
        );
        return;
    }

    let (packets_tx, packets_rx) = channel();
    let (engine_tx, engine_rx) = channel();
    let (session_tx, session_rx) = channel();
    let core: &'static Core = Box::leak(Box::new(Core::new(
        out.clone(),
        packets_tx,
        engine_tx.clone(),
    )));

    thread::Builder::new()
        .name("control".into())
        .spawn(move || control(input, core, engine_tx, session_tx))
        .expect("spawn the control thread");
    let session = thread::Builder::new()
        .name("session".into())
        .spawn(move || session::run(core, start, session_rx))
        .expect("spawn the session thread");

    engine::run(core, packets_rx, engine_rx);

    let reason = session.join().unwrap_or_else(|_| DownReason::Failed {
        message: "the VPN session crashed".into(),
    });
    down(&out, reason);
    // The control thread is blocked reading standard input; do not wait for it.
    std::process::exit(0);
}

fn down(out: &Output, reason: DownReason) {
    out.state(VpnState::Down { reason });
}

/// Reads commands until a stop or the end of input, which is the same thing:
/// the app is gone.
fn control(
    mut input: impl BufRead,
    core: &'static Core,
    engine: Sender<EngineMsg>,
    session: Sender<SessionMsg>,
) {
    loop {
        match read_line::<Command>(&mut input) {
            Ok(Some(Command::Forward { id, host, port })) => {
                let _ = engine.send(EngineMsg::Forward { id, host, port });
            }
            Ok(Some(Command::CloseForward { id })) => {
                let _ = engine.send(EngineMsg::CloseForward { id });
            }
            Ok(Some(Command::Answer {
                challenge_id,
                response,
            })) => {
                let _ = session.send(SessionMsg::Answer {
                    challenge_id,
                    response,
                });
            }
            Ok(Some(Command::Stop)) | Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                // Not the error itself: it may quote the line, and the line may be an answer.
                core.out
                    .log(Level::Warn, "ignored a line that is not a command");
            }
            Err(_) => break,
        }
    }
    let _ = session.send(SessionMsg::Stop);
    // The core only hears a stop while it is connecting or connected; one
    // asked for between two attempts is repeated until the session ends.
    while !core.finished() {
        core.request_stop();
        thread::sleep(Duration::from_millis(250));
    }
}
