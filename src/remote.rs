//! SSH, Docker exec, and SSH + Docker exec transport for remote herdr-core.

use crate::hc::{self, Core};
use crate::settings::{ConnectionChoices, RemoteEntry};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub use crate::settings::{RemoteEntry as Entry, validate_remote_entry as validate_entry};

const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_TEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOCKER_PS_TIMEOUT: Duration = Duration::from_secs(10);
pub const SSH_DOCKER_PS_TIMEOUT: Duration = Duration::from_secs(15);
pub const SSH_DOCKER_PROBE_TIMEOUT_MS: u64 = 15_000;
pub const SSH_EQUIVALENCE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SSH_DISCOVERY_CONCURRENCY: usize = 2;
pub const DISCOVERY_CANCELLED: &str = "discovery cancelled";

fn default_ssh_port() -> u16 {
    22
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SshSpec {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub key: Option<String>,
}

impl SshSpec {
    pub fn normalized(mut self) -> Self {
        self.key = self.key.filter(|k| !k.is_empty());
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        crate::settings::validate_ssh_fields(&self.host, self.port, &self.user, self.key.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DockerContainer {
    pub id: String,
    pub name: String,
    pub image: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SshEquivalenceResult {
    pub equivalent: bool,
    pub reason: Option<String>,
    pub diffs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConnectedTarget {
    Local,
    Remote(RemoteEntry),
}

// ============================================================================
// Connection Publication & Generation Tracking
// Lock hierarchy (strict, never invert):
//   REMOTE_MUTATION_LOCK -> PUBLISH_LOCK -> REMOTE_RECONCILE
//   PUBLISH_LOCK -> INSTALLED_CONNECTION -> CURRENT_TARGET -> CURRENT_CORE
// ============================================================================

static CURRENT_TARGET: Mutex<ConnectedTarget> = Mutex::new(ConnectedTarget::Local);
// Holds the currently installed Core and its target atomically, for routing that must not see a half-updated state
static INSTALLED_CONNECTION: Mutex<Option<(std::sync::Weak<Core>, ConnectedTarget)>> = Mutex::new(None);
// Serializes all host settings.json remote mutations (coordinated and legacy)
static REMOTE_MUTATION_LOCK: Mutex<()> = Mutex::new(());
// Global lock that pairs target publication with Core installation, preventing worker reads in between
static PUBLISH_LOCK: Mutex<()> = Mutex::new(());
// Current live Core for immediate reconnect on switch
static CURRENT_CORE: Mutex<Option<std::sync::Weak<Core>>> = Mutex::new(None);
// Monotonic generation bumped atomically on every connection publication path
static CONNECTION_GENERATION: AtomicU64 = AtomicU64::new(0);

// Tracks whether the window reconnect loop is currently active (sleeping/retrying)
// and wakes it immediately on explicit reconcileRetry while already disconnected.
static RECONNECT_LOOP_ACTIVE: AtomicBool = AtomicBool::new(false);
static RECONNECT_WAKE_TX: Mutex<Option<async_channel::Sender<()>>> = Mutex::new(None);

fn install_connection_inner(core: &Arc<Core>, target: ConnectedTarget) {
    let mut guard = INSTALLED_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((Arc::downgrade(core), target.clone()));
    *CURRENT_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = target;
    *CURRENT_CORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(core));
    CONNECTION_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn current_connection_generation() -> u64 {
    CONNECTION_GENERATION.load(Ordering::Acquire)
}

pub fn current_installed_connection_with_generation() -> (u64, ConnectedTarget, Option<String>) {
    let _publish_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let generation = CONNECTION_GENERATION.load(Ordering::Acquire);
    let target = current_installed_target_unlocked().unwrap_or_else(current_target);
    let wsl = match &target {
        ConnectedTarget::Local => crate::wsl::active().map(str::to_owned),
        ConnectedTarget::Remote(_) => None,
    };
    (generation, target, wsl)
}

fn current_installed_target_unlocked() -> Option<ConnectedTarget> {
    let guard = INSTALLED_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|(weak, target)| weak.upgrade().map(|_| target.clone()))
}

pub fn current_remote() -> Option<String> {
    match CURRENT_TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        ConnectedTarget::Local => None,
        ConnectedTarget::Remote(entry) => Some(entry.name().to_owned()),
    }
}

pub fn current_target() -> ConnectedTarget {
    CURRENT_TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_current_target(target: ConnectedTarget) {
    *CURRENT_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = target;
}

pub fn set_installed_connection(core: &Arc<Core>, target: ConnectedTarget) {
    install_connection_inner(core, target);
}

pub fn publish_connection_atomic(core: &Arc<Core>, target: ConnectedTarget) {
    with_publish_lock(|| {
        install_connection_inner(core, target);
        crate::update::reset_core();
    });
}

pub fn set_current_core(core: &Arc<Core>) {
    *CURRENT_CORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(core));
}

pub fn register_reconnect_wake() -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::bounded(1);
    *RECONNECT_WAKE_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    rx
}

pub fn set_reconnect_loop_active(active: bool) {
    RECONNECT_LOOP_ACTIVE.store(active, Ordering::Release);
}

fn wake_reconnect_loop() {
    if let Some(tx) = RECONNECT_WAKE_TX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.try_send(());
    }
}

pub fn kill_and_reap_core(core: &Arc<Core>) {
    if let Ok(mut child) = core.child.lock() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn trigger_reconnect_inner() -> Result<(), String> {
    wake_reconnect_loop();
    let core = CURRENT_CORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|w| w.upgrade());
    if let Some(core) = core {
        if let Ok(mut child) = core.child.lock() {
            match child.try_wait() {
                Ok(Some(_)) => {
                    // Already exited; if reconnect loop is active, waking it is enough.
                    if RECONNECT_LOOP_ACTIVE.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    return Ok(());
                }
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    return Ok(());
                }
            }
        }
        return Err("core child not available".into());
    }
    if RECONNECT_LOOP_ACTIVE.load(Ordering::Acquire) {
        return Ok(());
    }
    Err("no core connected".to_owned())
}

pub fn trigger_reconnect() -> Result<(), String> {
    trigger_reconnect_inner()
}

pub fn set_installed_connection_atomic(core: &Arc<Core>, target: ConnectedTarget) {
    let _publish_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    install_connection_inner(core, target);
}

pub fn current_installed_target_with_lock() -> Option<ConnectedTarget> {
    let _publish_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    current_installed_target_unlocked()
}

pub fn current_installed_connection() -> Option<(Arc<Core>, ConnectedTarget)> {
    let _publish_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let guard = INSTALLED_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|(weak, target)| weak.upgrade().map(|core| (core, target.clone())))
}

pub fn current_installed_remote_matches_unlocked(expected: &RemoteEntry, core: Option<&Arc<Core>>) -> bool {
    let guard = INSTALLED_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    let Some((weak, target)) = guard.as_ref() else {
        return false;
    };
    let Some(installed) = weak.upgrade() else {
        return false;
    };
    if let Some(expected_core) = core && !Arc::ptr_eq(&installed, expected_core) {
        return false;
    }
    matches!(target, ConnectedTarget::Remote(cur) if cur == expected)
}

pub fn has_installed_connection_unlocked() -> bool {
    let guard = INSTALLED_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|(weak, _)| weak.strong_count() > 0)
}

pub fn with_publish_lock<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let _guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

pub fn current_installed_target() -> Option<ConnectedTarget> {
    current_installed_target_unlocked()
}

pub fn current_remote_entry() -> Option<RemoteEntry> {
    match current_target() {
        ConnectedTarget::Remote(entry) => Some(entry),
        ConnectedTarget::Local => None,
    }
}

pub fn publish_connected_target(target: ConnectedTarget) {
    set_current_target(target);
}

// ============================================================================
// Phase-Gated Host Reconciliation State Machine
// Lock order: REMOTE_MUTATION_LOCK -> PUBLISH_LOCK -> REMOTE_RECONCILE
// REMOTE_RECONCILE_CV is waited on ONLY off GPUI's UI thread and NEVER while
// holding PUBLISH_LOCK.
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevisionKind {
    Legacy,
    Coordinated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconcileStatus {
    Idle,
    PendingRefresh,
    RefreshFailed(String),
    PendingReconnect,
    Reconnecting,
    ReconnectFailed(String),
    Superseded(String),
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ReconcileSnapshot {
    pub revision: u64,
    pub status: &'static str,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishOutcome {
    Published,
    RetryAfterMutation,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ReconcileRetryResult {
    pub outcome: &'static str,
    pub state: ReconcileSnapshot,
}

struct ReconcileState {
    desired_revision: u64,
    refreshed_revision: u64,
    reconciled_revision: u64,
    mutation_in_progress: bool,
    revision_kind: RevisionKind,
    pending_reconnect_needed: bool,
    status: ReconcileStatus,
    last_choices: Option<ConnectionChoices>,
}

impl ReconcileState {
    const fn new() -> Self {
        Self {
            desired_revision: 0,
            refreshed_revision: 0,
            reconciled_revision: 0,
            mutation_in_progress: false,
            revision_kind: RevisionKind::Legacy,
            pending_reconnect_needed: false,
            status: ReconcileStatus::Idle,
            last_choices: None,
        }
    }

    fn snapshot(&self) -> ReconcileSnapshot {
        let (status, error) = match &self.status {
            ReconcileStatus::Idle => ("idle", None),
            ReconcileStatus::PendingRefresh => ("pending_refresh", None),
            ReconcileStatus::RefreshFailed(e) => ("refresh_failed", Some(e.clone())),
            ReconcileStatus::PendingReconnect => ("pending_reconnect", None),
            ReconcileStatus::Reconnecting => ("reconnecting", None),
            ReconcileStatus::ReconnectFailed(e) => ("reconnect_failed", Some(e.clone())),
            ReconcileStatus::Superseded(e) => ("superseded", Some(e.clone())),
            ReconcileStatus::Done => ("done", None),
        };
        ReconcileSnapshot {
            revision: self.desired_revision,
            status,
            error,
        }
    }
}

static REMOTE_RECONCILE: Mutex<ReconcileState> = Mutex::new(ReconcileState::new());
static REMOTE_RECONCILE_CV: Condvar = Condvar::new();

fn notify_reconcile_changed() {
    crate::mods::notify_reconcile_state_changed();
}

pub fn current_reconcile_snapshot() -> ReconcileSnapshot {
    REMOTE_RECONCILE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot()
}

pub fn current_reconcile_value() -> serde_json::Value {
    serde_json::to_value(current_reconcile_snapshot()).unwrap_or_else(|_| {
        serde_json::json!({ "revision": 0, "status": "idle", "error": null })
    })
}

fn is_reconnect_eligible_locked(st: &ReconcileState) -> bool {
    !st.mutation_in_progress
        && (st.revision_kind == RevisionKind::Legacy
            || (st.refreshed_revision == st.desired_revision
                && matches!(
                    st.status,
                    ReconcileStatus::PendingReconnect
                        | ReconcileStatus::Reconnecting
                        | ReconcileStatus::ReconnectFailed(_)
                        | ReconcileStatus::Done
                )))
}

fn is_revision_publishable_locked(st: &ReconcileState, rev: u64) -> bool {
    st.desired_revision == rev
        && (st.revision_kind == RevisionKind::Legacy
            || (st.refreshed_revision == rev
                && matches!(
                    st.status,
                    ReconcileStatus::PendingReconnect
                        | ReconcileStatus::Reconnecting
                        | ReconcileStatus::ReconnectFailed(_)
                        | ReconcileStatus::Done
                )))
}

/// Acquires `PUBLISH_LOCK -> REMOTE_RECONCILE` once `ready(&state)` holds,
/// without ever holding `PUBLISH_LOCK` across `Condvar::wait`.
/// MUST ONLY be called off GPUI's UI thread.
fn lock_publish_and_reconcile_when_ready<F>(
    mut ready: F,
) -> (MutexGuard<'static, ()>, MutexGuard<'static, ReconcileState>)
where
    F: FnMut(&ReconcileState) -> bool,
{
    loop {
        {
            let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
            while !ready(&st) {
                st = REMOTE_RECONCILE_CV
                    .wait(st)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
        let pub_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rec_guard = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
        if ready(&rec_guard) {
            return (pub_guard, rec_guard);
        }
        drop(rec_guard);
        drop(pub_guard);
    }
}

/// Waits off the UI thread until no mutation is in progress AND the current
/// revision is eligible for reconnection (`Legacy` or refreshed `Coordinated`
/// in `PendingReconnect | Reconnecting | ReconnectFailed | Done`), then returns
/// that `desired_revision`.
pub fn wait_for_reconnect_revision() -> u64 {
    let (_pub_guard, st) = lock_publish_and_reconcile_when_ready(is_reconnect_eligible_locked);
    st.desired_revision
}

/// Waits off the UI thread until `!mutation_in_progress`.
pub fn wait_until_no_mutation_in_progress() {
    let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
    while st.mutation_in_progress {
        st = REMOTE_RECONCILE_CV
            .wait(st)
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// Records a `connect_target()` failure for `rev` (off the UI thread).
pub fn record_reconnect_failure_for_revision(rev: u64, error: String) {
    let changed = {
        let (_pub_guard, mut st) =
            lock_publish_and_reconcile_when_ready(|s| !s.mutation_in_progress);
        if is_revision_publishable_locked(&st, rev)
            && st.revision_kind == RevisionKind::Coordinated
        {
            st.status = ReconcileStatus::ReconnectFailed(error);
            REMOTE_RECONCILE_CV.notify_all();
            true
        } else {
            false
        }
    };
    if changed {
        notify_reconcile_changed();
    }
}

/// Non-blocking UI-thread compare-and-publish under `PUBLISH_LOCK -> REMOTE_RECONCILE`.
/// Never blocks on `REMOTE_RECONCILE_CV` or disk I/O: if a mutation is in progress,
/// immediately returns `PublishOutcome::RetryAfterMutation` so the caller can wait
/// on a background worker thread and retry with the same `Core`.
pub fn try_publish_connection_for_revision_nonblocking<F>(
    rev: u64,
    core: &Arc<Core>,
    target: ConnectedTarget,
    on_publish: F,
) -> PublishOutcome
where
    F: FnOnce(),
{
    let mut notify = false;
    let outcome = {
        let _pub_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
        if st.mutation_in_progress {
            PublishOutcome::RetryAfterMutation
        } else if is_revision_publishable_locked(&st, rev) {
            install_connection_inner(core, target);
            crate::update::reset_core();
            st.pending_reconnect_needed = false;
            if st.revision_kind == RevisionKind::Coordinated {
                st.status = ReconcileStatus::Done;
                st.reconciled_revision = rev;
                notify = true;
            }
            REMOTE_RECONCILE_CV.notify_all();
            drop(st);
            on_publish();
            PublishOutcome::Published
        } else {
            PublishOutcome::Superseded
        }
    };
    if notify {
        notify_reconcile_changed();
    }
    outcome
}

fn desired_target_from_choices(choices: &ConnectionChoices) -> Option<ConnectedTarget> {
    if choices.active_remote_error.is_some() {
        return None;
    }
    match choices.active_remote.as_deref() {
        None => Some(ConnectedTarget::Local),
        Some(name) => choices
            .remotes
            .iter()
            .find(|r| r.name() == name)
            .cloned()
            .map(ConnectedTarget::Remote),
    }
}

fn run_reconcile_refresh_with<L, T>(rev: u64, loader: L, trigger: T)
where
    L: FnOnce() -> Result<ConnectionChoices, String>,
    T: FnOnce() -> Result<(), String>,
{
    let load_result = loader();
    let changed = {
        let (_pub_guard, mut st) =
            lock_publish_and_reconcile_when_ready(|s| !s.mutation_in_progress);
        if st.desired_revision != rev
            || st.revision_kind != RevisionKind::Coordinated
            || !matches!(st.status, ReconcileStatus::PendingRefresh)
        {
            false
        } else {
            match load_result {
                Err(err) => {
                    // Keep revision_kind == Coordinated and refreshed_revision < rev
                    // so the reconnect/publish gate remains locked closed.
                    st.status = ReconcileStatus::RefreshFailed(err);
                    REMOTE_RECONCILE_CV.notify_all();
                    true
                }
                Ok(choices) => {
                    let desired = desired_target_from_choices(&choices);
                    let live = current_installed_target_unlocked();
                    st.last_choices = Some(choices);
                    st.refreshed_revision = rev;
                    let already_synced =
                        live.is_some() && live == desired && !st.pending_reconnect_needed;
                    if already_synced {
                        st.status = ReconcileStatus::Done;
                        st.reconciled_revision = rev;
                        REMOTE_RECONCILE_CV.notify_all();
                        true
                    } else {
                        st.status = ReconcileStatus::PendingReconnect;
                        match trigger() {
                            Ok(()) => {
                                st.status = ReconcileStatus::Reconnecting;
                            }
                            Err(err) => {
                                st.status = ReconcileStatus::ReconnectFailed(err);
                            }
                        }
                        REMOTE_RECONCILE_CV.notify_all();
                        true
                    }
                }
            }
        }
    };
    if changed {
        notify_reconcile_changed();
    }
}

fn spawn_reconcile_refresh_worker(rev: u64) {
    let _ = std::thread::Builder::new()
        .name(format!("remote-reconcile-{rev}"))
        .spawn(move || {
            run_reconcile_refresh_with(
                rev,
                crate::settings::load_connection_choices,
                trigger_reconnect_inner,
            );
        });
}

struct MutationRollbackGuard {
    committed: bool,
}

impl Drop for MutationRollbackGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _pub_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
            st.mutation_in_progress = false;
            REMOTE_RECONCILE_CV.notify_all();
        }
    }
}

fn mutate_remote_settings_with_spawner<F, S>(
    coordinated: bool,
    affects_active: bool,
    write_fn: F,
    spawn_refresh: S,
) -> Result<(u64, ReconcileSnapshot), String>
where
    F: FnOnce() -> std::io::Result<()>,
    S: FnOnce(u64),
{
    let _mut_guard = REMOTE_MUTATION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    {
        let _pub_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
        st.mutation_in_progress = true;
    }
    let mut rollback = MutationRollbackGuard { committed: false };

    // Perform settings.json CAS write under REMOTE_MUTATION_LOCK only (never holding PUBLISH_LOCK).
    write_fn().map_err(|e| e.to_string())?;
    rollback.committed = true;

    let (rev, snapshot, spawn_rev) = {
        let _pub_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
        st.desired_revision = st.desired_revision.saturating_add(1);
        let rev = st.desired_revision;
        st.mutation_in_progress = false;

        let mut spawn_rev = None;
        if coordinated {
            st.revision_kind = RevisionKind::Coordinated;
            st.status = ReconcileStatus::PendingRefresh;
            if affects_active {
                st.pending_reconnect_needed = true;
            }
            spawn_rev = Some(rev);
        } else if st.revision_kind == RevisionKind::Coordinated
            && matches!(
                st.status,
                ReconcileStatus::PendingRefresh
                    | ReconcileStatus::PendingReconnect
                    | ReconcileStatus::Reconnecting
            )
        {
            // Legacy write during active coordinated switch: hand off refresh for new revision
            // so the in-flight switch is never stranded on an unrefreshed revision.
            st.status = ReconcileStatus::PendingRefresh;
            if affects_active {
                st.pending_reconnect_needed = true;
            }
            spawn_rev = Some(rev);
        } else if st.revision_kind == RevisionKind::Coordinated
            && matches!(
                st.status,
                ReconcileStatus::RefreshFailed(_) | ReconcileStatus::ReconnectFailed(_)
            )
        {
            // Standalone legacy write after prior failure: supersede old error and restore legacy semantics.
            st.revision_kind = RevisionKind::Legacy;
            st.pending_reconnect_needed = false;
            st.status = ReconcileStatus::Superseded(
                "Settings changed externally; select a target to reconnect.".into(),
            );
        } else {
            st.revision_kind = RevisionKind::Legacy;
            // Standalone legacy write: do NOT auto-reconnect.
        }
        REMOTE_RECONCILE_CV.notify_all();
        (rev, st.snapshot(), spawn_rev)
    };
    drop(_mut_guard);
    notify_reconcile_changed();
    if let Some(r) = spawn_rev {
        spawn_refresh(r);
    }
    Ok((rev, snapshot))
}

pub fn mutate_remote_settings<F>(
    coordinated: bool,
    affects_active: bool,
    write_fn: F,
) -> Result<(u64, ReconcileSnapshot), String>
where
    F: FnOnce() -> std::io::Result<()>,
{
    mutate_remote_settings_with_spawner(
        coordinated,
        affects_active,
        write_fn,
        spawn_reconcile_refresh_worker,
    )
}

fn reconcile_retry_with<S, T>(
    expected_revision: u64,
    spawn_refresh: S,
    trigger: T,
) -> ReconcileRetryResult
where
    S: FnOnce(u64),
    T: FnOnce() -> Result<(), String>,
{
    let mut spawn_rev = None;
    let mut notify = false;
    let result = {
        let (_pub_guard, mut st) =
            lock_publish_and_reconcile_when_ready(|s| !s.mutation_in_progress);
        if st.desired_revision != expected_revision || st.revision_kind != RevisionKind::Coordinated
        {
            ReconcileRetryResult {
                outcome: "superseded",
                state: st.snapshot(),
            }
        } else {
            match &st.status {
                ReconcileStatus::RefreshFailed(_) => {
                    st.status = ReconcileStatus::PendingRefresh;
                    spawn_rev = Some(expected_revision);
                    notify = true;
                    REMOTE_RECONCILE_CV.notify_all();
                    ReconcileRetryResult {
                        outcome: "started",
                        state: st.snapshot(),
                    }
                }
                ReconcileStatus::ReconnectFailed(_) => {
                    if st.refreshed_revision != expected_revision {
                        st.status = ReconcileStatus::PendingRefresh;
                        spawn_rev = Some(expected_revision);
                        notify = true;
                        REMOTE_RECONCILE_CV.notify_all();
                        ReconcileRetryResult {
                            outcome: "started",
                            state: st.snapshot(),
                        }
                    } else {
                        st.status = ReconcileStatus::PendingReconnect;
                        let outcome = match trigger() {
                            Ok(()) => {
                                st.status = ReconcileStatus::Reconnecting;
                                "started"
                            }
                            Err(err) => {
                                st.status = ReconcileStatus::ReconnectFailed(err);
                                "failed"
                            }
                        };
                        notify = true;
                        REMOTE_RECONCILE_CV.notify_all();
                        ReconcileRetryResult {
                            outcome,
                            state: st.snapshot(),
                        }
                    }
                }
                ReconcileStatus::Done => ReconcileRetryResult {
                    outcome: "done",
                    state: st.snapshot(),
                },
                _ => ReconcileRetryResult {
                    outcome: "in_progress",
                    state: st.snapshot(),
                },
            }
        }
    };
    if notify {
        notify_reconcile_changed();
    }
    if let Some(rev) = spawn_rev {
        spawn_refresh(rev);
    }
    result
}

pub fn reconcile_retry(expected_revision: u64) -> ReconcileRetryResult {
    reconcile_retry_with(
        expected_revision,
        spawn_reconcile_refresh_worker,
        trigger_reconnect_inner,
    )
}

// ============================================================================
// Tilde Expansion, Quoting, SSH Spec Arguments & Environment Isolation
// ============================================================================

pub(crate) fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs_home() {
            return format!("{}/{}", home.display(), rest);
        }
    } else if path == "~" {
        if let Some(home) = dirs_home() {
            return home.display().to_string();
        }
    }
    path.to_owned()
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| crate::mods::home().into())
}

pub(crate) fn is_docker_env_key(key: &OsStr) -> bool {
    let s = key.to_string_lossy();
    s.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"docker_"))
}

