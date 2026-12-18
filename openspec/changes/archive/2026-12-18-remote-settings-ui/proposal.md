# Proposal

## Why

The Settings → Remote page (`defaults/frame/settings/pages/remote.js`) currently uses a bare prototype layout with raw controls, browser-only `confirm()` calls, five separate input fields, no SSH config discovery, and the same `server.svg` icon as Machines. Aligning its visual design and Add/Edit/Delete flows with Settings → Machines (`herd.js` and `machine-add`) makes remote core configuration consistent, usable, and clear while keeping all backend SSH transport, registry persistence, and shared mod APIs unchanged.

## What Changes

- Redesign Settings → Remote (`defaults/frame/settings/pages/remote.js`, `defaults/frame/settings/main.js`, `defaults/frame/settings/ui.js`) to match the Machines settings layout (`group`, `card`, `iconBox`, `button`, `confirmStrip`).
- Add a **`+ Add a Remote`** primary button in the top-right header of Settings when the Remote section is active, opening a standalone modal dialog (`defaults/frame/remote-add/`) modeled after `machine-add` (`‹ Remote / Add a Remote` breadcrumb, close button, `Esc` returns to Settings → Remote).
- Support adding a remote from `~/.ssh/config` (including inline `Include` files matching `machine-add`'s `includeFiles`, global pre-`Host` directives, wildcard `Host` inheritance, `Match` boundary isolation, first-value-wins precedence for `HostName`/`User`/`Port`, and `IdentityFile` accumulation): saving immediately when unambiguous, valid, and non-duplicate, or pre-filling the manual form and focusing the missing/ambiguous field (including missing `Key file`, multiple `IdentityFile` candidates, `Match`-affected hosts, failed wildcard `Include` expansion, or entries using `%` tokens / `${VAR}` expansions) for manual confirmation.
- Support direct entry using `account@IP:port` (hostname or IPv4 with optional `:port`, defaulting to `22`; rejecting newly entered bracketed IPv6 targets that `ssh` cannot connect to, while preserving edit compatibility for already-installed bracketed entries) alongside a `Key file` field with `Browse`, an auto-defaulted/editable `Name` field, `Test connection`, and UI-layer pre-save duplicate-name checks against both `remotes` and `remote_errors` (leaving `herdr.remote.saveRemote` API untouched).
- Support inline **Update (Edit)** and **Delete** (with inline `confirmStrip`, replacing `confirm()`) directly under each remote row, awaiting an explicit async `refreshRemote()` before invoking `reconnectNow()` on saves and active-remote deletions, and surfacing load or reconnect failures with explicit recovery actions (`Retry` / `Retry reconnect`).
- Indicate the currently active target (`This computer` or a configured remote) with a green dot (`t.ansi2`) and switch targets via full-row radio-style click.
- Remove the restart prompt message from Settings → Remote, since switching targets and active-target mutations already trigger immediate reconnection.
- Add a distinct `network.svg` icon (`defaults/frame/settings/network.svg`) for the Remote navigation item and remote list rows.
- Update `defaults/AGENTS.md` and `src/SKILL.md` to match the updated Settings → Remote UI and immediate reconnect behavior.

## Capabilities

### New Capabilities
<!-- None; all changes refine the existing remote-core UI contract -->

### Modified Capabilities
- `remote-core`: Update the Settings Remote page and active-remote UI requirements to reflect the Machines-aligned list layout, full-row radio switching with green indicator dot, standalone Add Remote dialog with SSH config import and `account@IP:port` + key file form, inline edit/delete confirmation, UI-layer duplicate-name guard, awaited refresh + immediate reconnect (with retry recovery on refresh/reconnect failure), and removal of the restart prompt message in Settings → Remote.

## Impact

- **UI / Frame Mods**:
  - `defaults/frame/settings/main.js`
  - `defaults/frame/settings/ui.js`
  - `defaults/frame/settings/pages/remote.js`
  - `defaults/frame/settings/network.svg` (new)
  - `defaults/frame/remote-add/mod.json` (new)
  - `defaults/frame/remote-add/main.js` (new)
- **Docs**:
  - `defaults/AGENTS.md`
  - `src/SKILL.md`
- **Tests**:
  - `src/mods/render_tests.rs` (mock `remote.*` host functions in fixture and add render coverage for `frame/settings` Remote section & `frame/remote-add`)
  - `scripts/settings.test.ts` and `scripts/remote-add.test.ts` (behavioral tests for `account@IP:port`, SSH config global/wildcard/Include/failed-glob/`Match`/multi-`IdentityFile`/`%`-token/`${VAR}` handling, duplicate conflicts, inline edit/confirmStrip, new vs legacy bracketed IPv6 handling, active deletion, nested click isolation, and failed write / failed refresh / failed reconnect recovery)
- **Backend (`src/remote.rs`, `src/settings.rs`, `src/mods.rs`)**: No changes; existing `herdr.remote.*` host APIs and Rust persistence remain untouched.
