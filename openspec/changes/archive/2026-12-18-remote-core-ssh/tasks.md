# Tasks

## 0. Maintainer approval

- [x] 0.1 Discuss with maintainer (Can) and get go-ahead — this change adds app-level transport behavior that mods cannot replicate, meeting all three "Before you grow the app's core" criteria; no implementation tasks should start before approval

## 1. Settings persistence

- [x] 1.1 Add `RemoteEntry { name, host, port, user, key }` and `remotes`/`active_remote` to `Person` in `src/settings.rs` with custom `Deserialize` reading `remotes` as `Vec<Value>` and per-entry `parse_remotes()` splitting into valid entries and `RemoteEntryError`s (with `raw_value` for round-trip); verify existing `settings.json` without those fields still loads and `cargo test settings` passes
- [x] 1.2 Add per-entry validation (unique `name` — first occurrence wins, duplicates are `RemoteEntryError`s; non-empty `host`/`user`/`key`, `host`/`user` not starting with `-`, port 1-65535) with per-entry isolation — a single malformed entry (e.g. string port, oversized int) must not invalidate the whole file; verify unit tests cover duplicate-name, missing-host, dash-prefixed host, string-port, and out-of-range-port cases, plus that malformed entries survive round-trip (other keys' CAS writes do not drop them; `raw_value` preserved), that a malformed first entry with a name does not let a later same-name valid entry promote, and that `remove_remote(name)` deletes every raw entry with that name atomically so no duplicate auto-promotes after deletion and reload
- [x] 1.3 Ensure `active_remote` fail-closed: invalid/missing/malformed target must produce `Need::Connect` with the specific error, never silent fallback to local; verify `load_connection_choices` returns both valid entries and `RemoteEntryError`s (with `raw_name`/`raw_value`), `connect_target()` only checks malformed `Err` entries when no valid entry with that name exists (duplicate errors are display-only disabled and do not block the valid first entry), and `main.rs` does not use `unwrap_or_default` on the remote path
- [x] 1.4 Add helpers `upsert_remote` / `remove_remote` / `set_active_remote` via the existing `edit_person_file` CAS loop and verify round-trip write/read preserves unrelated `settings.json` keys
- [x] 1.5 Extend `ConnectionChoices` to include `remotes`/`active_remote` and verify `load_connection_choices` round-trips them

## 2. SSH transport module

- [x] 2.1 Create `src/remote.rs` with `RemoteEntry` re-export, `validate_entry`, `ssh_args(entry) -> Vec<OsString>` (with `~` expansion, `IdentitiesOnly`, `BatchMode`, `ConnectTimeout`, `ServerAliveInterval`, `StrictHostKeyChecking=accept-new`, `--` before target), host/user format validation, shell-safe quoting helper `quote_remote_arg` (POSIX single-quote) for dynamic remote args, and `ssh_remote_command(entry, args) -> Command` that applies quoting to dynamic `hc` sub-commands; verify unit tests assert exact arg lists, reject `-`-prefixed hosts/users, and cover quoting of spaces/quotes/metacharacters in dynamic args verified against a fake remote shell's received argv (POSIX only; Windows remote out of scope)
- [x] 2.2 Implement `connect_remote(entry) -> Result<Arc<Core>, Need>` in `src/remote.rs` — spawn SSH, hello handshake with dedicated timeout (kill child on expiry), generation/version check via `hc::check`, and typed error mapping (ssh missing → key missing → auth/host-key → remote hc missing → incompatible core) with generic SSH stderr fallback (not locale-sensitive keyword matching — keywords are optional hints); verify with a fake `ssh` shim that hello handshake, framed I/O, and each error class mapping work
- [x] 2.3 Implement `test_connection(entry) -> Result<String, String>` (SSH probe `hc --version` via `ssh_remote_command`) in `src/remote.rs` and verify with a mock SSH script
- [x] 2.4 Handle missing `ssh` binary and `accept-new` unsupported on old OpenSSH (<7.6) with actionable `Need::Connect` error messages; verify

## 3. Core connection and startup branching

- [x] 3.1 Create shared `connect_target() -> Result<Arc<Core>, Need>` factory used by `main.rs` initial connect, `setup.rs` retry, and `window.rs` reconnect — it re-reads `active_remote` from `settings.json` each call and branches to remote or local; verify `active_remote=null` takes the local path, `active_remote=prod` skips local discovery and WSL, invalid `active_remote` (including malformed `Err` entries) shows `Need::Connect` fail-closed, and `active_remote` change takes effect on next connect (including reconnect) with restart-prompt wording reflecting this
- [x] 3.2 Update `src/wsl.rs` to be inactive when remote is selected and verify WSL/remote mutual exclusion; also update `prepare_wsl_check` (`main.rs` `herdr-app check` path) to branch on `active_remote`
- [x] 3.3 Update `src/window.rs` reconnect loop to call `connect_target()` instead of parameterless `Core::connect()` and verify that remote reconnects target the correct SSH destination without touching local core state
- [x] 3.4 Update `src/setup.rs` retry (Need::Connect Retry button) to also call `connect_target()` so SSH failures retry to the same remote via the factory; verify retry after SSH failure targets the same remote, and that `Need::Connect` for remote includes edit (reopen form pre-filled) and clear (`active_remote` → null) actions
- [x] 3.5 Audit and branch `src/mods.rs` (`run_blocking` for `hc` commands), `src/programs.rs` (agent shell detection — use remote POSIX shell/env, document Windows remote as unsupported with fallback), and `src/terminal.rs` (`hc put` local-path upload) for remote awareness — `hc` commands route through SSH with `quote_remote_arg` quoting, local file uploads show unsupported message with transfer guidance; verify
- [x] 3.6 Ensure `Need::Connect` vs `Need::Install` classification is correct for remote errors — SSH spawn/EOF/hello-timeout errors must map to `Connect` (retry/edit/clear), never to `Install`; verify `Need::Connect` for remote includes edit/clear actions and the copy-command includes `-p`/`-i` when non-default

## 4. Remote core update path

- [x] 4.1 Handle `Need::Fix` for remote cores — when the remote `hc` is too old or incompatible, show remote-specific guidance with the full SSH command including `-p` and `-i` when non-default (copy button includes the complete command) or attempt `hc update` over SSH when supported; verify the fix screen renders correctly for remote with non-default port/key
- [x] 4.2 Route `src/update.rs` periodic check and `after_update()` to the remote core when `active_remote` is set (inform-only probe, never `core_bin::update()`); verify explicit user update actions (Settings Updates button, Need::Fix confirm) execute `hc update` over SSH while periodic/after-update probes only notify; verify neither path touches local core when remote is active

## 5. Startup screen

- [x] 5.1 Add "Connect to a remote core" button to `Need::Install` in `src/setup.rs` and an inline remote form (name/host/port/user/key with Browse via `prompt_for_paths` and validation mirroring `settings.rs`); verify the form renders and validates before submit
- [x] 5.2 On setup-form save, persist via CAS, set `active_remote`, then relaunch via `update::relaunch()`; verify success relaunches into the remote core and failure shows `Need::Connect` with edit/clear actions

## 6. Settings Remote page and host API

- [x] 6.1 Add host API `remote.testConnection` in `src/mods.rs` that calls `remote::test_connection` and returns `{ ok, version }` or `{ ok: false, error }`; declare it in `api/herdr.d.ts` and run `just api-update`; verify the API is callable from JS
- [x] 6.2 Create `defaults/frame/settings/pages/remote.js` with list view (all remotes + "This computer" radio), add/edit/delete actions, and form validation mirroring `src/settings.rs` rules; verify the page renders in Settings
- [x] 6.3 Implement key-file Browse (via `prompt_for_paths`), "Test connection" (via the new host API), and verify both work end-to-end
- [x] 6.4 Implement active-target switching and post-edit restart flow guarded by confirmed CAS write — restart banner only after write `Ok`, text clarifying reconnect also picks up the change; verify switching/editing/deleting all trigger correct restart prompts
- [x] 6.5 Register the new section in `defaults/frame/settings/main.js` `sections()` and handle `enter`/`leave` lifecycle; verify navigation to/from the Remote page works

## 7. Documentation and API lock

- [x] 7.1 Update `defaults/AGENTS.md` to document the new `remotes` and `active_remote` keys in `settings.json` and verify `cargo test` passes (it checks every settings key is documented)
- [x] 7.2 Update `src/SKILL.md` with remote-core usage (how agents see remote terminals — takes effect on next connect including reconnect, restart is recommended for a clean switch)
- [x] 7.3 Run `just api-update` so the new `remote.testConnection` declarations appear in the PR diff; verify `cargo test` API compatibility check passes (do NOT run `just api-bless` — that is release-only)

## 8. Integration and verification

- [x] 8.1 End-to-end: configure two remotes, switch between them and local via restart, and verify each shows the correct core's workspaces/terminals (including remote's own `machine/*` terminals)
- [x] 8.2 Reconnect: kill the SSH connection mid-session and verify the reconnect overlay appears and re-establishes within the keepalive interval without touching local core
- [x] 8.3 Run `cargo test` and `just check` with no regressions; run `openspec validate --all` and `openspec validate --changes` with zero failures; verify on Linux (CI) and manually on macOS/Windows if available
