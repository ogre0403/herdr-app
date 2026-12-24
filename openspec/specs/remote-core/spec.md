# remote-core Specification

## Purpose

Lets users connect herdr-app to a herdr-core running on a remote host over SSH, treating its workspaces and terminals as if they were local — without requiring a local `hc` installation.

## Requirements

### Requirement: Remote core registry

The system SHALL persist remote cores in `settings.json` under `remotes`, supporting `kind: "ssh"` (default when omitted: `host`, `port` 1-65535 default 22, `user`, optional `key`), `kind: "docker"` (`container`, optional `user`), and `kind: "ssh_docker"` (`host`, `port` 1-65535 default 22, `user`, optional `key`, `container`, optional `container_user`). Each entry SHALL have a unique non-empty `name`, and `active_remote` SHALL hold the selected name or `null` using `snake_case` keys.

#### Scenario: Persist a new remote

- **WHEN** the user adds an SSH, Docker, or SSH + Docker remote with valid fields via the Remote settings page or Add Remote dialog
- **THEN** the entry is appended to `remotes` in `settings.json` and survives app restart

#### Scenario: Reject duplicate name

- **WHEN** the user tries to add or rename a remote to a name already in `remotes`
- **THEN** the operation is rejected with an error indicating the name conflict

#### Scenario: Existing file with duplicate names handled on load

- **WHEN** `settings.json` already contains two entries with the same `name` (e.g. from manual editing)
- **THEN** only the first occurrence is considered valid; the duplicates are treated as `RemoteEntryError` with detail "duplicate name" and shown as disabled; `active_remote` pointing to that name resolves to the valid first entry (duplicate errors do not block it — they are display-only disabled); deleting a name atomically removes every raw entry with that name (including duplicate errors) so no duplicate auto-promotes on next load, and a malformed first entry with that name keeps `active_remote` fail-closed — subsequent entries with the same name remain duplicate-disabled and SHALL NOT promote even if their own fields are valid

#### Scenario: Default port

- **WHEN** the user omits the port field or leaves it empty (empty string in the UI) on an SSH or SSH + Docker entry
- **THEN** the system treats it as port 22 (UI coerces empty string to 22 before saving; Rust uses `#[serde(default = "default_port")]` where `default_port() -> 22`)

#### Scenario: Tilde expansion for key path

- **WHEN** the optional `key` field on an SSH or SSH + Docker entry is present and starts with `~/`
- **THEN** the system resolves it relative to the user's home directory

#### Scenario: Invalid port rejected

- **WHEN** the user enters a port outside 1-65535 or a non-numeric value on an SSH or SSH + Docker entry
- **THEN** validation fails with a descriptive error before saving

#### Scenario: Key and host validation

- **WHEN** the user enters an empty `host` or empty `user` on an SSH or SSH + Docker entry
- **THEN** validation fails before saving
- **WHEN** the `host` or `user` value starts with `-`
- **THEN** validation fails (prevents SSH option injection)
- **WHEN** `key` is omitted, `null`, or `""` on an SSH or SSH + Docker entry
- **THEN** `key` normalizes to omitted (`None`) and validation succeeds
- **WHEN** `key` is a non-string value or whitespace-only string on an SSH or SSH + Docker entry
- **THEN** validation fails before saving

#### Scenario: Existing SSH entries without kind remain valid

- **WHEN** `settings.json` contains an SSH remote entry omitting the `kind` field (with or without `key`)
- **THEN** the system treats it as `kind: "ssh"` without requiring migration and ignores unknown fields other than `kind`

#### Scenario: Unknown kind fails closed per entry

- **WHEN** a `remotes` entry in `settings.json` has a `kind` value other than `"ssh"`, `"docker"`, or `"ssh_docker"` (or a non-string `kind`)
- **THEN** only that entry is treated as a `RemoteEntryError` (and fails closed if referenced by `active_remote`) without breaking other valid entries

---

### Requirement: Docker container target validation

The system SHALL validate Docker container fields on `docker` and `ssh_docker` entries before persistence or execution: `container` MUST be non-empty, without leading/trailing whitespace, and match `[a-zA-Z0-9][a-zA-Z0-9_.-]*`; optional container user (`user` on `docker`, `container_user` on `ssh_docker`) SHALL normalize `null`/omitted/`""` to `None`, and any non-empty value MUST match `<name-or-uid>[:<group-or-gid>]` with segments matching `[a-zA-Z0-9_][a-zA-Z0-9_.-]*`.

#### Scenario: Valid container without user

- **WHEN** the user saves or tests a Docker or SSH + Docker remote with `container: "dev-box"` and omitted, `null`, or `""` container user
- **THEN** validation succeeds and `docker exec` omits `-u`

#### Scenario: Valid container with user or uid:gid

- **WHEN** the user saves or tests a Docker or SSH + Docker remote with `container: "dev-box"` and container user `"alice"` or `"1000:1000"`
- **THEN** validation succeeds and `docker exec` passes `-u <user>`

#### Scenario: Invalid container or user rejected

- **WHEN** `container` is empty, has leading/trailing whitespace, starts with `-` or `.`, or contains whitespace or shell metacharacters, or a non-empty container user has leading/trailing whitespace (including whitespace-only), invalid characters, or malformed `:group`
- **THEN** validation fails with a descriptive error before saving or spawning `docker` or `ssh`

---

### Requirement: Active remote selection is mutually exclusive

The system SHALL connect to exactly one core at a time: either the local core (`active_remote` is `null`) or the remote identified by `active_remote`. WSL and remote modes SHALL be mutually exclusive — when `active_remote` is set, WSL routing is inactive. When `active_remote` is set, the app SHALL connect to that remote even if a local `hc` binary exists.

#### Scenario: Local mode by default