/// Uniform environment isolation for ALL app-owned SSH commands:
/// - Disables askpass (`SSH_ASKPASS` removed, `SSH_ASKPASS_REQUIRE=never`)
/// - When `scrub_docker_env` is true (all `ssh_docker` operations and remote Docker
///   discovery), dynamically removes every inherited `DOCKER_*` variable (ASCII
///   case-insensitive prefix match) to prevent OpenSSH `SendEnv` leakage while
///   leaving explicit user `SetEnv` directives and remote host defaults untouched.
pub(crate) fn apply_ssh_env(cmd: &mut Command, scrub_docker_env: bool) {
    cmd.env_remove("SSH_ASKPASS")
        .env("SSH_ASKPASS_REQUIRE", "never");
    if scrub_docker_env {
        for (k, _) in std::env::vars_os() {
            if is_docker_env_key(&k) {
                cmd.env_remove(k);
            }
        }
    }
}

/// POSIX single-quote escaping: ' -> '\''
pub fn quote_remote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "''".into();
    }
    let needs_quote = arg
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.' | '/' | ':'));
    if !needs_quote {
        return arg.to_owned();
    }
    let mut out = String::from("'");
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub(crate) fn ssh_runtime_base_flags() -> Vec<OsString> {
    vec![
        "-T".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "ControlMaster=no".into(),
        "-o".into(),
        "ControlPath=none".into(),
        "-o".into(),
        "ServerAliveInterval=30".into(),
        "-o".into(),
        "ServerAliveCountMax=3".into(),
    ]
}

pub fn ssh_spec_args(spec: &SshSpec) -> Result<Vec<OsString>, String> {
    spec.validate()?;
    let mut args = ssh_runtime_base_flags();
    args.push("-p".into());
    args.push(spec.port.to_string().into());
    if let Some(key) = spec.key.as_deref().filter(|k| !k.is_empty()) {
        args.push("-i".into());
        args.push(expand_tilde(key).into());
        args.push("-o".into());
        args.push("IdentitiesOnly=yes".into());
    }
    args.push("--".into());
    args.push(format!("{}@{}", spec.user, spec.host).into());
    Ok(args)
}

fn entry_ssh_spec(entry: &RemoteEntry) -> Result<SshSpec, String> {
    crate::settings::validate_remote_entry(entry)?;
    match entry {
        RemoteEntry::Ssh {
            host,
            port,
            user,
            key,
            ..
        }
        | RemoteEntry::SshDocker {
            host,
            port,
            user,
            key,
            ..
        } => Ok(SshSpec {
            host: host.clone(),
            port: *port,
            user: user.clone(),
            key: key.clone(),
        }
        .normalized()),
        RemoteEntry::Docker { .. } => Err("expected SSH or SSH + Docker remote entry".into()),
    }
}

pub fn ssh_args(entry: &RemoteEntry) -> Result<Vec<OsString>, String> {
    ssh_spec_args(&entry_ssh_spec(entry)?)
}

fn build_ssh_command_on(mut cmd: Command, entry: &RemoteEntry, args: &[String]) -> Result<Command, String> {
    let spec = entry_ssh_spec(entry)?;
    if !entry.is_ssh() {
        return Err("expected SSH remote entry".into());
    }
    apply_ssh_env(&mut cmd, false);
    cmd.args(ssh_spec_args(&spec)?);
    if args.is_empty() {
        cmd.arg("hc");
        cmd.arg("connect");
    } else {
        let quoted: Vec<String> = args.iter().map(|a| quote_remote_arg(a)).collect();
        let remote_cmd = format!("hc {}", quoted.join(" "));
        cmd.arg(remote_cmd);
    }
    Ok(cmd)
}

pub fn ssh_remote_command(entry: &RemoteEntry, args: &[String]) -> Result<Command, String> {
    build_ssh_command_on(crate::spawn::detached_command("ssh"), entry, args)
}

pub fn docker_args(entry: &RemoteEntry, args: &[String]) -> Result<Vec<OsString>, String> {
    crate::settings::validate_remote_entry(entry)?;
    let RemoteEntry::Docker {
        container, user, ..
    } = entry
    else {
        return Err("expected Docker remote entry".into());
    };
    let mut out: Vec<OsString> = vec!["exec".into(), "-i".into()];
    if let Some(user) = user.as_deref().filter(|u| !u.is_empty()) {
        out.push("-u".into());
        out.push(user.into());
    }
    out.push(container.into());
    out.push("hc".into());
    if args.is_empty() {
        out.push("connect".into());
    } else {
        for arg in args {
            out.push(arg.into());
        }
    }
    Ok(out)
}

pub fn docker_remote_command(entry: &RemoteEntry, args: &[String]) -> Result<Command, String> {
    let mut cmd = crate::spawn::detached_command("docker");
    cmd.args(docker_args(entry, args)?);
    Ok(cmd)
}

/// Formats the single-layer remote POSIX command for `ssh_docker` (no inner `sh -c`):
/// `docker exec -i [-u <container_user>] <container> hc <connect|quoted_args...>`
pub fn ssh_docker_exec_line(
    container: &str,
    container_user: Option<&str>,
    args: &[String],
) -> String {
    let mut remote_cmd = String::from("docker exec -i");
    if let Some(u) = container_user.filter(|s| !s.is_empty()) {
        remote_cmd.push_str(" -u ");
        remote_cmd.push_str(u);
    }
    remote_cmd.push(' ');
    remote_cmd.push_str(container);
    remote_cmd.push_str(" hc");
    if args.is_empty() {
        remote_cmd.push_str(" connect");
    } else {
        for arg in args {
            remote_cmd.push(' ');
            remote_cmd.push_str(&quote_remote_arg(arg));
        }
    }
    remote_cmd
}

fn build_ssh_docker_command_on(
    mut cmd: Command,
    entry: &RemoteEntry,
    args: &[String],
) -> Result<Command, String> {
    crate::settings::validate_remote_entry(entry)?;
    let RemoteEntry::SshDocker {
        host,
        port,
        user,
        key,
        container,
        container_user,
        ..
    } = entry
    else {
        return Err("expected SSH + Docker remote entry".into());
    };
    let spec = SshSpec {
        host: host.clone(),
        port: *port,
        user: user.clone(),
        key: key.clone(),
    }
    .normalized();
    apply_ssh_env(&mut cmd, true);
    cmd.args(ssh_spec_args(&spec)?);
    cmd.arg(ssh_docker_exec_line(
        container,
        container_user.as_deref(),
        args,
    ));
    Ok(cmd)
}

pub fn ssh_docker_remote_command(entry: &RemoteEntry, args: &[String]) -> Result<Command, String> {
    build_ssh_docker_command_on(crate::spawn::detached_command("ssh"), entry, args)
}

pub fn remote_command(entry: &RemoteEntry, args: &[String]) -> Result<Command, String> {
    match entry {
        RemoteEntry::Ssh { .. } => ssh_remote_command(entry, args),
        RemoteEntry::Docker { .. } => docker_remote_command(entry, args),
        RemoteEntry::SshDocker { .. } => ssh_docker_remote_command(entry, args),
    }
}

/// Builds a `Command` using `crate::spawn::command` (without `setsid()`) so
/// `spawn_contained` can place it in its own process group (`setpgid(0, 0)` on Unix)
/// or suspended Job Object (on Windows).
pub(crate) fn remote_command_for_containment(entry: &RemoteEntry, args: &[String]) -> Result<Command, String> {
    match entry {
        RemoteEntry::Ssh { .. } => build_ssh_command_on(crate::spawn::command("ssh"), entry, args),
        RemoteEntry::Docker { .. } => {
            let mut cmd = crate::spawn::command("docker");
            cmd.args(docker_args(entry, args)?);
            Ok(cmd)
        }
        RemoteEntry::SshDocker { .. } => {
            build_ssh_docker_command_on(crate::spawn::command("ssh"), entry, args)
        }
    }
}

pub(crate) fn docker_ps_command() -> Command {
    let mut cmd = crate::spawn::detached_command("docker");
    cmd.args(["ps", "--format", "{{json .}}"]);
    cmd
}

pub(crate) fn ssh_docker_ps_command(spec: &SshSpec) -> Result<Command, String> {
    let mut cmd = crate::spawn::command("ssh");
    apply_ssh_env(&mut cmd, true);
    cmd.args(ssh_spec_args(spec)?);
    cmd.arg(format!("docker ps --format {}", quote_remote_arg("{{json .}}")));
    Ok(cmd)
}

