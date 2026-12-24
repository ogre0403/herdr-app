# Design

## Context

See `proposal.md` for motivation and scope. `herdr-app` currently supports two remote core transports (`RemoteEntry::Ssh` and `RemoteEntry::Docker`) in `src/settings.rs` and `src/remote.rs`, configured via:
- `+ Add a Remote` (`defaults/frame/remote-add/main.js`, width 620 / max height 620, currently 2 tabs: `SSH` | `Docker`)
- Settings → Remote (`defaults/frame/settings/pages/remote.js`)
- Setup fallback/recovery form (`src/setup.rs`)
- Sidebar and workspace status mods (`defaults/mods/sheet-side/`, `defaults/mods/spaces/`, `defaults/mods/workspace-status/`)

**Core-growth justification (`AGENTS.md`)**: Adding `kind: "ssh_docker"` and the shared discovery/reconciliation/equivalence host APIs belongs in the app core because: (1) the app itself spawns, connects, reconnects, and routes core RPC / `hc` commands over the transport; (2) startup, Setup, and reconnect happen before any mod is running; and (3) mods cannot establish the app's framed JSON-RPC `Core` transport or coordinate `settings.json` connection lifecycle. Per `AGENTS.md`, explicit maintainer (Can) approval is a blocking prerequisite **before starting any implementation work** (distinct from plan review).

## Goals / Non-Goals

**Goals:**
- Support `kind: "ssh_docker"` in `RemoteEntry` across persistence, validation, connection, testing, ad-hoc `hc` commands, remote program shell detection (primary and sub-machines, preserving WSL local routing and Windows sub-machine fallback), updates, Setup, Settings → Remote, `+ Add a Remote`, and sidebar/status mods.
- Relax `key` to optional (`Option<String>`) across both `kind: "ssh"` and `kind: "ssh_docker"` without breaking existing `settings.json` files or existing `remote.load()` string consumers (`key: string` preserved as `""` when omitted).
- Enforce uniform SSH credential/route isolation (`-o ControlMaster=no -o ControlPath=none`, askpass disabled) across **all** app-owned SSH operations, and dynamically scrub all inherited `DOCKER_*` environment variables (ASCII case-insensitive) on `ssh_docker` children.
- Deliver a 3-tab (`SSH` | `Docker` | `SSH + Docker`) discovery UX in `+ Add a Remote` with ordered full-output `ssh -G` equivalence verification (off-UI-thread, cancellable, OS-scoped group/job containment), owner-scoped race-safe cancellation with deterministic owner reclamation, immutable target snapshots, and atomic host commit/refresh-before-reconnect/publication lifecycle coordination.
- Introduce a crisp 24×24 Lucide-style `ssh-docker.svg` icon (cube above network node stem) across Settings, Add Remote, and workspace-chrome mods, and keep `defaults/AGENTS.md` and `src/SKILL.md` in sync.

