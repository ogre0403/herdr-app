# Proposal

## Why

herdr-app currently only connects to a local herdr-core (`hc`). Users who run `hc` on a remote server (e.g. a VPS or dev machine) must either rely on herdr-core's own machine mesh (`hc machine add`) — which requires a local `hc` — or use the community TUI `hc-tui` which already supports direct SSH connections. Adding SSH-based remote core support to herdr-app removes the local-core requirement and lets users treat a remote `hc` as if it were local.

## What Changes

- **Remote core configuration** — `settings.json` gains `remotes` (array of SSH connection entries) and `active_remote` (currently selected target; `null` means local). Each entry stores `name`, `host`, `port`, `user`, and `key` (SSH private key path). JSON keys use `snake_case` matching the Rust field names.
- **Connection target routing** — `main.rs` reads `active_remote` at startup and branches via a shared `connect_target()` factory that handles both initial connect and reconnect. Local-core discovery is skipped entirely when a remote target is active, even if a local `hc` binary exists. The same factory is used by `window.rs`'s reconnect loop so remote reconnects resolve to the correct SSH target, not a stale local path.
- **SSH transport for `hc connect`** — `Core::connect_remote(entry)` spawns `ssh -i <key> -p <port> -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o IdentitiesOnly=yes -- <user>@<host> hc connect` and uses its stdin/stdout as the framed JSON-RPC channel. The framed protocol (header, channel multiplexing, event subscription) is identical to the local path. A dedicated hello timeout and mapped error taxonomy distinguish SSH failures from local-core failures.
- **Scope boundary** — The core RPC data plane (workspace/terminal CRUD, event subscription, terminal attach/I/O, `machine/*` mesh display) and explicitly listed `hc` CLI/control operations (including but not limited to connection testing, update probes, and `hc` commands from mods/programs routed through SSH) are remoted. `update.rs` (app self-update), `mods.rs` file watching (`AGENTS.md` sync), `prepare_wsl_check`, and desktop file uploads (`hc put` via `terminal.rs` reading a local path) remain local and are documented as such. All SSH quoting uses POSIX shell quoting — remote hosts are expected to be POSIX (Linux/macOS); Windows remote hosts are out of scope for ad-hoc `hc` routing. Ad-hoc `hc` commands issued by mods/programs via `run_blocking("hc", ...)` are routed through SSH when a remote is active, with explicit `quote_remote_arg` shell-quoting for dynamic arguments. Agent/program shell detection (`programs.rs`) resolves from the remote host's POSIX environment when in remote mode; on a non-POSIX (Windows) remote host this detection is unsupported and falls back to the desktop with a warning (subsequent core data-plane operations remain on the remote).
- **Startup screen** — When no local core is found (`Need::Install`), a third button "Connect to a remote core" opens a remote configuration form inline. On save the app persists the entry, sets it as `active_remote`, and requires a restart to establish the SSH connection (consistent with the WSL switch pattern).
- **Settings: Remote page** — A new independent "Remote" section in the Settings overlay lists all configured remotes plus "This computer", supports add / edit / delete / test-connection / switch, and uses `prompt_for_paths` for SSH key file selection. Switching the active target requires the CAS write to succeed before showing the restart prompt. A new host-API entry (`remote.testConnection`) bridges the JS UI to the Rust SSH probe. `just api-update` is run when the API surface changes.
- **Remote core update** — When `Need::Fix` is triggered for a remote core (too old / missing methods), the Update button runs `hc update` over SSH rather than locally, or shows guidance for manual remote update if that is not supported.

## Capabilities

### New Capabilities
- `remote-core`: Managing and connecting to herdr-core instances over SSH — remote registry, active-target selection, SSH transport, connection testing, and lifecycle (reconnect, version check).

### Modified Capabilities
- (none — existing core-connect and settings capabilities gain new paths but no requirement changes to previously specced behavior; this is the first spec set for the project)

## Impact

- **Rust**: `src/settings.rs`, `src/hc.rs`, `src/core_bin.rs`, `src/remote.rs` (new), `src/setup.rs`, `src/main.rs`, `src/wsl.rs`, `src/mods.rs` (host-API bridge), `src/window.rs` (reconnect + restart guard), `src/update.rs` (remote-aware version check / update).
- **JS (Settings UI)**: `defaults/frame/settings/main.js`, new `defaults/frame/settings/pages/remote.js`.
- **API surface**: `api/` updated for the new `remote.testConnection` bridge via `just api-update`.
- **Docs**: `defaults/AGENTS.md` (new `remotes`/`active_remote` keys) and `src/SKILL.md` updated in the same commit.
- **No breaking changes** — when `active_remote` is `null` (default, including all existing installs), every code path is identical to today. SSH is only invoked for explicitly configured remotes.
- **Platform**: SSH transport requires a system `ssh` binary. Graceful error when absent.
