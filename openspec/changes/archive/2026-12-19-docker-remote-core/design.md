# Design

## Context

See `proposal.md` for motivation and `specs/remote-core/spec.md` for behavioral requirements.

Today, `herdr-app` assumes every remote core is an SSH target:
- `src/settings.rs`: `RemoteEntry` is a flat struct `{ name, host, port, user, key }`.
- `src/remote.rs`: `connect_remote`, `test_connection`, and `ssh_remote_command` hardcode `ssh` flags and POSIX shell quoting.
- `src/mods.rs`: `run_blocking` (`command == "hc"`), `remote.load`, `remote.saveRemote`, and `remote.testConnection` pass `RemoteEntry` directly.
- `src/update.rs`, `src/setup.rs`, `src/terminal.rs`: assume SSH commands (`ssh ... hc update`), SSH-only form inputs, and `scp`/`rsync` upload notices.
- `defaults/frame/remote-add/main.js` and `defaults/frame/settings/pages/remote.js`: only support SSH config import and `account@IP:port` + key file.

Meanwhile, `hc-tui` (`b9fe67c`) established the `docker://[user@]<container>` remote model using non-TTY `docker exec -i [-u <user>] <container> hc ...` directly via argv without a shell wrapper.

## Goals / Non-Goals

**Goals:**
- Support local Docker container remotes alongside SSH remotes with full backward compatibility for existing `settings.json` entries that omit `kind`.
- Align Docker target validation, non-TTY `docker exec -i [-u <user>] <container> hc connect`, and diagnostic error handling with `hc-tui`'s Docker transport rules.
- Unify ad-hoc `hc` command routing (`mods.rs`, `update.rs`, `setup.rs`) and startup/error recovery (`setup.rs`) across SSH and Docker.
- Provide an intuitive `SSH` / `Docker` tab switcher in `+ Add a Remote`, automatic running-container discovery (`docker ps`) with `hc` availability probing (`hc --version`), and manual Docker entry (`Container`, optional `User`, `Name`).
- Provide cube iconography (`box.svg`) and inline Edit / Delete flows for Docker remotes in Settings → Remote.

