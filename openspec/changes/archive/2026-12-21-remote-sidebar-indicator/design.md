# Design

## Context

See `proposal.md` for motivation and `specs/remote-core/spec.md` for observable requirements.

Today, `herdr-app` connects to either a local core (`ConnectedTarget::Local`) or a remote SSH/Docker core (`ConnectedTarget::Remote(RemoteEntry)`), published atomically in `src/remote.rs` on initial launch (`src/main.rs`, `src/setup.rs`) and reconnect (`src/window.rs`). However:

- `machines()` in `Snapshot` (`src/mods.rs`) always represents the primary connected core with `name: null`, and mods rely on `null` as the internal key for grouping (`s.machine ?? null`) and targeting (`run("space.new", { machine: "" })`).
- `remote.load()` reads `settings.json` synchronously from disk and is not tracked by `LiveReads`, and `settings()` only refreshes mods when look/WSL fields change (`settings::set(s)` returns `false` when `active_remote` changes). Meanwhile, `reconnected()` only calls `refresh_snapshot_mods(cx)`, which skips mods whose tracked `Snapshot` keys did not change (e.g. switching between two empty cores).

## Goals / Non-Goals

**Goals:**
- Provide a zero-I/O, reactive mod API for the currently connected core target so UI mods stay synchronized with the actual core connection across switches and reconnects.
- Preserve `machine: null` / `""` data semantics inside `spaces()`, `machines()`, and `space.new` while changing only the displayed label and icon for the primary core (`m === null`) when connected to a remote core.
- Keep local core UX identical to today and avoid breaking existing mods or personal layouts.

**Non-Goals:**
- Changing `Settings -> Remote`'s `"This computer"` local switcher row, `Settings -> Your herd`, `win98`, or `terminals`' `picker` mod.
- Renaming `null` inside `machines()` or `spaces()` (which would break machine-qualified IDs and mod compatibility).

## Decisions

### 1. Expose `remote.current()` via `Snapshot` (`LiveReads`) rather than polling `remote.load()` or overloading `machines()`

- **Choice**: Add `pub remote: Value` (default `Value::Null`) to `Snapshot` in `src/mods.rs`, `publish_remote(Value) -> bool` helper, and `remote.current` host function registered with `reader(reads.clone(), "remote", |s| &s.remote)`. In `AppWindow::publish_model` (`src/window.rs`), OR `changed |= mods::publish_remote(...)` with the other `Snapshot` publications from `crate::remote::current_installed_target()` (falling back to `current_target()` if needed) so a remote-only switch between two empty cores still calls `self.refresh_snapshot_mods(cx)`.
- **`AGENTS.md` core-growth check ("Before you grow the app's core: ask Can")**:
  1. *Does the app itself act on it?* No — this is purely UI presentation in mods.
  2. *Can only the app see it?* Yes — only the app holds the live `ConnectedTarget` (`src/remote.rs`) across initial connect and `reconnected()`; `remote.load()` only reads `settings.json` from disk.
  3. *Can mods not do it correctly, even with care?* Yes — during `reconnected()`, `window.rs` only calls `refresh_snapshot_mods(cx)`, and `settings::set(s)` returns `false` when only `active_remote` changes; without a `Snapshot`-backed `LiveReads` key, mods cannot reactively re-render when switching between two empty cores without polling disk, nor stay aligned with the live connected core while a reconnect is in flight.
  - Because this adds to the shared mod API (`defaults/herdr.d.ts` / `api/herdr.d.ts`), implementation requires Can's go-ahead on the `remote.current()` API addition per `AGENTS.md`.
- **Rationale**:
  - Backed by `LiveReads`, any mod calling `remote.current()` subscribes automatically and re-renders on `reconnected()` even if `spaces` and `machines` are unchanged.
  - Reflects the live connected `Core` rather than pending `settings.json` edits while a reconnect is still in flight.
  - Non-breaking addition under the existing `export namespace remote` in `defaults/herdr.d.ts` (and `api/herdr.d.ts` via `just api-update`).
