---
id: 151
type: adr
status: accepted
date: 2026-12-16
tags: [mongodb, terminal, policy]
triggered_by_external_trap: false
related: [96, 107, 109, 137, 152]
supersedes: []
superseded_by: null
amends: []
---

# ADR #151: a `mongosh` script opened from a file runs once, in a tab of its own, through a one-shot `mongosh` — not in the terminal and not in the query editor

A user asked for a way to load a `.js` file on a MongoDB database, see it in a query page and see its result: the scripts AI tools write for MongoDB, which he runs in `mongosh` today. Those scripts use variables, loops, `forEach` and `printjson`, which the query editor's bounded grammar (`db::mongo::shell`) refuses by design (ADR #107), so opening the file in a query tab alone would show the script and an error. HuginnDB gets a **script tab** (`TabKind` `"script"`, MongoDB only) whose one Run button hands the buffer to a backend command that starts `mongosh` once, non-interactively, signed in exactly as the terminal signs in, and returns its output to the tab.

**Decision:** A dedicated `"script"` tab runs its buffer through a new `run_mongosh_script` command that spawns a one-shot `mongosh --file` on a temporary `.js` file under the app's local data directory, signed in through the same sign-in code as `terminal_open_mongosh`, guarded as `free_sql` with every verb, stoppable through `state.runs`, and returning plain text output.

**Alternatives rejected:**