pub(crate) fn parse_docker_ps_ndjson(stdout: &str) -> Result<Vec<DockerContainer>, String> {
    let mut containers = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid docker ps JSON output: {e}"))?;
        let id = v
            .get("ID")
            .or_else(|| v.get("id"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let names = v
            .get("Names")
            .or_else(|| v.get("names"))
            .or_else(|| v.get("name"))
            .and_then(|s| s.as_str())
            .unwrap_or("");
        let primary_name = names
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('/')
            .to_owned();
        let name = if primary_name.is_empty() {
            id.clone()
        } else {
            primary_name
        };
        if name.is_empty() {
            continue;
        }
        let image = v
            .get("Image")
            .or_else(|| v.get("image"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let status = v
            .get("Status")
            .or_else(|| v.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        containers.push(DockerContainer {
            id,
            name,
            image,
            status,
        });
    }
    Ok(containers)
}

pub fn list_docker_containers() -> Result<Vec<DockerContainer>, String> {
    let mut cmd = docker_ps_command();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = run_command_with_timeout(cmd, DOCKER_PS_TIMEOUT, "docker ps").map_err(|e| {
        if e == "not_found" {
            "docker not found — install Docker".to_owned()
        } else {
            e
        }
    })?;
    if !out.success {
        let err = out.stderr.trim();
        return Err(if err.is_empty() {
            "docker ps failed".into()
        } else {
            err.to_owned()
        });
    }
    parse_docker_ps_ndjson(&out.stdout)
}

// ============================================================================
// OS-Scoped Child Containment
// - Unix: setpgid(0, 0) in pre_exec + kill(-pgid, SIGKILL) + direct child wait().
//   Explicit boundary: terminates the direct child and any descendants remaining
//   in that process group; a `Match exec` or helper that explicitly calls
//   `setsid()` or daemonizes escapes POSIX process-group containment.
// - Windows: Job Object with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE (no breakaway),
//   spawned with CREATE_SUSPENDED, assigned to Job Object BEFORE ResumeThread.
// ============================================================================

#[derive(Clone)]
struct ContainmentHandle {
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job: Arc<WinJobHandle>,
}

impl ContainmentHandle {
    fn terminate(&self) {
        #[cfg(unix)]
        {
            if self.pgid > 0 {
                // SAFETY: sending SIGKILL to the dedicated child process group is safe.
                unsafe {
                    libc::kill(-self.pgid, libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        {
            self.job.close();
        }
    }
}

/// Platform-independent ordering skeleton for Windows suspended-assign-resume Job Object containment.
/// Guaranteed sequence: create_job -> spawn_suspended -> assign_to_job -> resume_thread.
/// On any failure after spawn, abort_cleanup runs and the child is never resumed.
#[allow(dead_code)]
fn run_suspended_assign_resume<J, C, E>(
    create_job: impl FnOnce() -> Result<J, E>,
    spawn_suspended: impl FnOnce() -> Result<C, E>,
    assign_to_job: impl FnOnce(&J, &C) -> Result<(), E>,
    resume_thread: impl FnOnce(&C) -> Result<(), E>,
    abort_cleanup: impl FnOnce(J, C),
) -> Result<(C, J), E> {
    let job = create_job()?;
    let child = spawn_suspended()?;
    if let Err(err) = assign_to_job(&job, &child) {
        abort_cleanup(job, child);
        return Err(err);
    }
    if let Err(err) = resume_thread(&child) {
        abort_cleanup(job, child);
        return Err(err);
    }
    Ok((child, job))
}

#[cfg(windows)]
mod win_job {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Thread32First(h_snapshot: *mut c_void, lpte: *mut ThreadEntry32) -> i32;
        fn Thread32Next(h_snapshot: *mut c_void, lpte: *mut ThreadEntry32) -> i32;
        fn OpenThread(dw_desired_access: u32, b_inherit_handle: i32, dw_thread_id: u32) -> *mut c_void;
        fn ResumeThread(h_thread: *mut c_void) -> u32;
    }

    pub(super) struct WinJobHandle {
        handle: Mutex<Option<usize>>,
    }

    impl WinJobHandle {
        fn new_kill_on_close() -> std::io::Result<Self> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
                info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&info as *const JobObjectExtendedLimitInformation).cast(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                );
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(err);
                }
                Ok(Self {
                    handle: Mutex::new(Some(job as usize)),
                })
            }
        }

        fn assign(&self, child: &Child) -> std::io::Result<()> {
            let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            let Some(raw) = *guard else {
                return Err(std::io::Error::other("job object already closed"));
            };
            unsafe {
                if AssignProcessToJobObject(raw as *mut c_void, child.as_raw_handle()) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        }

        pub(super) fn close(&self) {
            if let Some(raw) = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
                unsafe {
                    CloseHandle(raw as *mut c_void);
                }
            }
        }
    }

    impl Drop for WinJobHandle {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn resume_primary_thread(pid: u32) -> std::io::Result<()> {
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut te: ThreadEntry32 = std::mem::zeroed();
            te.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
            let mut resumed = false;
            if Thread32First(snap, &mut te) != 0 {
                loop {
                    if te.th32_owner_process_id == pid {
                        let th = OpenThread(THREAD_SUSPEND_RESUME, 0, te.th32_thread_id);
                        if !th.is_null() {
                            let prev = ResumeThread(th);
                            CloseHandle(th);
                            if prev == u32::MAX {
                                let err = std::io::Error::last_os_error();
                                CloseHandle(snap);
                                return Err(err);
                            }
                            resumed = true;
                        }
                    }
                    if Thread32Next(snap, &mut te) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            if !resumed {
                return Err(std::io::Error::other("could not locate primary thread to resume"));
            }
            Ok(())
        }
    }

    pub(super) fn spawn_contained(mut cmd: Command) -> std::io::Result<(Child, ContainmentHandle)> {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let (child, job) = run_suspended_assign_resume(
            WinJobHandle::new_kill_on_close,
            || cmd.spawn(),
            |job, child| job.assign(child),
            |child| resume_primary_thread(child.id()),
            |job, mut child| {
                job.close();
                let _ = child.kill();
                let _ = child.wait();
            },
        )?;
        Ok((
            child,
            ContainmentHandle {
                job: Arc::new(job),
            },
        ))
    }
}

#[cfg(windows)]
use win_job::WinJobHandle;

#[cfg(unix)]
fn spawn_contained(mut cmd: Command) -> std::io::Result<(Child, ContainmentHandle)> {
    use std::os::unix::process::CommandExt;
    // SAFETY: setpgid(0, 0) is async-signal-safe and runs only in the forked child
    // before exec, placing the child into its own process group (pgid == pid).
    // Boundary: descendants remaining in this process group are terminated via
    // kill(-pgid, SIGKILL); a helper calling setsid() escapes POSIX group containment.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    let pgid = child.id() as i32;
    Ok((child, ContainmentHandle { pgid }))
}

#[cfg(windows)]
fn spawn_contained(cmd: Command) -> std::io::Result<(Child, ContainmentHandle)> {
    win_job::spawn_contained(cmd)
}

// ============================================================================
// Owner-Scoped, Race-Safe DiscoveryCoordinator with Deterministic Reclamation
// ============================================================================

struct OwnerState {
    min_valid_seq: u64,
    retired: bool,
    in_flight: usize,
}

struct ActiveChild {
    owner: u64,
    seq: u64,
    slot: Arc<Mutex<Option<ContainmentHandle>>>,
}

struct CoordinatorState {
    next_owner_id: u64,
    next_slot_id: u64,
    active_permits: usize,
    owners: HashMap<u64, OwnerState>,
    active_children: HashMap<u64, ActiveChild>,
}

impl CoordinatorState {
    fn new() -> Self {
        Self {
            next_owner_id: 0,
            next_slot_id: 0,
            active_permits: 0,
            owners: HashMap::new(),
            active_children: HashMap::new(),
        }
    }

    fn is_valid(&self, owner: u64, seq: u64) -> bool {
        if seq == u64::MAX {
            return false;
        }
        let Some(o) = self.owners.get(&owner) else {
            return false;
        };
        !o.retired && seq >= o.min_valid_seq
    }
}

pub(crate) struct DiscoveryCoordinator {
    max_concurrency: usize,
    state: Mutex<CoordinatorState>,
    cv: Condvar,
}

impl DiscoveryCoordinator {
    fn new(max_concurrency: usize) -> Self {
        Self {
            max_concurrency,
            state: Mutex::new(CoordinatorState::new()),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn new_owner(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next_owner_id = st.next_owner_id.saturating_add(1);
        let id = st.next_owner_id;
        st.owners.insert(
            id,
            OwnerState {
                min_valid_seq: 0,
                retired: false,
                in_flight: 0,
            },
        );
        id
    }

    /// Allocates an immediately retired/cancelled owner ID without creating any
    /// entry in `owners` (used when a view is already closing during allocation).
    pub(crate) fn new_retired_owner(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next_owner_id = st.next_owner_id.saturating_add(1);
        st.next_owner_id
    }

    pub(crate) fn cancel(&self, owner: u64, up_to_seq: Option<u64>) {
        let slots: Vec<Arc<Mutex<Option<ContainmentHandle>>>> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(o) = st.owners.get_mut(&owner) else {
                return;
            };
            match up_to_seq {
                Some(seq) => {
                    o.min_valid_seq = o.min_valid_seq.max(seq.saturating_add(1));
                }
                None => {
                    o.retired = true;
                }
            }
            let reclaim = o.retired && o.in_flight == 0;
            let matching: Vec<_> = st
                .active_children
                .values()
                .filter(|c| c.owner == owner && up_to_seq.is_none_or(|s| c.seq <= s))
                .map(|c| c.slot.clone())
                .collect();
            if reclaim {
                st.owners.remove(&owner);
            }
            self.cv.notify_all();
            matching
        };
        for slot in slots {
            if let Some(handle) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                handle.terminate();
            }
        }
    }

    pub(crate) fn is_valid(&self, owner: u64, seq: u64) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.is_valid(owner, seq)
    }

    #[cfg(test)]
    fn owner_count(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).owners.len()
    }

    #[cfg(test)]
    fn active_permits(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_permits
    }

    fn run_contained_with_hook(
        &self,
        owner: u64,
        seq: u64,
        needs_permit: bool,
        mut cmd: Command,
        timeout: Duration,
        label: &str,
        before_spawn_hook: Option<&dyn Fn()>,
    ) -> Result<CommandOutput, String> {
        // 1. Validate owner & increment in_flight under lock
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.is_valid(owner, seq) {
                return Err(DISCOVERY_CANCELLED.into());
            }
            st.owners.get_mut(&owner).unwrap().in_flight += 1;
        }
        struct InFlightGuard<'a> {
            coord: &'a DiscoveryCoordinator,
            owner: u64,
        }
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                let mut st = self.coord.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(o) = st.owners.get_mut(&self.owner) {
                    o.in_flight = o.in_flight.saturating_sub(1);
                    if o.retired && o.in_flight == 0 {
                        st.owners.remove(&self.owner);
                    }
                }
            }
        }
        let _in_flight = InFlightGuard { coord: self, owner };

        // 2. Acquire bounded permit (waking immediately on cancellation)
        struct PermitGuard<'a> {
            coord: &'a DiscoveryCoordinator,
            held: bool,
        }
        impl Drop for PermitGuard<'_> {
            fn drop(&mut self) {
                if self.held {
                    let mut st = self.coord.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.active_permits = st.active_permits.saturating_sub(1);
                    self.coord.cv.notify_all();
                }
            }
        }
        let mut permit = PermitGuard {
            coord: self,
            held: false,
        };
        if needs_permit {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !st.is_valid(owner, seq) {
                    return Err(DISCOVERY_CANCELLED.into());
                }
                if st.active_permits < self.max_concurrency {
                    st.active_permits += 1;
                    permit.held = true;
                    break;
                }
                st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
        let _permit = permit;

        if let Some(hook) = before_spawn_hook {
            hook();
        }

        // 3. Race-safe spawn & child registration
        let slot: Arc<Mutex<Option<ContainmentHandle>>> = Arc::new(Mutex::new(None));
        let slot_id = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.is_valid(owner, seq) {
                return Err(DISCOVERY_CANCELLED.into());
            }
            st.next_slot_id = st.next_slot_id.saturating_add(1);
            let sid = st.next_slot_id;
            st.active_children.insert(
                sid,
                ActiveChild {
                    owner,
                    seq,
                    slot: slot.clone(),
                },
            );
            sid
        };
        struct SlotGuard<'a> {
            coord: &'a DiscoveryCoordinator,
            slot_id: u64,
        }
        impl Drop for SlotGuard<'_> {
            fn drop(&mut self) {
                let mut st = self.coord.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active_children.remove(&self.slot_id);
            }
        }
        let _slot_guard = SlotGuard {
            coord: self,
            slot_id,
        };

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let (mut child, handle) = spawn_contained(cmd).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "not_found".to_owned()
            } else {
                format!("cannot run {label}: {e}")
            }
        })?;

        // Re-check cancellation immediately after spawn before entering wait loop.
        {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.is_valid(owner, seq) {
                drop(st);
                handle.terminate();
                let _ = child.wait();
                return Err(DISCOVERY_CANCELLED.into());
            }
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());
        }

        // 4. Post-permit bounded wait with cancellation checks
        let stdout = child.stdout.take().map(drain_pipe);
        let stderr = child.stderr.take().map(drain_pipe);
        let deadline = Instant::now() + timeout;
        let status = loop {
            if !self.is_valid(owner, seq) {
                handle.terminate();
                let _ = child.wait();
                return Err(DISCOVERY_CANCELLED.into());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    handle.terminate();
                    let _ = child.wait();
                    return Err(format!(
                        "{label} timed out after {:.1}s",
                        timeout.as_secs_f64()
                    ));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => {
                    handle.terminate();
                    let _ = child.wait();
                    return Err(format!("{label} failed: {e}"));
                }
            }
        };

        if !self.is_valid(owner, seq) {
            handle.terminate();
            return Err(DISCOVERY_CANCELLED.into());
        }
        let stdout = match recv_pipe_within_cancellable(
            stdout,
            deadline,
            timeout,
            label,
            || !self.is_valid(owner, seq),
        ) {
            Ok(p) => p,
            Err(err) => {
                handle.terminate();
                return Err(err);
            }
        };
        let stderr = match recv_pipe_within_cancellable(
            stderr,
            deadline,
            timeout,
            label,
            || !self.is_valid(owner, seq),
        ) {
            Ok(p) => p,
            Err(err) => {
                handle.terminate();
                return Err(err);
            }
        };
        if !self.is_valid(owner, seq) {
            handle.terminate();
            return Err(DISCOVERY_CANCELLED.into());
        }
        Ok(CommandOutput {
            success: status.success(),
            stdout: stdout.text,
            stderr: stderr.text,
            stdout_truncated: stdout.truncated,
            stderr_truncated: stderr.truncated,
        })
    }

    pub(crate) fn run_contained(
        &self,
        owner: u64,
        seq: u64,
        needs_permit: bool,
        cmd: Command,
        timeout: Duration,
        label: &str,
    ) -> Result<CommandOutput, String> {
        self.run_contained_with_hook(owner, seq, needs_permit, cmd, timeout, label, None)
    }
}

static DISCOVERY_COORDINATOR: std::sync::LazyLock<DiscoveryCoordinator> =
    std::sync::LazyLock::new(|| DiscoveryCoordinator::new(MAX_SSH_DISCOVERY_CONCURRENCY));

pub fn new_discovery_owner() -> u64 {
    DISCOVERY_COORDINATOR.new_owner()
}

pub fn new_retired_discovery_owner() -> u64 {
    DISCOVERY_COORDINATOR.new_retired_owner()
}

pub fn cancel_discovery(owner: u64, up_to_seq: Option<u64>) {
    DISCOVERY_COORDINATOR.cancel(owner, up_to_seq);
}

pub fn retire_discovery_owner(owner: u64) {
    DISCOVERY_COORDINATOR.cancel(owner, None);
}

pub fn parse_discovery_owner_id(raw: &str) -> Result<u64, String> {
    raw.parse::<u64>()
        .map_err(|_| format!("invalid discovery owner id: {raw:?}"))
}

pub fn list_ssh_docker_containers(
    spec: &SshSpec,
    owner: u64,
    seq: u64,
) -> Result<Vec<DockerContainer>, String> {
    list_ssh_docker_containers_with_timeout(spec, owner, seq, SSH_DOCKER_PS_TIMEOUT)
}

pub fn list_ssh_docker_containers_with_timeout(
    spec: &SshSpec,
    owner: u64,
    seq: u64,
    timeout: Duration,
) -> Result<Vec<DockerContainer>, String> {
    let spec = spec.clone().normalized();
    spec.validate()?;
    let cmd = ssh_docker_ps_command(&spec)?;
    let out = DISCOVERY_COORDINATOR
        .run_contained(owner, seq, true, cmd, timeout, "ssh docker ps")
        .map_err(|e| {
            if e == "not_found" {
                "ssh not found — install OpenSSH".to_owned()
            } else {
                e
            }
        })?;
    if !out.success {
        let err = out.stderr.trim();
        return Err(if err.is_empty() {
            "remote docker ps failed".into()
        } else {
            err.to_owned()
        });
    }
    parse_docker_ps_ndjson(&out.stdout)
}

pub fn test_connection_for_discovery(
    entry: &RemoteEntry,
    timeout: Duration,
    owner: u64,
    seq: u64,
) -> Result<String, String> {
    let cmd = remote_command_for_containment(entry, &["--version".to_owned()])?;
    let label = transport_label(entry);
    let out = DISCOVERY_COORDINATOR
        .run_contained(owner, seq, true, cmd, timeout, label)
        .map_err(|e| {
            if e == "not_found" {
                missing_program_message(entry).to_owned()
            } else {
                e
            }
        })?;
    classify_probe_output(entry, label, out)
}

// ============================================================================
// Ordered Full-Output `ssh -G` Effective Config Equivalence Verification
// ============================================================================

const OPENSSH_DEFAULT_IDENTITY_FILES: &[&str] = &[
    "~/.ssh/id_rsa",
    "~/.ssh/id_dsa",
    "~/.ssh/id_ecdsa",
    "~/.ssh/id_ecdsa_sk",
    "~/.ssh/id_ed25519",
    "~/.ssh/id_ed25519_sk",
    "~/.ssh/id_xmss",
];

