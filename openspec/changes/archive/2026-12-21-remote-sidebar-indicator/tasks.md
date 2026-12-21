# Tasks

## 1. Live Remote Mod API & Docs

- [ ] 1.1 Confirm Can's approval for adding `remote.current()` to the shared mod API per `AGENTS.md` ("Before you grow the app's core: ask Can", using the three-question rationale recorded in `design.md`).
- [x] 1.2 Add `pub remote: Value` (default `Value::Null`) and `publish_remote(Value) -> bool` to `Snapshot` in `src/mods.rs`, and expose `remote.current` via `reader(reads.clone(), "remote", |s| &s.remote)`; verify with a unit test in `src/mods.rs` that `publish_remote` bumps the `"remote"` revision and triggers `snapshot_changed` for readers across local → remote, remote → different remote, and remote → local transitions even when `spaces` and `machines` are unchanged.
- [ ] 1.3 In `AppWindow::publish_model()` (`src/window.rs`), compute `{ "name": entry.name(), "kind": entry.kind() }` or `Value::Null` from `crate::remote::current_installed_target()` (falling back to `current_target()`) and include `changed |= mods::publish_remote(...)` so `self.refresh_snapshot_mods(cx)` runs on remote-only switches; verify with a `window.rs` / `mods.rs` test covering empty-core target switching (including remote → local) and `cargo test --locked -p herdr-app`.
- [x] 1.4 Declare `remote.current()` in `defaults/herdr.d.ts`, document it briefly in `defaults/AGENTS.md` (and `src/SKILL.md` if applicable), and run `just api-update` so `api/herdr.d.ts` stays in sync; verify `cargo test --locked -p herdr-app --test api_lock` passes.

## 2. Sidebar & Status Mod Presentation

- [x] 2.1 Add `network.svg` and `box.svg` to `defaults/mods/workspace-chrome/` matching the icons in `defaults/frame/settings/`, and verify `herdr-app check` on `workspace-chrome` passes.
- [x] 2.2 Update `defaults/mods/sheet-side/spaces.js`, `defaults/mods/sheet-side/main.js`, and `defaults/mods/sheet-side/menus.js` to read `remoteApi?.current?.() ?? null` (aliasing the imported `remote` namespace or renaming the local `const remote` array in `grouped()` to avoid variable shadowing), always show the `[null, ...]` primary-core header when connected to a remote core (even with zero machines), display the remote `name` and `network`/`box` icon in place of `"This computer"` / `monitor` in headers, collapsed rail tooltips, footer, and machines menu, while keeping local behavior and `machine: ""` targeting unchanged; verify `herdr-app check` passes on `defaults/mods/sheet-side`.
- [x] 2.3 Update `defaults/mods/spaces/main.js` (avoiding `const remote` shadowing) and `defaults/mods/workspace-status/main.js` with the same remote name/icon and header logic; verify `herdr-app check` passes on `defaults/mods/spaces` and `defaults/mods/workspace-status`.

## 3. Automated Tests & Verification

- [ ] 3.1 Update `src/mods/render_tests.rs` mock `herdr` module to include `remote.current` (default `null` in `fixture`) and add render tests covering: local with no machines (no header), local with machines (`"This computer"` + `monitor.svg`), SSH remote without machines (remote name + `network.svg` + `"+ New space there"` when empty), Docker remote with machines (remote name + `box.svg` + sub-machine `server.svg`), `sheet-side` footer (both primary remote core and sub-machine active space) + `machines` menu, and `workspace-status` (local, remote primary, sub-machine); verify `cargo test --locked -p herdr-app` passes.
- [x] 3.2 Update `scripts/spaces.test.ts` harness to support `remote.current` and add unit tests verifying local vs remote header grouping and scrolling indices (`activeAt`) with and without sub-machines; verify `bun run test:scripts` passes.
- [x] 3.3 Exercise expanded and collapsed sidebars in the isolated Linux UI sandbox (`scripts/sandbox up`, `do`/`shot` to inspect local and remote sidebar rendering, then `scripts/sandbox down` to clean up) per `AGENTS.md`.
- [ ] 3.4 Run `just test` (and `openspec validate remote-sidebar-indicator --strict`) to confirm all Rust tests, script tests, and spec validation pass end-to-end.
