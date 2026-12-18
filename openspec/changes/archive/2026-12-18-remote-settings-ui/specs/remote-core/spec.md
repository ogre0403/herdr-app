# Spec Delta

## MODIFIED Requirements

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

### Requirement: Active remote change takes effect on next connect

Editing or switching `active_remote` via the Settings page SHALL take effect immediately on the next `connect_target()` invocation (including immediate reconnects triggered by Settings → Remote), without requiring or showing a restart prompt in Settings → Remote.

#### Scenario: Reconnect picks up changed active remote

- **WHEN** the user changes `active_remote` in Settings and reconnect runs immediately or after a transport drop
- **THEN** the reconnect reads the updated `active_remote` from `settings.json` and connects to the new target
