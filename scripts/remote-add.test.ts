import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const source = await readFile(new URL("../defaults/frame/remote-add/main.js", import.meta.url), "utf8");

type HarnessOptions = {
  sshConfig?: string | null;
  homeDir?: string;
  initialRemotes?: any[];
  initialEntries?: any[];
  initialErrors?: any[];
  initialReconcileState?: { revision: number; status: string; error: string | null };
  fromSettings?: boolean;
  initialTab?: "ssh" | "docker" | "ssh_docker";
  readTextFileImpl?: (path: string) => Promise<string | null>;
  execImpl?: (cmd: string, args: string[]) => Promise<{ code: number; stdout: string; stderr: string }>;
  pickFilesImpl?: () => Promise<string[] | null>;
  listDockerContainersImpl?: () => Promise<any[]>;
  listSshDockerContainersImpl?: (spec: any, opts: any) => Promise<any[]>;
  checkSshConfigEquivalenceImpl?: (alias: string, spec: any, opts: any) => Promise<any>;
  testConnectionImpl?: (entry: any, options?: any) => Promise<any>;
  saveRemoteImpl?: (entry: any, original: string | null, options?: any) => Promise<any>;
};

let nextOwnerSeq = 1;

function createHarness(opts: HarnessOptions = {}) {
  const initialEntries = opts.initialEntries
    ? opts.initialEntries.map((r) => ({ ...r }))
    : (opts.initialRemotes ?? []).map((r) => ({ kind: r.kind ?? "ssh", ...r }));
  const state = {
    entries: initialEntries,
    get remotes() {
      return this.entries
        .filter((r) => !r.kind || r.kind === "ssh")
        .map(({ kind: _k, ...rest }) => ({ ...rest, key: rest.key ?? "" }));
    },
    active_remote: null as string | null,
    remote_errors: (opts.initialErrors ?? []).map((e) => ({ ...e })),
    active_remote_error: null as any,
    reconcile_state: opts.initialReconcileState
      ? { ...opts.initialReconcileState }
      : { revision: 0, status: "idle", error: null as string | null },
  };
  const calls: string[] = [];
  const saveCalls: { entry: any; original: string | null; options?: any }[] = [];
  const testCalls: { entry: any; options?: any }[] = [];
  const cancelCalls: { owner: string; upToSeq?: number | null }[] = [];
  const equivCalls: { alias: string; spec: any; opts: any }[] = [];
  const listSdCalls: { spec: any; opts: any }[] = [];
  const closed: string[] = [];
  const commands: [string, unknown][] = [];
  const tasks: Promise<void>[] = [];
  const failures: { load?: string; save?: string; reconnect?: string; testConn?: string } = {};
  const focusLog: string[] = [];

  function makeInput(name: string) {
    let val = "";
    const listeners: Record<string, ((e: any, cx: any) => void)[]> = {};
    return {
      on(ev: string, fn: (e: any, cx: any) => void) { (listeners[ev] ??= []).push(fn); },
      set_value(next: string) { val = next; },
      value() { return val; },
      focus() { focusLog.push(name); for (const fn of listeners.focus ?? []) fn({}, cx); },
      blur() { for (const fn of listeners.blur ?? []) fn({}, cx); },
      emit(ev: string, cxArg: any = cx) { for (const fn of listeners[ev] ?? []) fn({}, cxArg); },
    };
  }

  const element: any = new Proxy({}, { get: () => () => element });
  const inputQueue: any[] = [];
  const cx: any = {
    notify() {},
    stop_propagation() {},
    focus_handle: () => ({ focus() {} }),
    spawn(fn: (cx: any) => Promise<void>) { tasks.push(fn(cx)); },
    timer: { after() {}, every() {} },
  };

  const values: Record<string, any> = {
    View: class {},
    div: () => element,
    svg: () => element,
    v_flex: () => element,
    h_flex: () => element,
    Input: { new: () => element },
    InputState: {
      new: () => {
        const names = [
          "target", "key", "name",
          "container", "dockerUser", "dockerName",
          "sdTarget", "sdKey", "sdContainer", "sdContainerUser", "sdName",
        ];
        const inp = makeInput(names[inputQueue.length] ?? `input-${inputQueue.length}`);
        inputQueue.push(inp);
        return inp;
      },
    },
    home: () => opts.homeDir ?? "/home/test",
    readTextFile: opts.readTextFileImpl ?? (async (path: string) => {
      if (path.endsWith("/.ssh/config")) return opts.sshConfig ?? null;
      return null;
    }),
    exec: opts.execImpl ?? (async (cmd: string, args: string[]) => {
      const p = Bun.spawnSync([cmd, ...args]);
      return { code: p.exitCode, stdout: p.stdout.toString(), stderr: p.stderr.toString() };
    }),
    theme: () => ({
      background: "#17191d", foreground: "#eeeeef", muted: "#98999b", border: "#ffffff18",
      blocked: "#f0705f", accent: "#60a5fa", accent_foreground: "#000000", ansi2: "#4ade80", working: "#eab308", input: "#ffffff30",
    }),
    props: () => ({ overlay: "remote-add", from: opts.fromSettings ? "settings" : undefined, tab: opts.initialTab }),
    closeOverlay: (id: string) => closed.push(id),
    run: (cmd: string, args: unknown) => commands.push([cmd, args]),
    pickFiles: async () => (opts.pickFilesImpl ? opts.pickFilesImpl() : null),
    remote: {
      newDiscoveryOwner: () => String(nextOwnerSeq++),
      cancelDiscovery: (owner: string, upToSeq?: number | null) => {
        cancelCalls.push({ owner, upToSeq });
        calls.push(upToSeq == null ? `retire:${owner}` : `cancel:${owner}:${upToSeq}`);
        return null;
      },
      reconcileState: () => ({ ...state.reconcile_state }),
      reconcileRetry: async (rev: number) => {
        calls.push(`reconcileRetry:${rev}`);
        if (failures.reconnect) {
          state.reconcile_state = { revision: rev, status: "reconnect_failed", error: failures.reconnect };
          return { outcome: "failed", state: { ...state.reconcile_state } };
        }
        state.reconcile_state = { revision: rev, status: "done", error: null };
        return { outcome: "started", state: { ...state.reconcile_state } };
      },
      load: () => {
        calls.push("load");
        if (failures.load) throw new Error(failures.load);
        return {
          remotes: state.remotes,
          docker_remotes: state.entries.filter((r) => r.kind === "docker").map((r) => ({ ...r })),
          ssh_docker_remotes: state.entries.filter((r) => r.kind === "ssh_docker").map((r) => ({ ...r })),
          entries: state.entries.map((r) => (r.kind === "ssh" ? { ...r, key: r.key ?? "" } : { ...r })),
          active_remote: state.active_remote,
          remote_errors: state.remote_errors.map((e) => ({ ...e })),
          active_remote_error: state.active_remote_error,
          reconcile_state: { ...state.reconcile_state },
        };
      },
      saveRemote: async (entry: any, original: string | null, options?: { createOnly?: boolean; reconcile?: boolean }) => {
        calls.push(`save:${entry.name}`);
        saveCalls.push({ entry, original, options });
        if (opts.saveRemoteImpl) return opts.saveRemoteImpl(entry, original, options);
        if (failures.save) throw new Error(failures.save);
        if (options?.createOnly && !original) {
          const dup = state.entries.some((r) => r.name === entry.name)
            || state.remote_errors.some((e) => e.raw_name === entry.name);
          if (dup) throw new Error(`remote '${entry.name}' already exists`);
        }
        if (original) state.entries = state.entries.filter((r) => r.name !== original);
        state.entries = state.entries.filter((r) => r.name !== entry.name);
        state.entries.push({ kind: entry.kind ?? "ssh", ...entry });
        state.active_remote = entry.name;
        if (options?.reconcile) {
          state.reconcile_state = {
            revision: state.reconcile_state.revision + 1,
            status: failures.reconnect ? "reconnect_failed" : "reconnecting",
            error: failures.reconnect ?? null,
          };
        }
        return { revision: state.reconcile_state.revision, reconcile_state: { ...state.reconcile_state } };
      },
      checkSshConfigEquivalence: async (alias: string, spec: any, o: any) => {
        equivCalls.push({ alias, spec, opts: o });
        calls.push(`sshG:${alias}`);
        if (opts.checkSshConfigEquivalenceImpl) return opts.checkSshConfigEquivalenceImpl(alias, spec, o);
        return { equivalent: true, reason: null, diffs: [] };
      },
      listDockerContainers: async () => {
        calls.push("listDockerContainers");
        if (opts.listDockerContainersImpl) return opts.listDockerContainersImpl();
        return [];
      },
      listSshDockerContainers: async (spec: any, o: any) => {
        listSdCalls.push({ spec, opts: o });
        calls.push(`listSshDocker:${spec.user}@${spec.host}:${spec.port}`);
        if (opts.listSshDockerContainersImpl) return opts.listSshDockerContainersImpl(spec, o);
        return [];
      },
      testConnection: async (entry: any, options?: any) => {
        testCalls.push({ entry, options });
        if (entry.kind === "docker") {
          calls.push(`test:docker://${entry.user ? `${entry.user}@` : ""}${entry.container}`);
        } else if (entry.kind === "ssh_docker") {
          calls.push(`test:ssh+docker://${entry.user}@${entry.host}:${entry.port}/${entry.container_user ? `${entry.container_user}@` : ""}${entry.container}`);
        } else {
          calls.push(`test:${entry.user}@${entry.host}:${entry.port}`);
        }
        if (failures.testConn) throw new Error(failures.testConn);
        if (opts.testConnectionImpl) return opts.testConnectionImpl(entry, options);
        return { ok: true, version: "hc 0.1.48" };
      },
      reconnectNow: () => {
        calls.push("reconnectNow");
        return null;
      },
    },
  };

  const body = source
    .replace(/^import .*;\r?\n/gm, "")
    .replace(/^export /gm, "")
    .replace("default class RemoteAdd", "class RemoteAdd");
  const mod = new Function(
    ...Object.keys(values),
    `${body}\nreturn { RemoteAdd, parseTarget, validateRemoteEntry, findDuplicateName, remoteEntries, parseConfig, assessHost, surfaces };`,
  )(...Object.values(values));

  const view = new mod.RemoteAdd();
  view.init({}, cx);

  return {
    mod,
    view,
    state,
    calls,
    saveCalls,
    testCalls,
    cancelCalls,
    equivCalls,
    listSdCalls,
    closed,
    commands,
    failures,
    focusLog,
    cx,
    async settle() {
      while (tasks.length) await Promise.all(tasks.splice(0));
    },
  };
}

