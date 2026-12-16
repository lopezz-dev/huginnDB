//! Running a `mongosh` script once, non-interactively — what a script tab's
//! Run does (ADR #151).
//!
//! The terminal ([`super::session`]) keeps an interactive `mongosh` open in a
//! pseudo-terminal for as long as its tab lives. A script tab wants the other
//! thing: start `mongosh`, run the buffer, collect what it printed, end. So
//! this is a plain child process with piped stdio — no PTY, no session in the
//! registry — signed in exactly as the terminal signs in: the same URI from
//! the open pool, carried in the environment, and the same bootstrap passed to
//! `--eval` ([`super::mongosh::BOOTSTRAP`]), which `mongosh` runs before the
//! file and in the same context.
//!
//! **The script travels in a file.** On the command line it would be readable
//! by every user of the machine and capped at 32 767 characters on Windows;
//! piped to stdin, `mongosh` treats it as typed input and echoes a prompt for
//! every line. The file is created under the app's local data directory (not
//! the roaming config directory, which a domain profile copies to a server),
//! named at random, and removed when the run ends whatever happened —
//! [`sweep_leftovers`] clears what a crash left behind.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::app_identity::APP_DIR;
use crate::error::{AppError, AppResult};
use crate::runs::StopSignal;

/// How much of each stream is kept. A script that prints more is still run to
/// the end — the rest is read and dropped so the child never blocks on a full
/// pipe — and the outcome says it was cut.
pub const OUTPUT_CAP: usize = 4 * 1024 * 1024;

/// How the run ended. An enum rather than an exit code plus flags, so a
/// stopped run cannot also claim an exit code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ScriptEnd {
    /// `mongosh` exited by itself: `0` when the script ran through, `1` when
    /// it threw or did not parse.
    Exited { code: i32 },
    /// Stopped by the person (`cancel_query`). Whatever the script had
    /// written before that stays written.
    Stopped,
    /// Ended without an exit code — killed from outside, on Unix by a signal.
    Killed,
}

/// What a run printed and how it ended.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptOutcome {
    pub stdout: String,
    pub stderr: String,
    pub end: ScriptEnd,
    /// `stdout` or `stderr` was longer than [`OUTPUT_CAP`] and was cut.
    pub truncated: bool,
    pub duration_ms: u64,
}

/// Where the temporary script files live: the app's local data directory,
/// beside the `mongosh` HuginnDB may have downloaded. `APP_DIR` keeps a canary
/// build's files apart (ADR #26).
fn scripts_dir() -> AppResult<PathBuf> {
    dirs::data_local_dir()
        .map(|d| d.join(APP_DIR).join("mongosh-scripts"))
        .ok_or_else(|| AppError::Terminal("no local data directory available".into()))
}

/// The script on disk for the length of one run. Removed on drop, so an
/// error, a Stop or a panic all leave nothing behind.
struct ScriptFile(PathBuf);

