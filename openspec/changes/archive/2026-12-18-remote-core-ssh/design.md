# Design

## Context

herdr-app connects to herdr-core (`hc`) exclusively via a local child process: `core_bin::command()` spawns `hc connect` and speaks framed JSON-RPC over its stdin/stdout (`src/hc.rs:Core::connect`). WSL is the only branching transport — `src/wsl.rs` reroutes every `hc` invocation through `wsl.exe -d <distro>`. The explore phase confirmed: multi-machine display already works (spaces carry `machine`, terminals are `machine/tN`) but only through the local core's own mesh (`hc machine add`). A direct SSH transport reuses the identical framed protocol with a different stdin/stdout source.

Startup (`src/main.rs`) currently calls `core_bin::find(configured)` which returns `Option<PathBuf>` — the path to the local `hc` binary. When `None`, the app shows `Need::Install`. `Core::connect` then spawns that binary. A remote core has no local binary, so the startup branching must happen *before* `core_bin::find`.

## Goals / Non-Goals

**Goals:**
- Multiple named remotes stored in `settings.json`; one active target (or local) — takes effect on next connect (including automatic reconnect), with a restart prompt recommending an explicit restart for a clean switch.
- SSH transport for the *core data plane* (workspace/terminal CRUD, events, attach/I/O); app self-update and local file watching stay on the desktop.
- Zero impact on existing installs when `active_remote` is `null`.

**Non-Goals:**
- Concurrent connections to multiple cores in one window.
- TCP / WebSocket transport (only SSH).
- In-app SSH key generation or passphrase entry.
- Connection pooling / SSH multiplexing (one SSH process per app lifetime; reconnect spawns a new one).
- Desktop file upload over SSH (e.g. `hc put` reading a local path on the remote host) — reported as unsupported with guidance.

## Decisions

### 1. New `src/remote.rs` with a shared `connect_target()` factory

**Decision:** `src/remote.rs` holds the authoritative startup decision. A single shared helper `connect_target() -> Result<Arc<Core>, Need>` is used by both initial connect (`main.rs`) and reconnect (`window.rs`):

```
// Raw deserialization keeps remotes as Vec<Value> so a single bad entry does
// not fail the whole Person parse. A helper splits them:
fn parse_remotes(raw: Vec<Value>) -> (Vec<RemoteEntry>, Vec<RemoteEntryError>) {
    // tries RemoteEntry::deserialize(value) per entry; Ok → valid list,
    // Err → error list carrying raw name (if any) + validation detail
}
// ConnectionChoices exposes both:
struct ConnectionChoices {
    remotes: Vec<RemoteEntry>,              // valid entries only
    remote_errors: Vec<RemoteEntryError>,   // malformed entries with detail
    active_remote: Option<String>,
}

fn connect_target() -> Result<Arc<Core>, Need> {
    let choices = settings::load_connection_choices()?;
    if let Some(name) = &choices.active_remote {
        // Only truly malformed errors block valid entries — duplicate-name errors
        // are display-only disabled and do not prevent resolving the valid first entry.
        let has_valid = choices.remotes.iter().any(|r| &r.name == name);
        if !has_valid {
            if let Some(err) = choices.remote_errors.iter().find(|e| e.raw_name.as_deref() == Some(name.as_str())) {
                return Err(Need::Connect(format!("Active remote '{}' is invalid: {}", name, err.detail)));
            }
        }
        let entry = choices.remotes.iter().find(|r| &r.name == name)
            .ok_or_else(|| Need::Connect(format!("Active remote '{}' not found", name)))?;
        remote::validate_entry(entry)
            .map_err(|e| Need::Connect(format!("Active remote '{}' is invalid: {}", name, e)))?;
        return remote::connect_remote(entry);
    }
    // else: existing local path (WSL-aware find → Core::connect)
}
```

This ensures reconnects resolve the *current* `active_remote` from `settings.json` rather than a stale in-memory `PathBuf` or `None`. The previous design had no hook for `window.rs`'s reconnect loop — it still called parameterless `Core::connect()`, which would silently reconnect to local even when remote was intended.