test("parseTarget and validateRemoteEntry support optional SSH key and ssh_docker fields", () => {
  const { mod } = createHarness();
  expect(mod.parseTarget("alice@10.0.0.1")).toEqual({ user: "alice", host: "10.0.0.1", port: 22 });
  expect(mod.parseTarget("alice@example.com:2222")).toEqual({ user: "alice", host: "example.com", port: 2222 });
  expect(mod.parseTarget("alice@::1").error).toContain("Unbracketed IPv6");
  expect(mod.validateRemoteEntry({ kind: "ssh", name: "keyless", host: "10.0.0.1", port: 22, user: "alice" })).toBeNull();
  expect(mod.validateRemoteEntry({ kind: "ssh", name: "ws", host: "10.0.0.1", port: 22, user: "alice", key: "   " })).toContain("whitespace");
  expect(mod.validateRemoteEntry({ kind: "ssh", name: "v6", host: "[::1]", port: 22, user: "alice" })).toContain("Bracketed IPv6");
  expect(mod.validateRemoteEntry({ kind: "ssh_docker", name: "prod/dev", host: "10.0.0.1", port: 22, user: "alice", container: "dev-box" })).toBeNull();
  expect(mod.validateRemoteEntry({ kind: "ssh_docker", name: "prod/dev", host: "10.0.0.1", port: 22, user: "alice", container: "dev-box", container_user: "1000:1000" })).toBeNull();
  expect(mod.validateRemoteEntry({ kind: "ssh_docker", name: "prod/dev", host: "10.0.0.1", port: 22, user: "alice", container: "-bad" })).toContain("alphanumeric");
});

