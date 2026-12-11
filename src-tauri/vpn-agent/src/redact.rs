//! What of the OpenVPN core's log may reach the app.
//!
//! The core logs freely: options it was pushed, the steps of authentication.
//! The app writes these lines to its own log, which a person may paste into an
//! issue, so a line that may hold a secret is withheld whole rather than
//! trimmed: a pattern that misses one spelling would leak it.

/// Words that put a line under suspicion, compared lowercase. Deliberately
/// broad: a withheld line costs a little diagnosis, a leaked one costs a
/// credential.
const SUSPECT: &[&str] = &[
    "auth-token",
    "password",
    "passwd",
    "private key",
    "<key>",
    "<tls-auth>",
    "<tls-crypt",
    "<secret>",
    "session-id",
    "session_id",
    "challenge",
    "response",
    "cookie",
    "secret",
];

pub const WITHHELD: &str = "[a line of the OpenVPN core's log was withheld: it may hold a secret]";

/// The line to pass on for one core log line, or `None` for an empty one.
pub fn core_log_line(text: &str) -> Option<String> {
    let line = text.trim_end();
    if line.trim().is_empty() {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    if SUSPECT.iter().any(|word| lower.contains(word)) {
        return Some(WITHHELD.to_string());
    }
    Some(line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ordinary_line_passes_through() {
        assert_eq!(
            core_log_line("Contacting 203.0.113.7:1194 via UDP\n").as_deref(),
            Some("Contacting 203.0.113.7:1194 via UDP")
        );
    }

    #[test]
    fn a_line_that_may_hold_a_secret_is_withheld_whole() {
        for line in [
            "PUSH_REPLY,route 10.0.0.0 255.0.0.0,auth-token SESS_ID_abc123",
            "Creds: Username/Password",
            "Session-ID: 0123456789",
            "<key>\n-----BEGIN PRIVATE KEY-----",
            "CHALLENGE: SC:1,Enter code",
            "Dynamic Challenge Response: 1234",
        ] {
            assert_eq!(core_log_line(line).as_deref(), Some(WITHHELD), "{line}");
        }
    }

    #[test]
    fn an_empty_line_is_dropped() {
        assert_eq!(core_log_line("  \n"), None);
    }
}
