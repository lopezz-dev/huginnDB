//! Reading an `.ovpn` profile at import time: what to show, what to refuse,
//! and the files it points to, folded into the profile itself.
//!
//! This is not the authority on what a profile means. The OpenVPN 3 core in
//! `huginndb-vpn` parses it again when it connects and has the last word
//! (ADR #147). What this module owns is narrower:
//!
//! * **A summary** the interface can show without the profile itself: the
//!   server, whether it signs in with a username, and the text of its static
//!   challenge.
//! * **Refusing early** what the agent cannot do (a certificate held by the
//!   operating system or a smart card, a key behind a passphrase), so the
//!   person learns it when importing rather than at the first connection.
//! * **One self-contained profile.** Many real profiles name their keys as
//!   files next to them (`ca ca.crt`, `tls-crypt ta.key`). Those files are read
//!   and written inline, so what HuginnDB seals is everything the session
//!   needs and nothing on disk can drift from it. A file of credentials
//!   (`auth-user-pass creds.txt`) is taken apart instead: the username and
//!   password go to the keychain, and the profile keeps a bare
//!   `auth-user-pass`.

use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// The largest profile, or referenced file, accepted. Real ones are a few KB.
pub const MAX_BYTES: usize = 1024 * 1024;

/// What a profile asks the person for besides its own keys.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Challenge {
    pub prompt: String,
    /// Whether what is typed may be shown.
    pub echo: bool,
}

/// What may be shown about a profile without opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// `host:port`, with the protocol when the profile names one, of the
    /// first server it tries.
    pub remote: String,
    pub needs_user_pass: bool,
    pub challenge: Option<Challenge>,
}

/// A profile ready to seal.
pub struct Imported {
    /// The profile with every referenced file inline.
    pub text: Zeroizing<String>,
    pub summary: Summary,
    /// Read from an `auth-user-pass` file, if the profile had one.
    pub credentials: Option<Credentials>,
}

pub struct Credentials {
    pub username: String,
    pub password: Zeroizing<String>,
}

/// Directives whose argument is a file that can be written inline under the
/// same name.
const INLINE_FILES: &[&str] = &[
    "ca",
    "cert",
    "key",
    "extra-certs",
    "tls-crypt",
    "tls-crypt-v2",
    "crl-verify",
];

/// Directives the agent cannot honour, with why.
const UNSUPPORTED: &[(&str, &str)] = &[
    (
        "cryptoapicert",
        "the profile uses a certificate from the Windows certificate store",
    ),
    (
        "pkcs11-id",
        "the profile uses a certificate on a smart card",
    ),
    (
        "pkcs11-providers",
        "the profile uses a certificate on a smart card",
    ),
    (
        "pkcs12",
        "the profile keeps its certificate in a PKCS#12 file",
    ),
    (
        "management-external-key",
        "the profile expects another program to hold its private key",
    ),
    (
        "management-external-cert",
        "the profile expects another program to hold its certificate",
    ),
];