test("parseConfig + assessHost enforce fail-closed allowlist {HostName, User, Port, IdentityFile} and allow keyless SSH", async () => {
  const config = `
Host keyless
  HostName 10.0.0.1
  User alice
  Port 2222

Host proxyhost
  HostName 10.0.0.2
  User bob
  ProxyJump bastion

Host forwardhost
  HostName 10.0.0.3
  User carol
  ForwardAgent yes

Host singlekey
  HostName 10.0.0.4
  User dave
  IdentityFile ~/.ssh/id_dave

Host nonekey
  HostName 10.0.0.5
  User eve
  IdentityFile none

Host multikey
  HostName 10.0.0.6
  User frank
  IdentityFile ~/.ssh/a
  IdentityFile ~/.ssh/b
`;
  const h = createHarness({ sshConfig: config });
  const hosts = await h.mod.parseConfig(config);
  const byAlias = Object.fromEntries(hosts.map((x: any) => [x.alias, x]));

  expect(h.mod.assessHost(byAlias.keyless)).toEqual({
    ok: true,
    entry: { kind: "ssh", name: "keyless", host: "10.0.0.1", port: 2222, user: "alice" },
  });
  expect(h.mod.assessHost(byAlias.singlekey)).toEqual({
    ok: true,
    entry: { kind: "ssh", name: "singlekey", host: "10.0.0.4", port: 22, user: "dave", key: "~/.ssh/id_dave" },
  });
  expect(h.mod.assessHost(byAlias.proxyhost).ok).toBe(false);
  expect(h.mod.assessHost(byAlias.proxyhost).reason).toContain("proxyjump");
  expect(h.mod.assessHost(byAlias.forwardhost).ok).toBe(false);
  expect(h.mod.assessHost(byAlias.forwardhost).reason).toContain("forwardagent");
  expect(h.mod.assessHost(byAlias.nonekey).ok).toBe(false);
  expect(h.mod.assessHost(byAlias.multikey).ok).toBe(false);
});

