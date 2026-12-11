//! What the OpenVPN core's callbacks touch, and the callbacks themselves.
//!
//! The core calls back on the session thread, in the middle of its own event
//! loop: a callback only records, forwards or reports, and never blocks.

use crate::engine::{EngineMsg, TunConfig};
use crate::ffi::{self, Callbacks, Remote};
use crate::output::Output;
use crate::redact;
use huginndb_vpn_protocol::{Level, VpnState};
use std::ffi::{c_char, c_int, c_void};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use zeroize::Zeroizing;

/// Shared by the session, the engine, the control thread and the core's
/// callbacks. Lives as long as the process.
pub struct Core {
    pub out: Output,
    pub remote: Remote,
    packets: Mutex<Sender<Vec<u8>>>,
    engine: Mutex<Sender<EngineMsg>>,
    stopping: AtomicBool,
    finished: AtomicBool,
    attempt: Mutex<Attempt>,
}

/// What one connection attempt said about how it ended. Reset before each.
#[derive(Default)]
pub struct Attempt {
    /// The tunnel came up during this attempt.
    pub was_up: bool,
    /// The server asked for a response (DYNAMIC_CHALLENGE): its cookie.
    pub dynamic_cookie: Option<Zeroizing<String>>,
    pub auth_failed: Option<String>,
    /// The server wants something the agent does not do.
    pub unsupported: Option<String>,
    /// The last fatal event, as text.
    pub fatal: Option<String>,
}

impl Core {
    pub fn new(out: Output, packets: Sender<Vec<u8>>, engine: Sender<EngineMsg>) -> Self {
        Self {
            out,
            remote: Remote::default(),
            packets: Mutex::new(packets),
            engine: Mutex::new(engine),
            stopping: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            attempt: Mutex::new(Attempt::default()),
        }
    }

    pub fn callbacks(&'static self) -> Callbacks {
        Callbacks {
            ctx: self as *const Core as *mut c_void,
            on_log,
            on_event,
            on_tun_up,
            on_packet,
        }
    }

    /// Asked to stop: by the app, or because the app is gone.
    pub fn request_stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.remote.stop();
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    pub fn mark_finished(&self) {
        self.finished.store(true, Ordering::SeqCst);
    }

    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    pub fn begin_attempt(&self) {
        *self.attempt() = Attempt::default();
    }

    pub fn take_attempt(&self) -> Attempt {
        std::mem::take(&mut *self.attempt())
    }

    fn attempt(&self) -> std::sync::MutexGuard<'_, Attempt> {
        self.attempt.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn to_engine(&self, msg: EngineMsg) {
        let _ = self
            .engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(msg);
    }

    fn event(&'static self, name: &str, info: &str, error: bool, fatal: bool) {
        // A dynamic challenge's info is a cookie the server will check: never
        // log it. Every other event's info goes through the same filter as the
        // core's log.
        let shown = match name {
            "DYNAMIC_CHALLENGE" => None,
            _ => redact::core_log_line(info),
        };
        self.out.log(
            if error { Level::Warn } else { Level::Debug },
            match &shown {
                Some(info) => format!("OpenVPN event {name}: {info}"),
                None => format!("OpenVPN event {name}"),
            },
        );

        let mut attempt = self.attempt();
        match name {
            "DYNAMIC_CHALLENGE" => attempt.dynamic_cookie = Some(Zeroizing::new(info.to_string())),
            "AUTH_FAILED" => attempt.auth_failed = Some(auth_message(info)),
            "RECONNECTING" if attempt.was_up => {
                drop(attempt);
                self.out.state(VpnState::Reconnecting {
                    reason: shown
                        .unwrap_or_else(|| "the connection to the VPN server was lost".into()),
                });
                return;
            }
            "INFO" | "AUTH_PENDING" if needs_a_browser(info) => {
                attempt.unsupported =
                    Some("the VPN server asks for a sign-in in a web browser, which HuginnDB does not do yet".into());
                drop(attempt);
                // The core would wait for that sign-in until it timed out.
                // Stopping it from its own thread is not supported, so ask
                // from another one.
                std::thread::spawn(move || self.remote.stop());
                return;
            }
            _ => {}
        }
        if fatal {
            attempt.fatal = Some(match shown {
                Some(info) => format!("{name}: {info}"),
                None => name.to_string(),
            });
        }
    }