- **Open the file in the existing query tab, plus a second "Run in mongosh" button that sends it to the terminal** — the first design proposed. Two Run buttons on one editor with different engines, different permission meaning and results in two places (grid vs. bottom dock); the terminal is an interactive, long-lived PTY, and getting a script into it means typing it into a REPL whose multi-line mode and autocompletion rewrite pasted code, or a temporary file anyway. It also asks the terminal to be both an interactive session and a job runner.
- **Try the bounded grammar first and fall back to `mongosh` silently** — the same button would do things under different policy meanings depending on how the text happens to be written.
- **Embed a JavaScript engine** — a large dependency, and a loop can write in ways the write classifier (ADR #54) cannot see; this is the alternative ADR #107 already rejected.
- **Pass the script with `--eval`** — a process's arguments are world-readable (the reason the password travels in the environment, ADR #107) and Windows caps a command line at 32 767 characters.
- **Pipe the script to `mongosh`'s stdin** — `mongosh` treats it as REPL input and echoes a `> ` prompt for every line (checked against `mongosh` 2.13.0).
- **`--json` for structured results that could fill the grid** — `mongosh` refuses `--json` together with `--file` ("Cannot use --json without --eval or with --shell or with extra files"); with `--eval` it describes only the last expression's value, and anything the script `print`s lands on the same stdout ahead of it, while these scripts report through `printjson`, not a final expression. Checked against `mongosh` 2.13.0.

## Context

ADR #107 answered "AI tools write `mongosh` scripts" with the terminal, and that stays the place for interactive work. What it does not cover is the *file*: a script the user wants to keep, open, tweak and run again, with its output next to it — which is how a query tab already works for SQL. The spike (`mongosh` 2.13.0, `--nodb`) established what the runner can rely on:

- `--file x.js` runs the script and exits; output is exactly what the script prints, errors go to stderr, a thrown error or a syntax error exits `1`. A trailing expression is **not** printed.
- `--eval <BOOTSTRAP> --file x.js` runs the bootstrap first, in the same context, so the terminal's sign-in bootstrap works unchanged. `--eval` prints its own last value, which the bootstrap's `void 0` already silences.
- Without a TTY `mongosh` does not ask for a connection string on Windows, so `mongosh::startup_answer` is not needed.
- A syntax error is printed with ANSI colour codes even with stdout piped, and `NO_COLOR` / `FORCE_COLOR=0` do not remove them.
- The file extension is not enforced (`--file s.txt` runs), but the docs ask for `.js`; the temporary file uses `.js`.

## Detail

### Who does what

- **`commands::terminal::mongosh_sign_in`** (extracted from `terminal_open_mongosh`) *decides how to sign in*. It requires the open MongoDB pool, takes the effective profile, the cached password and the pool's tunnel port, and returns the program and the URI. The terminal and the runner both call it, and neither builds a URI of its own. It lives in the command layer because it reads `AppState` and `commands::connection::resolve_password`.
- **`terminal::oneshot::run`** *acts*. It writes the buffer to the temporary file and spawns `mongosh` with `terminal::mongosh::script_args` (`--nodb --eval <BOOTSTRAP> --file <file>`). The child gets piped stdio, no PTY, `CREATE_NO_WINDOW` on Windows and `kill_on_drop`, and the URI and database travel in the environment, as for the terminal. It keeps up to 4 MiB of stdout and stderr, reading the rest and dropping it so the child never blocks. It strips ANSI escapes and removes the file, whatever happened. `--quiet` is not passed (ADR #107): without a TTY, `mongosh` prints nothing of its own above what the script prints (checked against 2.13.0).
- **`commands::mongosh_script::run_mongosh_script`** is the Tauri command. It *enforces* the policy (below) and registers the run in `state.runs`, so `cancel_query` can stop it. Stopping kills `mongosh`; what a stopped script had already written stays written, and the result says so. It also logs the run to the Console: the script, the database and how it ended.
- **`components/script/ScriptTab`** *shows*. It has Monaco in `javascript` mode (highlighting only; gotcha #152), one Run/Stop button on the query tab's rebindable `runQuery`/`stopQuery` keys, and an output pane with stdout, stderr and how the run ended. It never decides anything about permissions; its lock is advisory (ADR #96).
- **`databaseMenu` / `DatabaseNodeMenu`** offer *New mongosh script* and *Open mongosh script file* (`.js` / `.mongodb`) on a MongoDB database node. They are an optional `mongoshScript` action group that the caller passes only for MongoDB, so no other driver stubs it. The file is read with the existing `readTextFile` (`lib/tabs/openScriptTab.ts`), and the tab opens on that database's view id. The run splits the view id back into the top-level connection and the database.
- **`lib/policy/access.ts`** owns `MONGOSH_NEEDS` / `mongoshLockWith` / `useMongoshLock`, moved out of `TerminalPanel`. The terminal, the script tab and the menu items therefore lock on exactly what `guard::mongosh` refuses.

### The temporary file

The file is written under `dirs::data_local_dir()/<APP_DIR>/mongosh-scripts`, beside the `mongosh` HuginnDB may download, and not under the roaming config directory that a domain profile copies to a server. `APP_DIR` keeps a canary build's files apart (ADR #26). The file is named with a random UUID and `.js`, created exclusively (mode `0600` on Unix), and deleted by a drop guard when the run ends: on success, on Stop, on error or on a failed spawn. `terminal::oneshot::sweep_leftovers` clears what a crash left behind at startup. The script text lives on disk only for the length of a run, and the file the user opened is never written to.

### Policy, lock and the AI

- Classified `free_sql` in `guard::HUMAN_POLICY`, asking `guard::mongosh` (`Need::FreeSql(Verbs::ALL)`) and `guard::database` for the target — exactly what opening `mongosh` asks, because inside a script everything is reachable and nothing can be classified. It is refused wherever the terminal's `mongosh` is.
- Not gated by the terminal module switch (`terminal.enabled`): that switch hides a panel; the way to forbid `mongosh` is the policy, and it covers both.
- Closed while the app is locked, like every command (`app_lock::OPEN_WHILE_LOCKED` is not touched).
- **Not exposed to the AI panel or the MCP connector**, and not routed through `bridge::exec`. The AI panel has no write tool by design (ADRs #71–#73), and a JavaScript script cannot be proved read-only.

### Limits

- No timeout: a script the user runs is unbounded, like a query (the 1.27 rule); Stop is the bound.
- Output is capped (a few MiB) and the result says when it was cut.
- Results are text. Showing documents in the grid would need structured output, which `mongosh` does not give for a file (see `--json` above); a script that wants a grid can be reduced to the bounded grammar in a query tab.

## Consequences

- `terminal_open_mongosh` loses its inline sign-in in favour of `sign_in`; its behaviour does not change and ADR #107's rules (open pool, password in the environment, bootstrap) now hold for both callers by construction.
- A new `TabKind` value, `"script"`. `tab_state.rs` keeps `kind` as a free string, so no migration; script tabs persist like query tabs, body included, under the same 64 KB cap.
- A new command in `guard::HUMAN_POLICY`; the test that fails on an unclassified command is what keeps it there.
- Saving the buffer back to the file it came from, and script tabs for SQL engines, are not part of this decision.
- `terminal::oneshot::tests::live_a_script_runs_once_signed_in_and_can_be_stopped` (`#[ignore]`, `HUGINNDB_TEST_MONGO_URI`) proves the sign-in through the bootstrap, the database switch, a write and a `printjson` read-back, a thrown error's exit code and stderr, and Stop on a script that never ends. It passed against MongoDB 7.0.30 with `mongosh` 2.13.0, and so did the same flows driven through the canary's interface.
