# remote-core Specification

## Purpose

Lets users connect herdr-app to a herdr-core running on a remote host over SSH, treating its workspaces and terminals as if they were local — without requiring a local `hc` installation.

## Requirements

### Requirement: Remote core registry

The system SHALL persist a list of remote cores in `settings.json` under `remotes`, each with `name` (unique, non-empty), `host` (IP or hostname), `port` (1-65535, default 22), `user` (SSH username), and `key` (path to SSH private key file, `~` expanded). An `active_remote` field SHALL hold the name of the currently selected remote, or `null` for local mode. All JSON keys SHALL use `snake_case` to match Rust field names.

#### Scenario: Persist a new remote

- **WHEN** the user adds a remote with valid fields via the Remote settings page
- **THEN** the entry is appended to `remotes` in `settings.json` and survives app restart

#### Scenario: Reject duplicate name

- **WHEN** the user tries to add or rename a remote to a name already in `remotes`
- **THEN** the operation is rejected with an error indicating the name conflict

#### Scenario: Existing file with duplicate names handled on load

- **WHEN** `settings.json` already contains two entries with the same `name` (e.g. from manual editing)
- **THEN** only the first occurrence is considered valid; the duplicates are treated as `RemoteEntryError` with detail "duplicate name" and shown as disabled; `active_remote` pointing to that name resolves to the valid first entry (duplicate errors do not block it — they are display-only disabled); deleting a name atomically removes every raw entry with that name (including duplicate errors) so no duplicate auto-promotes on next load, and a malformed first entry with that name keeps `active_remote` fail-closed — subsequent entries with the same name remain duplicate-disabled and SHALL NOT promote even if their own fields are valid

#### Scenario: Default port

- **WHEN** the user omits the port field or leaves it empty (empty string in the UI)
- **THEN** the system treats it as port 22 (UI coerces empty string to 22 before saving; Rust uses `#[serde(default = "default_port")]` where `default_port() -> 22`)

#### Scenario: Tilde expansion for key path

- **WHEN** the `key` field starts with `~/`
- **THEN** the system resolves it relative to the user's home directory

#### Scenario: Invalid port rejected

- **WHEN** the user enters a port outside 1-65535 or a non-numeric value
- **THEN** validation fails with a descriptive error before saving

#### Scenario: Key and host validation

- **WHEN** the user enters an empty `host`, empty `user`, or empty `key`
- **THEN** validation fails before saving
- **WHEN** the `host` or `user` value starts with `-`
- **THEN** validation fails (prevents SSH option injection)

---

### Requirement: Active remote selection is mutually exclusive

The system SHALL connect to exactly one core at a time: either the local core (`active_remote` is `null`) or the remote identified by `active_remote`. WSL and remote modes SHALL be mutually exclusive — when `active_remote` is set, WSL routing is inactive. When `active_remote` is set, the app SHALL connect to that remote even if a local `hc` binary exists.

#### Scenario: Local mode by default

- **WHEN** `active_remote` is `null` or absent (fresh install, existing user)
- **THEN** the app behaves exactly as today — local core discovery, WSL support, no SSH

#### Scenario: Remote mode selected despite local core present

- **WHEN** `active_remote` names a valid remote entry and a local `hc` binary also exists
- **THEN** the app skips local discovery and connects to the remote over SSH

#### Scenario: Active remote deleted

- **WHEN** the user deletes the remote currently referenced by `active_remote`
- **THEN** `active_remote` resets to `null` (local mode), the UI awaits state refresh and invokes immediate reconnect without displaying a restart prompt message in Settings → Remote, and any removal, refresh, or reconnect failure surfaces an error with an appropriate retry action

#### Scenario: Invalid active_remote fails closed

- **WHEN** `active_remote` points to a name not in `remotes` or to an entry with invalid fields
- **THEN** the app shows `Need::Connect` with an error identifying the invalid target, and does NOT silently fall back to local; the error screen offers an action to edit or clear `active_remote`

#### Scenario: Switch or edit takes effect on next connect (restart recommended)

