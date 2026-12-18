# Design

## Context

See `proposal.md` for motivation. Currently, `defaults/frame/settings/pages/remote.js` renders an unstyled prototype inside `Settings`, whereas `defaults/frame/settings/pages/herd.js` and `defaults/mods/machine-add/main.js` establish the visual and interaction patterns for machine management (`group`/`card`/`row`/`button`/`confirmStrip` from `defaults/frame/settings/ui.js`, header action button in `defaults/frame/settings/main.js`, and a standalone modal dialog for adding via `~/.ssh/config` or typed target).

Existing host APIs in `src/mods.rs` (`herdr.remote.load`, `saveRemote`, `removeRemote`, `setActiveRemote`, `testConnection`, `reconnectNow`) and Rust persistence/validation in `src/settings.rs` and `src/remote.rs` remain completely unchanged:
- `save_remote_and_activate` (`src/settings.rs:1145`) persists the entry and sets `active_remote` to `entry.name`.
- `remove_remote` removes all raw entries matching `name` and clears `active_remote` if it pointed to `name`.
- `validate_remote_entry` (`src/settings.rs:673`) accepts hostnames/IPv4 (`^[a-zA-Z0-9._-]+$`) and valid bracketed IPv6 (`[...]`), while `src/remote.rs` passes `user@host` directly to `ssh` and checks literal `PathBuf::from(&expand_tilde(&entry.key)).exists()`.

## Goals / Non-Goals

**Goals:**
- Keep the change strictly UI-only (`defaults/frame/` + docs + tests), preserving all existing Rust core code and shared `herdr.remote.*` mod APIs per `AGENTS.md` core/compatibility rules and the user's UI-only constraint.
- Match Settings → Machines visual design and interaction polish on Settings → Remote.
- Provide a standalone `+ Add a Remote` modal dialog (`frame-remote-add`) launched from Settings' top-right header, matching `machine-add`'s hand-off pattern (`closeWindow()` → `openOverlay(...)` → return to `app.settings { section: "remote" }` on dismiss).
- Support both `~/.ssh/config` host import (following OpenSSH global, wildcard, `Include`, `HostName`/`User`/`Port` precedence, `Match` isolation, and `IdentityFile` accumulation semantics) and `account@IP:port` + key file entry.
- Support inline edit and inline-confirmed delete (`confirmStrip`) directly on remote rows.
- Indicate the active core target with a green dot (`t.ansi2`) and switch targets by clicking anywhere on the row, keeping UI state and the live connection synchronized via an awaited `refreshRemote()` + `reconnectNow()`, recovering cleanly on refresh or reconnect failure, and displaying no restart prompt.
- Replace the duplicated `server.svg` icon with a dedicated `network.svg`.

**Non-Goals:**
- Changing `src/settings.rs`, `src/remote.rs`, `src/mods.rs`, `settings.json` schema, or shared mod API compatibility (including `herdr.remote.saveRemote`'s upsert semantics when `originalName` is omitted — any core API change requires Can's approval).
- Changing the startup/setup remote form in `src/setup.rs`.
- Refactoring `defaults/mods/machine-add/main.js` (keep `machine-add` untouched; implement dedicated SSH config + target helpers in `frame-remote-add` and Settings `remote.js`).

## Decisions

### 1. Standalone dialog under `defaults/frame/remote-add/` (`frame-remote-add`)
- **Choice**: Place the Add Remote dialog in `defaults/frame/remote-add/{mod.json, main.js}`, which `build.rs` embeds via `FRAME_MODS` and `src/mods.rs` loads as `frame-remote-add`.
- **Rationale**: Unlike `machine-add` (which is also opened from sidebar mods and welcome screens), Add Remote is an internal Settings dialog. Keeping it under `defaults/frame/` avoids exposing a standalone user mod in `~/.config/herdr-app/mods/` while still supporting `openOverlay({ mod: "frame-remote-add", kind: "dialog", modal: true, width: ..., props: { from: "settings" } })` and full `herdr.remote.*` host access.

### 2. Iconography (`defaults/frame/settings/network.svg` + `ui.js`)
- **Choice**: Add a 24x24 Lucide-style `network.svg` (`stroke="currentColor"`, `stroke-width="2"`) in `defaults/frame/settings/network.svg`. Update `Settings` navigation in `defaults/frame/settings/main.js` (`icon: "network"`) and update `ui.iconBox(t, name)` in `defaults/frame/settings/ui.js` to resolve `"network"` (alongside `"smartphone"`) from `"frame/settings/"`.