`remote.rs` exposes:
- `RemoteEntry { name, host, port, user, key }` with `#[serde(default = "default_port")]`
- `validate_entry(&entry) -> Result<(), String>` — host/user not starting with `-`, non-empty fields, port range, host/user format
- `ssh_args(&entry) -> Vec<OsString>` — SSH argument construction with shell-safe quoting for any future dynamic remote args (testable in isolation)
- `connect_remote(&entry) -> Result<Arc<Core>, Need>` — spawns SSH, performs hello handshake, validates generation/version
- `test_connection(&entry) -> Result<String, String>` — SSH probe `hc --version` for the Settings UI

No `OnceLock` for the active target — the branch reads `settings.json` and passes the resolved `RemoteEntry` as a value. This avoids the conflict where `Setup` would need to mutate a `OnceLock` already initialized to `None`.

The lenient `remotes` parser is `parse_remotes(raw: Vec<Value>) -> (Vec<RemoteEntry>, Vec<RemoteEntryError>)` as detailed in §4 — valid entries and malformed entries (with `raw_value` for round-trip) are split into two typed collections on `Person`/`ConnectionChoices`. Duplicate-name entries are emitted as `RemoteEntryError` with detail "duplicate name" but are display-only disabled and never block a valid first entry (§4). `connect_target()` therefore first searches `remotes` for a valid entry with that name; only when no valid entry exists does it check `remote_errors` for a fail-closed malformed entry. See §4 for the exact `Person` shape and the `ConnectionChoices` fields used by the factory.

**Alternative considered (rejected):** `OnceLock<RemoteEntry>` mirroring `wsl.rs`. Rejected — `Setup` needs to create a remote and retry, but a `OnceLock` initialized to `None` cannot switch to `Some`, and the reconnect loop would need access to the stored target. Passing the entry as a value and re-reading `settings.json` on reconnect avoids both issues.

**Alternative considered:** Reuse `core_bin::find` with a synthetic `PathBuf` (e.g. `ssh://...`). Rejected — downstream consumers (`core_bin::path()`, `use_core` PATH manipulation) assume a real filesystem path; a fake path would break them. The remote path skips `core_bin` entirely.

### 2. SSH command shape, security, and quoting

```
ssh -i <key> -p <port> -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o IdentitiesOnly=yes -o ServerAliveInterval=30 -o ServerAliveCountMax=3 -- <user>@<host> hc connect
```

- `-i <key>` with `IdentitiesOnly=yes` — use only the configured key, not ssh-agent defaults.
- `-o BatchMode=yes` — never prompt; passphrase-protected keys not in an agent fail with a clear error.
- `-o StrictHostKeyChecking=accept-new` — TOFU: accept unknown hosts on first use, reject on key *change*. Host key mismatches surface as `Need::Connect` with the SSH error. No fallback to a weaker setting on failure (fail-closed).
- `--` before `<user>@<host>` — prevents `-`-prefixed host values from being parsed as SSH options (defense in depth; validation also rejects them).
- `ServerAliveInterval`/`ServerAliveCountMax` — detect half-open TCP within ~90s.
- **Dynamic remote args:** `connect_remote` itself uses only the static `hc connect` (no quoting needed). Any ad-hoc `hc` commands routed through SSH in this change (`hc update`, `hc --version` for `test_connection`) SHALL shell-quote dynamic arguments in `remote.rs` via a `quote_remote_arg()` helper (single-quote wrapping with `'` → `'\''` escaping, POSIX shell). Remote hosts are assumed POSIX (Linux/macOS); Windows remote hosts are out of scope for ad-hoc routing. Tests SHALL verify via a fake remote shell that the remote argv is received exactly as intended for values containing spaces, quotes, and shell metacharacters — not just that the local quoting output looks correct.
- Host/user format validation: `host` and `user` SHALL match `^[a-zA-Z0-9._-]+$` or bracketed IPv6; rejected otherwise before SSH is spawned.

**SSH config file:** OpenSSH reads `~/.ssh/config` by default. This is *left enabled* — `ProxyJump`/`ProxyCommand` in the user's config continue to work. Documented in `defaults/AGENTS.md`.