- **WHEN** the user switches `active_remote`, adds a remote, or edits a remote (active or inactive) via the Settings Remote page or Add Remote dialog
- **THEN** the system confirms the CAS write to `settings.json` succeeded, awaits refreshed state, and triggers immediate reconnect via `connect_target()` without displaying a restart prompt message in Settings → Remote; if refresh or reconnect fails after a confirmed write, the UI surfaces the error with a retry action

---

### Requirement: SSH transport for core connection

The system SHALL establish the core connection over SSH by spawning the SSH command with the active remote's credentials and using its stdin/stdout as the framed JSON-RPC channel. The framed protocol SHALL be identical to the local path.

#### Scenario: Successful SSH connection

- **WHEN** the active remote has valid credentials and the remote host runs a compatible `hc`
- **THEN** the app completes the hello handshake within the timeout, validates generation/version, and opens the main window with the remote's workspaces and terminals

#### Scenario: Hello timeout

- **WHEN** the SSH connection is established but the hello handshake does not complete within the timeout
- **THEN** the app kills the SSH child and shows `Need::Connect` with a timeout error

#### Scenario: SSH binary missing

- **WHEN** no `ssh` binary is found on the local system
- **THEN** the connection fails with `Need::Connect` and an error explaining that SSH is required

#### Scenario: Key file not found

- **WHEN** the configured key file does not exist at connection time
- **THEN** the connection fails with `Need::Connect` and an error identifying the missing key path

#### Scenario: Authentication failure

- **WHEN** SSH authentication fails (wrong key, host key mismatch, etc.)
- **THEN** the connection fails with `Need::Connect` showing the SSH stderr and offering retry/edit

#### Scenario: Host unreachable

- **WHEN** the remote host is unreachable or the SSH connection times out (`ConnectTimeout`)
- **THEN** the `Need::Connect` screen shows the SSH error and offers retry

#### Scenario: Remote hc not installed

- **WHEN** the remote host has no `hc` binary
- **THEN** the connection fails with `Need::Connect` and an error indicating the remote `hc` is missing, with the SSH stderr as context

#### Scenario: Incompatible remote core

- **WHEN** the remote `hc` version is too old or generation-mismatched
- **THEN** the same version/generation error handling as local mode is shown (`Need::Fix` with update or manual guidance)

---

### Requirement: Scope of remote transport

The system SHALL remote the core RPC data plane (workspace/terminal CRUD, event subscription, terminal attach/I/O, `machine/*` mesh display) and the explicitly listed `hc` CLI/control operations (including but not limited to connection testing and update probes, plus `hc` commands from mods/programs routed through SSH). The following operations SHALL remain local: app self-update and `mods.rs` file watching.

#### Scenario: Remote workspaces and terminals visible

- **WHEN** the app is connected to a remote core that has workspaces and terminals
- **THEN** they appear in the sidebar and panes identically to the local case, including remote's own `machine/tN` terminals

#### Scenario: Remote core's machine mesh displayed

- **WHEN** the remote core has its own `hc machine add` connections
- **THEN** those machines' terminals are displayed with qualified addresses (`machine/tN`) as in local mode

---

### Requirement: Local-only operations remain local with clear messaging

App self-update, file watching for `AGENTS.md` sync, and `prepare_wsl_check` (skipped when remote is active) SHALL always run on the desktop. Ad-hoc `hc` commands from mods/programs SHALL be routed through SSH when remote is active (POSIX remote hosts only), with shell-safe quoting for dynamic arguments. Remote shell detection SHALL read the remote host's POSIX shell/env; non-POSIX (Windows) remote hosts are unsupported for program shell detection and SHALL fall back to local with a warning.

#### Scenario: Desktop file upload not supported over remote

- **WHEN** the user attempts a desktop file upload (e.g. drag-and-drop or paste) while connected to a remote core
- **THEN** the system shows an explanatory message that the file must be transferred to the remote host first, rather than attempting to read the local path on the remote

#### Scenario: Program shell detection on remote

- **WHEN** the app is in remote mode and needs to detect the agent/program shell
- **THEN** it SHALL use the remote host's shell and environment; on a non-POSIX remote host the detection is unsupported and the system falls back to local for that detection with a warning, while core data-plane operations remain on the remote