### 3. Full-row radio switching, green dot, awaited refresh, and post-write recovery
- **Choice**: Render `This computer` (`id="st-remote-local"`) and each configured remote inside `this.group(t, "Remote cores", rows)` using `card` rows:
  - Active row displays a green 7x7 dot (`t.ansi2`); inactive valid rows display a dim 7x7 dot (`t.dim`).
  - Clicking anywhere on an inactive valid row calls `setActiveRemote(target)` (`null` or `r.name`), awaits state refresh, and invokes `reconnectNow()`.
  - Action buttons (`Edit`, `Delete`), inline edit inputs/buttons, and `confirmStrip` call `cx.stop_propagation()` on `on_mouse_down("left", ...)` / `on_click` so row interactions never fire accidentally.
  - Malformed `remote_errors` entries render as non-clickable disabled error rows showing `e.raw_name` and `e.detail`.
  - **Properly awaited refresh (fixing existing `loadRemote` fire-and-forget bug)**:
    - Existing `remote.js` `loadRemote(cx)` called `cx.spawn(...)` without returning a Promise and swallowed errors with `catch {}`, so `await this.loadRemote(cx)` returned `undefined` immediately.
    - Replace that with `async refreshRemote()` which directly returns `await herdr.remote.load()`, updates `this.remoteData`, and propagates/records errors instead of swallowing them (`loadRemote(cx)` simply runs `cx.spawn` around `refreshRemote()` for lifecycle callers like `enterRemote(cx)`).
  - **Synchronized reconnect & post-write recovery**:
    - Because `saveRemote` activates the saved entry (`active_remote = entry.name`), every successful `saveRemote` (new add, inactive edit, active edit) and every `removeRemote` on the active remote triggers `reconnectNow()`.
    - **Order of operations**: After a confirmed write (`setActiveRemote`, `saveRemote`, `removeRemote`), immediately `await this.refreshRemote()` (closing edit/confirm state and updating `remoteData`, green dot, and `Added` badge) **before** calling `reconnectNow()`.
    - If `refreshRemote()` fails after a confirmed write: retain a `pendingReconnect` flag (when the write changed/updated the active target), display the load error notice (`"Saved, but failed to reload remotes: ..."`) with a **`Retry`** button that re-runs `refreshRemote()` and, once refresh succeeds, automatically resumes `reconnectNow()` (clearing `pendingReconnect`, or transitioning to `Retry reconnect` if reconnect fails) so the live target never stays stale.
    - If `reconnectNow()` fails after a confirmed write: preserve the refreshed state, display the error notice (`"Saved, but reconnect failed: ..."`), and render an explicit **`Retry reconnect`** button calling `herdr.remote.reconnectNow()` directly — so the user never retries `saveRemote` on an already-created entry.
  - Remove the restart prompt text from `remote.js` completely.
- **Escape handling**: Wire `this.cancelRemoteEdit()` into `Settings.dismiss(cx)` and `selectSection` in `defaults/frame/settings/main.js` (mirroring `cancelHerdEdit()`) so `Escape` cancels an active inline edit or delete confirmation before closing Settings.

### 4. `account@IP:port` parsing, bracketed IPv6 guard, inline Edit / Delete, and UI duplicate check
- **Choice**: Represent both Add and inline Edit forms with three inputs:
  - `Target` (`account@IP:port`, `:port` optional defaulting to `22`)
  - `Key file` (with `Browse` button calling `herdr.pickFiles({ prompt: "Select SSH key" })`)
  - `Name` (in Add: auto-defaults to parsed `host` until manually edited; in Edit: pre-filled with `r.name` and passes `r.name` as `original` to `herdr.remote.saveRemote`)
- **Target parser (`parseTarget`) & new vs legacy IPv6 validation**:
  - Split at the last `@` (reject missing `@`, empty `user`, or empty host/port).
  - If the host part starts with `[`, parse `[...]` and optional `:port` after `]`; otherwise split optional `:port` on `:` and validate integer `1..=65535` (default `22`).
  - Because `src/remote.rs` passes `user@host` verbatim to `ssh` (which fails for `user@[::1]`), **reject newly entered bracketed IPv6 targets** in `frame-remote-add` and when an inline Edit changes `host` to a new `[...]` value (`"Bracketed IPv6 targets are not supported by SSH transport"`).
  - **Compatibility for installed entries**: When inline Edit loads an existing entry whose saved `host` already equals that `[...]` value, permit saving updates to its other fields (or keeping that existing host) so installed user entries accepted by `src/settings.rs` remain editable.