### 3. Hello timeout, error taxonomy, and Setup recovery

- `connect_remote` has its own hello timeout (e.g. 15s, configurable; WSL uses `WSL_HELLO_TIMEOUT`). On timeout: kill the SSH child (`child.kill()` + `wait()`), return `Need::Connect("Remote core did not respond within Ns")`.
- Error mapping in `connect_remote`:
  | Condition | Detection | `Need` variant |
  |---|---|---|
  | `ssh` binary missing | `spawn` with `NotFound` | `Connect("ssh not found — install OpenSSH")` |
  | Key file missing | pre-spawn `Path::exists` check | `Connect("Key file not found: <path>")` |
  | Auth denied (generic) | SSH exit non-zero + any output | `Connect(ssh stderr/exit status)` — include raw output |
  | Remote `hc` missing | stdout not hello JSON (any stderr) — `command not found` is only an optional hint | `Connect("herdr-core not installed on <host>")` — generic message, hint appended if matched |
  | `hc` too old / wrong gen | `hc::check` fails on hello | `Fix(TooOld/Missing/Newer)` — see §6 for remote update guidance |
  | Non-`ConnectError` EOF / bad JSON | `read_hello` fails without `ConnectError` | `Connect("Failed to connect to remote core: <detail>")` — never fall through to `Need::Install` |
  | Invalid `active_remote` | name not in `remotes` or entry invalid | `Connect("Active remote 'X' not found or invalid: <reason>")` with edit/clear actions |

- SSH stderr matching uses **generic fallback**, not locale-sensitive keyword matching: any non-zero SSH exit with output is surfaced as `Connect(ssh_stderr)` regardless of whether specific keywords are found. Specific messages (e.g. "Permission denied") are *additional* hints, not required for correct error display.
- `Need::Connect` for remote SHALL include actions to edit the remote config or clear `active_remote` (unlike the current `Need::Connect` which only offers retry / WSL fallback).

### 4. Settings schema and fail-closed parsing

```rust
#[derive(Deserialize, Serialize)]
struct RemoteEntry {
    name: String,
    host: String,
    #[serde(default = "default_port")]
    port: u16,
    user: String,
    key: String,
}
fn default_port() -> u16 { 22 }

struct RemoteEntryError {
    raw_name: Option<String>, // name if extractable before validation failed
    raw_value: serde_json::Value, // original JSON so edit form can pre-fill & round-trip preserves it
    detail: String,
}

#[derive(Default)]
struct Person {
    remotes: Vec<RemoteEntry>,       // valid entries only
    remote_errors: Vec<RemoteEntryError>, // malformed entries kept for display/edit & round-trip
    active_remote: Option<String>,
    // existing fields unchanged (serde handled via custom impl, not derive)
}
// Custom Deserialize for Person: read "remotes" as Vec<Value>, then per-entry
// try RemoteEntry::deserialize(value) → Ok/Detailed Err. This avoids Vec<RemoteEntry>
// failing the whole file on one bad entry. Serialize writes both lists back as
// a single "remotes" array (valid entries as RemoteEntry, errors as raw_value)
// so no data is silently dropped during CAS writes of other settings keys.
fn parse_remotes(raw: Vec<Value>) -> (Vec<RemoteEntry>, Vec<RemoteEntryError>) { /* ... */ }
```