---

### Requirement: Connection testing

The system SHALL provide a way to test a remote configuration by running an SSH probe (`ssh <same args> hc --version`) and reporting success (version string) or failure (SSH/core error) without changing `active_remote`. The probe SHALL be exposed via a host API callable from the JS Settings page.

#### Scenario: Test with valid config

- **WHEN** the user clicks "Test connection" with a valid remote form
- **THEN** the system runs the SSH probe and shows the remote `hc` version on success

#### Scenario: Test with invalid host

- **WHEN** the user tests with an unreachable host
- **THEN** the system shows the SSH error message

---

### Requirement: Startup fallback to remote

When the app starts and no local core is found (`Need::Install`), the setup screen SHALL offer a third action "Connect to a remote core" alongside "Install it for me" and "I have it somewhere". Selecting it SHALL present the remote configuration form. On save the app SHALL persist the entry, set it as `active_remote`, close the setup window, and relaunch (matching the WSL switch pattern) to establish the SSH connection.

#### Scenario: No local core — remote option visible

- **WHEN** the setup screen shows `Need::Install` (no local `hc` found)
- **THEN** three buttons are visible: Install, Choose file, and Connect to remote

#### Scenario: Remote configured from setup

- **WHEN** the user fills the remote form from the setup screen and saves valid fields
- **THEN** the app stores the remote, sets it as `active_remote`, and relaunches to connect

#### Scenario: Remote connection fails from setup

- **WHEN** the SSH connection to the newly configured remote fails after relaunch
- **THEN** the setup screen shows `Need::Connect` with the SSH error and an action to edit the remote config or clear `active_remote`

---

### Requirement: Remote reconnection

When the SSH-backed core connection drops (network interruption, remote reboot, half-open TCP), the system SHALL reconnect by re-resolving `active_remote` from `settings.json` via the shared `connect_target()` factory. SSH keepalive (`ServerAliveInterval`/`ServerAliveCountMax`) SHALL bound half-open detection. The reconnected session SHALL target the same remote without touching local core state.

#### Scenario: SSH connection lost

- **WHEN** the SSH transport disconnects while in remote mode
- **THEN** the app shows the reconnecting overlay and retries with the same SSH target via `connect_target()`

#### Scenario: Reconnect re-reads active remote each iteration

- **WHEN** a reconnect is in progress
- **THEN** it SHALL re-read `active_remote` from `settings.json` each iteration so it does not reconnect to a stale target

---

### Requirement: Remote core update path

When a remote core is too old or incompatible (`Need::Fix`), the setup screen SHALL NOT offer to update the local core. Instead it SHALL show remote-specific fix guidance with the full SSH command including port and key (e.g. `ssh -i <key> -p <port> <user>@<host> hc update`) or attempt `hc update` over SSH when supported. The command copy button SHALL include the correct port and key flags.

#### Scenario: Remote core too old shows remote fix

- **WHEN** the remote `hc` fails the version/generation check
- **THEN** the `Need::Fix` screen shows remote-specific update instructions with the full SSH command (including `-p` and `-i` when non-default), not the local update button

---

### Requirement: Update probes are inform-only for remote

When `active_remote` is set, the periodic update check and `after_update()` probe SHALL query the remote core version via SSH and show an inform-only notification if newer, without executing `hc update`.

#### Scenario: Periodic and post-app-update probes are inform-only for remote

- **WHEN** the periodic update check or `after_update()` probe runs while `active_remote` is set
- **THEN** the system checks the remote core version and shows an inform-only notification if newer, without executing `hc update`

### Requirement: Explicit user update targets remote

When the user presses the update button in Settings → Updates or confirms the `Need::Fix` update while `active_remote` is set, the system SHALL execute `hc update --json` over SSH via `ssh_remote_command`.

#### Scenario: Explicit user update targets remote

- **WHEN** the user presses the update button in Settings → Updates or confirms `Need::Fix` update while `active_remote` is set
- **THEN** the system executes `hc update --json` over SSH via `ssh_remote_command`