**Non-Goals:**
- `hello.core.id` drift locking (`CorePin`) on reconnect — `herdr-app` preserves its existing reconnect flow so container restarts/recreations reconnect seamlessly.
- Passing raw `~/.ssh/config` host aliases directly to `ssh` at runtime (`user@host:port` stays explicit in `settings.json`, consistent with `herdr-app`'s existing SSH design; aliases whose effective OpenSSH config diverges from the literal target fail closed to manual confirmation).
- Supporting non-POSIX remote login shells (Windows SSH servers) for shell-quoted remote commands.
- Desktop drag-and-drop file upload over remote transports (remains unsupported with transport-specific notice).

## Decisions

### 1. `RemoteEntry` Schema and Serialization (`src/settings.rs`)
- **Decision**: Add `RemoteEntry::SshDocker` with serde tag `#[serde(rename = "ssh_docker")]` (matching `snake_case` settings convention):
  ```rust
  RemoteEntry::Ssh {
      name: String,
      host: String,
      port: u16,
      user: String,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      key: Option<String>,
  }
  RemoteEntry::Docker {
      name: String,
      container: String,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      user: Option<String>,
  }
  RemoteEntry::SshDocker {
      name: String,
      host: String,
      port: u16,
      user: String,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      key: Option<String>,
      container: String,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      container_user: Option<String>,
  }
  ```
- **Normalization & Validation**:
  - `key` (`Option<serde_json::Value>` during custom `Deserialize`): `None`, `Null`, or `""` normalizes to `None`; non-string fails closed per entry; whitespace-only string fails validation; non-empty string preserves the path (expanding `~/` at spawn time).
  - `container` and `container_user` reuse `is_valid_docker_container` (`[a-zA-Z0-9][a-zA-Z0-9_.-]*`) and `is_valid_docker_user` (`<name-or-uid>[:<group-or-gid>]`) shared with `RemoteEntry::Docker`.
  - `host`, `port` (`1..=65535`, default 22), and `user` reuse the existing SSH validation helpers shared with `RemoteEntry::Ssh`.
  - `RemoteEntry::normalized()` strips empty `key`, `user` (Docker), and `container_user` (SshDocker) before persisting to `settings.json`.

### 2. Uniform SSH Isolation, Single-Layer `docker exec`, and Dynamic `DOCKER_*` Scrubbing (`src/remote.rs`)
- **Decision**:
  - Extract a shared `SshSpec { host, port, user, key: Option<String> }` and helpers `ssh_spec_args(&SshSpec)` + `apply_ssh_env(cmd, scrub_docker_env: bool)`:
    - Apply **uniformly to all app-owned SSH operations** (core connect, reconnect, connection testing, remote container discovery, `ssh -G` equivalence checks, ad-hoc `hc` commands, and updates):
      - `-T`, `-p <port>`, `-o BatchMode=yes`, `-o ConnectTimeout=10`, `-o StrictHostKeyChecking=accept-new`, `-o ControlMaster=no`, `-o ControlPath=none`, `-o ServerAliveInterval=30`, `-o ServerAliveCountMax=3`, `--`, `user@host`.
      - Push `-i <expanded_key>` and `-o IdentitiesOnly=yes` **only** when `key` is `Some(...)`; likewise only check local key-file existence in `connect_remote` when `key` is `Some(...)`.
      - Always disable askpass: `cmd.env_remove("SSH_ASKPASS").env("SSH_ASKPASS_REQUIRE", "never")`.
    - When `scrub_docker_env` is `true` (all `ssh_docker` connect, test, ad-hoc `hc`, update, and `list_ssh_docker_containers` calls), iterate `std::env::vars_os()` and call `cmd.env_remove(k)` for **every** inherited variable whose key starts with `DOCKER_` using ASCII case-insensitive matching.
    - **Documented boundary**: Dynamic `DOCKER_*` scrubbing prevents any inherited local `DOCKER_*` variable (including `DOCKER_HOST`, `DOCKER_CONTEXT`, `DOCKER_CONFIG`, `DOCKER_TLS_VERIFY`, `DOCKER_CERT_PATH`, `DOCKER_API_VERSION`, and Windows mixed-case variants) from leaking via OpenSSH `SendEnv`. Explicit user-configured OpenSSH `SetEnv` directives, remote login environment, and the remote host's active Docker context remain intentionally under user control.
  - Build the remote POSIX command for `ssh_docker` as a single layer without an inner `sh -c`:
    ```
    docker exec -i [-u <container_user>] <container> hc connect
    docker exec -i [-u <container_user>] <container> hc <quoted_arg_1> <quoted_arg_2> ...
    ```
    Validated `container` and `container_user` contain only ASCII allowlist characters; every dynamic `hc` argument is POSIX-quoted once via `quote_remote_arg()`.
  - Stderr classification for `ssh_docker` combines SSH auth/host diagnostics and `is_docker_hc_missing_stderr()`.

### 3. Owner-Scoped, Race-Safe Discovery Coordinator with Reclamation (`src/remote.rs`, `src/mods.rs`)
- **Decision**:
  - Implement a Rust `DiscoveryCoordinator` (`Mutex<CoordinatorState>` + `Condvar`) governing **app-initiated SSH discovery (`list_ssh_docker_containers`), discovery-tagged container probes (`testConnection` with `{ discovery: { owner, seq } }`), and cancellable `ssh -G` equivalence checks**:
    - **Globally unique owner IDs, host-managed lifetime binding & deterministic reclamation**:
      - `remote.newDiscoveryOwner(): string` allocates a monotonic `u64` owner ID, inserts `OwnerState { min_valid_seq: 0, retired: false, in_flight: 0 }` into `owners: HashMap<u64, OwnerState>`, and binds the owner ID to the calling view's Rust host lifecycle guard (`ViewDiscoveryOwners` stored per mod/overlay view in `src/mods.rs`).
      - When the overlay/view is closed or **externally destroyed** (including `overlay.close`, window close, mod reload, or destruction racing with `newDiscoveryOwner()`), the Rust host lifecycle guard's `Drop` / destroy hook automatically calls `retire_discovery_owner(owner)` for every owner allocated by that view (if the view is already closing during allocation, `newDiscoveryOwner()` returns an immediately retired/cancelled ID without leaving an unretired entry in `owners`). JS `dismiss()` calling `cancelDiscovery(owner)` remains an immediate fast path.
      - Requests with an **unknown/already-reclaimed** owner ID, a `retired` owner, `seq == u64::MAX`, or `seq < min_valid_seq` are **immediately rejected as cancelled** without creating or modifying map entries (preventing late requests from resurrecting retired owners).
      - `cancelDiscovery(owner, upToSeq)` uses saturating advancement (`min_valid_seq = min_valid_seq.max(upToSeq.saturating_add(1))`); omitting `upToSeq` sets `retired = true`.
      - Every accepted operation increments `owner.in_flight` under the lock on entry and decrements it via an RAII guard on exit; whenever `retired && in_flight == 0` (either immediately in `retire` or when the last draining operation exits), `owners.remove(&owner)` reclaims all state cleanly.
      - Cancellation affects **only that owner's** work, never independent concurrent callers.
    - **Race-safe lifecycle across queued → starting → running**:
      1. **Queued**: Waiters acquire one of the `MAX_SSH_DISCOVERY_CONCURRENCY = 2` global permits on the `Condvar`, waking immediately on `condvar.notify_all()` if their `(owner, seq)` is cancelled while waiting — aborting without acquiring a permit or spawning.
      2. **Permit → spawn → registration**: Under the lock, re-check cancellation right before spawning; register an active slot (`Arc<Mutex<Option<ChildContainment>>>`) before calling `cmd.spawn()`. Immediately after spawning, re-lock: if cancelled during the spawn syscall, terminate via containment handle, reap the direct child, and release the permit via RAII.
      3. **Running**: `cancelDiscovery` terminates every matching registered child via its containment handle and wakes all queued waiters via `condvar.notify_all()`.
    - **Scope of cap & timeout budget**:
      - The permit cap (`2`) explicitly bounds **app-initiated SSH discovery and container-probe subprocesses** (it does not serialize non-discovery manual `Test connection` clicks, live core connections, other app instances, or external SSH clients).
      - The `15s` timeout (`SSH_DOCKER_PS_TIMEOUT = 15s`, `SSH_DOCKER_PROBE_TIMEOUT_MS = 15000`) measures **post-permit command execution time** (waiting in the local queue does not eat into the execution timeout; queued requests instead abort immediately if superseded). Slow auth, slow remote Docker daemons, or server-side `MaxStartups` throttling surface cleanly as retryable errors (`Refresh` / `Test connection`).

### 4. Ordered Full-Output `ssh -G` Verification & Atomic Host Commit/Refresh/Reconnect State Machine (`src/remote.rs`, `src/window.rs`, `src/mods.rs`, `defaults/frame/`)
- **Decision**:
  - **Two-layer fail-closed SSH config verification**:
    1. **Static allowlist (`parseConfig` / `assessHost`)**: Only `{ hostname, user, port, identityfile }` are allowlisted in matching blocks (ignoring comments, blank lines, `Host`, and structurally parsed `Include`). Any other directive, `Match`, unresolved `Include`, `%`/`${VAR}` expansion, bracketed IPv6, `IdentityFile none`, or >1 `IdentityFile` immediately flags the host for manual confirmation with an explicit hint.
    2. **Off-UI-thread, cancellable ordered full-output `ssh -G` comparison (`remote.checkSshConfigEquivalence(alias, spec, { owner, seq })`)**:
       - Runs on a Rust worker thread with a bounded timeout (`5s`), owner-scoped cancellation, and **explicit OS-scoped child containment**:
         - **Unix**: spawn in its own process group (`setpgid(0, 0)` in `pre_exec`), terminate via `kill(-pgid, SIGKILL)`, and reap the direct child (`wait()`). **Explicit boundary**: terminates the direct child and descendants remaining in that process group; a `Match exec` command that explicitly calls `setsid` or daemonizes escapes POSIX process-group containment.
         - **Windows**: create a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (no breakaway), spawn the child suspended (`CREATE_SUSPENDED`), assign it to the Job Object **before** calling `ResumeThread` (eliminating spawn-to-assignment races), and close the Job Object on timeout/cancel.
       - **Explicit side-effect boundary**: `ssh -G` evaluates user and system `/etc/ssh/ssh_config` rules, which can invoke system `Match exec` commands or DNS hostname canonicalization; it is NOT assumed side-effect-free or zero-network, so it runs only on explicit user host selection with cancellation and the containment boundary above.
       - Passes the **exact runtime flags and env** (`apply_ssh_env`, askpass disabled, `-T`, `BatchMode=yes`, `ConnectTimeout=10`, `StrictHostKeyChecking=accept-new`, `ControlMaster=no`, `ControlPath=none`, `ServerAliveInterval=30`, `ServerAliveCountMax=3`) to BOTH evaluations:
         - Alias: `ssh -G <runtime_flags> -- <alias>`
         - Literal: `ssh -G <runtime_flags> -p <port> [-i <expanded_key> -o IdentitiesOnly=yes] -- <user>@<host>`
       - Parses `ssh -G` stdout into an **ordered `Vec<(String, String)>`** of `(lowercase_key, raw_value)` records — preserving **exact cross-key emission order, duplicates, and interleaved multi-value directives** (such as `sendenv` / `setenv` / `identityfile` / `certificatefile`) — and compares element-by-element with ONLY two narrowly scoped normalizations:
         1. **`host` CLI-echo metadata record**: Require `("host", alias)` in the alias stream and `("host", spec.host)` at the exact same position in the literal stream, while strictly requiring `("hostname", ...)`, `("user", ...)`, `("port", ...)`, `("certificatefile", ...)`, and every other record to match identically in key, value, and order!
         2. **Verified single-key identity list narrowing**: When `spec.key == Some(k)`:
            - Allow `("identitiesonly", "no")` → `("identitiesonly", "yes")` (at the exact same position).
            - Compare the **exact ordered, tilde-expanded `identityfile` record sequences** that OpenSSH actually emits (rather than assuming `-i` always yields `[expanded_key]`): require that the alias's ordered `identityfile` list begins with `expanded_key` followed ONLY by OpenSSH's standard default `~/.ssh/id_*` fallback paths, AND that the literal's ordered `identityfile` list is strictly either `[expanded_key]` or `[expanded_key, ...exact_same_default_paths]` — **failing closed immediately** if a literal-host `Host` block, system config, or `-i` accumulation introduces any extra `identityfile` or any differing `certificatefile` entry!
            - Explicitly document that `ssh -G` compares OpenSSH's effective configured directives (it cannot inspect live `ssh-agent` keys/certificates, and `IdentitiesOnly=yes` restricts offered keys to the effective `IdentityFile`/`CertificateFile` set, which is why failing closed on any extra literal `identityfile` or `certificatefile` is required).
            - When `spec.key == None` (keyless), **zero** differences are permitted outside the `host` CLI-echo record.
       - Any other difference, cross-key reordering, duplicate mismatch, parse error, or `ssh -G` failure/timeout fails closed to manual confirmation naming the differing directive(s).
  - **Atomic Host Commit → Phase-Gated Refresh-Before-Reconnect → Non-Blocking UI Compare-and-Publish**:
    - **Deadlock-safe lock hierarchy & UI-thread non-blocking guarantee**: Strictly enforce `REMOTE_MUTATION_LOCK` → `PUBLISH_LOCK` → `REMOTE_RECONCILE` everywhere (`PUBLISH_LOCK` → `REMOTE_RECONCILE` is held only for microsecond in-memory updates; disk I/O runs only under `REMOTE_MUTATION_LOCK`; ALL `REMOTE_RECONCILE_CV` waits run strictly on background worker threads, NEVER on GPUI's UI thread).
    - **ReconcileState fields**: `desired_revision: u64`, `refreshed_revision: u64`, `reconciled_revision: u64`, `mutation_in_progress: bool`, `revision_kind: Legacy | Coordinated`, `pending_reconnect_needed: bool`, `status: Idle | PendingRefresh | RefreshFailed(String) | PendingReconnect | Reconnecting | ReconnectFailed(String) | Superseded(String) | Done`, `last_choices: Option<ConnectionChoices>`. Every transition notifies the reactive mod snapshot so mounted views reading `remote.reconcileState()` re-render automatically (no polling timers).
    - **All host mutations (BOTH coordinated `{ reconcile: true }` AND legacy non-reconciling calls)** serialize under `REMOTE_MUTATION_LOCK`:
      1. **Before the `settings.json` CAS write**: acquire `PUBLISH_LOCK` → `REMOTE_RECONCILE` and set `mutation_in_progress = true` (RAII rollback guard clears `mutation_in_progress = false` and calls `REMOTE_RECONCILE_CV.notify_all()` on CAS error/unwind without bumping `desired_revision`).
      2. Perform the `settings.json` CAS write under `REMOTE_MUTATION_LOCK`.
      3. **On CAS success**: acquire `PUBLISH_LOCK` → `REMOTE_RECONCILE`, atomically increment `desired_revision += 1` (`rev`), clear `mutation_in_progress = false`, call `REMOTE_RECONCILE_CV.notify_all()`, and:
         - For **legacy callers** (omitting `{ reconcile: true }`):
           - If `revision_kind == Coordinated && matches!(status, PendingRefresh | PendingReconnect | Reconnecting)` (an active in-flight coordinated switch): keep `revision_kind = Coordinated`, set `status = PendingRefresh` for `rev` (`refreshed_revision < rev`), emit reactive snapshot update, and hand off a refresh worker for `rev` so the in-flight switch is never stranded.
           - If `revision_kind == Coordinated && matches!(status, RefreshFailed(_) | ReconnectFailed(_))` (terminated in failure): switch to `revision_kind = Legacy`, clear `pending_reconnect_needed = false`, set `status = Superseded("Settings changed externally; select a target to reconnect.")` for `rev`, and emit reactive snapshot update so the old revision's error is never orphaned under `rev` and `reconcileRetry(old_rev)` never silently reconciles the legacy target.
           - Otherwise (`revision_kind == Legacy` or `status` is `Idle`/`Done`/`Superseded`): set `revision_kind = Legacy`, emit reactive snapshot update, and do NOT auto-reconnect (preserving legacy semantics).
         - For **coordinated `{ reconcile: true }` callers**: set `revision_kind = Coordinated`, `status = PendingRefresh` (`refreshed_revision < rev`), set `pending_reconnect_needed = true` if the mutation requested/modified the active target (carrying forward any previously true `pending_reconnect_needed`), and emit reactive snapshot update.
      - *Scope note*: External hand-edits to `settings.json` outside the host API are outside in-process revision tracking and take effect on the next `remote.load()` or `connect_target()`.
    - **Phase-gated refresh-before-reconnect** (every transition checks BOTH `desired_revision == rev` AND expected prior `status`):
      1. Release `REMOTE_MUTATION_LOCK` and run `load_connection_choices()` on a background thread.
      2. On that background thread, wait on `REMOTE_RECONCILE_CV` (with `PUBLISH_LOCK` released) until `!state.mutation_in_progress`, then acquire `PUBLISH_LOCK` → `REMOTE_RECONCILE` (re-waiting if another mutation began in between) and verify **`state.desired_revision == rev && state.revision_kind == Coordinated && matches!(state.status, PendingRefresh)`** BEFORE touching `last_choices`, `refreshed_revision`, `status`, or triggering reconnect!
      3. If reload failed: keep **`revision_kind = Coordinated`** (so the reconnect/publish gate stays **closed**!), set `status = RefreshFailed(err)`, emit reactive snapshot update, and call `REMOTE_RECONCILE_CV.notify_all()` (do NOT advance `refreshed_revision`; do NOT trigger reconnect; keep `pending_reconnect_needed` for explicit `reconcileRetry(rev)`).
      4. If reload succeeded: store `last_choices`, advance `refreshed_revision = rev`, call `REMOTE_RECONCILE_CV.notify_all()`, and evaluate reconnect need against the **live installed `ConnectedTarget`** plus `pending_reconnect_needed`:
         - If the live installed target ALREADY equals the reloaded desired target AND `!pending_reconnect_needed` (e.g. inactive deletion when synced): set `status = Done`, `reconciled_revision = rev`, emit reactive snapshot update.
         - Otherwise: transition `PendingRefresh` → `PendingReconnect`, and **while holding `PUBLISH_LOCK` → `REMOTE_RECONCILE`** (with `desired_revision == rev && refreshed_revision == rev` verified), call `trigger_reconnect_locked()`:
           - On trigger failure: set `status = ReconnectFailed(err)`, emit reactive snapshot update.
           - On trigger success: set `status = Reconnecting` (NOT `Done` yet), emit reactive snapshot update.
    - **Phase-gated reconnect loop & non-blocking UI compare-and-publish (`src/window.rs:952-979`)**:
      - On the **background executor** before calling `connect_target()`: wait on `REMOTE_RECONCILE_CV` until `!mutation_in_progress` AND EITHER `revision_kind == Legacy` OR (`revision_kind == Coordinated && refreshed_revision == desired_revision && matches!(status, PendingReconnect | Reconnecting | ReconnectFailed(_) | Done)`), then capture `let rev = desired_revision;`. (Because `PendingRefresh` and `RefreshFailed` both have `refreshed_revision < desired_revision` and are excluded from the allowed phase set, an already-running reconnect loop can **never** bypass `RefreshFailed` or `PendingRefresh`; meanwhile a successfully refreshed `Done` revision — whether reached via publication or via an already-synced no-reconnect mutation — remains immediately eligible for ordinary automatic reconnection after a later core crash, network drop, or container restart!)
      - If `connect_target()` returns `Err(need)`: on the background executor wait until `!mutation_in_progress`, then under `PUBLISH_LOCK` → `REMOTE_RECONCILE`, if `desired_revision == rev && (revision_kind == Legacy || (refreshed_revision == rev && matches!(status, PendingReconnect | Reconnecting | ReconnectFailed(_) | Done)))`, set `status = ReconnectFailed(need_summary)` and emit reactive snapshot update.
      - If `connect_target()` returns `Ok((fresh, target))`: loop:
        1. On the **background executor** (never on the UI thread), wait on `REMOTE_RECONCILE_CV` until `!mutation_in_progress`.
        2. Enter `this.update_in(...)` on GPUI's UI thread and call **strictly non-blocking** `try_publish_connection_for_revision_nonblocking(rev, &fresh, target)` under `PUBLISH_LOCK` → `REMOTE_RECONCILE`:
           - If `mutation_in_progress`: return `PublishOutcome::RetryAfterMutation` **immediately** without blocking the UI thread, release UI thread, and repeat step 1 on the background executor with the same `fresh`!
           - If `desired_revision == rev && (revision_kind == Legacy || (refreshed_revision == rev && matches!(status, PendingReconnect | Reconnecting | ReconnectFailed(_) | Done)))`: atomically call `install_connection_locked(&fresh, target)`, clear `pending_reconnect_needed = false`, set `status = Done`, `reconciled_revision = rev`, emit reactive snapshot update, and return `PublishOutcome::Published`!
           - Otherwise (superseded by a newer revision, or `PendingRefresh` / `RefreshFailed`): return `PublishOutcome::Superseded`, kill & reap `fresh`'s child off the UI thread, and loop to wait/connect to the next eligible revision!
    - Expose **reactive `remote.reconcileState()`** (backed by the mod `Snapshot` via `reader(reads.clone(), "reconcile_state", ...)`, automatically re-rendering mounted Settings / Add Remote views on every async host transition without polling) plus `remote.reconcileRetry(expectedRevision)` (verifying `desired_revision == expectedRevision && revision_kind == Coordinated`, advancing `RefreshFailed` → `PendingRefresh` worker or `ReconnectFailed` → reconnect trigger, and returning a clean superseded status if `desired_revision != expectedRevision`), while also returning the current `reconcile_state` snapshot in `remote.load()`.

### 5. Remote Program Shell Detection (Primary, Sub-Machines & WSL Local) and Single-Generation Cache (`src/programs.rs`, `src/mods.rs`, `src/remote.rs`)
- **Decision**:
  - Centralize connection installation in `src/remote.rs` via one internal helper called by **all** publication paths (`set_installed_connection`, `set_installed_connection_atomic`, `publish_connection_atomic`, `try_publish_connection_for_revision`), atomically incrementing `CONNECTION_GENERATION: AtomicU64`.
  - Expose `current_installed_connection_with_generation() -> (u64, ConnectedTarget, Option<String>)` under `PUBLISH_LOCK` capturing `(gen, target, wsl_distro)` atomically.
  - In `src/mods.rs::known_agents(on, list)`:
    - Store `SEEN` as a **single-generation bounded struct** `{ generation: u64, entries: HashMap<Option<String>, (Instant, Vec<String>, Vec<String>)> }`. Whenever `gen != state.generation`, clear `state.entries` and set `state.generation = gen`.
    - Capture `(gen, target, wsl)` atomically before running `programs::installed_for_target(&target, wsl.as_deref(), &commands, on.as_deref())`.
    - **Before BOTH caching AND returning**: re-check `current_connection_generation() == gen`. If the connection generation changed while in flight, discard the stale result (retry once against the current generation, or return an explicit stale-connection error).
  - In `src/programs.rs::installed_for_target(target, wsl, commands, machine)`:
    - Provide an explicit target-bound `run_hc_exec_json(target, wsl, machine, command, args, limit)` helper that NEVER re-reads the global installed target:
      - `ConnectedTarget::Remote(entry)` → `crate::remote::remote_command(entry, &hc_args)` (for both `machine == None` and `machine == Some(m)`).
      - `ConnectedTarget::Local` → WSL-aware local command builder using the captured `wsl` distro when `Some(...)` on Windows, or `crate::core_bin::path()` otherwise.
    - Always pass `--json --timeout 30` to `hc exec` with a `35s` outer wrapper timeout (`limit + 5s`), parsing structured JSON (`error.message`, `timed_out`, base64 `stdout`/`stderr`, `code`).
    - Missing-`sh` fallback behavior:
      - **Sub-machine (`machine == Some(m)`)**: On structured missing-`sh` error (`cannot start sh: program not found`), preserve the existing **Windows sub-machine `powershell.exe` fallback** over the **same captured `(target, wsl)`** (for both local and remote primary cores!).
      - **Primary remote (`machine == None`, `ConnectedTarget::Remote`)**: Checked before the `cfg!(windows)` local branch; fall back to local desktop detection with a warning **only** on structured missing-`sh` error (never on transport errors, timeouts, or malformed JSON).
      - **Primary local (`machine == None`, `ConnectedTarget::Local`)**: Keep existing local/WSL desktop detection unchanged.

### 6. Shell-Explicit Copyable Fix Commands (`src/setup.rs`)
- **Decision**:
  - In `src/setup.rs::format_remote_fix_command(entry)`:
    - Whenever `key` is `Some(k)` (including `~/.ssh/id_rsa`), include `-i <quoted_expanded_key> -o IdentitiesOnly=yes`.
    - Quote all local arguments independently of the remote POSIX command using an explicit shell contract:
      - **Unix (`cfg!(unix)`)**: POSIX `sh` single-quoting (`quote_posix_arg`), labeling the button `"Copy SSH command"` / `"Copy Docker command"` / `"Copy SSH + Docker command"`.
      - **Windows (`cfg!(windows)`)**: **PowerShell** single-quoted literals (`'...'` with `'` doubled as `''`), preventing `$var`, `$()`, `` ` ``, and `%VAR%` expansion, explicitly labeled `"Run in PowerShell:"` / `"Copy PowerShell command"`.
    - Keep the remote command (`hc update` for `Ssh`; `docker exec -i [-u <container_user>] <container> hc update` for `SshDocker`) quoted as a single local argument.
  - Add `RemoteFormKind::SshDocker` as 3rd tab in Setup (`SSH` | `Docker` | `SSH + Docker`).

### 7. Iconography, Settings, Sidebar/Status Mods, Docs, and Mod API (`src/mods.rs`, `defaults/`, `src/SKILL.md`)
- **Decision**:
  - Create 24×24 Lucide-style `ssh-docker.svg` (compact isometric cube in `y=2..14` joined via vertical stem to a horizontal network bus with two end nodes at `y=17..22`, `stroke="currentColor"`, `stroke-width="2"`, `stroke-linecap="round"`, `stroke-linejoin="round"`) in both `defaults/frame/settings/ssh-docker.svg` and `defaults/mods/workspace-chrome/ssh-docker.svg`; update `iconBox` in `defaults/frame/settings/ui.js`.
  - Update Settings → Remote (`defaults/frame/settings/pages/remote.js`), Sidebar/Status mods (`sheet-side/spaces.js`, `spaces/main.js`, `workspace-status/main.js`), and `src/terminal.rs` upload notices.
  - **Mod API & backward compatibility (`defaults/herdr.d.ts`, `api/herdr.d.ts`)**:
    - Preserve `key: string` (`""` when omitted) on `kind: "ssh"` entries in **both** `remote.load().remotes` AND `remote.load().entries` so no existing mod calling `entry.key.trim()` throws at runtime on keyless SSH entries.
    - Preserve legacy `saveRemote`/`setActiveRemote`/`removeRemote` non-reconciling behavior when `{ reconcile: true }` is omitted (while still invalidating stale revisions).
    - Add `ssh_docker_remotes`, `reconcile_state`, and `kind: "ssh_docker"` entries to `remote.load()`, add reactive `remote.reconcileState()` (mod snapshot reader), `remote.newDiscoveryOwner`, `remote.listSshDockerContainers`, `remote.cancelDiscovery`, `remote.checkSshConfigEquivalence`, and `remote.reconcileRetry`, and widen `remote.current().kind` to `"ssh" | "docker" | "ssh_docker"`.
    - Require explicit maintainer (Can) approval **before implementation begins** (Task 1.1) per `AGENTS.md`, then sync `api/herdr.d.ts` via `just api-update`.
  - Update both `defaults/AGENTS.md` and `src/SKILL.md` (line 150 remote cores section) so agent manuals match the shipped 3-kind remote feature.

## Risks / Trade-offs

- **[No SSH multiplexing across discovery probes]** → Opening independent SSH connections at global discovery concurrency 2 is slower when a host runs many containers, and does not constrain external SSH clients or non-discovery SSH ops, but eliminates `%C` wrong-key reuse, avoids Unix `SUN_LEN`/stale-socket failures, behaves identically across Windows/macOS/Linux, and surfaces any server throttling or slow auth/Docker timeouts as clean retryable errors.
- **[`ssh -G` `Match exec` containment boundary & agent visibility]** → `ssh -G` runs off the UI thread with a 5s timeout, cancellation, Unix process-group `kill(-pgid, SIGKILL)`, and Windows suspended-assign-resume Job Object termination; descendants remaining in the group/job are terminated, while a Unix `Match exec` command that calls `setsid` or daemonizes escapes POSIX process-group containment. Furthermore, `ssh -G` reflects configured OpenSSH directives rather than live `ssh-agent` contents, so single-key narrowing fails closed on any extra literal `identityfile` or `certificatefile` entry.
- **[Ordered full-output `ssh -G` comparison]** → Any non-allowlisted effective difference or cross-key directive reordering between alias and literal target fails closed to manual confirmation, trading occasional extra confirmation clicks for strict equivalence across all OpenSSH security/routing directives (including system `/etc/ssh/ssh_config`), while normalizing `host` CLI-echo metadata ensures normal `Host dev` / `HostName server` aliases work cleanly.
- **[External out-of-process edits to `settings.json`]** → In-process `REMOTE_RECONCILE` tracks all app/mod host API mutations; manual edits to `settings.json` outside the app are outside in-process revision tracking and take effect on the next `remote.load()` or `connect_target()`.
- **[OpenSSH `SetEnv` vs child env scrubbing]** → Dynamic `DOCKER_*` child-env scrubbing eliminates `SendEnv` leakage from local desktop variables while intentionally leaving explicit OpenSSH `SetEnv` and host-side defaults under user control.
- **[Widening `remote.current().kind` in `api/herdr.d.ts`]** → Unreleased branch API (not in `api/released/herdr.d.ts`); gated on explicit maintainer approval before implementation starts, while preserving `key: string` on SSH entries in `remote.load()` and legacy non-reconciling mutator defaults protects existing consumers.
- **[Windows PowerShell vs cmd.exe]** → Explicitly targeting and labeling PowerShell for copyable fix commands on Windows avoids cmd.exe `%VAR%`/`!VAR!` quoting hazards and matches Herdr's default Windows shell.

## Migration Plan

- Obtain explicit maintainer (Can) approval on core model (`kind: "ssh_docker"`) and shared mod API additions (`api/herdr.d.ts`) before beginning implementation (Task 1.1).
- Existing `settings.json` files deserialize identically with no migration needed.
- Sync `api/herdr.d.ts` via `just api-update` and update `defaults/AGENTS.md` and `src/SKILL.md` in the same change.
- Rollback is clean: removing `ssh_docker` entries from `settings.json` or switching `active_remote` back to local/SSH/Docker requires no external state cleanup.