**Non-Goals:**
- Supporting `--session <name>` selection for Docker remotes (`herdr-app` connects with `hc connect`, matching local and SSH).
- Pre-filling the manual Docker form when a running container lacks a working `hc` binary.
- Using a Docker Engine HTTP/Unix socket client library directly (spawning the local `docker` CLI honors the user's active Docker context, rootless Docker, Docker Desktop, and Podman-compatible wrappers automatically).
- Refactoring `defaults/mods/machine-add/` (keep `machine-add` untouched).

## Decisions

### 1. Backward-compatible `RemoteEntry` schema (`src/settings.rs` & `defaults/herdr.d.ts`)

- **Choice**: Model `RemoteEntry` in Rust as a discriminated enum or tagged structure with custom/backward-compatible serde:
  ```rust
  #[derive(Clone, Debug, PartialEq, Serialize)]
  #[serde(tag = "kind", rename_all = "lowercase")]
  pub enum RemoteEntry {
      Ssh {
          name: String,
          host: String,
          port: u16,
          user: String,
          key: String,
      },
      Docker {
          name: String,
          container: String,
          #[serde(default, skip_serializing_if = "Option::is_none")]
          user: Option<String>,
      },
  }
  ```
  Wait on `Deserialize`: existing `settings.json` files omit `"kind"` on SSH entries (`{ "name": "prod", "host": "...", ... }`). Therefore implement custom `Deserialize` for `RemoteEntry` (reading into a `serde_json::Map` / helper):
  - `"kind"` is a reserved discriminator field on `remotes` entries (no prior released version wrote `"kind"`, though unreleased `settings.rs` previously ignored unknown fields including `"kind"`; reserving `"kind"` is explicitly flagged for maintainer approval with Can):
    - If `"kind"` is absent or `"ssh"`: deserialize as `RemoteEntry::Ssh` using standard unknown-field-ignoring behavior (preserving compatibility with any other extra fields in existing `settings.json` entries; `port` defaults to `22`).
    - If `"kind"` is `"docker"`: deserialize as `RemoteEntry::Docker` (ignoring unknown fields other than `kind`). For `user`, `null`, omitted, or exact empty `""` deserializes to `None`; any non-empty string `Some(s)` is preserved verbatim without trimming so `validate_remote_entry` rejects leading/trailing whitespace (including whitespace-only strings like `"   "`), matching SSH `name`/`user` validation.
    - Any other `"kind"` value (e.g. an unknown string or non-string) fails closed per entry inside `parse_remotes` as a `RemoteEntryError` rather than silently misparsing as SSH, without breaking other valid entries.
- **Alternatives considered**:
  - `#[serde(untagged)]` enum without `"kind"`: ambiguous when an entry is malformed (error messages become "data did not match any variant of untagged enum", making `RemoteEntryError.detail` unhelpful).
  - Adding an optional `kind` field on a flat struct: mixes SSH fields (`host`, `port`, `key`) with Docker fields (`container`) and risks partial/invalid combinations passing deserialization.
- **Core & Shared Mod API Gate (`AGENTS.md`)**:
  - Answering the three `AGENTS.md` questions before growing core / `herdr.remote`:
    1. *Does the app itself act on it?* Yes — `connect_target()`, `mods::run_blocking`, `update_core()`, and `setup.rs` act on Docker entries directly.
    2. *Can only the app see it?* Yes — startup connection, `setup.rs` error recovery, and core reconnect run outside any mod.
    3. *Can mods not do it correctly, even with care?* Yes — JS `exec("docker", ...)` routes through WSL when WSL is active on Windows, whereas host-side `docker ps` discovery, `docker exec -i` framed core transport, and atomic `createOnly` CAS writes in `settings.json` cannot be implemented reliably in mods alone.
  - Implementation of these core/API additions and the reserved `kind` discriminator awaits Can's approval per `AGENTS.md`.
- **API compatibility (`defaults/herdr.d.ts`, `api/herdr.d.ts`)**:
  - Strategy: preserve 100% backward compatibility with existing `herdr.remote` TypeScript and JS consumers (`api/herdr.d.ts` as well as `api/released/herdr.d.ts`, where `remote` is not yet released):
    - **Non-breaking `remote.load()`**: keep `remote.load().remotes` returning **only SSH entries** with `{ name, host, port, user, key }` (so existing mods accessing `r.host` or `r.key` on `remote.load().remotes` never break at compile time or runtime). Add two additive properties on `remote.load()`: `docker_remotes: { kind: "docker"; name: string; container: string; user?: string }[]` and `entries: (SshRemoteEntry | DockerRemoteEntry)[]` (preserving exact `settings.json` order across SSH and Docker entries, with `kind: "ssh" | "docker"` populated for UI narrowing).
    - **Additive input widening (`remote.saveRemote`, `remote.testConnection`)**: accept `SshRemoteEntry | DockerRemoteEntry` (with `kind?: "ssh"` optional on SSH inputs) so existing SSH callers continue working unchanged.
    - **Atomic create-only duplicate enforcement**: add an optional third parameter `options?: { createOnly?: boolean }` to `remote.saveRemote(entry, originalName, options)` backed by `save_remote_and_activate_checked(..., create_only: bool)` inside `edit_person_file`'s CAS lock. When `createOnly: true` and `originalName` is null, concurrent/existing duplicates in `remotes` or `remote_errors` fail atomically with `AlreadyExists` instead of upserting; omitting `options` preserves existing upsert behavior.
    - **Host-side Docker listing (`remote.listDockerContainers`)**: add `remote.listDockerContainers(): Promise<{ id: string; name: string; image: string; status: string }[]>` to run `docker ps` directly on the desktop host (bypassing WSL). Run `just api-update` to lock the additive declarations in `api/herdr.d.ts`.

### 2. Docker validation, `docker exec` transport, and shared framing (`src/remote.rs`)

- **Choice**:
  - **Validation** (mirroring `hc-tui/crates/hc-proto/src/endpoint/docker.rs`):
    - `container`: non-empty, no leading/trailing whitespace, first byte ASCII alphanumeric, remaining bytes ASCII alphanumeric or `_`, `.`, `-` (`[a-zA-Z0-9][a-zA-Z0-9_.-]*`).
    - `user` (when `Some(u)` and non-empty): no leading/trailing whitespace, optional single `:` separating user and group segments, each segment `[a-zA-Z0-9_][a-zA-Z0-9_.-]*`.
  - **Argv construction (`docker_args`)**:
    - `["exec", "-i"]` + optional `["-u", user]` + `[container, "hc", ...args]`.
    - When `args` is empty (core connection), passes `["connect"]`.
    - Never passes `-t` (TTY) and never wraps in `sh -c`, so ad-hoc `hc` arguments (e.g. `hc exec`, `hc run`, `hc update --json`) pass directly to `hc` without shell quoting issues.
  - **Shared connection spawning (`connect_remote`)**:
    - Refactor `connect_remote` so both `RemoteEntry::Ssh` and `RemoteEntry::Docker` construct their `Command` (`ssh` vs `docker`), spawn with piped stdin/stdout/stderr, and share the exact same stderr reader thread, `HELLO_TIMEOUT` hello handshake, `hc::check` mismatch mapping (`Need::Fix`), writer thread, and framed `Core` reader loop.
    - Keep `which_program("ssh")` / `which_program("docker")` pre-checks (checking both bare name and `.exe` on Windows) and improve stderr diagnostics for Docker (e.g., `"Cannot connect to the Docker daemon"`, `"No such container"`, `"is not running"`, `"executable file not found"` / `"not found"` for missing `hc`).
  - **Unified command builder & bounded `test_connection` (`remote_command`, `test_connection`)**:
    - Replace direct `ssh_remote_command` callers in `src/mods.rs` (`run_blocking`), `src/update.rs` (`update_core`), and `src/remote.rs` (`test_connection`) with `remote_command(entry, args)`, which delegates to `ssh_remote_command` or `docker_remote_command`.
    - Update `test_connection` (and add an optional `timeout_ms` parameter on `remote.testConnection` or internal timeout helper, e.g., 15s default for manual test and 5s for container discovery probes) to spawn the child with piped stdout/stderr and enforce a deadline rather than blocking indefinitely on `Command::output()`: on timeout, kill and `wait()` the child process and return a descriptive timeout error.
  - **Remote shell detection & launch (`src/programs.rs`, `src/window.rs`, `src/remote_shell.rs`)**:
    - Already branch on `matches!(current_installed_target(), Some(ConnectedTarget::Remote(_)))` and execute `hc` via `Core` RPC / `run_blocking("hc", ...)`, so POSIX Docker containers automatically get remote `knownAgents()` detection and `remote_shell::launch` without additional changes.

### 3. Startup, Fix, and Recovery (`src/setup.rs`, `src/terminal.rs`)

- **Choice**:
  - In `src/setup.rs`:
    - Add a transport selector (`SSH` | `Docker`) to `Setup::remote_form` (`RemoteFormKind::Ssh | RemoteFormKind::Docker`), with `container_input` alongside existing SSH inputs.
    - `open_remote_form()` inspects the active remote (or matching `remote_errors` raw JSON object) and pre-selects `Docker` or `Ssh` with the existing values.
    - `remote_fix_command()` generates `docker exec -i [-u <user>] <container> hc update` (quoting `<user>`/`<container>` only if needed for copy-paste display, though valid characters are already shell-safe) when active remote is Docker, and `Need::Fix` uses `"Copy Docker command"` vs `"Copy SSH command"`.
    - `Setup::update()` calls `crate::remote::remote_command(&entry, &["update".into(), "--json".into()])` and uses transport-appropriate spawn error text.
  - In `src/terminal.rs`:
    - When `load_connection_choices()` has an active Docker remote, the desktop file-upload unsupported notice advises transferring the file into the container first (e.g., via `docker cp`) instead of `scp`/`rsync`.

### 4. Container Discovery & Probing in `+ Add a Remote` (`defaults/frame/remote-add/main.js`)

- **Choice**:
  - Add a segmented tab bar (`SSH` | `Docker`) at the top of `RemoteAdd`, styled after `machine-add`'s `tabs()` switcher.
  - In the `Docker` tab:
    - Call `remote.listDockerContainers()` (implemented in `src/remote.rs` / `src/mods.rs` via `crate::spawn::detached_command("docker")` with `["ps", "--format", "{{json .}}"]` and a bounded timeout) so discovery always runs against the desktop host's `docker` CLI/daemon — bypassing WSL routing on Windows even when `wsl` is active, matching `connect_remote` and `test_connection`. Surface explicit error messages with `Refresh` when `docker` is missing, times out, or the daemon is not running.
    - Parse each container record into `{ id, name, image, status }` (using primary container name from `Names`).
    - Concurrently probe each running container's `hc` availability using `remote.testConnection({ kind: "docker", name: c.name, container: c.name }, { timeoutMs: 5000 })` (with bounded concurrency and a request generation token so stale probe results are discarded on refresh or dialog dismiss). Track per-container state: `"checking"` | `{ ok: true, version }` | `{ ok: false, error }`.
    - **UI behavior**:
      - Containers with `ok: true` show their `hc` version (e.g. `hc 0.1.47`) and an `Add` action (clicking the row or `Add` performs `remote.saveRemote(..., null, { createOnly: true })` for atomic duplicate enforcement, awaits `refresh()`, and runs `reconnectNow()`).
      - Containers with `ok: false` show an unavailable badge/status (e.g. `hc unavailable`) and are non-clickable / cannot be added; clicking does **not** pre-fill the manual form.
    - Below the container list, render the manual Docker form:
      - `Container` (`placeholder: "dev-box"`)
      - `User (optional)` (`placeholder: "alice or 1000:1000"`)
      - `Name` (`placeholder: "dev-box"`, auto-synced to `Container` until manually edited)
      - `Test connection` and `Add` buttons (`saveRemote(..., null, { createOnly: true })`), with the same `formError`, `testResult`, `loadError` (`Retry`), and `reconnectError` (`Retry reconnect`) handling as SSH.
- **Rationale**:
  - Using a dedicated host-side `remote.listDockerContainers()` rather than JS `exec("docker", ...)` avoids WSL redirection on Windows (where `src/mods.rs` routes `exec()` through `wsl.exe` when WSL is active, which would list WSL containers while `connect_remote` runs host `docker`), and using `remote.testConnection` ensures `hc` probing uses the exact same `docker exec -i` validator and command path as actual connection.

### 5. Cube Icon & Settings → Remote UI (`defaults/frame/settings/`)

- **Choice**:
  - Add `defaults/frame/settings/box.svg` using a 24x24 Lucide-style cube icon (`stroke="currentColor"`, `stroke-width="2"`, `stroke-linecap="round"`, `stroke-linejoin="round"`), matching `network.svg` and `server.svg`.
  - Update `iconBox(t, name)` in `defaults/frame/settings/ui.js` to resolve `"box"` from `"frame/settings/"`.
  - Update `defaults/frame/settings/pages/remote.js`:
    - `remoteRow`: choose `"box"` when `r.kind === "docker"` and `"network"` otherwise; render subtitle `` `docker://${r.user ? `${r.user}@` : ""}${r.container}` `` for Docker entries.
    - `startRemoteEdit`: populate `remoteEdit.kind = r.kind || "ssh"`; for Docker, populate `remoteContainerInput`, `remoteUserInput`, and `remoteNameInput`, and render the Docker inline edit form (`Container`, `User (optional)`, `Name`, `Test connection`, `Cancel`, `Save`).
    - `confirmDeleteRemote` / `confirmStrip`: works identically for SSH and Docker rows.
    - Update group caption from `"Connect to a herdr-core running on a remote host over SSH."` to `"Connect to a herdr-core running on a remote host over SSH or inside a local Docker container."`.

## Risks / Trade-offs

- **Probing many running containers on `Docker` tab open** → Running `docker exec -i <c> hc --version` in parallel across many containers could spike subprocesses or stall on a hung container.
  - *Mitigation*: Run probes with a bounded concurrency pool (e.g., 4–6 at a time) and a per-probe timeout (e.g., 5 seconds), and re-use or ignore stale probe results if the dialog closes or refreshes.
- **`docker` CLI unavailable or daemon stopped when opening `Docker` tab** → `remote.listDockerContainers()` returns an error.
  - *Mitigation*: Display a clear, non-fatal inline status message in the container list area with a `Retry` / `Refresh` button while keeping the manual form accessible.
- **External `hc` calls inside Docker containers lacking `hc` on default `PATH`** → Non-login `docker exec` uses the container's default `PATH` (e.g., `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`), so binaries installed only in `~/.bashrc` won't be found.
  - *Mitigation*: Align with `hc-tui`'s documented contract (`hc` on container default `PATH`, or specify `-u` if needed) and surface stderr clearly in `Test connection` and `Need::Connect`.