test("parseConfig expands inline Include files and flags failed globs, unreadable includes, and Match blocks", async () => {
  const homeDir = await mkdtemp(join(tmpdir(), "herdr-ra-ssh-"));
  try {
    await mkdir(join(homeDir, ".ssh", "conf.d"), { recursive: true });
    const mainConfig = `
Host app
  HostName 10.0.0.10
  Include conf.d/*.conf
  Port 2222
`;
    await writeFile(join(homeDir, ".ssh", "conf.d", "01-auth.conf"), "User alice\nIdentityFile ~/.ssh/id_app\n");
    const h = createHarness({ homeDir, readTextFileImpl: (p) => readFile(p, "utf8") });
    const [app] = await h.mod.parseConfig(mainConfig);
    expect(app).toMatchObject({ host: "10.0.0.10", user: "alice", port: 2222, identityFiles: ["~/.ssh/id_app"], hasUnresolvedInclude: false });

    const matchHosts = await h.mod.parseConfig("Match host prod exec \"true\"\n  User m\nHost prod\n  HostName 10.0.0.1\n  User alice\n");
    expect(matchHosts[0].hasMatch).toBe(true);
    expect(h.mod.assessHost(matchHosts[0]).ok).toBe(false);
  } finally {
    await rm(homeDir, { recursive: true, force: true });
  }
});