fn is_openssh_default_identity_file(expanded_path: &str) -> bool {
    OPENSSH_DEFAULT_IDENTITY_FILES
        .iter()
        .any(|d| expand_tilde(d) == expanded_path)
}

fn parse_ssh_g_output(stdout: &str) -> Result<Vec<(String, String)>, String> {
    let mut records = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let (key, value) = match line.split_once(' ') {
            Some((k, v)) => (k.to_ascii_lowercase(), v.to_owned()),
            None => (line.to_ascii_lowercase(), String::new()),
        };
        if key.is_empty() {
            return Err(format!("malformed ssh -G line: {line:?}"));
        }
        records.push((key, value));
    }
    if records.is_empty() {
        return Err("empty ssh -G output".into());
    }
    Ok(records)
}

/// Compares ordered full `ssh -G` records between an `~/.ssh/config` alias and
/// the literal runtime target (`user@host:port` + optional `key`).
/// Preserves exact cross-key emission order, duplicates, and interleaved directives.
///
/// Allowed normalizations ONLY:
/// 1. `host` CLI-echo metadata record at the exact same position (`alias` vs `spec.host`),
///    while strictly comparing `hostname`, `user`, `port`, `certificatefile`, and every
///    other directive in order.
/// 2. When `spec.key == Some(k)` (single-key alias):
///    - `identitiesonly`: `"no"` -> `"yes"` at the exact same position
///    - `identityfile` contiguous block: alias must start with `expanded_key` followed
///      ONLY by OpenSSH standard default `~/.ssh/id_*` paths, and literal must equal
///      either `[expanded_key]` or `[expanded_key, ...exact_same_default_paths]`.
///      Any extra literal `identityfile` or any differing `certificatefile` fails closed.
///
/// When `spec.key == None` (keyless), zero differences are permitted outside `host`.
/// Note: `ssh -G` inspects effective configured OpenSSH directives (it cannot inspect
/// live `ssh-agent` keys/certificates), which is why failing closed on any extra
/// literal `identityfile` or `certificatefile` is required.
pub(crate) fn compare_ssh_g_records(
    alias: &str,
    spec: &SshSpec,
    alias_records: &[(String, String)],
    literal_records: &[(String, String)],
) -> SshEquivalenceResult {
    let mut diffs: Vec<String> = Vec::new();
    let mut push_diff = |d: String| {
        if !diffs.contains(&d) {
            diffs.push(d);
        }
    };

    let expanded_key = spec
        .key
        .as_deref()
        .filter(|k| !k.is_empty())
        .map(expand_tilde);

    let mut ai = 0usize;
    let mut li = 0usize;
    let mut saw_host = false;
    let mut normalized_identity_block = false;

    while ai < alias_records.len() || li < literal_records.len() {
        let a_is_id = ai < alias_records.len() && alias_records[ai].0 == "identityfile";
        let l_is_id = li < literal_records.len() && literal_records[li].0 == "identityfile";

        if expanded_key.is_some() && !normalized_identity_block && (a_is_id || l_is_id) {
            if a_is_id != l_is_id {
                push_diff("identityfile".into());
                break;
            }
            normalized_identity_block = true;
            let mut alias_ids = Vec::new();
            while ai < alias_records.len() && alias_records[ai].0 == "identityfile" {
                alias_ids.push(expand_tilde(&alias_records[ai].1));
                ai += 1;
            }
            let mut literal_ids = Vec::new();
            while li < literal_records.len() && literal_records[li].0 == "identityfile" {
                literal_ids.push(expand_tilde(&literal_records[li].1));
                li += 1;
            }
            let key = expanded_key.as_deref().unwrap();
            let alias_ok = alias_ids.first().map(String::as_str) == Some(key)
                && alias_ids[1..]
                    .iter()
                    .all(|p| is_openssh_default_identity_file(p));
            let literal_ok = literal_ids == vec![key.to_owned()] || literal_ids == alias_ids;
            if !alias_ok || !literal_ok {
                push_diff("identityfile".into());
            }
            continue;
        }

        if ai >= alias_records.len() {
            push_diff(literal_records[li].0.clone());
            li += 1;
            continue;
        }
        if li >= literal_records.len() {
            push_diff(alias_records[ai].0.clone());
            ai += 1;
            continue;
        }

        let (ak, av) = &alias_records[ai];
        let (lk, lv) = &literal_records[li];
        ai += 1;
        li += 1;

        if ak != lk {
            push_diff(format!("{ak}/{lk} (order)"));
            break;
        }
        if ak == "host" {
            saw_host = true;
            if av != alias || lv != &spec.host {
                push_diff("host".into());
            }
        } else if ak == "identitiesonly" && expanded_key.is_some() {
            let ok = (av == "no" && lv == "yes") || av == lv;
            if !ok {
                push_diff("identitiesonly".into());
            }
        } else if av != lv {
            push_diff(ak.clone());
        }
    }

    if !saw_host {
        push_diff("host".into());
    }

    if diffs.is_empty() {
        SshEquivalenceResult {
            equivalent: true,
            reason: None,
            diffs,
        }
    } else {
        let reason = format!(
            "Effective SSH config differs from literal target ({})",
            diffs.join(", ")
        );
        SshEquivalenceResult {
            equivalent: false,
            reason: Some(reason),
            diffs,
        }
    }
}

fn ssh_g_alias_command(alias: &str, config_path: Option<&Path>) -> Command {
    let mut cmd = crate::spawn::command("ssh");
    apply_ssh_env(&mut cmd, false);
    cmd.arg("-G");
    if let Some(cfg) = config_path {
        cmd.arg("-F").arg(cfg);
    }
    cmd.args(ssh_runtime_base_flags());
    cmd.arg("--").arg(alias);
    cmd
}

fn ssh_g_literal_command(spec: &SshSpec, config_path: Option<&Path>) -> Result<Command, String> {
    let mut cmd = crate::spawn::command("ssh");
    apply_ssh_env(&mut cmd, false);
    cmd.arg("-G");
    if let Some(cfg) = config_path {
        cmd.arg("-F").arg(cfg);
    }
    cmd.args(ssh_spec_args(spec)?);
    Ok(cmd)
}

fn is_valid_ssh_alias(alias: &str) -> bool {
    !alias.is_empty()
        && !alias.starts_with('-')
        && !alias.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(crate) fn check_ssh_config_equivalence_with_config(
    alias: &str,
    spec: &SshSpec,
    owner: u64,
    seq: u64,
    config_path: Option<&Path>,
    timeout: Duration,
) -> Result<SshEquivalenceResult, String> {
    if !is_valid_ssh_alias(alias) {
        return Ok(SshEquivalenceResult {
            equivalent: false,
            reason: Some(format!("invalid SSH config alias {alias:?}")),
            diffs: vec!["host".into()],
        });
    }
    let spec = spec.clone().normalized();
    if let Err(err) = spec.validate() {
        return Ok(SshEquivalenceResult {
            equivalent: false,
            reason: Some(err),
            diffs: vec![],
        });
    }

    let deadline = Instant::now() + timeout;
    let alias_cmd = ssh_g_alias_command(alias, config_path);
    let alias_out = match DISCOVERY_COORDINATOR.run_contained(
        owner,
        seq,
        false,
        alias_cmd,
        deadline.saturating_duration_since(Instant::now()),
        "ssh -G",
    ) {
        Ok(out) => out,
        Err(e) if e == DISCOVERY_CANCELLED => return Err(DISCOVERY_CANCELLED.into()),
        Err(e) => {
            let reason = if e == "not_found" {
                "ssh not found — install OpenSSH".to_owned()
            } else {
                e
            };
            return Ok(SshEquivalenceResult {
                equivalent: false,
                reason: Some(reason),
                diffs: vec![],
            });
        }
    };
    if !alias_out.success {
        let msg = alias_out.stderr.trim();
        return Ok(SshEquivalenceResult {
            equivalent: false,
            reason: Some(if msg.is_empty() {
                "ssh -G failed for alias".into()
            } else {
                format!("ssh -G failed for alias: {msg}")
            }),
            diffs: vec![],
        });
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(SshEquivalenceResult {
            equivalent: false,
            reason: Some(format!("ssh -G timed out after {:.1}s", timeout.as_secs_f64())),
            diffs: vec![],
        });
    }

    let literal_cmd = ssh_g_literal_command(&spec, config_path)?;
    let literal_out = match DISCOVERY_COORDINATOR.run_contained(
        owner,
        seq,
        false,
        literal_cmd,
        remaining,
        "ssh -G",
    ) {
        Ok(out) => out,
        Err(e) if e == DISCOVERY_CANCELLED => return Err(DISCOVERY_CANCELLED.into()),
        Err(e) => {
            let reason = if e == "not_found" {
                "ssh not found — install OpenSSH".to_owned()
            } else {
                e
            };
            return Ok(SshEquivalenceResult {
                equivalent: false,
                reason: Some(reason),
                diffs: vec![],
            });
        }
    };
    if !literal_out.success {
        let msg = literal_out.stderr.trim();
        return Ok(SshEquivalenceResult {
            equivalent: false,
            reason: Some(if msg.is_empty() {
                "ssh -G failed for literal target".into()
            } else {
                format!("ssh -G failed for literal target: {msg}")
            }),
            diffs: vec![],
        });
    }

    if alias_out.stdout_truncated || literal_out.stdout_truncated {
        return Ok(SshEquivalenceResult {
            equivalent: false,
            reason: Some(
                "ssh -G output exceeded capture limit; cannot verify full SSH config equivalence"
                    .into(),
            ),
            diffs: vec!["output_truncated".into()],
        });
    }

    let alias_records = match parse_ssh_g_output(&alias_out.stdout) {
        Ok(r) => r,
        Err(e) => {
            return Ok(SshEquivalenceResult {
                equivalent: false,
                reason: Some(e),
                diffs: vec![],
            });
        }
    };
    let literal_records = match parse_ssh_g_output(&literal_out.stdout) {
        Ok(r) => r,
        Err(e) => {
            return Ok(SshEquivalenceResult {
                equivalent: false,
                reason: Some(e),
                diffs: vec![],
            });
        }
    };

    Ok(compare_ssh_g_records(
        alias,
        &spec,
        &alias_records,
        &literal_records,
    ))
}

pub fn check_ssh_config_equivalence(
    alias: &str,
    spec: &SshSpec,
    owner: u64,
    seq: u64,
) -> Result<SshEquivalenceResult, String> {
    check_ssh_config_equivalence_with_config(
        alias,
        spec,
        owner,
        seq,
        None,
        SSH_EQUIVALENCE_TIMEOUT,
    )
}

// ============================================================================
// Core Connection & Probe Execution
// ============================================================================

pub fn connect_target() -> Result<(Arc<Core>, ConnectedTarget), crate::setup::Need> {
    use crate::setup::Need;
    let choices = crate::settings::load_connection_choices().map_err(Need::Connect)?;
    if let Some(err) = &choices.active_remote_error {
        return Err(Need::Connect(format!(
            "Active remote is invalid: {}",
            err.detail
        )));
    }
    if let Some(name) = &choices.active_remote {
        let has_valid = choices.remotes.iter().any(|r| r.name() == name);
        if !has_valid {
            if let Some(err) = choices
                .remote_errors
                .iter()
                .find(|e| e.raw_name.as_deref() == Some(name.as_str()))
            {
                return Err(Need::Connect(format!(
                    "Active remote '{}' is invalid: {}",
                    name, err.detail
                )));
            }
            return Err(Need::Connect(format!("Active remote '{}' not found", name)));
        }
        let entry = choices.remotes.iter().find(|r| r.name() == name).unwrap();
        crate::settings::validate_remote_entry(entry)
            .map_err(|e| Need::Connect(format!("Active remote '{}' is invalid: {}", name, e)))?;
        let core = connect_remote(entry)?;
        return Ok((core, ConnectedTarget::Remote(entry.clone())));
    }
    let bin = crate::core_bin::find(choices.core.as_deref()).map_err(Need::Connect)?;
    match bin {
        None => Err(Need::Install),
        Some(bin) => {
            crate::core_bin::use_core(bin);
            let core = Core::connect().map_err(Need::connection)?;
            crate::hc::check(&core.hello).map_err(Need::Fix)?;
            Ok((core, ConnectedTarget::Local))
        }
    }
}

fn transport_label(entry: &RemoteEntry) -> &'static str {
    match entry {
        RemoteEntry::Ssh { .. } | RemoteEntry::SshDocker { .. } => "ssh",
        RemoteEntry::Docker { .. } => "docker",
    }
}

fn missing_program_message(entry: &RemoteEntry) -> &'static str {
    match entry {
        RemoteEntry::Ssh { .. } | RemoteEntry::SshDocker { .. } => {
            "ssh not found — install OpenSSH"
        }
        RemoteEntry::Docker { .. } => "docker not found — install Docker",
    }
}

fn is_ssh_transport_stderr(stderr: &str) -> bool {
    stderr.contains("Permission denied")
        || stderr.contains("Host key")
        || stderr.contains("Connection refused")
        || stderr.contains("Could not resolve")
        || stderr.contains("Connection timed out")
        || stderr.contains("No route to host")
}

fn is_docker_hc_missing_stderr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("executable file not found")
        || lower.contains("no such file or directory")
        || (lower.contains("hc") && lower.contains("not found"))
}