- **WHEN** `active_remote` is `null` or absent (fresh install, existing user)
- **THEN** the app behaves exactly as today — local core discovery, WSL support, no remote transport

#### Scenario: Remote mode selected despite local core present

- **WHEN** `active_remote` names a valid SSH, Docker, or SSH + Docker remote entry and a local `hc` binary also exists
- **THEN** the app skips local discovery and connects to the remote via its configured transport (SSH, Docker exec, or SSH + Docker exec)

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

The system SHALL establish the core connection over SSH by spawning `ssh` with `-T`, `BatchMode=yes`, askpass disabled, `-o ControlMaster=no -o ControlPath=none`, keepalive, and optional `-i <key>` / `-o IdentitiesOnly=yes` when `key` is set, using its stdin/stdout as the framed JSON-RPC channel. The framed protocol SHALL be identical to the local path.

#### Scenario: Successful SSH connection

- **WHEN** the active remote has valid SSH settings (with an explicit key or relying on `ssh-agent` / `~/.ssh/config` / default keys) and the remote host runs a compatible `hc`
- **THEN** the app completes the hello handshake within the timeout using `-o ControlMaster=no -o ControlPath=none`, validates generation/version, and opens the main window with the remote's workspaces and terminals

#### Scenario: SSH connection without explicit key

- **WHEN** the active SSH remote omits `key` (or has `key: null` / `""`)
- **THEN** the app omits `-i` and `-o IdentitiesOnly=yes` and skips local key-file existence checks while keeping `-T`, `BatchMode=yes`, `-o ControlMaster=no -o ControlPath=none`, and askpass disabled

#### Scenario: Hello timeout

- **WHEN** the SSH connection is established but the hello handshake does not complete within the timeout
- **THEN** the app kills the SSH child and shows `Need::Connect` with a timeout error

#### Scenario: SSH binary missing

- **WHEN** no `ssh` binary is found on the local system
- **THEN** the connection fails with `Need::Connect` and an error explaining that SSH is required

#### Scenario: Key file not found

- **WHEN** a non-empty `key` file is configured and does not exist at connection time
- **THEN** the connection fails with `Need::Connect` and an error identifying the missing key path

#### Scenario: Authentication failure

- **WHEN** SSH authentication fails (wrong key, no agent key available, host key mismatch, etc.)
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

### Requirement: Docker exec transport for core connection

The system SHALL establish a Docker remote core connection by spawning `docker exec -i [-u <user>] <container> hc connect` directly without allocating a TTY or wrapping the command in a shell, using its stdin/stdout as the framed JSON-RPC channel.

#### Scenario: Successful Docker connection

- **WHEN** `active_remote` names a valid Docker remote entry whose container is running and has a compatible `hc` binary on its default `PATH`
- **THEN** the app spawns `docker exec -i [-u <user>] <container> hc connect`, completes the hello handshake within the timeout, validates generation/version, and opens the main window with the container's workspaces and terminals

#### Scenario: Docker binary missing

- **WHEN** no `docker` binary is found on the local system
- **THEN** the connection fails with `Need::Connect` and an error explaining that `docker` is required

#### Scenario: Docker daemon unreachable or container not running

- **WHEN** the local Docker daemon is unreachable, the configured container does not exist, or the container is not running
- **THEN** the connection fails with `Need::Connect` showing the Docker stderr diagnostic and offering retry, edit, or clear actions

#### Scenario: Container hc not installed or missing from PATH

- **WHEN** `hc` is not available on the container's default `PATH`
- **THEN** the connection fails with `Need::Connect` indicating `hc` is missing in the container, with the `docker exec` stderr as context

#### Scenario: Docker hello timeout

- **WHEN** `docker exec` starts but the hello handshake does not complete within the timeout
- **THEN** the app kills the `docker` child process and shows `Need::Connect` with a timeout error

#### Scenario: Incompatible container core

- **WHEN** the container's `hc` version is too old or generation-mismatched
- **THEN** the same version/generation error handling as local mode is shown (`Need::Fix` with Docker update guidance or manual `docker exec` command)

---

### Requirement: Scope of remote transport

The system SHALL remote the core RPC data plane (workspace/terminal CRUD, event subscription, terminal attach/I/O, `machine/*` mesh display) and the explicitly listed `hc` CLI/control operations (including but not limited to connection testing and update probes, plus `hc` commands from mods/programs routed through the active remote transport — SSH, Docker exec, or SSH + Docker exec). The following operations SHALL remain local: app self-update and `mods.rs` file watching.

#### Scenario: Remote workspaces and terminals visible

- **WHEN** the app is connected to an SSH, Docker, or SSH + Docker remote core that has workspaces and terminals
- **THEN** they appear in the sidebar and panes including remote's own `machine/tN` terminals, while sidebar and status indicators identify the remote core by its configured name and transport icon instead of `"This computer"`

#### Scenario: Remote core's machine mesh displayed

- **WHEN** the remote core has its own `hc machine add` connections
- **THEN** those machines' terminals are displayed with qualified addresses (`machine/tN`) as in local mode

---

### Requirement: Local-only operations remain local with clear messaging

App self-update, `AGENTS.md` file watching, and `prepare_wsl_check` SHALL always run on the desktop. Ad-hoc `hc` commands from mods/programs SHALL route through the active remote transport (SSH, Docker, or SSH + Docker). Remote shell detection SHALL execute inside the active remote host or container's POSIX shell/env with core-enforced timeout and connection-generation cache isolation on all desktop OSes, falling back to local only when the remote lacks POSIX `sh`.

#### Scenario: Desktop file upload not supported over remote

- **WHEN** the user attempts a desktop file upload (e.g. drag-and-drop or paste) while connected to an SSH, Docker, or SSH + Docker remote core
- **THEN** the system shows an explanatory message that the file must be transferred first (`docker cp` for local Docker containers, `scp`/`rsync` for SSH hosts, or transferring to the remote host and `docker cp` into the container for SSH + Docker remotes), rather than attempting to read the local path on the remote