test("SSH tab verifies ordered ssh -G equivalence before saving and fails closed on divergence or timeout", async () => {
  const sshConfig = `
Host keyless
  HostName 10.0.0.1
  User alice

Host divergent
  HostName 10.0.0.2
  User bob
  IdentityFile ~/.ssh/id_bob

Host timeout-host
  HostName 10.0.0.3
  User carol
`;
  const h = createHarness({
    sshConfig,
    checkSshConfigEquivalenceImpl: async (alias) => {
      if (alias === "divergent") {
        return { equivalent: false, reason: "Effective SSH config differs from literal target (knownhostscommand, certificatefile)", diffs: ["knownhostscommand", "certificatefile"] };
      }
      if (alias === "timeout-host") {
        return { equivalent: false, reason: "ssh -G timed out after 5.0s", diffs: [] };
      }
      return { equivalent: true, reason: null, diffs: [] };
    },
  });
  await h.settle();
  h.calls.length = 0;

  // 1. Keyless equivalent host saves directly with createOnly + reconcile
  const keyless = h.view.hosts.find((x: any) => x.alias === "keyless");
  h.view.selectHost(keyless, h.cx);
  await h.settle();
  expect(h.calls).toEqual(["sshG:keyless", "load", "save:keyless", "load"]);
  expect(h.saveCalls[0].options).toEqual({ createOnly: true, reconcile: true });
  expect(h.saveCalls[0].entry).toEqual({ kind: "ssh", name: "keyless", host: "10.0.0.1", port: 22, user: "alice" });

  // 2. Divergent ssh -G fails closed to manual pre-fill with diff hint
  h.calls.length = 0;
  const divHost = h.view.hosts.find((x: any) => x.alias === "divergent");
  h.view.selectHost(divHost, h.cx);
  await h.settle();
  expect(h.calls.filter((c) => c.startsWith("save:"))).toEqual([]);
  expect(h.view.formHint).toContain("knownhostscommand");
  expect(h.view.target).toBe("bob@10.0.0.2:22");

  // 3. Timeout in ssh -G fails closed to manual pre-fill
  h.calls.length = 0;
  const toHost = h.view.hosts.find((x: any) => x.alias === "timeout-host");
  h.view.selectHost(toHost, h.cx);
  await h.settle();
  expect(h.calls.filter((c) => c.startsWith("save:"))).toEqual([]);
  expect(h.view.formHint).toContain("timed out");
});