### Requirement: No local core access when remote is active

When any update path runs while `active_remote` is set, the system SHALL NOT call `core_bin::update()` or probe the local core version.

#### Scenario: Remote active never touches local core

- **WHEN** any update path runs while `active_remote` is set
- **THEN** the system SHALL NOT call `core_bin::update()` or probe the local core version

---

### Requirement: Settings Remote page

The system SHALL provide an independent "Remote" section in Settings styled like Machines, using a dedicated `network` icon. It SHALL list "This computer" and configured remotes (plus disabled error rows), mark the active target with a green dot, support full-row radio switching, provide a top-right `+ Add a Remote` button opening a standalone Add Remote dialog (`~/.ssh/config` import and `account@IP:port` + key file), and support inline edit and delete confirmation.

#### Scenario: Distinct Remote icon

- **WHEN** Settings renders the navigation sidebar and Remote list rows
- **THEN** the Remote section and remote entries use the `network` icon (`network.svg`) rather than the `server` icon used by Machines

#### Scenario: Switch active target via full-row radio click

- **WHEN** the user clicks anywhere on the "This computer" row or a valid remote row (outside action buttons and inline edit/delete controls)
- **THEN** `active_remote` is updated via CAS write (`null` for "This computer" or the remote's `name`), UI state refreshes, reconnect is triggered immediately, and the green indicator dot moves to the active row with no restart prompt shown; write, refresh, or reconnect failures surface an error with a retry action

#### Scenario: Add remote from header action and SSH config

- **WHEN** the user clicks the top-right `+ Add a Remote` button in Settings → Remote
- **THEN** Settings closes and opens the standalone Add Remote modal dialog listing named hosts parsed from `~/.ssh/config` (supporting inline `Include` files via `sh` as in `machine-add`, global directives before the first `Host`, wildcard `Host` inheritance, `Match` isolation, first-value-wins precedence for `HostName`/`User`/`Port`, and `IdentityFile` accumulation)
- **WHEN** the user selects an SSH config host whose `user`, `host`, `port`, and single literal `key` are all present, unambiguous (no `Match` blocks, no failed `Include` glob expansion, and no unreadable `Include` file), free of unresolved `%` tokens or `${VAR}` env expansions, valid (non-bracketed host), and not conflicting with `remotes` or `remote_errors` names
- **THEN** the system saves the entry, refreshes state, and triggers immediate reconnect
- **WHEN** the user selects an SSH config host with missing required fields, multiple `IdentityFile` candidates, `IdentityFile none`, `Match`-affected config, failed `Include` glob expansion or unreadable `Include` file, unresolved `%` tokens or `${VAR}` expansions, bracketed IPv6 host, or a duplicate name conflict
- **THEN** the dialog pre-fills the manual form with the available fields, shows an explanatory hint, and focuses the missing, ambiguous, or conflicting field for confirmation

#### Scenario: Add remote via account@IP:port shorthand

- **WHEN** the user enters a hostname or IPv4 target in `account@IP:port` format (with `:port` optional, defaulting to 22) and provides a `key` file path (typing or via `Browse`)
- **THEN** the system parses `user`, `host`, and `port`, validates all fields (defaulting `name` to `host` if not customized, rejecting new bracketed IPv6 targets), performs a fresh UI pre-save duplicate check against `remotes` and `remote_errors`, allows testing via `Test connection`, persists the entry on save, awaits refreshed state, and triggers immediate reconnect

#### Scenario: Browse for key file

- **WHEN** the user clicks "Browse" next to the key field in either the Add Remote dialog or an inline row editor
- **THEN** the system file picker opens and the selected path populates the key field

#### Scenario: Delete remote with confirmation

- **WHEN** the user clicks Delete on a remote row
- **THEN** an inline confirmation strip expands below that row before removal from `remotes`, cancelling or pressing Escape dismisses it without removing the entry, and confirming deletion of the active remote resets `active_remote` to `null`, awaits refreshed state, and triggers immediate reconnect

#### Scenario: Edit remote

- **WHEN** the user clicks Edit on a remote row
- **THEN** an inline edit form expands below that row pre-filled with `account@IP:port`, `key` (with `Browse`), and `name`, plus `Test connection`, `Save`, and `Cancel` (preserving edit compatibility if the installed entry already has a bracketed IPv6 host, while rejecting newly introduced bracketed IPv6 hosts); saving valid non-conflicting changes updates the entry in place, activates it per `saveRemote`, awaits refreshed state, and triggers immediate reconnect

---

### Requirement: Backward compatibility

Existing installations with no `remotes` or `active_remote` in `settings.json` SHALL continue to work without any behavioral change. Missing fields SHALL be treated as `remotes: []` and `active_remote: null`.

#### Scenario: Upgrade with no remote config

- **WHEN** a user upgrades from a version without remote support
- **THEN** the app starts in local mode with no visible difference

#### Scenario: Malformed remote entry — isolated handling

- **WHEN** `settings.json` contains a remote entry with invalid fields (e.g. bad port, empty name)
- **THEN** the system reports per-entry validation errors in the settings error display without crashing, and the invalid entry is shown as disabled with its error explanation

---

### Requirement: Settings parsing fail-closed

The system SHALL parse `remotes` with per-entry isolation: a malformed entry (e.g. string port, oversized port) SHALL NOT cause the entire `settings.json` to fail to load. `active_remote` pointing to a missing or invalid entry SHALL be treated as an error (`Need::Connect`), not a silent fallback to local.

#### Scenario: Single malformed entry does not break other entries

- **WHEN** one entry in `remotes` has an invalid port type (e.g. string instead of number)
- **THEN** the other valid entries still load and are usable; only the malformed entry is shown as disabled

#### Scenario: Active remote is malformed fails closed

- **WHEN** `active_remote` references a name whose entry has invalid fields
- **THEN** startup shows `Need::Connect` with the specific validation error, not local mode

---

### Requirement: Setup retry and remote error recovery

Setup retry (`Need::Connect` Retry button) and any automatic reconnect SHALL resolve through the same `connect_target()` factory as initial connect, so that retrying after an SSH failure reconnects to the same remote target. The error screen for remote failures SHALL offer edit (reopen the remote form with current values) and clear (reset `active_remote` to `null` and return to local) actions in addition to retry.

#### Scenario: Retry after SSH failure targets the same remote

- **WHEN** initial SSH connect fails and the user presses Retry on the `Need::Connect` screen
- **THEN** the app reconnects to the same remote via `connect_target()`, not to the local core

#### Scenario: Edit remote from error screen

- **WHEN** the user selects edit on the remote `Need::Connect` error screen
- **THEN** the remote form reopens pre-filled with the current entry's values for correction

#### Scenario: Clear active remote from error screen

- **WHEN** the user selects clear on the remote `Need::Connect` error screen
- **THEN** `active_remote` is reset to `null` and the app falls back to local core discovery

---

### Requirement: Active remote change takes effect on next connect

Editing or switching `active_remote` via the Settings page SHALL take effect immediately on the next `connect_target()` invocation (including immediate reconnects triggered by Settings → Remote), without requiring or showing a restart prompt in Settings → Remote.

#### Scenario: Reconnect picks up changed active remote

- **WHEN** the user changes `active_remote` in Settings and reconnect runs immediately or after a transport drop
- **THEN** the reconnect reads the updated `active_remote` from `settings.json` and connects to the new target

---

### Requirement: Ad-hoc hc commands over SSH use safe quoting

Any ad-hoc `hc` commands routed through SSH (e.g. `hc update`, `hc --version` probe) SHALL shell-escape dynamic arguments so that values containing spaces, quotes, or shell metacharacters are passed safely to the remote shell. The quoting SHALL be verified with tests covering those characters.

#### Scenario: Remote hc command with special characters in args is quoted safely

- **WHEN** an `hc` command with arguments containing spaces, quotes, or shell metacharacters is routed through SSH
- **THEN** the remote POSIX shell receives the arguments exactly as intended, verified by tests that check the remote argv (not just the local quoting output); Windows remote hosts are out of scope