pub fn connect_remote(entry: &RemoteEntry) -> Result<Arc<Core>, crate::setup::Need> {
    use crate::setup::Need;
    if let Err(e) = crate::settings::validate_remote_entry(entry) {
        return Err(Need::Connect(format!(
            "Active remote '{}' is invalid: {}",
            entry.name(),
            e
        )));
    }
    match entry {
        RemoteEntry::Ssh { key, .. } | RemoteEntry::SshDocker { key, .. } => {
            if which_program("ssh").is_none() {
                return Err(Need::Connect("ssh not found — install OpenSSH".into()));
            }
            if let Some(key) = key.as_deref().filter(|k| !k.is_empty()) {
                let key_path = expand_tilde(key);
                if !PathBuf::from(&key_path).exists() {
                    return Err(Need::Connect(format!("Key file not found: {}", key)));
                }
            }
        }
        RemoteEntry::Docker { .. } => {
            if which_program("docker").is_none() {
                return Err(Need::Connect("docker not found — install Docker".into()));
            }
        }
    }

    let mut cmd = remote_command(entry, &[]).map_err(Need::Connect)?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Need::Connect(missing_program_message(entry).into())
        } else {
            Need::Connect(format!("Failed to spawn {}: {e}", transport_label(entry)))
        }
    })?;

    let mut stderr = child.stderr.take().unwrap();
    let (error_tx, errors) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("remote-stderr".into())
        .spawn(move || {
            let mut captured = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = std::io::Read::read(&mut stderr, &mut buf) {
                if n == 0 {
                    break;
                }
                captured.extend_from_slice(&buf[..n.min(65536 - captured.len())]);
            }
            let _ = error_tx.send(String::from_utf8_lossy(&captured).into_owned());
        })
        .map_err(|e| Need::Connect(e.to_string()))?;

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());

    let hello = {
        let (send, recv) = std::sync::mpsc::channel();
        match std::thread::Builder::new()
            .name("remote-hello".into())
            .spawn(move || {
                let result =
                    read_hello(&mut stdin, &mut reader).map(|hello| (stdin, reader, hello));
                let _ = send.send(result);
            }) {
            Ok(_) => match recv.recv_timeout(HELLO_TIMEOUT) {
                Ok(result) => result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Need::Connect(format!(
                        "Remote core did not respond within {} seconds",
                        HELLO_TIMEOUT.as_secs()
                    )));
                }
                Err(e) => Err(anyhow::anyhow!(e)),
            },
            Err(e) => Err(e.into()),
        }
    };

    let (mut stdin, mut reader, hello) = match hello {
        Ok(c) => c,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            if error.is::<hc::ConnectError>() {
                return Err(Need::Connect(error.to_string()));
            }
            if let Some(ce) = error.downcast_ref::<hc::ConnectError>() {
                return Err(Need::Connect(ce.to_string()));
            }
            let stderr_text = errors.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
            if !stderr_text.is_empty() {
                let trimmed = stderr_text.trim();
                match entry {
                    RemoteEntry::Ssh { .. } => {
                        if is_ssh_transport_stderr(trimmed) || trimmed.contains("No such file") {
                            return Err(Need::Connect(trimmed.to_owned()));
                        }
                        return Err(Need::Connect(format!("{}: {}", error, trimmed)));
                    }
                    RemoteEntry::Docker { container, .. } => {
                        if is_docker_hc_missing_stderr(trimmed) {
                            return Err(Need::Connect(format!(
                                "herdr-core (hc) not found on PATH in container '{container}': {trimmed}"
                            )));
                        }
                        return Err(Need::Connect(trimmed.to_owned()));
                    }
                    RemoteEntry::SshDocker { container, .. } => {
                        if is_ssh_transport_stderr(trimmed) {
                            return Err(Need::Connect(trimmed.to_owned()));
                        }
                        if is_docker_hc_missing_stderr(trimmed) {
                            return Err(Need::Connect(format!(
                                "herdr-core (hc) not found on PATH in container '{container}': {trimmed}"
                            )));
                        }
                        return Err(Need::Connect(trimmed.to_owned()));
                    }
                }
            }
            let msg = error.to_string();
            if msg.contains("bad hello") {
                return Err(Need::Connect(match entry {
                    RemoteEntry::Ssh { host, .. } => {
                        format!("herdr-core not installed on {}: {}", host, msg)
                    }
                    RemoteEntry::Docker { container, .. } => format!(
                        "herdr-core (hc) not installed or failed in container '{}': {}",
                        container, msg
                    ),
                    RemoteEntry::SshDocker {
                        host, container, ..
                    } => format!(
                        "herdr-core (hc) not installed or failed in container '{}' on {}: {}",
                        container, host, msg
                    ),
                }));
            }
            return Err(Need::Connect(msg));
        }
    };

    if let Some(err) = hello.get("error") {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Need::Connect(format!("core refused hello: {err}")));
    }

    let result_hello = hello.get("result").cloned().unwrap_or(hello.clone());
    if let Err(mismatch) = hc::check(&result_hello) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Need::Fix(mismatch));
    }

    let (writer, frames) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new()
        .name("ssh-writer".into())
        .spawn(move || {
            while let Ok(frame) = frames.recv() {
                if std::io::Write::write_all(&mut stdin, &frame).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| Need::Connect(e.to_string()))?;

    let routes = Arc::new(Mutex::new(hc::Routes::default()));
    let (lost_tx, lost) = async_channel::bounded::<()>(1);
    let core = Arc::new(Core {
        hello: result_hello,
        writer,
        routes: routes.clone(),
        next_id: AtomicU64::new(1),
        child: Mutex::new(child),
        lost,
    });

    let routes_clone = routes.clone();
    std::thread::Builder::new()
        .name("ssh-reader".into())
        .spawn(move || {
            let _lost_tx = lost_tx;
            while let Some((channel, kind, payload)) = hc::read_frame(&mut reader) {
                let mut r = routes_clone.lock().unwrap();
                if channel == 0 {
                    let Ok(msg) = serde_json::from_slice::<serde_json::Value>(&payload) else {
                        continue;
                    };
                    let Some(id) = msg.get("id").and_then(|v| v.as_u64()) else {
                        continue;
                    };
                    if let Some(tx) = r.replies.remove(&id) {
                        let _ = tx.send(match msg.get("error") {
                            Some(e) => Err(e.clone()),
                            None => Ok(msg
                                .get("result")
                                .cloned()
                                .unwrap_or(serde_json::Value::Null)),
                        });
                    }
                    continue;
                }
                let item = match kind {
                    hc::DATA => hc::Stream::Data(payload),
                    hc::SIZE_CONTROL if let [c0, c1, r0, r1, flags] = payload.as_slice() => {
                        hc::Stream::SizeControl {
                            cols: u16::from_le_bytes([*c0, *c1]),
                            rows: u16::from_le_bytes([*r0, *r1]),
                            leads: flags & 1 != 0,
                        }
                    }
                    hc::CLOSE => hc::Stream::Closed(
                        serde_json::from_slice(&payload).unwrap_or(serde_json::Value::Null),
                    ),
                    _ => continue,
                };
                let closing = matches!(item, hc::Stream::Closed(_));
                match r.streams.get(&channel) {
                    Some(tx) => {
                        let _ = tx.try_send(item);
                    }
                    None => {
                        r.early.entry(channel).or_default().push(item);
                    }
                }
                if closing {
                    r.automatic_input.remove(&channel);
                    r.streams.remove(&channel);
                }
            }
            let mut r = routes_clone.lock().unwrap();
            r.closed = true;
            r.automatic_input.clear();
            for (_, tx) in r.streams.drain() {
                let _ = tx.try_send(hc::Stream::Lost);
            }
            for (_, tx) in r.replies.drain() {
                let _ = tx.send(Err(serde_json::json!({"message": "lost the core"})));
            }
        })
        .map_err(|e| Need::Connect(e.to_string()))?;

    Ok(core)
}

pub(crate) fn which_program(name: &str) -> Option<PathBuf> {
    let exe = format!("{name}.exe");
    for dir in std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
    {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        let candidate_exe = dir.join(&exe);
        if candidate_exe.is_file() {
            return Some(candidate_exe);
        }
    }
    None
}

fn read_hello(
    stdin: &mut impl std::io::Write,
    stdout: &mut impl std::io::BufRead,
) -> Result<serde_json::Value> {
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true}}\n")?;
    let mut line = String::new();
    stdout.read_line(&mut line)?;
    serde_json::from_str(&line).context("bad hello reply from core")
}

pub(crate) const PIPE_CAPTURE_LIMIT: usize = 1024 * 1024;

pub(crate) struct CommandOutput {
    pub(crate) success: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) stdout_truncated: bool,
    pub(crate) stderr_truncated: bool,
}

struct DrainedPipe {
    text: String,
    truncated: bool,
}

fn drain_pipe_with_limit(
    mut pipe: impl std::io::Read + Send + 'static,
    limit: usize,
) -> std::sync::mpsc::Receiver<DrainedPipe> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = Vec::new();
        let _ = pipe.by_ref().take((limit as u64).saturating_add(1)).read_to_end(&mut buf);
        let truncated = buf.len() > limit;
        if truncated {
            buf.truncate(limit);
        }
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        let _ = tx.send(DrainedPipe {
            text: String::from_utf8_lossy(&buf).into_owned(),
            truncated,
        });
    });
    rx
}

fn drain_pipe(pipe: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<DrainedPipe> {
    drain_pipe_with_limit(pipe, PIPE_CAPTURE_LIMIT)
}

fn recv_pipe_within_cancellable(
    rx: Option<std::sync::mpsc::Receiver<DrainedPipe>>,
    deadline: Instant,
    timeout: Duration,
    label: &str,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<DrainedPipe, String> {
    let Some(rx) = rx else {
        return Ok(DrainedPipe {
            text: String::new(),
            truncated: false,
        });
    };
    loop {
        if is_cancelled() {
            return Err(DISCOVERY_CANCELLED.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "{label} timed out after {:.1}s",
                timeout.as_secs_f64()
            ));
        }
        let step = remaining.min(Duration::from_millis(25));
        match rx.recv_timeout(step) {
            Ok(pipe) => return Ok(pipe),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(DrainedPipe {
                    text: String::new(),
                    truncated: false,
                });
            }
        }
    }
}

fn recv_pipe_within(
    rx: Option<std::sync::mpsc::Receiver<DrainedPipe>>,
    deadline: Instant,
    timeout: Duration,
    label: &str,
) -> Result<DrainedPipe, String> {
    recv_pipe_within_cancellable(rx, deadline, timeout, label, || false)
}

/// Runs `cmd` inside OS-scoped containment (Unix process group / Windows Job Object),
/// bounding BOTH direct child exit AND stdout/stderr pipe draining by `timeout`,
/// and terminating the process group / Job Object on timeout or error.
pub(crate) fn run_contained_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    label: &str,
    capture_limit: usize,
) -> Result<CommandOutput, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, handle) = spawn_contained(cmd).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "not_found".to_owned()
        } else {
            format!("cannot run {label}: {e}")
        }
    })?;
    let stdout = child.stdout.take().map(|p| drain_pipe_with_limit(p, capture_limit));
    let stderr = child.stderr.take().map(|p| drain_pipe_with_limit(p, capture_limit));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                handle.terminate();
                let _ = child.wait();
                return Err(format!("{label} timed out after {:.1}s", timeout.as_secs_f64()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                handle.terminate();
                let _ = child.wait();
                return Err(format!("{label} failed: {e}"));
            }
        }
    };
    let stdout = match recv_pipe_within(stdout, deadline, timeout, label) {
        Ok(p) => p,
        Err(err) => {
            handle.terminate();
            return Err(err);
        }
    };
    let stderr = match recv_pipe_within(stderr, deadline, timeout, label) {
        Ok(p) => p,
        Err(err) => {
            handle.terminate();
            return Err(err);
        }
    };
    Ok(CommandOutput {
        success: status.success(),
        stdout: stdout.text,
        stderr: stderr.text,
        stdout_truncated: stdout.truncated,
        stderr_truncated: stderr.truncated,
    })
}

fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    label: &str,
) -> Result<CommandOutput, String> {
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "not_found".to_owned()
        } else {
            format!("cannot run {label}: {e}")
        }
    })?;
    let stdout = child.stdout.take().map(drain_pipe);
    let stderr = child.stderr.take().map(drain_pipe);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{label} timed out after {:.1}s", timeout.as_secs_f64()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{label} failed: {e}"));
            }
        }
    };
    let stdout = recv_pipe_within(stdout, deadline, timeout, label)?;
    let stderr = recv_pipe_within(stderr, deadline, timeout, label)?;
    Ok(CommandOutput {
        success: status.success(),
        stdout: stdout.text,
        stderr: stderr.text,
        stdout_truncated: stdout.truncated,
        stderr_truncated: stderr.truncated,
    })
}

fn classify_probe_output(
    entry: &RemoteEntry,
    label: &str,
    out: CommandOutput,
) -> Result<String, String> {
    if !out.success {
        let err = out.stderr.trim().to_owned();
        if err.is_empty() {
            return Err(format!("{label} probe failed"));
        }
        if (entry.is_docker() || entry.is_ssh_docker())
            && !is_ssh_transport_stderr(&err)
            && is_docker_hc_missing_stderr(&err)
        {
            return Err(format!("hc not found in container: {err}"));
        }
        return Err(err);
    }
    let text = out.stdout.trim().to_owned();
    if text.starts_with("hc ") {
        Ok(text)
    } else {
        Err(format!("unexpected response: {text}"))
    }
}

pub fn test_connection(entry: &RemoteEntry) -> Result<String, String> {
    test_connection_with_timeout(entry, DEFAULT_TEST_TIMEOUT)
}

pub fn test_connection_with_timeout(
    entry: &RemoteEntry,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = remote_command(entry, &["--version".to_owned()])?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let label = transport_label(entry);
    let out = run_command_with_timeout(cmd, timeout, label).map_err(|e| {
        if e == "not_found" {
            missing_program_message(entry).to_owned()
        } else {
            e
        }
    })?;
    classify_probe_output(entry, label, out)
}