test("SSH + Docker tab lists saved SSH remotes and config hosts, auto-probes verified hosts with 15s timeout, quick-adds with immutable snapshot, and blocks unavailable rows", async () => {
  const sshConfig = `
Host cfg-ok
  HostName 10.1.0.5
  User alice
  Port 2222

Host cfg-proxy
  HostName 10.1.0.6
  User bob
  ProxyJump jump
`;
  const h = createHarness({
    initialTab: "ssh_docker",
    initialRemotes: [{ name: "prod-ssh", host: "10.0.0.1", port: 22, user: "ops", key: "~/.ssh/id_ops" }],
    sshConfig,
    listSshDockerContainersImpl: async (spec) => {
      if (spec.host === "10.0.0.1") {
        return [
          { id: "1", name: "dev-box", image: "ubuntu:24.04", status: "Up 2h" },
          { id: "2", name: "no-hc", image: "alpine", status: "Up 1h" },
        ];
      }
      return [{ id: "3", name: "cfg-box", image: "debian:12", status: "Up 5m" }];
    },
    testConnectionImpl: async (entry) => {
      if (entry.container === "no-hc") return { ok: false, error: "hc not found in container" };
      return { ok: true, version: "hc 0.1.48" };
    },
  });
  await h.settle();
  h.calls.length = 0;

  // 1. Selecting saved SSH remote immediately runs listSshDockerContainers + discovery-tagged 15000ms probes
  const saved = h.view.savedSshRemotes()[0];
  h.view.selectSshDockerSavedHost(saved, h.cx);
  await h.settle();
  expect(h.listSdCalls[0].opts).toMatchObject({ owner: h.view.discoveryOwner, timeoutMs: 15000 });
  expect(h.testCalls.every((t) => t.options?.timeoutMs === 15000 && t.options?.discovery?.owner === h.view.discoveryOwner)).toBe(true);
  expect(h.view.sdProbe["dev-box"]).toEqual({ ok: true, version: "hc 0.1.48" });
  expect(h.view.sdProbe["no-hc"]).toEqual({ ok: false, error: "hc not found in container" });

  // 2. Clicking unavailable container does NOT pre-fill manual form or save
  h.saveCalls.length = 0;
  h.view.selectSshDockerContainer({ id: "2", name: "no-hc" }, h.view.sdTargetSnapshot, h.cx);
  await h.settle();
  expect(h.saveCalls).toHaveLength(0);
  expect(h.view.sdContainerValue).toBe("");

  // 3. One-click add available container builds entry from immutable snapshot with default name <host_or_alias>/<container>
  const snap = h.view.sdTargetSnapshot;
  h.view.selectSshDockerContainer({ id: "1", name: "dev-box" }, snap, h.cx);
  await h.settle();
  expect(h.saveCalls[0]).toEqual({
    entry: {
      kind: "ssh_docker",
      name: "prod-ssh/dev-box",
      host: "10.0.0.1",
      port: 22,
      user: "ops",
      key: "~/.ssh/id_ops",
      container: "dev-box",
    },
    original: null,
    options: { createOnly: true, reconcile: true },
  });

  // 4. Duplicate quick-add pre-fills manual form focused on sdName without overwriting
  h.saveCalls.length = 0;
  h.focusLog.length = 0;
  h.view.selectSshDockerContainer({ id: "1", name: "dev-box" }, snap, h.cx);
  await h.settle();
  expect(h.saveCalls).toHaveLength(0);
  expect(h.view.formHint).toContain("already exists");
  expect(h.focusLog.at(-1)).toBe("sdName");

  // 5. Selecting verified ~/.ssh/config host runs ssh -G then auto-lists containers
  h.listSdCalls.length = 0;
  const cfgOk = h.view.hosts.find((x: any) => x.alias === "cfg-ok");
  h.view.selectSshDockerConfigHost(cfgOk, h.cx);
  await h.settle();
  expect(h.equivCalls.at(-1)?.alias).toBe("cfg-ok");
  expect(h.listSdCalls).toHaveLength(1);
  expect(h.view.sdContainers.map((c: any) => c.name)).toEqual(["cfg-box"]);

  // 6. Selecting unverified ~/.ssh/config host (ProxyJump) does NOT auto-probe; opens custom inputs with hint
  h.listSdCalls.length = 0;
  const cfgProxy = h.view.hosts.find((x: any) => x.alias === "cfg-proxy");
  h.view.selectSshDockerConfigHost(cfgProxy, h.cx);
  await h.settle();
  expect(h.listSdCalls).toHaveLength(0);
  expect(h.view.sdCustomOpen).toBe(true);
  expect(h.view.formHint).toContain("proxyjump");
});