    fn tun_up(&self, config: TunConfig) {
        self.attempt().was_up = true;
        self.to_engine(EngineMsg::TunUp(config));
    }
}

/// What a person should read for an AUTH_FAILED: the server's reason, if it
/// gave one that carries no secret.
fn auth_message(info: &str) -> String {
    match redact::core_log_line(info) {
        Some(reason) if reason != redact::WITHHELD => {
            format!("the VPN server refused the sign-in: {reason}")
        }
        _ => "the VPN server refused the sign-in".into(),
    }
}

/// OpenVPN's pending-authentication forms that open a browser page.
fn needs_a_browser(info: &str) -> bool {
    ["OPEN_URL:", "WEB_AUTH:", "CR_TEXT:"]
        .iter()
        .any(|prefix| info.starts_with(prefix))
}

/// The DNS servers the shim lists, as a comma-separated string.
pub fn parse_dns(list: &str) -> Vec<Ipv4Addr> {
    list.split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect()
}

fn core_of(ctx: *mut c_void) -> &'static Core {
    // SAFETY: ctx is the `&'static Core` that `Core::callbacks` handed out.
    unsafe { &*(ctx as *const Core) }
}

extern "C" fn on_log(ctx: *mut c_void, text: *const c_char) {
    // SAFETY: the shim passes a NUL-terminated string valid for the call.
    let text = unsafe { ffi::callback_text(text) };
    if let Some(line) = redact::core_log_line(&text) {
        core_of(ctx).out.log(Level::Info, line);
    }
}

extern "C" fn on_event(
    ctx: *mut c_void,
    name: *const c_char,
    info: *const c_char,
    error: c_int,
    fatal: c_int,
) {
    // SAFETY: as above.
    let (name, info) = unsafe { (ffi::callback_text(name), ffi::callback_text(info)) };
    core_of(ctx).event(&name, &info, error != 0, fatal != 0);
}

extern "C" fn on_tun_up(
    ctx: *mut c_void,
    ip4: *const c_char,
    prefix: c_int,
    mtu: c_int,
    dns4: *const c_char,
) {
    let core = core_of(ctx);
    // SAFETY: as above.
    let (ip4, dns4) = unsafe { (ffi::callback_text(ip4), ffi::callback_text(dns4)) };
    let Ok(ip) = ip4.parse::<Ipv4Addr>() else {
        core.out.log(
            Level::Error,
            format!(
                "the VPN server pushed no usable IPv4 address ({ip4:?}); only IPv4 is supported"
            ),
        );
        return;
    };
    let prefix = match u8::try_from(prefix) {
        Ok(p @ 1..=32) => p,
        _ => {
            core.out.log(
                Level::Error,
                format!("the VPN server pushed an invalid prefix /{prefix}"),
            );
            return;
        }
    };
    core.tun_up(TunConfig {
        ip,
        prefix,
        mtu: usize::try_from(mtu)
            .ok()
            .filter(|m| *m >= 576)
            .unwrap_or(1500),
        dns: parse_dns(&dns4),
    });
}

extern "C" fn on_packet(ctx: *mut c_void, data: *const u8, len: usize) {
    // SAFETY: the shim passes a buffer of `len` bytes valid for the call.
    let packet = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    let _ = core_of(ctx)
        .packets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(packet);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pushed_dns_list_keeps_only_ipv4_addresses() {
        assert_eq!(
            parse_dns("10.8.0.1, 1.1.1.1,fe80::1,,junk"),
            vec![Ipv4Addr::new(10, 8, 0, 1), Ipv4Addr::new(1, 1, 1, 1)]
        );
        assert!(parse_dns("").is_empty());
    }

    #[test]
    fn a_refusal_keeps_the_servers_reason_unless_it_may_hold_a_secret() {
        assert_eq!(
            auth_message("account locked"),
            "the VPN server refused the sign-in: account locked"
        );
        assert_eq!(
            auth_message("bad password for x"),
            "the VPN server refused the sign-in"
        );
        assert_eq!(auth_message(""), "the VPN server refused the sign-in");
    }

    #[test]
    fn a_web_sign_in_is_recognised() {
        assert!(needs_a_browser("OPEN_URL:https://vpn.example/auth"));
        assert!(needs_a_browser("WEB_AUTH::https://vpn.example/auth"));
        assert!(!needs_a_browser("some other info"));
    }
}