- JSON keys are `snake_case` (`active_remote`); all Rust fields match without `rename`.
- `default_port` is a `serde(default)` fn, not `Default::default()` (which would give 0). UI empty-string → 22 coercion happens before serialization.
- **Per-entry isolation:** Raw `remotes` array is `Vec<Value>`; `parse_remotes()` tries `RemoteEntry::deserialize` per entry, collecting `Ok` entries into `remotes` and `Err` entries into `remote_errors` with the original `Value` and validation detail. On serialize, both lists are merged back into a single `remotes` array (errors as `raw_value`) so malformed entries survive round-trip CAS writes of unrelated settings keys. `connect_target()` checks `remotes` first for a valid name match; only when no valid entry exists does it check `remote_errors` for fail-closed (malformed entries, not duplicate-name display-only errors). The factory pseudocode in §1 shows the exact lookup order.
- Duplicate `name` on load: `parse_remotes()` keeps the first occurrence as valid; subsequent duplicates are emitted as `RemoteEntryError` with "duplicate name" detail and shown as disabled. `active_remote` pointing to that name resolves to the valid first entry — duplicate errors are display-only and do not cause fail-closed for that name. `remove_remote(name)` atomically deletes every raw entry with that name (including duplicate `RemoteEntryError`s) so a duplicate never auto-promotes on next load. If the first raw occurrence is itself malformed, its `RemoteEntryError` retains that name and `active_remote` pointing there remains fail-closed; subsequent same-name entries stay duplicate-disabled and SHALL NOT promote.
- Helpers: `set_active_remote(name)` / `remove_remote(name)` / `upsert_remote(entry)` all via `edit_person_file` CAS loop. Callers check the `io::Result` before showing the restart prompt.

### 5. Scope boundary — what is and isn't remoted

| Operation | Transport | Notes |
|---|---|---|
| Core data plane: `terminal.run/list/kill/label/attach`, `doc.get/set`, `events.subscribe`, `machine.ls` display | Remote SSH when active | Via `connect_target()` framed channel |
| `update.rs` app self-update | Always local | Updates the desktop app |
| `mods.rs` file watching (`AGENTS.md` sync, `mods/` watching) | Always local | Desktop filesystem only |
| `prepare_wsl_check` (`main.rs` for `herdr-app check`) | Skipped when remote is active; explicit branch on `active_remote` | WSL and remote are mutually exclusive |
| `mods.rs` `run_blocking("hc", ...)` for `hc` commands from mods | Remote when active — check remote target presence then use `remote::ssh_remote_command` + `spawn`; otherwise `core_bin::path()` | POSIX remote hosts only; dynamic args via `quote_remote_arg` |
| `programs.rs` `hc` invocations (agent shell detection, env probing) | Remote when active — resolve remote shell/env from remote host; on mismatch (e.g. Windows remote host), document as unsupported and fall back to local with a warning | Remote POSIX hosts only |
| `terminal.rs` image paste (`hc put` with local path) | Unsupported over remote — show explanatory message with transfer guidance | Remote host cannot read desktop file path |

### 6. Remote core update path

When `Need::Fix` is triggered for a remote core (too old / missing methods / wrong generation), `setup.rs` SHALL NOT offer the local `core_bin::update()` button. Instead:
- If the remote core supports `hc update` over SSH, offer "Update remote core" that runs `ssh ... hc update --json` via `remote::ssh_args` (including `-p` and `-i` when non-default) and shows the result.
- Otherwise show guidance: `ssh -i <key> -p <port> <user>@<host> hc update` with a copy button that includes the full command with port/key flags.
- Spec requirement "Remote core update path" covers this scenario.

When `active_remote` is set:
- **Periodic / post-app-update probe** (`src/update.rs:check()` and `src/main.rs:197 after_update()`): check remote core version via `ssh ... hc --version` and show an inform-only notification if newer. No automatic `hc update` on the remote. Impact: add `src/update.rs` to the modified-files list.
- **Explicit user update** (`Settings → Updates` update button and `Need::Fix` confirmation): execute `hc update --json` over SSH via `ssh_remote_command` (with correct `-p`/`-i` flags). Any path with `active_remote` set SHALL NOT call `core_bin::update()` or probe the local core.

### 7. Startup and setup screen

- `main.rs` startup order:
  1. Load `ConnectionChoices` (now includes `remotes`/`active_remote` + legacy `core`/`wsl`).
  2. Call `connect_target()` which handles both local and remote paths (including fail-closed for invalid `active_remote`).
  3. On `Err(Need::Install)` → `setup::open(Need::Install)`.