test("Pre-commit races: edits, tab switches, browse, and dismiss cancel discovery and discard stale results", async () => {
  let resolveEquiv!: (v: any) => void;
  let resolveList!: (v: any) => void;
  let resolveTest!: (v: any) => void;
  let resolvePick!: (v: string[] | null) => void;

  const h = createHarness({
    initialTab: "ssh_docker",
    sshConfig: "Host slow\n  HostName 10.2.0.1\n  User alice\n",
    checkSshConfigEquivalenceImpl: () => new Promise((r) => { resolveEquiv = r; }),
    listSshDockerContainersImpl: () => new Promise((r) => { resolveList = r; }),
    testConnectionImpl: () => new Promise((r) => { resolveTest = r; }),
    pickFilesImpl: () => new Promise((r) => { resolvePick = r; }),
  });
  await h.settle();

  // 1. Edit target while ssh -G is in flight -> cancels seq & discards late equivalence result
  const slow = h.view.hosts[0];
  h.view.selectSshDockerConfigHost(slow, h.cx);
  await new Promise((r) => setTimeout(r, 5));
  expect(h.view.sdVerifying).toBe(true);

  h.view.sdTargetInput.set_value("bob@10.9.9.9:22");
  h.view.sdTargetInput.emit("change", h.cx);
  expect(h.cancelCalls.length).toBeGreaterThanOrEqual(1);
  resolveEquiv({ equivalent: true, reason: null, diffs: [] });
  await h.settle();
  expect(h.listSdCalls).toHaveLength(0);

  // 2. Manual list containers in flight -> tab switch cancels discovery and discards late container list
  h.view.refreshSshDockerContainers(h.cx);
  await new Promise((r) => setTimeout(r, 5));
  expect(h.view.sdLoading).toBe(true);
  h.view.selectTab("ssh", h.cx);
  expect(h.view.tab).toBe("ssh");
  resolveList([{ id: "9", name: "stale-box", image: "img", status: "Up" }]);
  await h.settle();
  expect(h.view.sdContainers).toBeNull();

  // 3. Stale manual testConnection passes discovery { owner, seq } and cancels active probe on target edit
  h.view.targetInput.set_value("alice@10.0.0.1");
  h.view.targetInput.emit("change", h.cx);
  h.testCalls.length = 0;
  h.cancelCalls.length = 0;
  h.view.testManual(h.cx);
  await new Promise((r) => setTimeout(r, 5));
  expect(h.view.testResult?.status).toBe("testing");
  const manualTestCall = h.testCalls.at(-1);
  expect(manualTestCall?.options?.discovery?.owner).toBe(h.view.testOwner);
  expect(manualTestCall?.options?.discovery?.seq).toBeGreaterThan(0);
  h.view.targetInput.set_value("alice@10.0.0.2");
  h.view.targetInput.emit("change", h.cx);
  expect(h.view.testResult).toBeNull();
  expect(
    h.cancelCalls.some((c) => c.owner === h.view.testOwner && c.upToSeq === manualTestCall.options.discovery.seq),
  ).toBe(true);
  resolveTest({ ok: true, version: "hc stale" });
  await h.settle();
  expect(h.view.testResult).toBeNull();

  // 3b. Manual SSH + Docker Test connection also passes discovery { owner, seq } and cancels on edit/dismiss
  h.view.selectTab("ssh_docker", h.cx);
  h.view.sdTargetInput.set_value("alice@10.0.0.5:22");
  h.view.sdTargetInput.emit("change", h.cx);
  h.view.sdContainerInput.set_value("dev-box");
  h.view.sdContainerInput.emit("change", h.cx);
  h.testCalls.length = 0;
  h.cancelCalls.length = 0;
  h.view.testSshDockerManual(h.cx);
  await new Promise((r) => setTimeout(r, 5));
  const sdTestCall = h.testCalls.at(-1);
  expect(sdTestCall?.options?.discovery?.owner).toBe(h.view.testOwner);
  expect(sdTestCall?.options?.discovery?.seq).toBeGreaterThan(0);
  h.view.sdContainerInput.set_value("dev-box-2");
  h.view.sdContainerInput.emit("change", h.cx);
  expect(
    h.cancelCalls.some((c) => c.owner === h.view.testOwner && c.upToSeq === sdTestCall.options.discovery.seq),
  ).toBe(true);
  resolveTest({ ok: false, cancelled: true, error: "discovery cancelled" });
  await h.settle();

  // 4. Stale file picker discarded after tab switch
  h.view.selectTab("ssh", h.cx);
  h.view.browseKey(h.cx, false);
  await new Promise((r) => setTimeout(r, 5));
  h.view.selectTab("docker", h.cx);
  resolvePick(["/stale/key"]);
  await h.settle();
  expect(h.view.keyValue).toBe("");

  // 5. Dismiss retires BOTH discoveryOwner and testOwner cleanly
  const owner = h.view.discoveryOwner;
  const testOwner = h.view.testOwner;
  h.view.dismiss(h.cx);
  expect(h.cancelCalls.some((c) => c.owner === owner && c.upToSeq == null)).toBe(true);
  expect(h.cancelCalls.some((c) => c.owner === testOwner && c.upToSeq == null)).toBe(true);
});