/// Reads `text`, an `.ovpn` that sat in `dir`, resolving the files it names
/// with `read` (relative paths against `dir`).
pub fn import(
    text: &str,
    dir: Option<&Path>,
    read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<Imported, String> {
    if text.len() > MAX_BYTES {
        return Err("the profile is larger than 1 MB; that is not an OpenVPN profile".into());
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    let mut out = Zeroizing::new(String::with_capacity(text.len() * 2));
    let mut credentials = None;
    let mut first_remote: Option<(String, Option<String>, Option<String>)> = None;
    let mut port: Option<String> = None;
    let mut proto: Option<String> = None;
    let mut needs_user_pass = false;
    let mut challenge = None;
    // Inside an inline block (`<ca>` … `</ca>`): copied as is.
    let mut block: Option<String> = None;

    let file = |name: &str| -> Result<Zeroizing<String>, String> {
        let path = PathBuf::from(name);
        let path = match (path.is_absolute(), dir) {
            (false, Some(dir)) => dir.join(path),
            _ => path,
        };
        let bytes = Zeroizing::new(read(&path).map_err(|e| {
            format!(
                "cannot read {}, which the profile names: {e}",
                path.display()
            )
        })?);
        if bytes.len() > MAX_BYTES {
            return Err(format!("{} is larger than 1 MB", path.display()));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| format!("{} is not a text file", path.display()))?;
        Ok(Zeroizing::new(
            text.strip_prefix('\u{feff}').unwrap_or(text).to_string(),
        ))
    };

    for raw in text.lines() {
        let line = raw.trim();
        if let Some(tag) = &block {
            if line.eq_ignore_ascii_case(&format!("</{tag}>")) {
                block = None;
            } else if tag == "key" && line.contains("ENCRYPTED") {
                return Err(encrypted_key());
            }
            push_line(&mut out, raw);
            continue;
        }
        if let Some(tag) = line.strip_prefix('<').and_then(|l| l.strip_suffix('>')) {
            // A `<connection>` block holds directives (its own `remote`), not
            // data: read inside it like the rest of the file.
            if !tag.starts_with('/') && !tag.eq_ignore_ascii_case("connection") {
                if let Some((_, why)) = UNSUPPORTED
                    .iter()
                    .find(|(d, _)| tag.eq_ignore_ascii_case(d))
                {
                    return Err(unsupported(why));
                }
                block = Some(tag.to_ascii_lowercase());
            }
            push_line(&mut out, raw);
            continue;
        }
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            push_line(&mut out, raw);
            continue;
        }

        let args = split_args(line);
        let Some(directive) = args.first().map(|d| d.to_ascii_lowercase()) else {
            push_line(&mut out, raw);
            continue;
        };
        let directive = directive.trim_start_matches("--").to_string();
        if let Some((_, why)) = UNSUPPORTED.iter().find(|(d, _)| *d == directive) {
            return Err(unsupported(why));
        }
        let arg = args.get(1).map(String::as_str);
        let inline_arg = arg.filter(|a| !a.eq_ignore_ascii_case("[inline]"));

        match directive.as_str() {
            "remote" if first_remote.is_none() => {
                if let Some(host) = arg {
                    first_remote =
                        Some((host.to_string(), args.get(2).cloned(), args.get(3).cloned()));
                }
                push_line(&mut out, raw);
            }
            "port" => {
                port = arg.map(str::to_string);
                push_line(&mut out, raw);
            }
            "proto" => {
                proto = arg.map(str::to_string);
                push_line(&mut out, raw);
            }
            "askpass" => {
                return Err(encrypted_key());
            }
            "auth-user-pass" => {
                needs_user_pass = true;
                if let Some(name) = inline_arg {
                    let creds = file(name)?;
                    let mut lines = creds.lines();
                    let username = lines.next().unwrap_or("").trim().to_string();
                    let password = Zeroizing::new(lines.next().unwrap_or("").to_string());
                    if username.is_empty() {
                        return Err(format!(
                            "{name}, the profile's credentials file, has no username"
                        ));
                    }
                    credentials = Some(Credentials { username, password });
                }
                out.push_str("auth-user-pass\n");
            }
            "static-challenge" => {
                if let Some(prompt) = arg {
                    challenge = Some(Challenge {
                        prompt: prompt.to_string(),
                        echo: args.get(2).is_some_and(|e| e == "1"),
                    });
                }
                push_line(&mut out, raw);
            }
            "tls-auth" => match inline_arg {
                Some(name) => {
                    let body = file(name)?;
                    push_block(&mut out, "tls-auth", &body);
                    if let Some(direction) = args.get(2) {
                        out.push_str(&format!("key-direction {direction}\n"));
                    }
                }
                None => push_line(&mut out, raw),
            },
            d if INLINE_FILES.contains(&d) => match inline_arg {
                Some(name) => {
                    let body = file(name)?;
                    if d == "key" && body.contains("ENCRYPTED") {
                        return Err(encrypted_key());
                    }
                    push_block(&mut out, d, &body);
                }
                None => push_line(&mut out, raw),
            },
            _ => push_line(&mut out, raw),
        }
    }

    let Some((host, remote_port, remote_proto)) = first_remote else {
        return Err("the profile names no server (`remote`)".into());
    };
    let port = remote_port.or(port).unwrap_or_else(|| "1194".into());
    let proto = remote_proto.or(proto);
    let remote = match proto {
        Some(proto) => format!("{host}:{port} ({proto})"),
        None => format!("{host}:{port}"),
    };

    Ok(Imported {
        text: out,
        summary: Summary {
            remote,
            needs_user_pass,
            challenge,
        },
        credentials,
    })
}

fn unsupported(why: &str) -> String {
    format!("{why}, which HuginnDB's VPN does not support yet")
}

fn encrypted_key() -> String {
    "the profile's private key is protected by a passphrase, which HuginnDB's VPN does not \
     support yet"
        .into()
}

fn push_line(out: &mut String, line: &str) {
    out.push_str(line.trim_end_matches('\r'));
    out.push('\n');
}

fn push_block(out: &mut String, tag: &str, body: &str) {
    out.push_str(&format!("<{tag}>\n"));
    out.push_str(body.trim_end());
    out.push_str(&format!("\n</{tag}>\n"));
}

/// Splits a directive's line into arguments the way OpenVPN does: by
/// whitespace, with double or single quotes holding spaces and a backslash
/// escaping the next character inside double quotes.
fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_arg = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            (None, c) => {
                current.push(c);
                in_arg = true;
            }
        }
    }
    if in_arg {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn files(map: &[(&str, &str)]) -> impl Fn(&Path) -> std::io::Result<Vec<u8>> {
        let map: HashMap<PathBuf, Vec<u8>> = map
            .iter()
            .map(|(p, b)| (PathBuf::from(p), b.as_bytes().to_vec()))
            .collect();
        move |p: &Path| {
            map.get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
        }
    }

    fn no_files() -> impl Fn(&Path) -> std::io::Result<Vec<u8>> {
        files(&[])
    }

    const INLINE: &str = "client\nremote vpn.example 1194 udp\n<ca>\n-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n</ca>\n";

    #[test]
    fn an_inline_profile_is_summarised_and_kept_as_is() {
        let imported = import(INLINE, None, &no_files()).unwrap();
        assert_eq!(imported.summary.remote, "vpn.example:1194 (udp)");
        assert!(!imported.summary.needs_user_pass);
        assert_eq!(imported.summary.challenge, None);
        assert_eq!(imported.text.as_str(), INLINE);
    }

    #[test]
    fn the_port_and_protocol_fall_back_to_their_own_directives() {
        let s = import(
            "remote vpn.example\nport 443\nproto tcp-client\n",
            None,
            &no_files(),
        )
        .unwrap()
        .summary;
        assert_eq!(s.remote, "vpn.example:443 (tcp-client)");
        let s = import("remote vpn.example\n", None, &no_files())
            .unwrap()
            .summary;
        assert_eq!(s.remote, "vpn.example:1194");
    }

    #[test]
    fn files_named_next_to_the_profile_are_written_inline() {
        let dir = Path::new("/profiles");
        let read = files(&[
            ("/profiles/ca.crt", "CA-PEM\n"),
            ("/profiles/keys/client.key", "KEY-PEM\n"),
            ("/abs/ta.key", "TA-KEY\n"),
        ]);
        let text = "remote vpn.example\nca ca.crt\nkey keys/client.key\ntls-auth /abs/ta.key 1\n";
        let imported = import(text, Some(dir), &read).unwrap();
        assert_eq!(
            imported.text.as_str(),
            "remote vpn.example\n<ca>\nCA-PEM\n</ca>\n<key>\nKEY-PEM\n</key>\n<tls-auth>\nTA-KEY\n</tls-auth>\nkey-direction 1\n"
        );
    }

    #[test]
    fn a_credentials_file_goes_to_the_keychain_not_the_profile() {
        let read = files(&[("/p/creds.txt", "alice\ns3cret\n")]);
        let imported = import(
            "remote vpn.example\nauth-user-pass creds.txt\n",
            Some(Path::new("/p")),
            &read,
        )
        .unwrap();
        assert!(imported.summary.needs_user_pass);
        assert_eq!(
            imported.text.as_str(),
            "remote vpn.example\nauth-user-pass\n"
        );
        let creds = imported.credentials.unwrap();
        assert_eq!(creds.username, "alice");
        assert_eq!(creds.password.as_str(), "s3cret");
    }

    #[test]
    fn a_static_challenge_is_read_with_its_quoted_prompt() {
        let s = import(
            "remote vpn.example\nauth-user-pass\nstatic-challenge \"Enter your code\" 1\n",
            None,
            &no_files(),
        )
        .unwrap()
        .summary;
        assert!(s.needs_user_pass);
        assert_eq!(
            s.challenge,
            Some(Challenge {
                prompt: "Enter your code".into(),
                echo: true
            })
        );
    }

    #[test]
    fn what_the_agent_cannot_do_is_refused_at_import() {
        for text in [
            "remote v\ncryptoapicert \"SUBJ:me\"\n",
            "remote v\npkcs12 client.p12\n",
            "remote v\n<pkcs12>\nAAAA\n</pkcs12>\n",
            "remote v\nmanagement-external-key\n",
            "remote v\naskpass pass.txt\n",
            "remote v\n<key>\n-----BEGIN ENCRYPTED PRIVATE KEY-----\n</key>\n",
        ] {
            assert!(import(text, None, &no_files()).is_err(), "{text}");
        }
    }

    #[test]
    fn a_missing_file_or_server_is_a_clear_error() {
        let e = import(
            "remote v\nca missing.crt\n",
            Some(Path::new("/p")),
            &no_files(),
        )
        .err()
        .unwrap();
        assert!(e.contains("missing.crt"), "{e}");
        let e = import("client\n", None, &no_files()).err().unwrap();
        assert!(e.contains("remote"), "{e}");
    }

    #[test]
    fn comments_inline_markers_and_a_bom_are_left_alone() {
        let text = "\u{feff}# remote not.this\nremote vpn.example\nca [inline]\n<ca>\nX\n</ca>\n";
        let imported = import(text, None, &no_files()).unwrap();
        assert_eq!(imported.summary.remote, "vpn.example:1194");
        assert!(imported.text.starts_with("# remote not.this\n"));
    }

    #[test]
    fn arguments_split_like_openvpn() {
        assert_eq!(
            split_args(r#"static-challenge "say \"hi\" now" 0"#),
            ["static-challenge", "say \"hi\" now", "0"]
        );
        assert_eq!(split_args("ca 'my file.crt'"), ["ca", "my file.crt"]);
    }
}