- **Delete confirmation**: Replace `confirm(...)` with `this.confirmStrip(t, ...)` directly inside the target row, matching `herd.js` (`machineRow`).
- **UI-layer pre-save duplicate check (preserving UI-only scope)**:
  - Keep `herdr.remote.saveRemote` untouched in `src/mods.rs` / `src/settings.rs` (since changing a shared mod API requires Can's review and breaks upsert mod callers).
  - Right before calling `saveRemote(entry, original)`, call `await herdr.remote.load()` and reject if `entry.name` conflicts with any entry in `fresh.remotes` or `fresh.remote_errors` (`raw_name`) — excluding `original` when `original === entry.name` in an edit.

### 5. `~/.ssh/config` parsing (OpenSSH global/wildcard/Include/`Match`/`IdentityFile` semantics)
- **Choice**: Unlike `machine-add` (which passes the alias to `ssh <alias>` and lets OpenSSH resolve options), `remote-core` stores explicit `{ name, host, port, user, key }` and runs `ssh -i <key> -p <port> <user>@<host>`. Therefore `frame-remote-add`'s `parseConfig` evaluates OpenSSH semantics conservatively:
  - **Global directives & `Include` expansion**:
    - Directives appearing before the first `Host` or `Match` block apply globally to every host (equivalent to top-of-file `Host *`).
    - Expand `Include` directives inline at the exact line they appear using `includeFiles` (matching `defaults/mods/machine-add/main.js` `sh` glob expansion). Track `hasUnresolvedInclude = true` whenever a wildcard `Include` pattern fails to expand (e.g. `sh` unavailable or non-zero exit) **or** reading an included file fails (`readTextFile` rejects / is unreadable) so an incomplete config can **never** look valid for auto-save. Preserve enclosing block context if `Include` appears inside a `Host` block.
  - **`Host` wildcard inheritance, `Match` isolation, and precedence**:
    - Record each block's patterns (`*`, `?`, `!negated`) and directives in file order.
    - A `Match` directive closes the preceding `Host` block, ignores directives until the next `Host`, and marks hosts in the config as `hasMatch = true`.
    - Collect distinct concrete (non-wildcard, non-negated) aliases as selectable hosts. For each alias, walk matching blocks (global + matching `Host` patterns) in file order:
      - `HostName`, `User`, `Port`: **first-value-wins** (case-insensitive keys, `Key Value` or `Key=Value`, stripping surrounding quotes).
      - `IdentityFile`: **accumulates** all matching entries in order (deduplicating identical values).
  - **Auto-save vs manual confirmation (`Option A`)**:
    - Route to manual confirmation whenever any of these hold: missing `User`, `Port` outside `1..=65535`, `IdentityFile none`, `0` or `>1` distinct `IdentityFile` candidates, `hasMatch`, `hasUnresolvedInclude`, unresolved `%`-tokens (`%r`, `%h`, `%n`, `%p`, `%u`, `%i`, `%L`, `%l`, `%%`, etc.) or `${VAR}` env expansions in `HostName`/`User`/`IdentityFile`, bracketed IPv6 host, or duplicate name conflict.
    - Otherwise save directly via `herdr.remote.saveRemote(entry, null)`, await `refresh()`, and invoke `reconnectNow()` (with `Retry` / `Retry reconnect` fallback on failure).
    - When routing to manual confirmation: pre-fill the bottom manual form (`target`, first `key` candidate if any, `name`), display a concise inline hint explaining why confirmation is needed, and focus the relevant input (`keyInput` if key needs attention/selection, `nameInput` on conflict, else `targetInput`).

### 6. Render & behavioral test coverage and documentation sync
- **Render tests (`src/mods/render_tests.rs`)**: Stub `remote.load`, `remote.saveRemote`, `remote.removeRemote`, `remote.setActiveRemote`, `remote.testConnection`, and `remote.reconnectNow` in `src/mods/render_tests.rs`'s fixture `module()` and add render tests for `frame/settings` (`section: "remote"`) and `frame/remote-add`.
- **Stateful JS tests (`scripts/settings.test.ts`, `scripts/remote-add.test.ts`)**: Use stateful host mocks to test failed writes, failed post-write `remote.load()` + `Retry` (verifying successful retry resumes the pending `reconnectNow()`), failed `reconnectNow()` + `Retry reconnect` (verifying retry does not re-call `saveRemote`), active deletion, inactive edit vs active edit vs new add, UI duplicate checks (`remotes` + `remote_errors`), new vs legacy bracketed IPv6 edit compatibility, nested control click propagation, and `~/.ssh/config` global/wildcard/Include/failed-glob/unreadable-include/`Match`/multi-`IdentityFile`/`%`-token/`${VAR}` handling.
- **Docs (`defaults/AGENTS.md`, `src/SKILL.md`)**: Update the Remote sections (`defaults/AGENTS.md:970-971`, `src/SKILL.md:150`) to describe the redesigned Settings → Remote UI, `+ Add a Remote` dialog, and immediate reconnect without a restart banner.

## Risks / Trade-offs

- **UI-only duplicate check vs external concurrent writers**:
  - *Risk*: Keeping `herdr.remote.saveRemote` untouched means concurrent writes from outside the UI between `remote.load()` and `remote.saveRemote()` still follow `save_remote_and_activate`'s upsert semantics, whereas the `remote-core` spec's `Reject duplicate name` scenario assumes strict duplicate rejection.
  - *Mitigation*: Fresh `remote.load()` immediately before `saveRemote` prevents duplicate overwrites in normal UI operation while respecting `AGENTS.md`'s core/API freeze and the user's UI-only constraint; if strict cross-writer atomicity is ever needed on `originalName == null`, propose that small `src/settings.rs` / `src/mods.rs` change to Can separately.
- **Conservative auto-save gating (`Match`, failed `Include` glob, multi-`IdentityFile`, `%` / `${VAR}`)**:
  - *Risk*: Complex SSH configs route to one-click manual confirmation instead of silent one-click save.
  - *Mitigation*: Pre-filling the form with `Test connection` prevents silently persisting broken or wrong SSH credentials while keeping import fast.