#[cfg(test)]
pub(crate) fn reset_reconcile_for_tests() {
    let _mut_guard = REMOTE_MUTATION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _pub_guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = REMOTE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
    *st = ReconcileState::new();
    REMOTE_RECONCILE_CV.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::RemoteEntry;
    use std::sync::Barrier;

    static RECONCILE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn entry(host: &str, user: &str, key: Option<&str>) -> RemoteEntry {
        RemoteEntry::Ssh {
            name: "test".into(),
            host: host.into(),
            port: 22,
            user: user.into(),
            key: key.map(str::to_owned),
        }
    }

    fn docker_entry(container: &str, user: Option<&str>) -> RemoteEntry {
        RemoteEntry::Docker {
            name: "dock".into(),
            container: container.into(),
            user: user.map(str::to_owned),
        }
    }

    fn ssh_docker_entry(
        host: &str,
        user: &str,
        key: Option<&str>,
        container: &str,
        container_user: Option<&str>,
    ) -> RemoteEntry {
        RemoteEntry::SshDocker {
            name: "sd".into(),
            host: host.into(),
            port: 2222,
            user: user.into(),
            key: key.map(str::to_owned),
            container: container.into(),
            container_user: container_user.map(str::to_owned),
        }
    }

    #[test]
    fn ssh_args_rejects_dash_prefix_and_whitespace_key_allows_keyless() {
        assert!(ssh_args(&entry("-bad", "user", Some("/tmp/key"))).is_err());
        assert!(ssh_args(&entry("host", "-bad", Some("/tmp/key"))).is_err());
        assert!(ssh_args(&entry("host", "user", Some("   "))).is_err());
        assert!(ssh_args(&docker_entry("dev", None)).is_err());

        // Keyless SSH omits -i and IdentitiesOnly=yes, keeps -T and ControlMaster/ControlPath isolation
        let keyless_args: Vec<String> = ssh_args(&entry("example.com", "alice", None))
            .unwrap()
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(keyless_args.contains(&"-T".to_owned()));
        assert!(keyless_args.contains(&"ControlMaster=no".to_owned()));
        assert!(keyless_args.contains(&"ControlPath=none".to_owned()));
        assert!(keyless_args.contains(&"BatchMode=yes".to_owned()));
        assert!(!keyless_args.contains(&"-i".to_owned()));
        assert!(!keyless_args.contains(&"IdentitiesOnly=yes".to_owned()));
        assert_eq!(keyless_args.last().unwrap(), "alice@example.com");
    }

    #[test]
    fn ssh_and_ssh_docker_commands_apply_uniform_isolation_and_single_layer_exec() {
        let with_key = RemoteEntry::Ssh {
            name: "prod".into(),
            host: "example.com".into(),
            port: 2222,
            user: "alice".into(),
            key: Some("/tmp/id_test".into()),
        };
        let ssh_connect = remote_command(&with_key, &[]).unwrap();
        let ssh_test = remote_command(&with_key, &["--version".into()]).unwrap();
        let ssh_update = remote_command(&with_key, &["update".into(), "--json".into()]).unwrap();
        let ssh_adhoc = remote_command(&with_key, &["exec".into(), "--".into(), "echo hi".into()]).unwrap();
        let sd = ssh_docker_entry("example.com", "alice", Some("/tmp/id_test"), "dev-box", Some("1000:1000"));
        let sd_connect = remote_command(&sd, &[]).unwrap();
        let sd_update = remote_command(&sd, &["update".into(), "--json".into()]).unwrap();
        let sd_ps = ssh_docker_ps_command(&entry_ssh_spec(&sd).unwrap()).unwrap();
        let alias_g = ssh_g_alias_command("dev", None);
        let literal_g = ssh_g_literal_command(&entry_ssh_spec(&sd).unwrap(), None).unwrap();

        for cmd in [&ssh_connect, &ssh_test, &ssh_update, &ssh_adhoc, &sd_connect, &sd_update, &sd_ps, &alias_g, &literal_g] {
            let argv: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(argv.contains(&"-T".to_owned()), "missing -T in {argv:?}");
            assert!(argv.contains(&"ControlMaster=no".to_owned()), "missing ControlMaster=no in {argv:?}");
            assert!(argv.contains(&"ControlPath=none".to_owned()), "missing ControlPath=none in {argv:?}");
            assert!(argv.contains(&"BatchMode=yes".to_owned()), "missing BatchMode=yes in {argv:?}");
            let envs: Vec<(String, Option<String>)> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned())))
                .collect();
            assert!(
                envs.iter().any(|(k, v)| k == "SSH_ASKPASS" && v.is_none()),
                "SSH_ASKPASS must be removed in {envs:?}"
            );
            assert!(
                envs.iter().any(|(k, v)| k == "SSH_ASKPASS_REQUIRE" && v.as_deref() == Some("never")),
                "SSH_ASKPASS_REQUIRE=never must be set in {envs:?}"
            );
        }

        // Single-layer docker exec command (no inner sh -c)
        let sd_argv: Vec<String> = sd_connect.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(sd_argv.last().unwrap(), "docker exec -i -u 1000:1000 dev-box hc connect");
        assert!(!sd_argv.last().unwrap().contains("sh -c"));

        let sd_no_user = ssh_docker_entry("example.com", "alice", None, "dev-box", None);
        let sd_no_user_cmd = remote_command(&sd_no_user, &["run".into(), "a 'b' $HOME; id".into()]).unwrap();
        let sd_no_user_argv: Vec<String> = sd_no_user_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(!sd_no_user_argv.contains(&"-i".to_owned()));
        assert!(!sd_no_user_argv.contains(&"IdentitiesOnly=yes".to_owned()));
        assert_eq!(
            sd_no_user_argv.last().unwrap(),
            "docker exec -i dev-box hc run 'a '\\''b'\\'' $HOME; id'"
        );
    }

    #[test]
    fn dynamic_docker_env_scrubbing_is_case_insensitive() {
        assert!(is_docker_env_key(OsStr::new("DOCKER_HOST")));
        assert!(is_docker_env_key(OsStr::new("DOCKER_API_VERSION")));
        assert!(is_docker_env_key(OsStr::new("docker_context")));
        assert!(is_docker_env_key(OsStr::new("DoCkEr_CeRt_PaTh")));
        assert!(!is_docker_env_key(OsStr::new("DOCKER")));
        assert!(!is_docker_env_key(OsStr::new("PATH")));

        #[cfg(unix)]
        {
            // Spawn a real sh child via apply_ssh_env to verify inherited DOCKER_* vars are scrubbed
            // and SSH_ASKPASS is removed while SSH_ASKPASS_REQUIRE=never is present.
            let mut outer = Command::new("sh");
            outer.args(["-c", "true"]);
            // Verify Command env removals directly on a constructed ssh_docker command when
            // DOCKER_* exists in the process environment via a child test probe:
            // Avoid mutating process-wide env across parallel tests by spawning a helper sh
            // that prints env after apply_ssh_env when we inspect get_envs().
            // For deterministic verification of apply_ssh_env's env_remove calls on live env:
            let mut cmd = Command::new("sh");
            cmd.env("SSH_ASKPASS", "/bin/false")
                .env("DOCKER_HOST", "tcp://1.2.3.4:2375")
                .env("DOCKER_API_VERSION", "1.44")
                .env("docker_custom_lower", "x");
            // apply_ssh_env removes SSH_ASKPASS and sets SSH_ASKPASS_REQUIRE=never;
            // also check that for every inherited DOCKER_* var in std::env::vars_os(), it removes it.
            apply_ssh_env(&mut cmd, true);
            let envs: Vec<(String, Option<String>)> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned())))
                .collect();
            assert!(envs.iter().any(|(k, v)| k == "SSH_ASKPASS" && v.is_none()));
            assert!(envs.iter().any(|(k, v)| k == "SSH_ASKPASS_REQUIRE" && v.as_deref() == Some("never")));
            for (k, _) in std::env::vars_os() {
                if is_docker_env_key(&k) {
                    let ks = k.to_string_lossy().into_owned();
                    assert!(
                        envs.iter().any(|(ek, ev)| ek == &ks && ev.is_none()),
                        "inherited {ks} was not scrubbed"
                    );
                }
            }
        }
    }

    #[test]
    fn all_connection_publication_paths_bump_generation() {
        let _guard = RECONCILE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_reconcile_for_tests();
        let core = crate::hc::offline();
        let g0 = current_connection_generation();

        set_installed_connection(&core, ConnectedTarget::Local);
        let g1 = current_connection_generation();
        assert!(g1 > g0);

        set_installed_connection_atomic(&core, ConnectedTarget::Local);
        let g2 = current_connection_generation();
        assert!(g2 > g1);

        publish_connection_atomic(&core, ConnectedTarget::Local);
        let g3 = current_connection_generation();
        assert!(g3 > g2);

        let rev = wait_for_reconnect_revision();
        let out = try_publish_connection_for_revision_nonblocking(rev, &core, ConnectedTarget::Local, || {});
        assert_eq!(out, PublishOutcome::Published);
        let g4 = current_connection_generation();
        assert!(g4 > g3);

        let (cap_gen, cap_target, _) = current_installed_connection_with_generation();
        assert_eq!(cap_gen, g4);
        assert_eq!(cap_target, ConnectedTarget::Local);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_docker_exec_line_round_trips_special_chars_through_real_sh() {
        let args = vec![
            "exec".into(),
            "--".into(),
            "hello world".into(),
            "a'b\"c".into(),
            "$HOME".into(),
            "`id`".into(),
            "x; echo pwned".into(),
            "".into(),
        ];
        let line = ssh_docker_exec_line("dev-box", Some("1000:1000"), &args);
        // Replace leading `docker` with a shell function capturing exact argv
        let script = format!(
            "docker() {{ for a in \"$@\"; do printf '%s\\0' \"$a\"; done; }}\n{line}"
        );
        let out = Command::new("sh").args(["-c", &script]).output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let mut received: Vec<String> = out
            .stdout
            .split(|&b| b == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        // Trailing NUL produces a final empty element
        assert_eq!(received.pop(), Some(String::new()));
        let mut expected = vec![
            "exec".to_owned(),
            "-i".to_owned(),
            "-u".to_owned(),
            "1000:1000".to_owned(),
            "dev-box".to_owned(),
            "hc".to_owned(),
        ];
        expected.extend(args);
        assert_eq!(received, expected);
    }

    #[test]
    fn docker_args_and_command_pass_direct_argv_without_tty_or_shell() {
        let without_user = docker_entry("dev-box", None);
        assert_eq!(
            docker_args(&without_user, &[]).unwrap(),
            vec![OsString::from("exec"), "-i".into(), "dev-box".into(), "hc".into(), "connect".into()]
        );

        let with_user = docker_entry("dev-box", Some("1000:1000"));
        assert_eq!(
            docker_args(&with_user, &["--version".into()]).unwrap(),
            vec![OsString::from("exec"), "-i".into(), "-u".into(), "1000:1000".into(), "dev-box".into(), "hc".into(), "--version".into()]
        );

        let special_args = vec![
            "run".into(),
            "--".into(),
            "sh".into(),
            "-c".into(),
            "echo 'hello world' && $HOME; `id`".into(),
        ];
        let cmd = docker_remote_command(&with_user, &special_args).unwrap();
        assert_eq!(cmd.get_program(), "docker");
        let argv: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            argv,
            vec![
                "exec",
                "-i",
                "-u",
                "1000:1000",
                "dev-box",
                "hc",
                "run",
                "--",
                "sh",
                "-c",
                "echo 'hello world' && $HOME; `id`",
            ]
        );
        assert!(!argv.contains(&"-t".to_owned()));

        let routed = remote_command(&without_user, &["update".into(), "--json".into()]).unwrap();
        assert_eq!(routed.get_program(), "docker");
        let routed_argv: Vec<String> = routed.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(routed_argv, vec!["exec", "-i", "dev-box", "hc", "update", "--json"]);
    }

    #[test]
    fn docker_validation_rejects_bad_targets_before_spawning() {
        assert!(docker_args(&docker_entry("-bad", None), &[]).is_err());
        assert!(docker_args(&docker_entry("bad container", None), &[]).is_err());
        assert!(docker_args(&docker_entry("dev", Some("   ")), &[]).is_err());
        assert!(docker_args(&docker_entry("dev", Some("-root")), &[]).is_err());
        assert!(docker_args(&docker_entry("dev", Some("a:b:c")), &[]).is_err());
        assert!(test_connection(&docker_entry("bad;rm", None)).is_err());
    }

    #[test]
    fn docker_ps_command_runs_host_docker_directly_without_wsl() {
        let cmd = docker_ps_command();
        assert_eq!(cmd.get_program(), "docker");
        let argv: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(argv, vec!["ps", "--format", "{{json .}}"]);
    }

    #[test]
    fn parse_docker_ps_ndjson_handles_primary_names_and_empty_lines() {
        let ndjson = r#"
{"ID":"abc123def456","Names":"/dev-box,alias1","Image":"ubuntu:24.04","Status":"Up 2 hours"}

{"ID":"fedcba654321","Names":"agent-env","Image":"ghcr.io/herdr/dev:latest","Status":"Up 5 minutes"}
"#;
        let parsed = parse_docker_ps_ndjson(ndjson).unwrap();
        assert_eq!(
            parsed,
            vec![
                DockerContainer {
                    id: "abc123def456".into(),
                    name: "dev-box".into(),
                    image: "ubuntu:24.04".into(),
                    status: "Up 2 hours".into(),
                },
                DockerContainer {
                    id: "fedcba654321".into(),
                    name: "agent-env".into(),
                    image: "ghcr.io/herdr/dev:latest".into(),
                    status: "Up 5 minutes".into(),
                },
            ]
        );
        assert!(parse_docker_ps_ndjson("   \n\n").unwrap().is_empty());
        assert!(parse_docker_ps_ndjson("{not-json}").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn discovery_coordinator_cancels_queued_starting_running_and_reclaims_owners() {
        let coord = Arc::new(DiscoveryCoordinator::new(2));

        // Unknown / retired / u64::MAX rejected without creating map entries
        assert_eq!(coord.owner_count(), 0);
        let err = coord
            .run_contained(999, 1, true, Command::new("true"), Duration::from_secs(1), "test")
            .err()
            .unwrap();
        assert_eq!(err, DISCOVERY_CANCELLED);
        assert_eq!(coord.owner_count(), 0);

        let retired = coord.new_retired_owner();
        assert_eq!(coord.owner_count(), 0);
        assert!(!coord.is_valid(retired, 0));

        let owner_a = coord.new_owner();
        let owner_b = coord.new_owner();
        assert_eq!(coord.owner_count(), 2);

        // seq == u64::MAX rejected
        assert_eq!(
            coord
                .run_contained(owner_a, u64::MAX, true, Command::new("true"), Duration::from_secs(1), "test")
                .err()
                .unwrap(),
            DISCOVERY_CANCELLED
        );

        // Occupy both permits with owner_a (seq 1) and owner_b (seq 1)
        let c1 = coord.clone();
        let t1 = std::thread::spawn(move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 10"]);
            c1.run_contained(owner_a, 1, true, cmd, Duration::from_secs(5), "sleep")
        });
        let c2 = coord.clone();
        let t2 = std::thread::spawn(move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 0.25; echo ok-b"]);
            c2.run_contained(owner_b, 1, true, cmd, Duration::from_secs(5), "sleep")
        });

        // Wait until both permits are occupied
        let start = Instant::now();
        while coord.active_permits() < 2 && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(coord.active_permits(), 2);

        // Queue a 3rd request on owner_a (seq 2) — it must block waiting for a permit
        let c3 = coord.clone();
        let t3 = std::thread::spawn(move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo should-not-run"]);
            c3.run_contained(owner_a, 2, true, cmd, Duration::from_secs(5), "queued")
        });
        std::thread::sleep(Duration::from_millis(30));

        // Cancel ONLY owner_a (up to seq 2): both running t1 and queued t3 abort immediately,
        // while independent owner_b (t2) finishes normally!
        coord.cancel(owner_a, Some(2));
        assert_eq!(t1.join().unwrap().err().unwrap(), DISCOVERY_CANCELLED);
        assert_eq!(t3.join().unwrap().err().unwrap(), DISCOVERY_CANCELLED);
        let res_b = t2.join().unwrap().unwrap();
        assert!(res_b.success);
        assert_eq!(res_b.stdout.trim(), "ok-b");

        // Test cancellation between permit acquisition and spawn (race-safe)
        let barrier = Arc::new(Barrier::new(2));
        let b_worker = barrier.clone();
        let c_race = coord.clone();
        let t_race = std::thread::spawn(move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo raced"]);
            c_race.run_contained_with_hook(
                owner_a,
                3,
                true,
                cmd,
                Duration::from_secs(5),
                "race",
                Some(&move || {
                    b_worker.wait();
                    // Wait for cancel to arrive before spawn proceeds
                    std::thread::sleep(Duration::from_millis(40));
                }),
            )
        });
        barrier.wait();
        coord.cancel(owner_a, Some(3));
        assert_eq!(t_race.join().unwrap().err().unwrap(), DISCOVERY_CANCELLED);

        // Retire both owners -> deterministically reclaimed, no leak, no resurrection
        coord.cancel(owner_a, None);
        coord.cancel(owner_b, None);
        assert_eq!(coord.owner_count(), 0);
        assert_eq!(coord.active_permits(), 0);
        assert_eq!(
            coord
                .run_contained(owner_a, 100, true, Command::new("true"), Duration::from_secs(1), "late")
                .err()
                .unwrap(),
            DISCOVERY_CANCELLED
        );
        assert_eq!(coord.owner_count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn discovery_coordinator_reclaims_retired_owner_after_in_flight_drains_and_does_not_block_non_discovery() {
        let coord = Arc::new(DiscoveryCoordinator::new(2));
        let owner = coord.new_owner();
        let c1 = coord.clone();
        let t1 = std::thread::spawn(move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 10"]);
            c1.run_contained(owner, 1, true, cmd, Duration::from_secs(5), "s1")
        });
        let c2 = coord.clone();
        let t2 = std::thread::spawn(move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 10"]);
            c2.run_contained(owner, 2, true, cmd, Duration::from_secs(5), "s2")
        });
        let start = Instant::now();
        while coord.active_permits() < 2 && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Non-discovery command (run_command_with_timeout) runs immediately without waiting on discovery permits
        let mut non_disc = Command::new("sh");
        non_disc.args(["-c", "echo fast"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let fast = run_command_with_timeout(non_disc, Duration::from_secs(1), "non-discovery").unwrap();
        assert_eq!(fast.stdout.trim(), "fast");

        // External destruction retires owner while requests are running -> drains & reclaims to 0
        coord.cancel(owner, None);
        assert_eq!(t1.join().unwrap().err().unwrap(), DISCOVERY_CANCELLED);
        assert_eq!(t2.join().unwrap().err().unwrap(), DISCOVERY_CANCELLED);
        assert_eq!(coord.owner_count(), 0);
        assert_eq!(coord.active_permits(), 0);
    }

    #[test]
    fn windows_suspended_assign_resume_ordering_and_rollback() {
        let steps = std::cell::RefCell::new(Vec::new());
        let res = run_suspended_assign_resume(
            || {
                steps.borrow_mut().push("create_job");
                Ok::<_, &str>("job")
            },
            || {
                steps.borrow_mut().push("spawn_suspended");
                Ok("child")
            },
            |_, _| {
                steps.borrow_mut().push("assign_to_job");
                Ok(())
            },
            |_| {
                steps.borrow_mut().push("resume_thread");
                Ok(())
            },
            |_, _| steps.borrow_mut().push("abort_cleanup"),
        );
        assert_eq!(res, Ok(("child", "job")));
        assert_eq!(
            *steps.borrow(),
            vec!["create_job", "spawn_suspended", "assign_to_job", "resume_thread"]
        );

        let fail_steps = std::cell::RefCell::new(Vec::new());
        let err = run_suspended_assign_resume(
            || {
                fail_steps.borrow_mut().push("create_job");
                Ok::<_, &str>("job")
            },
            || {
                fail_steps.borrow_mut().push("spawn_suspended");
                Ok("child")
            },
            |_, _| {
                fail_steps.borrow_mut().push("assign_to_job");
                Err("assign failed")
            },
            |_| {
                fail_steps.borrow_mut().push("resume_thread");
                Ok(())
            },
            |_, _| fail_steps.borrow_mut().push("abort_cleanup"),
        );
        assert_eq!(err, Err("assign failed"));
        assert_eq!(
            *fail_steps.borrow(),
            vec!["create_job", "spawn_suspended", "assign_to_job", "abort_cleanup"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn containment_kills_in_group_descendants_and_documents_setsid_boundary() {
        let root = crate::test_tmp().join(format!("herdr-pgid-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let pid_file = root.join("desc.pid");
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let (mut child, handle) = spawn_contained(cmd).unwrap();
        let start = Instant::now();
        while !pid_file.exists() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let desc_pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(unsafe { libc::kill(desc_pid, 0) }, 0, "descendant should be alive");

        handle.terminate();
        let _ = child.wait();
        // Wait briefly for kernel to reap killed in-group descendant
        let deadline = Instant::now() + Duration::from_secs(2);
        while unsafe { libc::kill(desc_pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_ne!(
            unsafe { libc::kill(desc_pid, 0) },
            0,
            "in-group descendant must be terminated by kill(-pgid, SIGKILL)"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn containment_terminates_pipe_holding_descendant_after_parent_exits() {
        let coord = DiscoveryCoordinator::new(2);
        let owner = coord.new_owner();
        let root = crate::test_tmp().join(format!("herdr-pipe-desc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let pid_file = root.join("desc.pid");

        // Parent forks same-group child inheriting stdout and exits 0 immediately.
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}'; exit 0", pid_file.display()),
        ]);

        let start = Instant::now();
        let err = coord
            .run_contained(owner, 1, false, cmd, Duration::from_millis(120), "ssh -G")
            .err()
            .unwrap();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(start.elapsed() < Duration::from_secs(2));

        let desc_pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while unsafe { libc::kill(desc_pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_ne!(
            unsafe { libc::kill(desc_pid, 0) },
            0,
            "pipe-holding descendant must be terminated after parent exited"
        );
        coord.cancel(owner, None);
        assert_eq!(coord.owner_count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_config_equivalence_fails_closed_when_output_exceeds_capture_limit() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD_ENV: &str = "HERDR_TEST_SSH_G_OVERFLOW";
        let root = crate::test_tmp().join(format!("herdr-sshg-overflow-{}", std::process::id()));
        if std::env::var_os(CHILD_ENV).is_none() {
            let _ = std::fs::remove_dir_all(&root);
            let fake_bin = root.join("bin");
            std::fs::create_dir_all(&fake_bin).unwrap();
            let fake_ssh = fake_bin.join("ssh");
            // Emits > 1 MiB of identical records, THEN a differing directive AFTER the 1 MiB mark!
            std::fs::write(
                &fake_ssh,
                r#"#!/bin/sh
last=""
for a in "$@"; do last="$a"; done
case "$last" in
  *@*) echo "host 10.0.0.5" ;;
  *) echo "host bigalias" ;;
esac
echo "user alice"
echo "hostname 10.0.0.5"
echo "port 22"
# Emit > 1 MiB of identical padding lines (each 64 bytes -> 17000 lines > 1.08 MiB)
awk 'BEGIN { for (i = 0; i < 17000; i++) printf "sendenv PAD_%052d\n", i }'
# Differing directive AFTER 1 MiB capture boundary!
case "$last" in
  *@*) echo "knownhostscommand /bin/false" ;;
  *) echo "knownhostscommand /bin/true" ;;
esac
"#,
            )
            .unwrap();
            std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
            let orig_path = std::env::var("PATH").unwrap_or_default();
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "remote::tests::ssh_config_equivalence_fails_closed_when_output_exceeds_capture_limit",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .env("PATH", format!("{}:{orig_path}", fake_bin.display()))
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(&root);
            assert!(
                out.status.success(),
                "overflow child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let owner = new_discovery_owner();
        let res = check_ssh_config_equivalence(
            "bigalias",
            &SshSpec {
                host: "10.0.0.5".into(),
                port: 22,
                user: "alice".into(),
                key: None,
            },
            owner,
            1,
        )
        .unwrap();
        assert!(!res.equivalent, "truncated >1 MiB ssh -G output must fail closed: {res:?}");
        assert!(res.diffs.contains(&"output_truncated".to_owned()), "diffs: {:?}", res.diffs);
        retire_discovery_owner(owner);
    }

    #[cfg(unix)]
    #[test]
    fn discovery_tagged_test_connection_terminates_child_on_cancel_and_enforces_cap() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD_ENV: &str = "HERDR_TEST_DISCOVERY_TEST_CONN";
        let root = crate::test_tmp().join(format!("herdr-disc-testconn-{}", std::process::id()));
        if std::env::var_os(CHILD_ENV).is_none() {
            let _ = std::fs::remove_dir_all(&root);
            let fake_bin = root.join("bin");
            std::fs::create_dir_all(&fake_bin).unwrap();
            let fake_ssh = fake_bin.join("ssh");
            let active_dir = root.join("active");
            std::fs::create_dir_all(&active_dir).unwrap();
            std::fs::write(
                &fake_ssh,
                format!(
                    r#"#!/bin/sh
PIDFILE="{active}/$$.pid"
echo $$ > "$PIDFILE"
trap 'rm -f "$PIDFILE"' EXIT
sleep 15
echo "hc 0.1.99"
"#,
                    active = active_dir.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
            let orig_path = std::env::var("PATH").unwrap_or_default();
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "remote::tests::discovery_tagged_test_connection_terminates_child_on_cancel_and_enforces_cap",
                    "--nocapture",
                ])
                .env(CHILD_ENV, active_dir.to_string_lossy().as_ref())
                .env("PATH", format!("{}:{orig_path}", fake_bin.display()))
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(&root);
            assert!(
                out.status.success(),
                "child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let active_dir = PathBuf::from(std::env::var(CHILD_ENV).unwrap());
        let owner = new_discovery_owner();
        let entry = ssh_docker_entry("10.0.0.5", "alice", None, "dev-box", None);

        // Start 3 concurrent discovery-tagged testConnection probes: cap is 2!
        let handles: Vec<_> = (1..=3u64)
            .map(|seq| {
                let e = entry.clone();
                std::thread::spawn(move || {
                    test_connection_for_discovery(&e, Duration::from_secs(10), owner, seq)
                })
            })
            .collect();

        // Wait until 2 fake ssh children are running, then verify a 3rd NEVER spawns concurrently
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut pids = Vec::new();
        while Instant::now() < deadline {
            pids = std::fs::read_dir(&active_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|s| s.trim().parse::<i32>().ok())
                .collect();
            if pids.len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(60));
        let count_after_wait = std::fs::read_dir(&active_dir).unwrap().count();
        assert_eq!(count_after_wait, 2, "global discovery cap of 2 must prevent 3rd ssh from spawning");

        // Cancel owner -> kills running ssh children AND aborts queued 3rd probe immediately
        retire_discovery_owner(owner);
        for h in handles {
            assert_eq!(h.join().unwrap().err().as_deref(), Some(DISCOVERY_CANCELLED));
        }
        for pid in pids {
            let d = Instant::now() + Duration::from_secs(2);
            while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < d {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "cancelled test_connection ssh pid {pid} must be terminated");
        }
    }

    #[test]
    fn compare_ssh_g_records_preserves_order_and_fails_closed_on_interleaved_and_extra_identities() {
        let keyless = SshSpec {
            host: "10.0.0.5".into(),
            port: 22,
            user: "alice".into(),
            key: None,
        };
        let a_ok = vec![
            ("host".into(), "dev".into()),
            ("user".into(), "alice".into()),
            ("hostname".into(), "10.0.0.5".into()),
            ("sendenv".into(), "LANG".into()),
            ("setenv".into(), "FOO=1".into()),
            ("sendenv".into(), "LC_*".into()),
        ];
        let l_ok = vec![
            ("host".into(), "10.0.0.5".into()),
            ("user".into(), "alice".into()),
            ("hostname".into(), "10.0.0.5".into()),
            ("sendenv".into(), "LANG".into()),
            ("setenv".into(), "FOO=1".into()),
            ("sendenv".into(), "LC_*".into()),
        ];
        assert!(compare_ssh_g_records("dev", &keyless, &a_ok, &l_ok).equivalent);

        // Reordered interleaved sendenv/setenv fails closed
        let l_reordered = vec![
            ("host".into(), "10.0.0.5".into()),
            ("user".into(), "alice".into()),
            ("hostname".into(), "10.0.0.5".into()),
            ("sendenv".into(), "LC_*".into()),
            ("setenv".into(), "FOO=1".into()),
            ("sendenv".into(), "LANG".into()),
        ];
        let res = compare_ssh_g_records("dev", &keyless, &a_ok, &l_reordered);
        assert!(!res.equivalent);
        assert!(res.diffs.contains(&"sendenv".to_owned()));

        // Keyless rejects identitiesonly diff
        let a_io = vec![("host".into(), "dev".into()), ("identitiesonly".into(), "no".into())];
        let l_io = vec![("host".into(), "10.0.0.5".into()), ("identitiesonly".into(), "yes".into())];
        assert!(!compare_ssh_g_records("dev", &keyless, &a_io, &l_io).equivalent);

        // Single-key allows configured key + defaults narrowing to [key] or [key, ...defaults]
        let single_key = SshSpec {
            host: "10.0.0.5".into(),
            port: 22,
            user: "alice".into(),
            key: Some("~/.ssh/id_custom".into()),
        };
        let a_sk = vec![
            ("host".into(), "dev".into()),
            ("identitiesonly".into(), "no".into()),
            ("identityfile".into(), "~/.ssh/id_custom".into()),
            ("identityfile".into(), "~/.ssh/id_rsa".into()),
            ("identityfile".into(), "~/.ssh/id_ed25519".into()),
        ];
        let l_sk_narrow = vec![
            ("host".into(), "10.0.0.5".into()),
            ("identitiesonly".into(), "yes".into()),
            ("identityfile".into(), expand_tilde("~/.ssh/id_custom")),
        ];
        assert!(compare_ssh_g_records("dev", &single_key, &a_sk, &l_sk_narrow).equivalent);

        // Extra literal identityfile fails closed immediately
        let l_sk_extra = vec![
            ("host".into(), "10.0.0.5".into()),
            ("identitiesonly".into(), "yes".into()),
            ("identityfile".into(), expand_tilde("~/.ssh/id_custom")),
            ("identityfile".into(), "/etc/ssh/extra_literal_key".into()),
        ];
        let extra_res = compare_ssh_g_records("dev", &single_key, &a_sk, &l_sk_extra);
        assert!(!extra_res.equivalent);
        assert!(extra_res.diffs.contains(&"identityfile".to_owned()));

        // Extra/differing certificatefile fails closed immediately
        let a_cert = vec![
            ("host".into(), "dev".into()),
            ("certificatefile".into(), "/tmp/a-cert.pub".into()),
        ];
        let l_cert = vec![
            ("host".into(), "10.0.0.5".into()),
            ("certificatefile".into(), "/tmp/b-cert.pub".into()),
        ];
        let cert_res = compare_ssh_g_records("dev", &single_key, &a_cert, &l_cert);
        assert!(!cert_res.equivalent);
        assert!(cert_res.diffs.contains(&"certificatefile".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn real_openssh_ssh_g_equivalence_tests() {
        if which_program("ssh").is_none() {
            return;
        }
        let root = crate::test_tmp().join(format!("herdr-sshg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let key_path = root.join("id_custom");
        let extra_key_path = root.join("id_literal_extra");
        let cert_path = root.join("id_custom-cert.pub");
        std::fs::write(&key_path, "dummy").unwrap();
        std::fs::write(&extra_key_path, "dummy").unwrap();
        std::fs::write(&cert_path, "dummy").unwrap();

        let cfg = root.join("ssh_config");
        std::fs::write(
            &cfg,
            format!(
                r#"
Host dev-keyless
    HostName 10.20.30.40
    User alice
    Port 2222

Host dev-key
    HostName 10.20.30.41
    User bob
    Port 2200
    IdentityFile {key}

Host dev-literal-extra-key
    HostName 10.20.30.42
    User carol
    IdentityFile {key}

Host 10.20.30.42
    IdentityFile {extra}

Host dev-cert
    HostName 10.20.30.43
    User dave
    IdentityFile {key}
    CertificateFile {cert}

Host dev-khc
    HostName 10.20.30.44
    User eve
    KnownHostsCommand /bin/true

Host dev-auth
    HostName 10.20.30.45
    User frank
    PreferredAuthentications publickey
"#,
                key = key_path.display(),
                extra = extra_key_path.display(),
                cert = cert_path.display(),
            ),
        )
        .unwrap();

        let owner = new_discovery_owner();

        // 1. Distinct alias vs HostName (keyless) -> equivalent
        let r1 = check_ssh_config_equivalence_with_config(
            "dev-keyless",
            &SshSpec {
                host: "10.20.30.40".into(),
                port: 2222,
                user: "alice".into(),
                key: None,
            },
            owner,
            1,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(r1.equivalent, "expected keyless equivalent, got: {r1:?}");

        // 2. Distinct alias vs HostName (single-key) -> equivalent
        let r2 = check_ssh_config_equivalence_with_config(
            "dev-key",
            &SshSpec {
                host: "10.20.30.41".into(),
                port: 2200,
                user: "bob".into(),
                key: Some(key_path.to_string_lossy().into_owned()),
            },
            owner,
            2,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(r2.equivalent, "expected single-key equivalent, got: {r2:?}");

        // 3. Literal-host adds extra IdentityFile -> fails closed
        let r3 = check_ssh_config_equivalence_with_config(
            "dev-literal-extra-key",
            &SshSpec {
                host: "10.20.30.42".into(),
                port: 22,
                user: "carol".into(),
                key: Some(key_path.to_string_lossy().into_owned()),
            },
            owner,
            3,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(!r3.equivalent, "expected extra literal IdentityFile to fail closed");
        assert!(r3.diffs.contains(&"identityfile".to_owned()), "diffs: {:?}", r3.diffs);

        // 4. Alias has CertificateFile -> fails closed
        let r4 = check_ssh_config_equivalence_with_config(
            "dev-cert",
            &SshSpec {
                host: "10.20.30.43".into(),
                port: 22,
                user: "dave".into(),
                key: Some(key_path.to_string_lossy().into_owned()),
            },
            owner,
            4,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(!r4.equivalent, "expected CertificateFile mismatch to fail closed");

        // 5. KnownHostsCommand difference -> fails closed
        let r5 = check_ssh_config_equivalence_with_config(
            "dev-khc",
            &SshSpec {
                host: "10.20.30.44".into(),
                port: 22,
                user: "eve".into(),
                key: None,
            },
            owner,
            5,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(!r5.equivalent);
        assert!(
            r5.diffs.iter().any(|d| d.contains("knownhostscommand")),
            "diffs: {:?}",
            r5.diffs
        );

        // 6. Auth preference difference -> fails closed
        let r6 = check_ssh_config_equivalence_with_config(
            "dev-auth",
            &SshSpec {
                host: "10.20.30.45".into(),
                port: 22,
                user: "frank".into(),
                key: None,
            },
            owner,
            6,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(!r6.equivalent);
        assert!(
            r6.diffs.iter().any(|d| d.contains("preferredauthentications")),
            "diffs: {:?}",
            r6.diffs
        );

        // 7. Cancelled owner returns DISCOVERY_CANCELLED immediately
        cancel_discovery(owner, Some(10));
        let r7 = check_ssh_config_equivalence_with_config(
            "dev-keyless",
            &SshSpec {
                host: "10.20.30.40".into(),
                port: 2222,
                user: "alice".into(),
                key: None,
            },
            owner,
            10,
            Some(&cfg),
            SSH_EQUIVALENCE_TIMEOUT,
        );
        assert_eq!(r7.err().as_deref(), Some(DISCOVERY_CANCELLED));

        // 8. Real OpenSSH RevokedHostKeys and interleaved SendEnv/SetEnv differences fail closed
        let cfg2 = root.join("ssh_config_extra");
        let revoked_file = root.join("revoked_keys");
        std::fs::write(&revoked_file, "").unwrap();
        std::fs::write(
            &cfg2,
            format!(
                r#"
Host dev-revoked
    HostName 10.20.30.46
    User grace
    RevokedHostKeys {revoked}

Host dev-env
    HostName 10.20.30.47
    User heidi
    SendEnv FOO
    SetEnv BAR=1
    SendEnv BAZ
"#,
                revoked = revoked_file.display(),
            ),
        )
        .unwrap();
        let r8 = check_ssh_config_equivalence_with_config(
            "dev-revoked",
            &SshSpec { host: "10.20.30.46".into(), port: 22, user: "grace".into(), key: None },
            owner,
            11,
            Some(&cfg2),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(!r8.equivalent);
        assert!(r8.diffs.iter().any(|d| d.contains("revokedhostkeys")), "diffs: {:?}", r8.diffs);

        let r9 = check_ssh_config_equivalence_with_config(
            "dev-env",
            &SshSpec { host: "10.20.30.47".into(), port: 22, user: "heidi".into(), key: None },
            owner,
            12,
            Some(&cfg2),
            SSH_EQUIVALENCE_TIMEOUT,
        )
        .unwrap();
        assert!(!r9.equivalent);
        assert!(
            r9.diffs.iter().any(|d| d.contains("sendenv") || d.contains("setenv")),
            "diffs: {:?}",
            r9.diffs
        );

        retire_discovery_owner(owner);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn e2e_ssh_docker_handshake_reconnect_scrubbing_and_isolation() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD_ENV: &str = "HERDR_TEST_SSH_DOCKER_E2E";
        let root = crate::test_tmp().join(format!("herdr-sd-e2e-{}", std::process::id()));

        if std::env::var_os(CHILD_ENV).is_none() {
            let _ = std::fs::remove_dir_all(&root);
            let fake_bin = root.join("bin");
            std::fs::create_dir_all(&fake_bin).unwrap();
            let log_file = root.join("ssh_calls.log");
            let id_counter = root.join("core_id.seq");
            std::fs::write(&id_counter, "0").unwrap();

            // Fake `ssh`: verifies uniform isolation flags (-T, ControlMaster=no, ControlPath=none),
            // verifies NO inherited DOCKER_* vars and NO SSH_ASKPASS leaked (and SSH_ASKPASS_REQUIRE=never),
            // logs every invocation, then executes the remote command via real `/bin/sh -c` with fake `docker` on PATH.
            let fake_ssh = fake_bin.join("ssh");
            std::fs::write(
                &fake_ssh,
                format!(
                    r#"#!/bin/sh
set -eu
LOG="{log}"
# Assert askpass disabled and zero DOCKER_* variables leaked
if [ -n "${{SSH_ASKPASS:-}}" ]; then
  echo "SSH_ASKPASS leaked!" >&2; exit 91
fi
if [ "${{SSH_ASKPASS_REQUIRE:-}}" != "never" ]; then
  echo "SSH_ASKPASS_REQUIRE not never!" >&2; exit 92
fi
if env | grep -i '^docker_' >/dev/null 2>&1; then
  echo "DOCKER_* variable leaked: $(env | grep -i '^docker_')" >&2; exit 93
fi
# Assert uniform isolation flags
has_t=0; has_cm=0; has_cp=0
for a in "$@"; do
  case "$a" in
    -T) has_t=1 ;;
    ControlMaster=no) has_cm=1 ;;
    ControlPath=none) has_cp=1 ;;
  esac
done
if [ "$has_t" -ne 1 ] || [ "$has_cm" -ne 1 ] || [ "$has_cp" -ne 1 ]; then
  echo "missing isolation flags: $*" >&2; exit 94
fi
printf 'SSH_CALL:%s\n' "$*" >> "$LOG"
# Extract remote command (last arg after -- user@host)
remote_cmd=""
for a in "$@"; do remote_cmd="$a"; done
exec /bin/sh -c "$remote_cmd"
"#,
                    log = log_file.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

            // Fake `docker`: handles `ps --format {{json .}}` and `exec -i [-u <u}] <container> hc ...`
            let fake_docker = fake_bin.join("docker");
            std::fs::write(
                &fake_docker,
                format!(
                    r#"#!/bin/sh
set -eu
SEQ_FILE="{seq}"
if [ "${{1:-}}" = "ps" ]; then
  printf '{{"ID":"c111","Names":"/dev-box","Image":"ubuntu:24.04","Status":"Up 2 hours"}}\n'
  exit 0
fi
if [ "${{1:-}}" = "exec" ]; then
  shift
  [ "${{1:-}}" = "-i" ] && shift
  if [ "${{1:-}}" = "-u" ]; then shift 2; fi
  container="$1"; shift
  bin="$1"; shift
  if [ "$bin" != "hc" ]; then
    echo "expected hc, got $bin" >&2; exit 95
  fi
  if [ "${{1:-}}" = "--version" ]; then
    echo "hc 0.1.99"
    exit 0
  fi
  if [ "${{1:-}}" = "connect" ]; then
    # Read hello line and reply with a fresh core.id on every connect (simulating container restart!)
    IFS= read -r _hello_line
    n=$(cat "$SEQ_FILE")
    n=$((n + 1))
    printf '%s' "$n" > "$SEQ_FILE"
    printf '{{"jsonrpc":"2.0","id":0,"result":{{"generation":{gen},"version":"0.1.99","methods":{methods},"core":{{"id":"core-restart-%s","version":"0.1.99"}}}}}}\n' "$n"
    # Keep framed connection open briefly until stdin closes
    cat >/dev/null
    exit 0
  fi
  if [ "${{1:-}}" = "update" ]; then
    printf '{{"updated":true,"container":"%s","args":"%s"}}\n' "$container" "$*"
    exit 0
  fi
  # Ad-hoc argv echo (pipe-separated)
  for a in "$@"; do printf '%s|' "$a"; done
  exit 0
fi
echo "unexpected docker args: $*" >&2; exit 96
"#,
                    seq = id_counter.display(),
                    gen = crate::hc::GENERATION,
                    methods = serde_json::to_string(crate::hc::USES).unwrap(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&fake_docker, std::fs::Permissions::from_mode(0o755)).unwrap();

            let orig_path = std::env::var("PATH").unwrap_or_default();
            let new_path = format!("{}:{orig_path}", fake_bin.display());
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "remote::tests::e2e_ssh_docker_handshake_reconnect_scrubbing_and_isolation",
                    "--nocapture",
                ])
                .env(CHILD_ENV, root.to_string_lossy().as_ref())
                .env("PATH", new_path)
                .env("SSH_ASKPASS", "/bin/false")
                .env("DOCKER_HOST", "tcp://192.0.2.1:2375")
                .env("DOCKER_API_VERSION", "1.44")
                .env("docker_lower_custom", "must-scrub")
                .env("DoCkEr_MiXeD", "must-scrub")
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(&root);
            assert!(
                out.status.success(),
                "E2E child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        // Running inside isolated child with fake ssh/docker on PATH and dirty DOCKER_*/SSH_ASKPASS env!
        let sd = RemoteEntry::SshDocker {
            name: "prod/dev-box".into(),
            host: "10.0.0.5".into(),
            port: 2222,
            user: "alice".into(),
            key: None,
            container: "dev-box".into(),
            container_user: Some("1000:1000".into()),
        };

        // 1. Probe (test_connection)
        let ver = test_connection(&sd).unwrap();
        assert_eq!(ver, "hc 0.1.99");

        // 2. Discovery list_ssh_docker_containers
        let owner = new_discovery_owner();
        let containers = list_ssh_docker_containers(
            &SshSpec { host: "10.0.0.5".into(), port: 2222, user: "alice".into(), key: None },
            owner,
            1,
        )
        .unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].name, "dev-box");
        retire_discovery_owner(owner);

        // 3. Handshake + container restart reconnect with DIFFERENT core.id (no core.id drift lock!)
        let core1 = connect_remote(&sd).unwrap_or_else(|e| panic!("connect1 failed: {}", match e {
            crate::setup::Need::Connect(m) => m,
            crate::setup::Need::Fix(m) => format!("Fix({m:?})"),
            crate::setup::Need::Install => "Install".into(),
        }));
        let id1 = core1.hello.pointer("/core/id").and_then(|v| v.as_str()).unwrap().to_owned();
        kill_and_reap_core(&core1);

        let core2 = connect_remote(&sd).unwrap_or_else(|e| panic!("connect2 failed: {}", match e {
            crate::setup::Need::Connect(m) => m,
            crate::setup::Need::Fix(m) => format!("Fix({m:?})"),
            crate::setup::Need::Install => "Install".into(),
        }));
        let id2 = core2.hello.pointer("/core/id").and_then(|v| v.as_str()).unwrap().to_owned();
        assert_ne!(id1, id2, "simulated container restart must yield a new core.id and reconnect cleanly");
        kill_and_reap_core(&core2);

        // 4. Ad-hoc hc update --json + special-char argv routing
        let upd_out = remote_command(&sd, &["update".into(), "--json".into()])
            .unwrap()
            .output()
            .unwrap();
        assert!(upd_out.status.success(), "stderr: {}", String::from_utf8_lossy(&upd_out.stderr));
        assert!(String::from_utf8_lossy(&upd_out.stdout).contains("\"updated\":true"));

        let special_out = remote_command(
            &sd,
            &["label".into(), "t1".into(), "note=a 'b' $HOME; id".into()],
        )
        .unwrap()
        .output()
        .unwrap();
        assert!(special_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&special_out.stdout),
            "label|t1|note=a 'b' $HOME; id|"
        );
    }

    #[test]
    fn reconcile_b_failed_refresh_never_bypassed_or_overwritten_by_a() {
        let _guard = RECONCILE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_reconcile_for_tests();
        let core_a = crate::hc::offline();
        let core_b = crate::hc::offline();
        set_installed_connection(&core_a, ConnectedTarget::Local);

        // Mutation A (rev 1) succeeds refresh & triggers reconnect
        let (rev_a, _) = mutate_remote_settings_with_spawner(true, true, || Ok(()), |_| {}).unwrap();
        assert_eq!(rev_a, 1);
        run_reconcile_refresh_with(
            rev_a,
            || Ok(ConnectionChoices::default()),
            || Ok(()),
        );
        assert_eq!(current_reconcile_snapshot().status, "reconnecting");
        assert_eq!(wait_for_reconnect_revision(), rev_a);

        // Mutation B (rev 2) commits, then its refresh FAILS
        let (rev_b, _) = mutate_remote_settings_with_spawner(true, true, || Ok(()), |_| {}).unwrap();
        assert_eq!(rev_b, 2);
        run_reconcile_refresh_with(rev_b, || Err("settings.json unreadable".into()), || Ok(()));
        let snap = current_reconcile_snapshot();
        assert_eq!(snap.revision, rev_b);
        assert_eq!(snap.status, "refresh_failed");

        // A completing its connection MUST be Superseded (never overwriting B's RefreshFailed with Done)
        assert_eq!(
            try_publish_connection_for_revision_nonblocking(rev_a, &core_b, ConnectedTarget::Local, || {}),
            PublishOutcome::Superseded
        );
        // Even a publish attempt claiming rev_b MUST be rejected while RefreshFailed
        assert_eq!(
            try_publish_connection_for_revision_nonblocking(rev_b, &core_b, ConnectedTarget::Local, || {}),
            PublishOutcome::Superseded
        );
        assert_eq!(current_reconcile_snapshot().status, "refresh_failed");

        // A reconnect loop waiting for eligibility MUST stay blocked while B is in RefreshFailed
        let woke = Arc::new(AtomicBool::new(false));
        let woke_bg = woke.clone();
        let waiter = std::thread::spawn(move || {
            let r = wait_for_reconnect_revision();
            woke_bg.store(true, Ordering::Release);
            r
        });
        std::thread::sleep(Duration::from_millis(40));
        assert!(!woke.load(Ordering::Acquire), "RefreshFailed must keep reconnect gate closed");

        // Retry rev_b -> refresh succeeds -> waiter wakes with rev_b -> publish reaches Done
        let retry = reconcile_retry_with(
            rev_b,
            |r| run_reconcile_refresh_with(r, || Ok(ConnectionChoices::default()), || Ok(())),
            || Ok(()),
        );
        assert_eq!(retry.outcome, "started");
        assert_eq!(waiter.join().unwrap(), rev_b);
        assert_eq!(
            try_publish_connection_for_revision_nonblocking(rev_b, &core_b, ConnectedTarget::Local, || {}),
            PublishOutcome::Published
        );
        assert_eq!(current_reconcile_snapshot().status, "done");

        // After Done, a later core loss / container restart MUST remain eligible for automatic reconnect!
        assert_eq!(wait_for_reconnect_revision(), rev_b);
    }

    #[test]
    fn reconcile_no_reconnect_done_remains_eligible_for_later_core_loss() {
        let _guard = RECONCILE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_reconcile_for_tests();
        let core = crate::hc::offline();
        set_installed_connection(&core, ConnectedTarget::Local);

        // Inactive delete when already synced (live == Local, desired == Local, affects_active == false)
        let triggered = Arc::new(AtomicBool::new(false));
        let trig_c = triggered.clone();
        let (rev, _) = mutate_remote_settings_with_spawner(true, false, || Ok(()), |_| {}).unwrap();
        run_reconcile_refresh_with(
            rev,
            || Ok(ConnectionChoices::default()),
            || {
                trig_c.store(true, Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(!triggered.load(Ordering::SeqCst), "synced inactive delete must not reconnect");
        assert_eq!(current_reconcile_snapshot().status, "done");

        // Later core loss still reconnects cleanly on rev
        assert_eq!(wait_for_reconnect_revision(), rev);
        assert_eq!(
            try_publish_connection_for_revision_nonblocking(rev, &core, ConnectedTarget::Local, || {}),
            PublishOutcome::Published
        );
    }

    #[test]
    fn reconcile_stalled_cas_returns_retry_after_mutation_without_blocking_ui_and_failed_cas_rolls_back() {
        let _guard = RECONCILE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_reconcile_for_tests();
        let core = crate::hc::offline();
        set_installed_connection(&core, ConnectedTarget::Local);

        let (rev1, _) = mutate_remote_settings_with_spawner(true, true, || Ok(()), |_| {}).unwrap();
        run_reconcile_refresh_with(rev1, || Ok(ConnectionChoices::default()), || Ok(()));

        let entered_cas = Arc::new(Barrier::new(2));
        let release_cas = Arc::new(Barrier::new(2));
        let e_bg = entered_cas.clone();
        let r_bg = release_cas.clone();

        // Start a stalled CAS write that will FAIL (e.g. duplicate name / I/O error)
        let writer = std::thread::spawn(move || {
            mutate_remote_settings_with_spawner(
                true,
                true,
                || {
                    e_bg.wait();
                    r_bg.wait();
                    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "duplicate"))
                },
                |_| {},
            )
        });

        entered_cas.wait();
        // Non-blocking UI publish immediately returns RetryAfterMutation instead of stalling UI thread
        let start = Instant::now();
        let out = try_publish_connection_for_revision_nonblocking(rev1, &core, ConnectedTarget::Local, || {});
        assert_eq!(out, PublishOutcome::RetryAfterMutation);
        assert!(start.elapsed() < Duration::from_millis(100));

        // Release failing CAS -> rolls back mutation_in_progress without bumping desired_revision
        release_cas.wait();
        assert!(writer.join().unwrap().is_err());
        assert_eq!(current_reconcile_snapshot().revision, rev1);

        // Now UI publish for rev1 succeeds!
        assert_eq!(
            try_publish_connection_for_revision_nonblocking(rev1, &core, ConnectedTarget::Local, || {}),
            PublishOutcome::Published
        );
        assert_eq!(current_reconcile_snapshot().status, "done");
    }

    #[test]
    fn reconcile_legacy_writes_handoff_active_and_supersede_failed_states() {
        let _guard = RECONCILE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_reconcile_for_tests();
        let core = crate::hc::offline();
        set_installed_connection(&core, ConnectedTarget::Local);

        // 1. Standalone legacy write from Idle does NOT auto-reconnect
        let spawned = Arc::new(AtomicBool::new(false));
        let sp = spawned.clone();
        let (r1, _) = mutate_remote_settings_with_spawner(false, true, || Ok(()), |_| {
            sp.store(true, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(r1, 1);
        assert!(!spawned.load(Ordering::SeqCst));

        // 2. Coordinated write commits (PendingRefresh), then legacy write arrives mid-flight -> hands off refresh for rev 3
        let (r2, _) = mutate_remote_settings_with_spawner(true, true, || Ok(()), |_| {}).unwrap();
        assert_eq!(r2, 2);
        let handed_off = Arc::new(AtomicU64::new(0));
        let ho = handed_off.clone();
        let (r3, _) = mutate_remote_settings_with_spawner(false, false, || Ok(()), |rev| {
            ho.store(rev, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(r3, 3);
        assert_eq!(handed_off.load(Ordering::SeqCst), 3);
        assert_eq!(current_reconcile_snapshot().status, "pending_refresh");

        // 3. Refresh fails on r3 -> subsequent standalone legacy write transitions to Superseded & clears retryability
        run_reconcile_refresh_with(r3, || Err("io error".into()), || Ok(()));
        assert_eq!(current_reconcile_snapshot().status, "refresh_failed");

        let (r4, snap4) = mutate_remote_settings_with_spawner(false, true, || Ok(()), |_| {}).unwrap();
        assert_eq!(r4, 4);
        assert_eq!(snap4.status, "superseded");
        // Retrying old r3 or new r4 returns superseded and never reconciles the legacy target
        assert_eq!(reconcile_retry_with(r3, |_| panic!("must not spawn"), || Ok(())).outcome, "superseded");
        assert_eq!(reconcile_retry_with(r4, |_| panic!("must not spawn"), || Ok(())).outcome, "superseded");

        // 4. Unreachable target: Reconnecting -> ReconnectFailed -> retry -> Done
        let (r5, _) = mutate_remote_settings_with_spawner(true, true, || Ok(()), |_| {}).unwrap();
        run_reconcile_refresh_with(r5, || Ok(ConnectionChoices::default()), || Ok(()));
        assert_eq!(current_reconcile_snapshot().status, "reconnecting");
        record_reconnect_failure_for_revision(r5, "Host unreachable".into());
        let failed = current_reconcile_snapshot();
        assert_eq!(failed.status, "reconnect_failed");
        assert_eq!(failed.error.as_deref(), Some("Host unreachable"));
        let retried = reconcile_retry_with(r5, |_| {}, || Ok(()));
        assert_eq!(retried.outcome, "started");
        assert_eq!(current_reconcile_snapshot().status, "reconnecting");
        assert_eq!(
            try_publish_connection_for_revision_nonblocking(r5, &core, ConnectedTarget::Local, || {}),
            PublishOutcome::Published
        );
        assert_eq!(current_reconcile_snapshot().status, "done");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_kills_and_reaps_hung_probe() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let start = Instant::now();
        let err = run_command_with_timeout(cmd, Duration::from_millis(80), "docker")
            .err()
            .unwrap();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_bounds_descendant_holding_pipes() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 2 &"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let start = Instant::now();
        let err = run_command_with_timeout(cmd, Duration::from_millis(80), "docker")
            .err()
            .unwrap();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(start.elapsed() < Duration::from_millis(1000));
    }

    #[test]
    fn quote_remote_arg_handles_special_chars() {
        assert_eq!(quote_remote_arg("simple"), "simple");
        assert_eq!(quote_remote_arg("a b"), "'a b'");
        assert_eq!(quote_remote_arg("a'b"), "'a'\\''b'");
        assert_eq!(quote_remote_arg("a; rm -rf"), "'a; rm -rf'");
        assert_eq!(quote_remote_arg(""), "''");
    }

    #[test]
    fn quote_survives_fake_shell() {
        let cases = vec![
            "hello world",
            "a'b\"c",
            "x; echo pwned",
            "$HOME",
            "`id`",
            "a&b| c",
        ];
        for input in cases {
            let quoted = quote_remote_arg(input);
            let out = Command::new("sh")
                .args(["-c", &format!("printf '%s' {}", quoted)])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                input,
                "failed for {input:?} quoted as {quoted:?}"
            );
        }
    }

    #[test]
    fn tilde_expansion() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/test".into());
        assert_eq!(expand_tilde("~/key"), format!("{home}/key"));
        assert_eq!(expand_tilde("/absolute"), "/absolute");
    }
}