- **Alternatives considered**:
  - *Mod-only `remote.load()`*: Reads `settings.json` from disk synchronously, is not reactive on `reconnected()`, and drifts from the displayed core during reconnect.
  - *Changing `machines()` `null` to remote name*: Breaks `s.machine ?? null === m` matching and `space.new { machine: "" }` semantics.
  - *Adding `remote` to `Settings`*: `Settings::compose()` is not recomposed in `reconnected()` and `settings()` is not tracked by `LiveReads`.

### 2. Primary-core label & icon resolution helper in sidebar/status mods

- **Choice**: Resolve the primary core (`m === null`) presentation from `remote.current?.()` (aliased as `remoteApi` or renaming the local `remote` array in `grouped()` so `const remote = [...]` in `sheet-side/spaces.js` and `spaces/main.js` does not shadow the imported `remote` namespace):
  - Label: `current?.name ?? "This computer"` (and lowercase `"this computer"` only when local in `"New space on ..."` tooltips).
  - Icon: `current ? (current.kind === "docker" ? "box" : "network") : "monitor"` (while sub-machines `m !== null` keep `"server"`).
- **Guard for tests/older harnesses**: Read via `remoteApi?.current?.() ?? null` so unit harnesses or older callers that do not mock `remote.current` gracefully treat the connection as local until explicitly provided.
- **Where applied**:
  - `defaults/mods/sheet-side/spaces.js`: `grouped()` enters the `[null, ...remote]` header path when `remote.length > 0 || Boolean(current)` (so remote cores always show their header even when `remote.length === 0`). Keep `this.folded` keyed by `null` for the primary core, and keep `run("space.new", { machine: m ?? "" })` and `id("machine-local")` unchanged so DOM IDs and core RPC targets stay stable even if a sub-machine shares the remote's `name`.
  - `defaults/mods/sheet-side/main.js`: `footer()` uses the primary-core label and icon when `machine === null`, and `machine` + `"server"` when `machine !== null`.
  - `defaults/mods/sheet-side/menus.js`: `machines()` uses the primary-core label and icon for the `name === null` entry.
  - `defaults/mods/spaces/main.js` and `defaults/mods/workspace-status/main.js`: Mirror the exact same behavior for personal layouts built from shipped mods.

### 3. Icon placement in `workspace-chrome`

- **Choice**: Copy `network.svg` and `box.svg` from `defaults/frame/settings/` into `defaults/mods/workspace-chrome/` so all shipped mods reference `mods/workspace-chrome/${icon}.svg` uniformly without reaching across into `frame/settings/`.
- **Rationale**: Keeps asset paths consistent with `monitor.svg` and `server.svg` (and `mod.clone` rewriting rules), and matches Settings → Remote Lucide `stroke-width="2"` style (`settings.svg` in `workspace-chrome` uses the same style).

## Risks / Trade-offs

- **Empty local vs empty remote visual difference**: When connected to a remote core with 0 spaces and 0 machines, `Spaces` will now render the remote header plus `"+ New space there"` (or collapsed `+` rail button), whereas an empty local core renders nothing under `Spaces`. → Intentional per requirement ("不論是否有 machine") so the user always sees which remote core is active and can create a space there immediately.
- **API compatibility lock**: Adding `remote.current()` changes `defaults/herdr.d.ts` and `api/herdr.d.ts`, while `api/released/herdr.d.ts` stays at the released floor until release time (`just api-bless`). → Non-breaking additive namespace export; `just api-update` updates `api/herdr.d.ts` and `cargo test` verifies lock compatibility.
- **Duplicate name between remote core and sub-machine**: If a remote core `"prod"` also has an `hc machine add` machine named `"prod"`, both headers display `"prod"`. → Internal keys (`null` vs `"prod"`), element IDs (`machine-local` vs `machine-prod`), and icons (`network`/`box` vs `server`) remain distinct, preventing state/folding collisions.