#### Scenario: Program shell detection on remote

- **WHEN** the app is connected to an SSH, Docker, or SSH + Docker remote core (or local core, including WSL on Windows) and needs to detect installed agents/programs on the primary core or a sub-machine (`--on <machine>`)
- **THEN** it SHALL atomically capture the installed `(connection_generation, target)` (plus local WSL context when local) across all connection publication paths, route both primary and sub-machine `hc exec --json [--on <machine>] --timeout 30 -- <remote_shell::check>` calls explicitly through that captured target (preserving WSL-aware local execution for local targets and never re-reading the global target onto a newly switched core), retain only the current generation in the `knownAgents` cache, and re-check the connection generation before both caching and returning (retrying once or returning a stale-connection error if the core changed); on a structured missing-`sh` error, sub-machine checks (`--on <machine>`) SHALL preserve the `powershell.exe` fallback over that same captured target for Windows sub-machines, whereas primary remote checks (`machine == None`) SHALL fall back to local detection with a warning ONLY on structured missing-`sh` errors (never on transport errors, timeouts, or malformed output)

---

### Requirement: Connection testing

The system SHALL test a remote configuration by running a transport `hc --version` probe over SSH, Docker exec, or SSH + Docker exec (using `-o ControlMaster=no -o ControlPath=none` on SSH probes and scrubbing all inherited `DOCKER_*` env for SSH + Docker) and reporting success (version string) or failure (transport/core error) without changing `active_remote`. The probe SHALL be exposed via a host API callable from the JS Settings and Add Remote pages.

#### Scenario: Test with valid config

- **WHEN** the user clicks "Test connection" with a valid SSH remote form (with or without `key`)
- **THEN** the system runs the SSH probe with `-o ControlMaster=no -o ControlPath=none` (so pre-existing SSH masters cannot bypass credential validation) and shows the remote `hc` version on success

#### Scenario: Test with valid Docker config

- **WHEN** the user clicks "Test connection" with a valid Docker remote form
- **THEN** the system runs `docker exec -i [-u <user>] <container> hc --version` and shows the container `hc` version on success

#### Scenario: Test with valid SSH + Docker config

- **WHEN** the user clicks "Test connection" with a valid SSH + Docker remote form (with or without `key` or `container_user`)
- **THEN** the system runs `ssh <same args> -o ControlMaster=no -o ControlPath=none "docker exec -i [-u <container_user>] <container> hc --version"` with all inherited `DOCKER_*` env scrubbed and shows the container `hc` version on success

#### Scenario: Test with invalid host

- **WHEN** the user tests with an unreachable host
- **THEN** the system shows the SSH error message

#### Scenario: Test with unreachable or missing container hc

- **WHEN** the user tests a Docker or SSH + Docker remote whose container is stopped/missing, lacks `hc` on its default `PATH`, or hangs past the probe timeout
- **THEN** the system terminates any timed-out probe process and shows the Docker/SSH or timeout error message

---

### Requirement: Startup fallback to remote

When the app starts and no local core is found (`Need::Install`), the setup screen SHALL offer a third action "Connect to a remote core" alongside "Install it for me" and "I have it somewhere". Selecting it SHALL present the remote configuration form supporting SSH, Docker, and SSH + Docker targets. On save the app SHALL persist the entry, set it as `active_remote`, close the setup window, and relaunch (matching the WSL switch pattern) to establish the remote connection.

#### Scenario: No local core — remote option visible

- **WHEN** the setup screen shows `Need::Install` (no local `hc` found)
- **THEN** three buttons are visible: Install, Choose file, and Connect to remote

#### Scenario: Remote configured from setup

- **WHEN** the user selects SSH, Docker, or SSH + Docker in the setup remote form and saves valid fields
- **THEN** the app stores the remote, sets it as `active_remote`, and relaunches to connect

#### Scenario: Remote connection fails from setup

- **WHEN** the connection to the newly configured SSH, Docker, or SSH + Docker remote fails after relaunch
- **THEN** the setup screen shows `Need::Connect` with the transport error and an action to edit the remote config or clear `active_remote`

---

### Requirement: Remote reconnection

When the remote-backed core connection drops, the system SHALL reconnect by re-resolving `active_remote` from `settings.json` via `connect_target()`. For SSH and SSH + Docker remotes, SSH keepalive (`ServerAliveInterval`/`ServerAliveCountMax`) SHALL bound half-open detection. Reconnects SHALL target the same remote without touching local core state or enforcing `hello.core.id` drift locking.

#### Scenario: SSH connection lost

- **WHEN** the SSH transport disconnects while in remote mode
- **THEN** the app shows the reconnecting overlay and retries with the same SSH target via `connect_target()`

#### Scenario: Docker connection lost

- **WHEN** the Docker exec transport disconnects while in Docker remote mode
- **THEN** the app shows the reconnecting overlay and retries with the same Docker container target via `connect_target()`

#### Scenario: SSH + Docker connection lost

- **WHEN** the SSH + Docker transport disconnects while in `ssh_docker` remote mode (including after container restart or recreation)
- **THEN** the app shows the reconnecting overlay and retries with the same `ssh_docker` target via `connect_target()` without locking on `hello.core.id` changes

#### Scenario: Reconnect re-reads active remote each iteration

- **WHEN** a reconnect is in progress
- **THEN** it SHALL re-read `active_remote` from `settings.json` each iteration so it does not reconnect to a stale target

---

### Requirement: Remote core update path