test("Committed save blocks edits/tab-switch/dismissal and reactive reconcileState handles failure -> retry -> done", async () => {
  let resolveSave!: (v: any) => void;
  const h = createHarness({
    initialTab: "ssh_docker",
    fromSettings: true,
    saveRemoteImpl: async (entry) => {
      return await new Promise((r) => {
        resolveSave = (res) => {
          h.state.entries.push({ ...entry });
          h.state.active_remote = entry.name;
          r(res);
        };
      });
    },
  });
  await h.settle();

  h.view.sdTargetInput.set_value("alice@10.5.0.1:2222");
  h.view.sdTargetInput.emit("change", h.cx);
  h.view.sdContainerInput.set_value("dev-box");
  h.view.sdContainerInput.emit("change", h.cx);
  h.view.sdContainerUserInput.set_value("1000:1000");
  h.view.sdContainerUserInput.emit("change", h.cx);
  expect(h.view.sdNameValue).toBe("10.5.0.1/dev-box");

  h.view.submitSshDockerManual(h.cx);
  await new Promise((r) => setTimeout(r, 5));
  expect(h.view.saving).toBe(true);

  // While saving: tab switch and dismiss are blocked!
  h.view.selectTab("ssh", h.cx);
  expect(h.view.tab).toBe("ssh_docker");
  h.view.dismiss(h.cx);
  expect(h.closed).toEqual([]);

  // Resolve save -> host transitions to reconnecting -> unreachable target fails -> reconcileRetry -> done
  h.state.reconcile_state = { revision: 1, status: "reconnect_failed", error: "Host unreachable" };
  resolveSave({ revision: 1, reconcile_state: { ...h.state.reconcile_state } });
  await h.settle();
  expect(h.view.saving).toBe(false);
  expect(h.saveCalls[0].entry).toEqual({
    kind: "ssh_docker",
    name: "10.5.0.1/dev-box",
    host: "10.5.0.1",
    port: 2222,
    user: "alice",
    container: "dev-box",
    container_user: "1000:1000",
  });
  expect(h.saveCalls[0].options).toEqual({ createOnly: true, reconcile: true });

  // Retry via host reconcileRetry(1)
  h.calls.length = 0;
  h.view.retryReconcile(1, h.cx);
  await h.settle();
  expect(h.calls).toEqual(["reconcileRetry:1", "load"]);
  expect(h.state.reconcile_state.status).toBe("done");

  // External overlay destruction (close()) retires owner cleanly without triggering duplicate reconnects
  const owner = h.view.discoveryOwner;
  await h.view.close();
  expect(h.cancelCalls.some((c) => c.owner === owner && c.upToSeq == null)).toBe(true);
});

test("Docker tab discovers containers with bounded probing, quick-adds with reconcile, and discards stale probes", async () => {
  let inFlight = 0;
  let maxInFlight = 0;
  const containers = [
    { id: "1", name: "dev-box", image: "ubuntu:24.04", status: "Up 2h" },
    { id: "2", name: "no-hc", image: "alpine:3.20", status: "Up 1h" },
    { id: "3", name: "extra-1", image: "ubuntu:24.04", status: "Up 1m" },
    { id: "4", name: "extra-2", image: "ubuntu:24.04", status: "Up 1m" },
    { id: "5", name: "extra-3", image: "ubuntu:24.04", status: "Up 1m" },
  ];
  const h = createHarness({
    listDockerContainersImpl: async () => containers,
    testConnectionImpl: async (entry) => {
      inFlight++;
      maxInFlight = Math.max(maxInFlight, inFlight);
      await new Promise((r) => setTimeout(r, 5));
      inFlight--;
      if (entry.container === "no-hc") return { ok: false, error: "hc not found in container" };
      return { ok: true, version: "hc 0.1.48" };
    },
  });
  await h.settle();
  h.view.selectTab("docker", h.cx);
  await h.settle();
  expect(maxInFlight).toBeLessThanOrEqual(4);
  expect(h.view.dockerProbe["dev-box"]).toEqual({ ok: true, version: "hc 0.1.48" });
  expect(h.view.dockerProbe["no-hc"]).toEqual({ ok: false, error: "hc not found in container" });

  // Quick-add passes { createOnly: true, reconcile: true }
  h.saveCalls.length = 0;
  h.view.selectContainer(containers[0], h.cx);
  await h.settle();
  expect(h.saveCalls[0]).toEqual({
    entry: { kind: "docker", name: "dev-box", container: "dev-box" },
    original: null,
    options: { createOnly: true, reconcile: true },
  });
});
