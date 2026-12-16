//! A script tab's Run: a `mongosh` script run once, signed in as a MongoDB
//! connection (ADR #151). The run itself is [`crate::terminal::oneshot`].
//!
//! Inside a script everything is reachable — any collection, any write, any
//! drop — and none of it can be classified before it runs: it is JavaScript,
//! not a statement. So it asks the policy exactly what opening `mongosh` in
//! the terminal asks (`guard::mongosh`, free text with every verb) and is
//! refused wherever that is. It is not gated by the terminal's on/off switch,
//! which hides a panel; forbidding `mongosh` is the policy's job, and the
//! policy covers both.
//!
//! Not reachable by the AI panel or the MCP connector: neither routes here,
//! and a script cannot be proved read-only.

use tauri::{AppHandle, State};

use crate::error::AppResult;
use crate::log_bus::{LogEntry, LogKind, LogSink, TauriSink};
use crate::state::AppState;
use crate::terminal::oneshot::{self, ScriptEnd, ScriptOutcome};

/// Run `script` once on the open MongoDB connection `connection_id` — a
/// top-level connection, not a per-database view — switched to `database`
/// when one is given. `run_id` lets `cancel_query` stop it; stopping kills
/// `mongosh`, and what the script had already written stays written.
#[tauri::command]
pub async fn run_mongosh_script(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    connection_id: String,
    database: Option<String>,
    script: String,
    run_id: String,
) -> AppResult<ScriptOutcome> {
    // Registered first, so a Stop pressed while `mongosh` starts finds it.
    let run = state.runs.start(run_id)?;
    crate::commands::guard::mongosh(state.inner(), &connection_id)?;
    let database = database.filter(|d| !d.trim().is_empty());
    if let Some(db) = database.as_deref() {
        crate::commands::guard::database(state.inner(), &connection_id, db)?;
    }
    let (program, uri) = crate::commands::terminal::mongosh_sign_in(state.inner(), &connection_id)?;

    let outcome = oneshot::run(&program, &uri, database.as_deref(), &script, &run.signal()).await;
    TauriSink::new(&app, window.label()).log(log_entry(
        &connection_id,
        database.as_deref(),
        &script,
        &outcome,
    ));
    outcome
}

/// The Console's record of a run: the script as the person wrote it, and how
/// it ended. The output itself stays in the tab.
fn log_entry(
    connection_id: &str,
    database: Option<&str>,
    script: &str,
    outcome: &AppResult<ScriptOutcome>,
) -> LogEntry {
    let mut entry = LogEntry::new(LogKind::Sql)
        .connection_id(connection_id)
        .driver("mongodb")
        .sql(script);
    if let Some(db) = database {
        entry = entry.message(format!("mongosh script on {db}"));
    } else {
        entry = entry.message("mongosh script");
    }
    match outcome {
        Ok(o) => {
            entry = entry.duration_ms(o.duration_ms);
            match o.end {
                ScriptEnd::Exited { code: 0 } => entry,
                ScriptEnd::Exited { code } => entry.error(format!("mongosh exited with {code}")),
                ScriptEnd::Stopped => entry.error("stopped"),
                ScriptEnd::Killed => entry.error("mongosh was killed"),
            }
        }
        Err(e) => entry.error(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(end: ScriptEnd) -> AppResult<ScriptOutcome> {
        Ok(ScriptOutcome {
            stdout: String::new(),
            stderr: String::new(),
            end,
            truncated: false,
            duration_ms: 12,
        })
    }

    #[test]
    fn the_console_says_how_a_run_ended() {
        let ok = log_entry(
            "c",
            Some("shop"),
            "print(1)",
            &outcome(ScriptEnd::Exited { code: 0 }),
        );
        assert_eq!(ok.error, None);
        assert_eq!(ok.sql.as_deref(), Some("print(1)"));
        assert_eq!(ok.message.as_deref(), Some("mongosh script on shop"));
        assert_eq!(ok.duration_ms, Some(12));

        let failed = log_entry("c", None, "x", &outcome(ScriptEnd::Exited { code: 1 }));
        assert_eq!(failed.error.as_deref(), Some("mongosh exited with 1"));
        let stopped = log_entry("c", None, "x", &outcome(ScriptEnd::Stopped));
        assert_eq!(stopped.error.as_deref(), Some("stopped"));
    }
}