- `setup.rs` `Need::Install` adds a third button "Connect to a remote core" that opens an inline remote form (same fields as Settings page, with `prompt_for_paths` for key). On valid save: `upsert_remote` + `set_active_remote` via CAS, then `update::relaunch()` (same as WSL's "Continue without WSL" flow).
- `setup.rs` `Need::Connect` retry SHALL also call `connect_target()` (not parameterless `Core::connect()`) so SSH failures reconnect to the same remote. The error screen for remote also offers edit (reopen form pre-filled) and clear (reset `active_remote` to `null`) actions so the user is never stuck on an unfixable error screen.
- `active_remote` changes take effect on next `connect_target()` invocation, including reconnects. The restart prompt clarifies that reconnects will already use the new target, but restart is recommended to apply cleanly without waiting for a disconnect.

### 8. Settings Remote page + host API

- New file `defaults/frame/settings/pages/remote.js` exporting `remotePage` (same shape as `herdPage`).
- Registered in `defaults/frame/settings/main.js` `sections()` as `{ id: "remote", title: "Remote", icon: "server" }`.
- UI: list with radio selection for active target (including "This computer"), add/edit/delete with validated form, `Browse` via `prompt_for_paths` (existing GPUI API), `Test connection` → new host API, and a restart banner guarded by confirmed CAS write.
- **Host API** `remote.testConnection`: new entry in `src/mods.rs` that spawns `ssh ... hc --version` and returns `{ ok, version }` or `{ ok: false, error }`. Declared in `api/herdr.d.ts`; run `just api-update` (not `api-bless` — that is release-only; `api-bless` is not part of PR tasks).

### 9. Reconnect and restart semantics

`window.rs` reconnect loop SHALL call `connect_target()` (not parameterless `Core::connect()`) so it re-reads `active_remote` from `settings.json` each iteration. An SSH transport drop surfaces as `Stream::Lost` the same way as a local core crash. SSH keepalive (`ServerAliveInterval`) bounds half-open detection.

`active_remote` changes take effect on the next `connect_target()` call — whether that is an explicit restart or an automatic reconnect after a drop. The restart prompt text SHALL reflect this: "This will also apply on next reconnect, but restart is recommended." This resolves the apparent conflict between "restart required" and "reconnect picks up new target".

`active_remote` deletion resets to `null`; if the connection drops before restart, the reconnect picks up the local target and shows a prompt clarifying it is now on local mode.

## Risks / Trade-offs

| Risk | Mitigation |
|---|---|
| `ssh` binary missing | Pre-spawn check + `Need::Connect` with "Install OpenSSH" hint |
| Key file deleted / permissions wrong between save and connect | Connect-time check + per-entry error in settings display |
| `StrictHostKeyChecking=accept-new` unsupported on OpenSSH <7.6 | Fail with `Need::Connect` explaining the requirement; no fallback |
| Host key changed (TOFU mismatch) | SSH stderr surfaced as `Need::Connect` with guidance |
| Remote `hc` too old / wrong generation | Remote-specific `Need::Fix` with SSH update or manual guidance |
| Half-open TCP after network partition | `ServerAliveInterval=30` / `ServerAliveCountMax=3` detects within ~90s |
| Users expect simultaneous local+remote panes | Documented as restart-based mutual exclusion |
| `~/.ssh/config` affecting SSH behavior | Documented as intentional (OpenSSH default); not suppressed |
| Desktop file upload over remote | Explicitly unsupported with explanatory message |

## Migration Plan

1. Ship with `active_remote` defaulting to `null` — no migration needed for existing installs.
2. `settings.json` with no `remotes` field loads as `remotes: []`; forward-compatible via `#[serde(default)]`.
3. Rollback: set `active_remote` to `null` (or delete `remotes`) and restart to return to local mode. No data loss — remote workspaces live on the remote core's document.
4. No database or document migration; `mirror::Document` and `model::Space.machine` are transport-agnostic.
5. Discuss with maintainer (Can) before any implementation — this adds app-level transport behavior that mods cannot replicate, matching the repo's "Before you grow the app's core" criteria.

## Open Questions

- Icon asset for the new Remote section: reuse `server.svg` or add `remote.svg` — decided during implementation.