When a remote core is too old or incompatible (`Need::Fix`), the setup screen SHALL NOT offer to update the local core. Instead it SHALL show remote-specific fix guidance with a shell-explicitly quoted `ssh`, `docker exec`, or `ssh ... "docker exec ..."` command (POSIX `sh` on Unix, PowerShell single-quoted literals on Windows) matching the target's actual auth options (`-i` + `-o IdentitiesOnly=yes` whenever any `key` is set, `-p` when non-default, `-u` when set).

#### Scenario: Remote core too old shows remote fix

- **WHEN** the SSH, Docker, or SSH + Docker remote `hc` fails the version/generation check
- **THEN** the `Need::Fix` screen shows remote-specific update instructions and copyable command quoted for POSIX `sh` on Unix or explicitly labeled PowerShell (`'...'` single-quoted literals preventing `$`/`` ` ``/`%` expansion) on Windows, including `-i <quoted_key> -o IdentitiesOnly=yes` whenever any `key` is configured (including `~/.ssh/id_rsa` and keys with spaces, quotes, or metacharacters), `-p <port>` when port != 22, and `-u <user>` when set, not the local update button

---

### Requirement: Update probes are inform-only for remote

When `active_remote` is set, the periodic update check and `after_update()` probe SHALL query the remote core version via the active remote transport (SSH, Docker, or SSH + Docker) and show an inform-only notification if newer, without executing `hc update`.

#### Scenario: Periodic and post-app-update probes are inform-only for remote

- **WHEN** the periodic update check or `after_update()` probe runs while `active_remote` is set
- **THEN** the system checks the remote core version via SSH, Docker, or SSH + Docker and shows an inform-only notification if newer, without executing `hc update`

---

### Requirement: Explicit user update targets remote

When the user presses the update button in Settings → Updates or confirms the `Need::Fix` update while `active_remote` is set, the system SHALL execute `hc update --json` over the active remote transport (SSH, Docker, or SSH + Docker).

#### Scenario: Explicit user update targets remote

- **WHEN** the user presses the update button in Settings → Updates or confirms `Need::Fix` update while `active_remote` is set
- **THEN** the system executes `hc update --json` via `remote_command` over SSH, Docker, or SSH + Docker

---

### Requirement: No local core access when remote is active

When any update path runs while `active_remote` is set, the system SHALL NOT call `core_bin::update()` or probe the local core version.

#### Scenario: Remote active never touches local core

- **WHEN** any update path runs while `active_remote` is set
- **THEN** the system SHALL NOT call `core_bin::update()` or probe the local core version

---

### Requirement: Settings Remote page

The system SHALL provide a "Remote" section in Settings styled like Machines, using `network` for navigation and SSH rows, `box` for Docker rows, and `ssh-docker` (`ssh-docker.svg`) for SSH + Docker rows. It SHALL list "This computer" and configured remotes, mark the active target with a green dot, support full-row switching, open `+ Add a Remote` (`SSH` / `Docker` / `SSH + Docker` tabs), and support inline edit and delete confirmation.

#### Scenario: Distinct Remote icon

- **WHEN** Settings renders the navigation sidebar and Remote list rows
- **THEN** the Remote navigation item and SSH remote rows use `network.svg`, local Docker container rows use `box.svg`, and SSH + Docker rows use `ssh-docker.svg` rather than `server.svg`, `network.svg`, or `box.svg`

#### Scenario: Docker row subtitle formatting

- **WHEN** Settings renders a configured Docker container remote row
- **THEN** the row displays its `name` and subtitle `docker://[user@]<container>`

#### Scenario: SSH + Docker and optional-key SSH row subtitle formatting

- **WHEN** Settings renders a configured SSH + Docker remote row
- **THEN** the row displays its `name` and subtitle `ssh+docker://<user>@<host>:<port>/[<container_user>@]<container>`
- **WHEN** Settings renders a configured SSH remote row
- **THEN** the row displays its `name` and subtitle `<user>@<host>:<port>` (with ` · <key>` appended only when `key` is set)

#### Scenario: Switch active target via full-row radio click

- **WHEN** the user clicks anywhere on the "This computer" row or a valid remote row (outside action buttons and inline edit/delete controls)
- **THEN** `active_remote` is updated via CAS write (`null` for "This computer" or the remote's `name`), UI state refreshes, reconnect is triggered immediately, and the green indicator dot moves to the active row with no restart prompt shown; write, refresh, or reconnect failures surface an error with a retry action

#### Scenario: Add remote from header action and SSH config

- **WHEN** the user clicks the top-right `+ Add a Remote` button in Settings → Remote
- **THEN** Settings closes and opens the standalone Add Remote modal dialog with `SSH`, `Docker`, and `SSH + Docker` tabs, with the `SSH` tab listing named hosts parsed from `~/.ssh/config` (supporting inline `Include` files via `sh` as in `machine-add`, global directives before the first `Host`, wildcard `Host` inheritance, `Match` isolation, first-value-wins precedence for `HostName`/`User`/`Port`, and `IdentityFile` accumulation)
- **WHEN** the user selects an SSH config host whose matching blocks contain only allowlisted directives (`HostName`, `User`, `Port`, and zero or one literal `IdentityFile` not `none`), with `user`, `host`, and valid `port` present, no `Match` blocks, no failed `Include` glob expansion, no unreadable `Include` file, no unresolved `%` tokens or `${VAR}` env expansions, valid non-bracketed host, passing off-UI-thread ordered full-output `ssh -G` effective-config equivalence verification (using exact runtime flags across user and `/etc/ssh/ssh_config`, preserving cross-key record order, normalizing only the `host` CLI-echo metadata record while requiring `hostname`, `user`, `port`, `certificatefile`, and all other directives to match identically, except verified single-key `IdentitiesOnly=yes` / ordered expanded `identityfile` narrowing with zero extra literal identities or certificates), and not conflicting with `remotes` or `remote_errors` names
- **THEN** the system saves the entry (with `key` omitted when no `IdentityFile` is configured), refreshes state, and triggers immediate reconnect
- **WHEN** the user selects an SSH config host with missing required fields (`user`/`host`), multiple `IdentityFile` candidates, `IdentityFile none`, any directive outside `{HostName, User, Port, IdentityFile}`, any non-allowlisted difference in full `ssh -G` effective output (including system `/etc/ssh/ssh_config`, `KnownHostsCommand`, `RevokedHostKeys`, `CheckHostIP`, `HostbasedAuthentication`, `GSSAPIAuthentication`, `PreferredAuthentications`, or literal-host rules) or `ssh -G` failure/timeout, `Match`-affected config, failed `Include` glob expansion or unreadable `Include` file, unresolved `%` tokens or `${VAR}` expansions, bracketed IPv6 host, or a duplicate name conflict
- **THEN** the dialog pre-fills the manual form with the available fields, shows an explanatory hint naming the issue or mismatch, and focuses the missing, ambiguous, or conflicting field for confirmation

#### Scenario: Add remote via account@IP:port shorthand

- **WHEN** the user enters a hostname or IPv4 target in `account@IP:port` format (with `:port` optional, defaulting to 22) and optionally provides a `key` file path (typing or via `Browse`)
- **THEN** the system parses `user`, `host`, and `port`, validates all fields (defaulting `name` to `host` if not customized, rejecting new bracketed IPv6 targets), performs a fresh UI pre-save duplicate check against `remotes` and `remote_errors`, allows testing via `Test connection` (invalidated on subsequent edits), persists the entry on save, awaits refreshed state, and triggers immediate reconnect

#### Scenario: Browse for key file

- **WHEN** the user clicks "Browse" next to the optional key field in the Add Remote dialog (`SSH` or `SSH + Docker` tab) or an inline SSH / SSH + Docker row editor
- **THEN** the system file picker opens and the selected path populates the key field (discarding stale picker results if the user switched tabs, switched edited rows, or closed the editor before the picker resolved)

#### Scenario: Delete remote with confirmation

- **WHEN** the user clicks Delete on an SSH, Docker, or SSH + Docker remote row
- **THEN** an inline confirmation strip expands below that row before removal from `remotes`, cancelling or pressing Escape dismisses it without removing the entry, and confirming deletion of the active remote resets `active_remote` to `null`, awaits refreshed state, and triggers immediate reconnect

#### Scenario: Edit remote

- **WHEN** the user clicks Edit on an SSH remote row
- **THEN** an inline edit form expands below that row pre-filled with `account@IP:port`, optional `key` (with `Browse`), and `name`, plus `Test connection` (guarded against subsequent edits), `Save`, and `Cancel` (preserving edit compatibility if the installed entry already has a bracketed IPv6 host, while rejecting newly introduced bracketed IPv6 hosts); saving valid non-conflicting changes updates the entry in place, activates it per `saveRemote`, awaits refreshed state, and triggers immediate reconnect
- **WHEN** the user clicks Edit on a Docker remote row
- **THEN** an inline edit form expands below that row pre-filled with `container`, optional `user`, and `name`, plus `Test connection` (guarded against subsequent edits), `Save`, and `Cancel`; saving valid non-conflicting changes updates the entry in place, activates it per `saveRemote`, awaits refreshed state, and triggers immediate reconnect
- **WHEN** the user clicks Edit on an SSH + Docker remote row
- **THEN** an inline edit form expands below that row pre-filled with `account@IP:port`, optional `key` (with `Browse`), `container`, optional `container_user`, and `name`, plus `Test connection` (guarded against subsequent edits), `Save`, and `Cancel` (preserving edit compatibility if the installed entry already has a bracketed IPv6 host, while rejecting newly introduced bracketed IPv6 hosts); saving valid non-conflicting changes updates the entry in place, activates it per `saveRemote`, awaits refreshed state, and triggers immediate reconnect

---

### Requirement: Add Remote Docker container discovery and manual entry

The `+ Add a Remote` dialog SHALL provide an `SSH` / `Docker` / `SSH + Docker` tab switcher; when `Docker` is selected, it SHALL list running containers from the local desktop host's `docker` CLI (`docker ps`, bypassing WSL on Windows), probe each container for an available `hc` command, allow adding containers where `hc` is usable, mark containers without usable `hc` as unavailable without pre-filling the manual form, and provide a manual entry form (`Container`, optional `User`, and `Name`).

#### Scenario: List running containers and probe hc availability

- **WHEN** the user opens the `Docker` tab in `+ Add a Remote` (or clicks refresh)
- **THEN** the dialog queries the host `docker` CLI (`docker ps`) — bypassing WSL routing on Windows — to list running containers and probes `hc --version` inside each running container with bounded concurrency and per-probe timeout to show whether `hc` is available, discarding stale probe results if the list is refreshed or the dialog is closed

#### Scenario: Add a running container with working hc

- **WHEN** the user clicks a running container row (or its `Add` button) whose `hc` probe succeeded and whose name does not conflict with `remotes` or `remote_errors`
- **THEN** the system saves `{ name, kind: "docker", container }` (activating it), refreshes state, and triggers immediate reconnect

#### Scenario: Container without working hc is unavailable and does not pre-fill

- **WHEN** a running container's `hc` probe fails (e.g. `hc` not installed or not in default `PATH`)
- **THEN** the row displays an unavailable status, cannot be added directly, and clicking it SHALL NOT pre-fill the manual form

#### Scenario: Duplicate container name conflict on quick add

- **WHEN** the user tries to quick-add or manually add a remote whose name already exists in `remotes` or `remote_errors` (including concurrently)
- **THEN** the atomic create-only save rejects the conflict and the dialog reports the duplicate name error instead of overwriting the existing entry

#### Scenario: Manual Docker container entry with optional user

- **WHEN** the user enters a `Container` name/ID, optionally enters a `User` (`-u`), and optionally customizes `Name` (defaulting to `Container` when blank)
- **THEN** the user can test the configuration via `Test connection` (`docker exec -i [-u <user>] <container> hc --version`) and save via `Add`, triggering fresh duplicate validation, persistence, state refresh, and immediate reconnect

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

Setup retry (`Need::Connect` Retry button) and any automatic reconnect SHALL resolve through the same `connect_target()` factory as initial connect, so that retrying after a remote failure reconnects to the same remote target. The error screen for remote failures SHALL offer edit (reopen the matching SSH, Docker, or SSH + Docker remote form with current values) and clear (reset `active_remote` to `null` and return to local) actions in addition to retry.

#### Scenario: Retry after SSH failure targets the same remote

- **WHEN** initial SSH connect fails and the user presses Retry on the `Need::Connect` screen
- **THEN** the app reconnects to the same remote via `connect_target()`, not to the local core

#### Scenario: Retry after Docker failure targets the same remote

- **WHEN** initial Docker connect fails and the user presses Retry on the `Need::Connect` screen
- **THEN** the app reconnects to the same Docker remote via `connect_target()`, not to the local core

#### Scenario: Retry after SSH + Docker failure targets the same remote

- **WHEN** initial SSH + Docker connect fails and the user presses Retry on the `Need::Connect` screen
- **THEN** the app reconnects to the same SSH + Docker remote via `connect_target()`, not to the local core

#### Scenario: Edit remote from error screen

- **WHEN** the user selects edit on the remote `Need::Connect` error screen
- **THEN** the remote form reopens with the active entry's transport mode (`SSH`, `Docker`, or `SSH + Docker`) and values pre-filled for correction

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

Any ad-hoc `hc` commands routed through SSH or SSH + Docker (e.g. `hc update`, `hc --version` probe, mod `hc()` calls) SHALL shell-escape dynamic arguments so that values containing spaces, quotes, or shell metacharacters are passed safely to the remote POSIX shell. The quoting SHALL be verified with tests covering those characters.

#### Scenario: Remote hc command with special characters in args is quoted safely

- **WHEN** an `hc` command with arguments containing spaces, quotes, or shell metacharacters is routed through SSH or SSH + Docker
- **THEN** the remote POSIX shell receives the arguments exactly as intended (with `docker exec -i [-u <container_user>] <container> hc <quoted_args...>` for SSH + Docker and no inner `sh -c`), verified by tests that check the remote argv (not just the local quoting output); Windows remote hosts are out of scope

---

### Requirement: Ad-hoc hc commands over Docker pass direct argv

Any ad-hoc `hc` commands routed through a Docker remote (e.g. `hc update --json`, `hc --version`, mod `hc()` calls) SHALL pass arguments directly to `docker exec -i [-u <user>] <container> hc <args...>` without invoking a shell wrapper.

#### Scenario: Docker hc command preserves special characters in args

- **WHEN** an `hc` command with arguments containing spaces, quotes, or shell metacharacters is routed through a Docker remote
- **THEN** `docker exec` receives each argument as a separate argv element directly after `hc` without shell interpolation

---

### Requirement: Remote core indicator in sidebar and status mods

When connected to a local core, the sidebar Spaces list, footer, machine menu, and workspace status SHALL preserve `"This computer"` behavior (omitting the local header when no machines exist). When connected to a remote core, those surfaces SHALL display the remote's `name` and icon (`network` for SSH, `box` for Docker, `ssh-docker` for SSH + Docker) in place of `"This computer"`, and SHALL always render the remote header in Spaces even when no machines exist.

#### Scenario: Local core with no machines preserves flat space list

- **WHEN** the app is connected to the local core and no `hc machine add` machines exist
- **THEN** the Spaces list in `sheet-side` and `spaces` renders space rows directly without a `"This computer"` group header, while the sidebar footer and machine switcher menu display `"This computer"` with the `monitor` icon

#### Scenario: Local core with machines preserves This computer header

- **WHEN** the app is connected to the local core and one or more `hc machine add` machines exist
- **THEN** the Spaces list renders `"This computer"` with the `monitor` icon before its spaces, followed by each machine header with the `server` icon and its spaces

#### Scenario: Remote core without machines displays remote header

- **WHEN** the app is connected to an SSH remote named `"prod"`, a Docker remote named `"dev-box"`, or an SSH + Docker remote named `"prod/dev-box"` and no `hc machine add` machines exist on that remote
- **THEN** the Spaces list still renders the remote core's group header labeled `"prod"` (with `network` icon), `"dev-box"` (with `box` icon), or `"prod/dev-box"` (with `ssh-docker` icon) above its spaces, or above `"+ New space there"` when the remote core has no spaces, and collapsed rail tooltips reference the remote name instead of `"This computer"`

#### Scenario: Remote core with machines displays remote header and machine groups

- **WHEN** the app is connected to a remote core named `"prod"` (SSH, Docker, or SSH + Docker) that also has `hc machine add` machines (e.g. `"gpu-box"`)
- **THEN** the Spaces list renders the `"prod"` header (with `network`, `box`, or `ssh-docker` icon) and its spaces first, followed by `"gpu-box"` (with `server` icon) and its spaces, while new-space actions on `"prod"` still target the remote core itself (`machine: ""`)

#### Scenario: Sidebar footer, machines menu, and workspace status show remote name

- **WHEN** the app is connected to a remote core named `"prod"` and the active space lives directly on that remote core (`machine === null`)
- **THEN** the `sheet-side` footer, the `machines` popup menu item for the primary core, and the `workspace-status` mod display `"prod"` with the `network` (SSH), `box` (Docker), or `ssh-docker` (SSH + Docker) icon instead of `"This computer"`; if the active space is on a sub-machine `"gpu-box"`, the footer and `workspace-status` display `"gpu-box"` with the `server` icon while the `machines` menu still labels the primary core `"prod"`

#### Scenario: Settings Remote page keeps This computer local row

- **WHEN** the user opens Settings → Remote while connected to a remote core
- **THEN** the local target option in Settings → Remote continues to display `"This computer"` so the user can switch back to the local core

---

### Requirement: Live connected remote mod API

The `herdr` mod API SHALL expose `remote.current()` returning `{ name: string, kind: "ssh" | "docker" | "ssh_docker" } | null` reflecting the live connected core (`null` for local), backed by the reactive mod snapshot so mods reading it automatically re-render on initial connect and reconnect. `remote.load()` SHALL preserve `key: string` (`""` when omitted) on `ssh` entries in both `remotes` and `entries`.

#### Scenario: Local connection reports null

- **WHEN** the app is connected to the local core
- **THEN** `remote.current()` returns `null`

#### Scenario: Remote connection reports name and kind reactively

- **WHEN** the app connects or reconnects to an SSH remote `"prod"`, Docker remote `"dev-box"`, or SSH + Docker remote `"prod/dev-box"`
- **THEN** `remote.current()` returns `{ name: "prod", kind: "ssh" }`, `{ name: "dev-box", kind: "docker" }`, or `{ name: "prod/dev-box", kind: "ssh_docker" }` respectively, and mods that called `remote.current()` re-render automatically even when both cores have zero spaces and zero machines

#### Scenario: Existing remote.load() string consumers remain safe on keyless SSH entries

- **WHEN** a keyless SSH remote exists in `settings.json` and a mod calls `remote.load()`
- **THEN** both `remotes` and `entries` return `key: ""` (a string, never `undefined`) on that SSH entry so existing consumers calling string methods such as `entry.key.trim()` do not throw

### Requirement: SSH-tunneled Docker exec transport for core connection

The system SHALL establish an `ssh_docker` remote core connection by spawning `ssh` with `-T`, `BatchMode=yes`, askpass disabled, `-o ControlMaster=no -o ControlPath=none`, keepalive, and optional `-i <key>` / `-o IdentitiesOnly=yes` when `key` is set, executing `docker exec -i [-u <container_user>] <container> hc connect` without an inner `sh -c`, while scrubbing all inherited local `DOCKER_*` environment variables (ASCII case-insensitive prefix).

#### Scenario: Successful SSH + Docker connection

- **WHEN** `active_remote` names a valid `ssh_docker` entry whose SSH host is reachable and whose target container is running with a compatible `hc` on its default `PATH`
- **THEN** the app spawns `ssh` with `-o ControlMaster=no -o ControlPath=none`, askpass disabled, and all inherited `DOCKER_*` variables (ASCII case-insensitive, including `DOCKER_HOST`, `DOCKER_CONTEXT`, `DOCKER_CONFIG`, `DOCKER_TLS_VERIFY`, `DOCKER_CERT_PATH`, `DOCKER_API_VERSION`, etc.) removed from the child environment, executes `docker exec -i [-u <container_user>] <container> hc connect` on the remote host (leaving explicit user OpenSSH `SetEnv` directives and remote host Docker defaults untouched), completes the hello handshake within the timeout, validates generation/version, and opens the main window with the container's workspaces and terminals

#### Scenario: SSH + Docker connection without explicit key

- **WHEN** `active_remote` names a valid `ssh_docker` entry with `key` omitted, `null`, or `""`
- **THEN** the app omits `-i` and `-o IdentitiesOnly=yes` and skips local key-file existence checks while keeping `-o ControlMaster=no -o ControlPath=none`, `-T`, `BatchMode=yes`, and askpass disabled so OpenSSH authenticates via `ssh-agent`, `~/.ssh/config`, or default keys

#### Scenario: SSH binary missing or configured key file missing

- **WHEN** no `ssh` binary is found on the local system, or the `ssh_docker` entry specifies a non-empty `key` path that does not exist
- **THEN** the connection fails with `Need::Connect` identifying the missing `ssh` binary or missing key path before spawning

#### Scenario: Remote Docker error or container hc missing

- **WHEN** remote `docker` is unavailable, the container does not exist or is stopped, or `hc` is missing from the container's default `PATH`
- **THEN** the connection fails with `Need::Connect` showing the diagnostic stderr context and offering retry, edit, or clear actions

#### Scenario: SSH + Docker hello timeout

- **WHEN** `ssh` starts for an `ssh_docker` entry but the hello handshake does not complete within the timeout
- **THEN** the app kills and reaps the `ssh` child process and shows `Need::Connect` with a timeout error

#### Scenario: Incompatible container core over SSH

- **WHEN** the remote container's `hc` version is too old or generation-mismatched
- **THEN** the app shows `Need::Fix` with SSH + Docker update guidance and the full copyable `ssh` + `docker exec` command

---

### Requirement: Add Remote SSH + Docker container discovery and manual entry

The `+ Add a Remote` dialog's `SSH + Docker` tab SHALL list saved SSH remotes and `~/.ssh/config` hosts plus manual SSH target entry, automatically query remote `docker ps` and probe `hc --version` per container when a verified SSH host is selected using an owner-scoped cancellable discovery coordinator, allow one-click adding available containers, mark unavailable containers without pre-filling, and provide manual container entry.

#### Scenario: Selecting a verified SSH host automatically lists and probes remote containers

- **WHEN** the user selects a saved SSH remote or an `~/.ssh/config` host that passes both the fail-closed allowlist (`{HostName, User, Port, IdentityFile}` only, zero or one literal `IdentityFile` not `none`, no `Match`, no unresolved `Include`, no `%`/`${VAR}`, non-bracketed host) and off-UI-thread ordered full-output `ssh -G` effective-config equivalence verification (comparing the ordered sequence of all `(key, value)` records printed by OpenSSH using exact runtime flags across user and `/etc/ssh/ssh_config`, normalizing only the `host` CLI-echo metadata record while requiring `hostname`, `user`, `port`, `certificatefile`, and every other directive in exact order, except for single-key aliases where `identitiesonly` `no`->`yes` and exact ordered expanded `identityfile` verification confirm zero extra literal identities or certificates) in the `SSH + Docker` tab
- **THEN** the dialog immediately connects over SSH (running remote `docker ps` with all inherited `DOCKER_*` env scrubbed, askpass disabled, and `-o ControlMaster=no -o ControlPath=none`) to list running containers and probes `hc --version` inside each container through an owner-scoped Rust discovery coordinator capping app-initiated SSH discovery/probe concurrency at 2, enforcing a 15s post-permit execution timeout (surfacing server throttling or slow auth/Docker responses as retryable errors), and binding every row and probe to an immutable snapshot of that SSH target

#### Scenario: Selecting an incomplete, unverified, or divergent SSH config host or Custom SSH target

- **WHEN** the user selects an `~/.ssh/config` host with missing/ambiguous fields, any directive outside `{HostName, User, Port, IdentityFile}`, any non-allowlisted difference or reordering in ordered full `ssh -G` output (including system `/etc/ssh/ssh_config`, extra literal `IdentityFile`/`CertificateFile`, `KnownHostsCommand`, `RevokedHostKeys`, `CheckHostIP`, `HostbasedAuthentication`, `GSSAPIAuthentication`, `PreferredAuthentications`, or literal-host rules) or `ssh -G` failure/timeout, or selects custom SSH host entry
- **THEN** the dialog does NOT auto-probe; it reveals/focuses the SSH `Target (account@IP:port)` and optional `Key file` (with `Browse`) inputs pre-filled with available fields and an explanatory hint naming the issue/mismatch, and queries remote containers only when the user triggers `List containers` / `Refresh`

#### Scenario: Pre-commit edits or context changes cancel queued, starting, and running discovery work

- **WHEN** the user edits the custom SSH `Target` or `Key` (including via `Browse`), switches SSH hosts, refreshes, switches tabs, closes the dialog, or the overlay is externally destroyed while `ssh -G` verification, discovery `docker ps`, container probes, `Test connection`, or `pickFiles` are queued, starting, or running
- **THEN** the dialog (and its Rust host-managed view lifecycle guard on external destruction) cancels only its own owner's superseded discovery sequence (aborting queued permit waiters, killing/reaping any active child and process-group/Job-Object descendants still within that OS containment boundary, reclaiming retired owner state once drained while rejecting unknown/retired IDs, and never cancelling independent concurrent callers), clears stale container rows and test results, and discards late pre-commit async responses both before and after every `await`

#### Scenario: Committed save reconciles refresh before reconnect and newest revision wins even if overlay is destroyed

- **WHEN** the user submits a quick-add or manual add (using opt-in host-coordinated `{ reconcile: true }`) and `saveRemote` is in flight (including concurrent coordinated or legacy mutations, failing CAS writes, inactive remote deletions, or external overlay destruction)
- **THEN** conflicting form edits, tab switches, and user dismissal are blocked during the save, and the Rust host serializes all host mutations (marking `mutation_in_progress` around the CAS write so off-UI-thread workers wait for the CAS outcome without blocking the UI thread while UI publication performs a non-blocking compare-and-publish, bumping `desired_revision` on CAS commit, tracking explicit `revision_kind` (`Legacy` | `Coordinated`) so `RefreshFailed` keeps the reconnect/publish gate closed until retried or superseded, handing off active `PendingRefresh`/`PendingReconnect`/`Reconnecting` switches across interleaved legacy mutations, and marking previously failed revisions `Superseded` on later standalone legacy writes so `reconcileRetry` never silently reconciles a legacy target), gates reconnect start and publication on matching `refreshed_revision == desired_revision` and expected phase, carries forward reconnect needs against the live installed target (skipping reconnect on inactive deletion only when already synced), tracks distinct `Reconnecting` / `ReconnectFailed` / `Superseded` / `Done` states (transitioning to `Done` ONLY after matching-revision publication or confirmed sync), and publishes reactive `remote.reconcileState()` snapshot updates so any mounted or subsequently opened Settings view automatically observes async `RefreshFailed`, `ReconnectFailed`, `Superseded`, or `Done` transitions without polling or duplicate reconnects

#### Scenario: One-click add available remote container

- **WHEN** the user clicks a running remote container row (or its `Add` button) whose `hc` probe succeeded
- **THEN** the system builds the `kind: "ssh_docker"` entry from that row's immutable SSH target snapshot with default `name` `<host_or_alias>/<container>`; if that name does not conflict with `remotes` or `remote_errors`, it saves with `createOnly: true`, refreshes state, and triggers immediate reconnect; if the name conflicts, it pre-fills the manual form with the conflict hint focused on `Name` (or reports the conflict) without overwriting the existing entry

#### Scenario: Remote container without working hc is unavailable and does not pre-fill

- **WHEN** a remote running container's `hc` probe fails
- **THEN** the row displays an unavailable status, cannot be added directly, and clicking it SHALL NOT pre-fill the manual container form

#### Scenario: Manual SSH + Docker container entry with optional container user and optional key

- **WHEN** the user enters a valid SSH `Target`, optional `Key file`, `Container`, optional `Container user`, and optional `Name` (defaulting to `<host>/<container>` when blank)
- **THEN** the user can test the configuration via `Test connection` (guarded against subsequent form edits) and save via `Add`, triggering fresh duplicate validation, atomic create-only persistence, state refresh, and immediate reconnect

---
