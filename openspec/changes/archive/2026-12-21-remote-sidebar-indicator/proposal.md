# Proposal

## Why

When `herdr-app` connects to a remote `herdr-core` (via SSH or Docker container), the default `main` layout's left sidebar renders identically to a local `herdr-core`: it omits any group header when no `hc machine add` machines exist and labels the core's own spaces as `"This computer"` whenever machines exist, as well as in the sidebar footer and machine switcher menu. Users cannot tell at a glance whether they are working in a local core or which remote core (SSH or Docker) they are currently connected to.

## What Changes

- Keep local `herdr-core` display completely unchanged (`"This computer"` with `monitor` icon when machines exist, no group header in the Spaces list when no machines exist).
- When connected to a remote `herdr-core` (SSH or Docker container), replace `"This computer"` with the active remote's `name` across the `main` layout's left sidebar (`sheet-side` Spaces list, collapsed rail tooltips, footer machine indicator, and machines popup menu) as well as the standalone `spaces` and `workspace-status` shipped mods.
- When connected to a remote `herdr-core` with zero `hc machine add` machines, still display the remote core's group header (with its `name`, transport icon, `+` action, status dot, and fold toggle) above its spaces (or `+ New space there` when empty).
- Use transport-consistent icons matching Settings → Remote: `network` for SSH remote cores and `box` (cube) for Docker container remote cores (while `hc machine add` machines continue using `server`).
- Expose the live connected target reactively to mods via `herdr.remote.current()` (`{ name: string, kind: "ssh" | "docker" } | null`) backed by the app's `Snapshot` so sidebar mods update immediately on initial connect and reconnect without disk polling.

## Capabilities

### New Capabilities

<!-- None: this extends existing remote-core UI visibility and mod API behavior. -->

### Modified Capabilities

- `remote-core`: Distinguish the active remote core (SSH or Docker) from `"This computer"` in the sidebar, machine menu, and workspace status mods, always rendering the remote core header in the Spaces list regardless of whether sub-machines exist, and expose the live connected remote reactively via `remote.current()`.

## Impact

- **Core / Mod API (`src/mods.rs`, `src/window.rs`, `defaults/herdr.d.ts`, `api/herdr.d.ts`, `defaults/AGENTS.md`)**: Add reactive `remote` snapshot field published on `publish_model()` from `crate::remote::current_installed_target()` and expose `remote.current()`; update `api/herdr.d.ts` via `just api-update`.
- **Shipped Icons & Mods (`defaults/mods/workspace-chrome/`, `defaults/mods/sheet-side/`, `defaults/mods/spaces/`, `defaults/mods/workspace-status/`)**: Add `network.svg` and `box.svg` to `workspace-chrome` and update UI rendering in `sheet-side` (`spaces.js`, `main.js`, `menus.js`), `spaces/main.js`, and `workspace-status/main.js`.
- **Tests (`src/mods/render_tests.rs`, `scripts/spaces.test.ts`)**: Update mock host module fixtures and add unit/render coverage for local vs SSH remote vs Docker remote with and without machines.