impl ScriptFile {
    fn create(dir: &Path, script: &str) -> AppResult<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{}.js", uuid::Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        // From here on the guard owns the path, so a failed write is cleaned
        // up too.
        let guard = Self(path);
        file.write_all(script.as_bytes())?;
        file.flush()?;
        Ok(guard)
    }
}

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Remove the script files a previous run of the app left behind — it crashed
/// or was killed mid-run, so no guard ran. Called once at startup, before any
/// script can run. Best effort: a file that will not go is tried again next
/// launch.
pub fn sweep_leftovers() {
    let Ok(dir) = scripts_dir() else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "js") {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Run `script` once with `program` (a `mongosh`), signed in with `uri` and
/// switched to `database` when one is given, until it ends or `stop` is
/// asked for.
pub async fn run(
    program: &Path,
    uri: &str,
    database: Option<&str>,
    script: &str,
    stop: &StopSignal,
) -> AppResult<ScriptOutcome> {
    run_in(&scripts_dir()?, program, uri, database, script, stop).await
}

async fn run_in(
    dir: &Path,
    program: &Path,
    uri: &str,
    database: Option<&str>,
    script: &str,
    stop: &StopSignal,
) -> AppResult<ScriptOutcome> {
    let file = ScriptFile::create(dir, script)?;
    let started = Instant::now();

    let mut cmd = tokio::process::Command::new(program);
    cmd.args(super::mongosh::script_args(&file.0))
        .env(super::mongosh::URI_ENV, uri)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match database.map(str::trim).filter(|d| !d.is_empty()) {
        Some(db) => cmd.env(super::mongosh::DB_ENV, db),
        None => cmd.env_remove(super::mongosh::DB_ENV),
    };
    if let Some(home) = dirs::home_dir() {
        cmd.current_dir(home);
    }
    #[cfg(windows)]
    {
        // A GUI app starting a console program: without this a console window
        // flashes on the desktop for every run.
        cmd.creation_flags(crate::updater::process::CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Terminal(format!("could not start mongosh: {e}")))?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let out_task = tokio::spawn(read_capped(stdout, OUTPUT_CAP));
    let err_task = tokio::spawn(read_capped(stderr, OUTPUT_CAP));

    let end = tokio::select! {
        status = child.wait() => match status?.code() {
            Some(code) => ScriptEnd::Exited { code },
            None => ScriptEnd::Killed,
        },
        _ = stop.requested() => {
            // Killing closes the pipes, so both readers reach end-of-stream.
            let _ = child.kill().await;
            ScriptEnd::Stopped
        }
    };

    let (out, out_cut) = out_task
        .await
        .map_err(|e| AppError::Terminal(e.to_string()))??;
    let (err, err_cut) = err_task
        .await
        .map_err(|e| AppError::Terminal(e.to_string()))??;
    drop(file);

    Ok(ScriptOutcome {
        stdout: strip_ansi(&String::from_utf8_lossy(&out)),
        stderr: strip_ansi(&String::from_utf8_lossy(&err)),
        end,
        truncated: out_cut || err_cut,
        duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
    })
}

/// Everything `reader` yields, keeping the first `cap` bytes; `true` when
/// there was more. Reads to the end either way, so the writer never blocks.
async fn read_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> AppResult<(Vec<u8>, bool)> {
    let mut kept = Vec::new();
    let mut cut = false;
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            return Ok((kept, cut));
        }
        let room = cap.saturating_sub(kept.len());
        if n > room {
            cut = true;
        }
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
}

/// `text` without terminal escape sequences. `mongosh` colours a syntax
/// error's code frame even when its output is a pipe, and neither `NO_COLOR`
/// nor `FORCE_COLOR=0` stops it (checked against 2.13.0); the tab shows plain
/// text, so the sequences are removed here.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameters and intermediates up to a final byte @–~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: up to BEL or ST (ESC \).
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // Any other escape is two characters long.
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::RunRegistry;
    use std::sync::Arc;

    #[test]
    fn colour_codes_are_removed_and_the_text_is_kept() {
        let coloured = "SyntaxError: x\n\u{1b}[0m\u{1b}[31m\u{1b}[1m>\u{1b}[22m\u{1b}[39m\u{1b}[90m 1 |\u{1b}[39m const";
        assert_eq!(strip_ansi(coloured), "SyntaxError: x\n> 1 | const");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}plain"), "plain");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{1b}\\plain"), "plain");
        assert_eq!(strip_ansi("ñandú — ok"), "ñandú — ok");
    }

    #[tokio::test]
    async fn output_past_the_cap_is_cut_and_still_read_to_the_end() {
        let data = vec![b'x'; 20_000];
        let (kept, cut) = read_capped(&data[..], 1000).await.unwrap();
        assert_eq!(kept.len(), 1000);
        assert!(cut);
        let (kept, cut) = read_capped(&data[..], 20_000).await.unwrap();
        assert_eq!(kept.len(), 20_000);
        assert!(!cut);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("huginndb-oneshot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_script_file_is_gone_once_its_guard_drops() {
        let dir = scratch("guard");
        let file = ScriptFile::create(&dir, "print(1)").unwrap();
        let path = file.0.clone();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "print(1)");
        assert_eq!(path.extension().unwrap(), "js");
        drop(file);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_program_that_cannot_start_leaves_no_script_behind() {
        let dir = scratch("nostart");
        let registry = Arc::new(RunRegistry::default());
        let run = registry.start("r".into()).unwrap();
        let err = run_in(
            &dir,
            Path::new("definitely-not-a-mongosh-binary"),
            "mongodb://127.0.0.1",
            None,
            "print(1)",
            &run.signal(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("could not start mongosh"), "{err}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The `mongosh` to run the live tests with: `HUGINNDB_TEST_MONGOSH`, else
    /// whatever `locate` finds.
    fn mongosh() -> PathBuf {
        std::env::var_os("HUGINNDB_TEST_MONGOSH")
            .map(PathBuf::from)
            .unwrap_or_else(|| super::super::mongosh::locate("").expect("a mongosh"))
    }

    /// Against a real server: `HUGINNDB_TEST_MONGO_URI` (no database in it),
    /// e.g. `mongodb://127.0.0.1:27099`. Signs in through the bootstrap,
    /// switches database, writes, reads back with `printjson`, reports a
    /// thrown error and stops a script that never ends.
    #[tokio::test]
    #[ignore = "needs a MongoDB server and mongosh"]
    async fn live_a_script_runs_once_signed_in_and_can_be_stopped() {
        let uri = std::env::var("HUGINNDB_TEST_MONGO_URI").expect("HUGINNDB_TEST_MONGO_URI");
        let program = mongosh();
        let dir = scratch("live");
        let registry = Arc::new(RunRegistry::default());

        let script = r#"
            const coll = db.getCollection("oneshot_live");
            coll.drop();
            const docs = [];
            for (let i = 0; i < 3; i++) { docs.push({ i, label: "n" + i }); }
            coll.insertMany(docs);
            let total = 0;
            coll.find().sort({ i: 1 }).forEach(d => { total += d.i; });
            printjson({ db: db.getName(), total, count: coll.countDocuments() });
            coll.drop();
        "#;
        let run = registry.start("ok".into()).unwrap();
        let ok = run_in(
            &dir,
            &program,
            &uri,
            Some("huginn_oneshot"),
            script,
            &run.signal(),
        )
        .await
        .unwrap();
        drop(run);
        assert_eq!(ok.end, ScriptEnd::Exited { code: 0 }, "{ok:?}");
        assert!(ok.stdout.contains("db: 'huginn_oneshot'"), "{ok:?}");
        assert!(ok.stdout.contains("total: 3"), "{ok:?}");
        assert!(ok.stdout.contains("count: 3"), "{ok:?}");
        assert!(!ok.stdout.contains(&uri), "the URI is never echoed: {ok:?}");

        let run = registry.start("bad".into()).unwrap();
        let bad = run_in(
            &dir,
            &program,
            &uri,
            Some("huginn_oneshot"),
            "print('before'); throw new Error('boom');",
            &run.signal(),
        )
        .await
        .unwrap();
        drop(run);
        assert_eq!(bad.end, ScriptEnd::Exited { code: 1 }, "{bad:?}");
        assert!(bad.stdout.contains("before"), "{bad:?}");
        assert!(bad.stderr.contains("boom"), "{bad:?}");

        let run = registry.start("loop".into()).unwrap();
        let signal = run.signal();
        let stopper = {
            let registry = registry.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                assert!(registry.stop("loop"));
            })
        };
        let stopped = run_in(
            &dir,
            &program,
            &uri,
            None,
            "while (true) { sleep(100); }",
            &signal,
        )
        .await
        .unwrap();
        stopper.await.unwrap();
        assert_eq!(stopped.end, ScriptEnd::Stopped, "{stopped:?}");

        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "no script left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
