# Proposal

## Why

`herdr-app` currently supports connecting to remote `herdr-core` instances only over SSH, while `hc-tui` recently introduced `docker://[user@]<container>` remote endpoints over non-TTY `docker exec -i`. Adding local Docker container remotes to `herdr-app` lets users manage and attach to containerized `herdr-core` instances from Settings → Remote, `+ Add a Remote`, and startup recovery with the same workflow as SSH remotes.

## What Changes

- Extend the `remotes` registry in `settings.json` (`src/settings.rs`) and the `herdr.remote` API (`defaults/herdr.d.ts`, `api/herdr.d.ts`, `src/mods.rs`) to support a `kind` discriminator (`"ssh"` or `"docker"`), keeping existing SSH entries without `kind` backward-compatible as `"ssh"` and preserving `remote.load().remotes` as SSH-only while adding `entries` (ordered union) and `docker_remotes`, widening `saveRemote`/`testConnection` inputs, adding atomic `createOnly` duplicate enforcement to `saveRemote`, and adding host-side `remote.listDockerContainers()`. Docker container remotes are stored as `{ name, kind: "docker", container, user? }` where `user` (for `-u`) is optional.
- Add Docker transport and command routing in `src/remote.rs` (`docker exec -i [-u <user>] <container> hc connect` and `docker exec -i [-u <user>] <container> hc <args...>` without a TTY or shell wrapper), plus `test_connection` (`hc --version`) and strict container/user validation matching `hc-tui`'s `docker://[user@]<container>` rules.
- Route core updates (`src/update.rs`), mod `hc` calls (`src/mods.rs`), startup/recovery/fix flows (`src/setup.rs`), and terminal local-file drop notices (`src/terminal.rs`) through the active transport kind (SSH or Docker).
- Redesign the `+ Add a Remote` dialog (`defaults/frame/remote-add/main.js`) with an `SSH` / `Docker` tab switcher:
  - **SSH**: keeps existing `~/.ssh/config` import and `account@IP:port` + key file entry.
  - **Docker**: lists running local containers on the desktop host (`remote.listDockerContainers()` using `docker ps`, bypassing WSL on Windows), probes each container for a working `hc` command (`hc --version`), lets users pick and add containers with available `hc` (while showing unavailable containers as disabled without pre-filling the manual form), and provides a manual entry form (`Container`, optional `User`, auto-defaulted/editable `Name`, `Test connection`, `Add`).
- Update Settings → Remote (`defaults/frame/settings/pages/remote.js`, `defaults/frame/settings/ui.js`) and add a cube icon (`defaults/frame/settings/box.svg`):
  - Render Docker container rows with the cube (`box`) icon and `docker://[user@]<container>` subtitle, while SSH rows keep the `network` icon.
  - Support full-row active switching, inline `Edit` (`Container`, optional `User`, `Name`, `Test connection`, `Save`, `Cancel`), and inline `Delete` confirmation for Docker remotes.
- Update `defaults/AGENTS.md` and `src/SKILL.md`, and add Rust, render, and script tests covering Docker parsing, transport, UI flows, and `setup.rs` recovery.

## Capabilities

### New Capabilities
<!-- None; Docker container support extends the existing remote-core capability -->

### Modified Capabilities
- `remote-core`: Extend the remote core registry, transport, connection testing, update/fix paths, setup/error recovery, Settings Remote page, and Add a Remote dialog to support both SSH and local Docker container remotes (`docker exec -i [-u <user>] <container> hc connect`), including running-container discovery with `hc` availability probing, cube iconography, and inline edit/delete for container remotes.

## Impact

- **Maintainer Gate (`AGENTS.md`)**:
  - Changes core `RemoteEntry` schema (`settings.json` / `src/settings.rs`), reserves `kind` on `remotes` entries (changing prior unknown-field ignoring for `kind`), and adds to the shared `herdr.remote` mod API (`defaults/herdr.d.ts`). Requires answering the 3-question core gate and obtaining Can's approval before implementation.
- **Backend / Core (`src/`)**:
  - `src/settings.rs` (`RemoteEntry` union/kind, validation, per-entry isolated parsing, backward-compatible deserialization)
  - `src/remote.rs` (Docker exec transport, `remote_command`, `test_connection`, container/user validation)
  - `src/mods.rs` (`run_blocking` `hc` routing, `remote.*` host bindings)
  - `src/update.rs` (remote `hc update --json` via `remote_command`)
  - `src/setup.rs` (Docker support in `Need::Install`, `Need::Connect` edit form, and `Need::Fix` update/copy command)
  - `src/terminal.rs` (Docker-aware file-upload-unsupported notice)
- **API & UI (`defaults/`, `api/`)**:
  - `defaults/herdr.d.ts` and `api/herdr.d.ts` (updated via `just api-update`)
  - `defaults/frame/settings/box.svg` (new Lucide-style cube icon)
  - `defaults/frame/settings/ui.js` (`iconBox` resolution for `"box"`)
  - `defaults/frame/settings/pages/remote.js` (cube icon, `docker://[user@]<container>` subtitle, inline Docker edit/delete)
  - `defaults/frame/remote-add/main.js` (`SSH` / `Docker` tabs, `docker ps` + `hc` probe list, manual Docker form)
- **Docs & Tests**:
  - `defaults/AGENTS.md`, `src/SKILL.md`
  - `src/remote.rs`, `src/settings.rs`, `src/mods/render_tests.rs`, `scripts/remote-add.test.ts`, `scripts/settings.test.ts`
