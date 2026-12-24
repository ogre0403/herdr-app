// Add a remote herdr-core target via SSH (~/.ssh/config or target + optional key),
// local Docker container, or Docker container on a remote SSH host (SSH + Docker).
import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, InputState, Input } from "gpui-base";
import { exec, home, readTextFile, theme, props, closeOverlay, run, pickFiles, remote } from "herdr";

const I = (name) => `mods/workspace-chrome/${name}.svg`;
const MONO = "JetBrains Mono";
const MATCH_SENTINEL = Symbol("match");
const DOCKER_PROBE_CONCURRENCY = 4;
const DOCKER_PROBE_TIMEOUT_MS = 5000;
const SSH_DOCKER_PROBE_CONCURRENCY = 2;
const SSH_DOCKER_PROBE_TIMEOUT_MS = 15000;
const ALLOWED_SSH_CONFIG_DIRECTIVES = new Set(["hostname", "user", "port", "identityfile"]);

function stripQuotes(value) {
  const trimmed = String(value ?? "").trim();
  if ((trimmed.startsWith('"') && trimmed.endsWith('"')) || (trimmed.startsWith("'") && trimmed.endsWith("'"))) {
    return trimmed.slice(1, -1);
  }
  return trimmed;
}

function matchSshPattern(pattern, str) {
  const re = "^" + pattern.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".") + "$";
  return new RegExp(re).test(str);
}

function matchesHostPatterns(patterns, alias) {
  let positive = false;
  for (const pat of patterns) {
    if (pat.startsWith("!")) {
      if (matchSshPattern(pat.slice(1), alias)) return false;
    } else if (matchSshPattern(pat, alias)) {
      positive = true;
    }
  }
  return positive;
}

function hasTokenOrEnv(value) {
  return typeof value === "string" && (/%/.test(value) || /\$\{/.test(value));
}

export function parseTarget(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) return { error: "Target is required (account@IP:port)" };
  const at = trimmed.lastIndexOf("@");
  if (at === -1) return { error: "Target must be in account@IP:port format" };
  const user = trimmed.slice(0, at);
  const rest = trimmed.slice(at + 1);
  if (!user) return { error: "Account (user) is required before @" };
  if (!rest) return { error: "Host is required after @" };

  let host = "";
  let port = 22;
  let portStr = null;

  if (rest.startsWith("[")) {
    const close = rest.indexOf("]");
    if (close === -1) return { error: "Invalid bracketed IPv6 host" };
    host = rest.slice(0, close + 1);
    const after = rest.slice(close + 1);
    if (after === "") {
      port = 22;
    } else if (after.startsWith(":")) {
      portStr = after.slice(1);
      if (!portStr) return { error: "Port is required after ':'" };
    } else {
      return { error: "Invalid port after host" };
    }
  } else {
    const firstColon = rest.indexOf(":");
    const lastColon = rest.lastIndexOf(":");
    if (firstColon === -1) {
      host = rest;
      port = 22;
    } else if (firstColon !== lastColon) {
      return { error: "Unbracketed IPv6 targets are not supported; use hostname or IPv4" };
    } else {
      host = rest.slice(0, firstColon);
      portStr = rest.slice(firstColon + 1);
      if (!host) return { error: "Host is required before ':'" };
      if (!portStr) return { error: "Port is required after ':'" };
    }
  }

  if (portStr !== null) {
    if (!/^\d+$/.test(portStr)) return { error: "Port must be 1-65535" };
    port = Number(portStr);
    if (!Number.isInteger(port) || port < 1 || port > 65535) return { error: "Port must be 1-65535" };
  }

  return { user, host, port };
}

export function remoteEntries(data) {
  if (Array.isArray(data?.entries)) return data.entries;
  return [
    ...(data?.remotes ?? []),
    ...(data?.docker_remotes ?? []),
    ...(data?.ssh_docker_remotes ?? []),
  ];
}

function validateSshPart(entry) {
  if (!entry.host || !entry.host.trim()) return "host is required";
  if (entry.host !== entry.host.trim()) return "host must not have leading/trailing whitespace";
  if (entry.host.startsWith("-")) return "host must not start with '-'";
  if (entry.host.startsWith("[")) return "Bracketed IPv6 targets are not supported by SSH transport";
  if (!/^[a-zA-Z0-9._-]+$/.test(entry.host)) return "host contains invalid characters";
  if (!entry.user || !entry.user.trim()) return "user is required";
  if (entry.user !== entry.user.trim()) return "user must not have leading/trailing whitespace";
  if (entry.user.startsWith("-")) return "user must not start with '-'";
  if (!/^[a-zA-Z0-9._-]+$/.test(entry.user)) return "user contains invalid characters";
  if (entry.key != null && entry.key !== "") {
    if (typeof entry.key !== "string") return "key must be a string";
    if (!entry.key.trim()) return "key must not be whitespace-only";
  }
  if (!Number.isInteger(entry.port) || entry.port < 1 || entry.port > 65535) return "port must be 1-65535";
  return null;
}

function validateDockerPart(container, user, userLabel = "user") {
  if (!container || !container.trim()) return "container is required";
  if (container !== container.trim()) return "container must not have leading/trailing whitespace";
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(container)) {
    return "container must start with an alphanumeric character and contain only letters, digits, '.', '_', or '-'";
  }
  if (user != null && user !== "") {
    if (typeof user !== "string") return `${userLabel} must be a string`;
    if (user !== user.trim()) return `${userLabel} must not have leading/trailing whitespace`;
    if (!/^[a-zA-Z0-9_][a-zA-Z0-9_.-]*(?::[a-zA-Z0-9_][a-zA-Z0-9_.-]*)?$/.test(user)) {
      return `${userLabel} must match <name-or-uid>[:<group-or-gid>]`;
    }
  }
  return null;
}

export function validateRemoteEntry(entry) {
  if (!entry.name || !entry.name.trim()) return "name is required";
  if (entry.name !== entry.name.trim()) return "name must not have leading/trailing whitespace";
  if (entry.kind === "docker") {
    return validateDockerPart(entry.container, entry.user, "user");
  }
  if (entry.kind === "ssh_docker") {
    return validateSshPart(entry) || validateDockerPart(entry.container, entry.container_user, "container_user");
  }
  return validateSshPart(entry);
}

export function findDuplicateName(data, name) {
  const entries = remoteEntries(data);
  const errors = data?.remote_errors ?? [];
  return entries.some((r) => r.name === name) || errors.some((e) => e.raw_name === name);
}

function emptyRemoteData() {
  return {
    remotes: [],
    docker_remotes: [],
    ssh_docker_remotes: [],
    entries: [],
    active_remote: null,
    remote_errors: [],
    active_remote_error: null,
    reconcile_state: { revision: 0, status: "idle", error: null },
  };
}

// An Include's files, as ssh finds them: ~ is home, a relative path is
// under ~/.ssh, and a pattern matches files (through sh; marks failedGlob on error).
async function includeFiles(value) {
  const paths = (value.match(/"[^"]*"|\S+/g) ?? [])
    .map((p) => p.replace(/^"|"$/g, ""))
    .map((p) => (p.startsWith("~/") ? `${home()}/${p.slice(2)}` : p.startsWith("/") || /^[a-z]:[\\/]/i.test(p) ? p : `${home()}/.ssh/${p}`));
  const files = [];
  let failedGlob = false;
  for (const p of paths) {
    if (!/[*?[]/.test(p)) {
      files.push(p);
      continue;
    }
    const glob = /^[a-z]:/i.test(p) ? p.replace(/\\/g, "/") : p;
    const r = await exec("sh", ["-c", 'IFS=; for p in "$@"; do for f in $p; do [ -f "$f" ] && printf "%s\\n" "$f"; done; done', "sh", glob]).catch(() => null);
    if (!r || r.code !== 0) {
      failedGlob = true;
      continue;
    }
    files.push(...(r.stdout ?? "").split("\n").filter(Boolean));
  }
  return { files, failedGlob };
}

async function parseSshLines(text, ctx, inheritedBlock = null, depth = 0) {
  if (text == null) return;
  let cur = inheritedBlock && inheritedBlock !== MATCH_SENTINEL
    ? { isGlobal: inheritedBlock.isGlobal, patterns: [...inheritedBlock.patterns], directives: [] }
    : inheritedBlock === MATCH_SENTINEL
      ? MATCH_SENTINEL
      : null;
  let curPushed = false;

  const pushDirective = (key, value) => {
    if (cur === MATCH_SENTINEL) return;
    if (cur === null) {
      cur = { isGlobal: true, patterns: ["*"], directives: [] };
      curPushed = false;
    }
    if (!curPushed) {
      ctx.blocks.push(cur);
      curPushed = true;
    }
    cur.directives.push({ key, value });
  };

  for (const raw of String(text).split(/\r?\n/)) {
    const trimmed = raw.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const m = trimmed.match(/^([^\s#=]+)\s*=?\s*(.*)$/);
    if (!m) continue;
    const key = m[1].toLowerCase();
    const rawValue = m[2].trim();
    if (key === "host") {
      const patterns = (rawValue.match(/"[^"]*"|\S+/g) ?? []).map(stripQuotes).filter(Boolean);
      cur = { isGlobal: false, patterns, directives: [] };
      curPushed = true;
      ctx.blocks.push(cur);
      for (const p of patterns) {
        if (!p.startsWith("!") && !/[*?]/.test(p) && !ctx.aliases.includes(p)) {
          ctx.aliases.push(p);
        }
      }
    } else if (key === "match") {
      ctx.hasMatch = true;
      cur = MATCH_SENTINEL;
      curPushed = false;
    } else if (key === "include") {
      if (depth >= 16) {
        ctx.hasUnresolvedInclude = true;
        continue;
      }
      const template = cur === MATCH_SENTINEL ? MATCH_SENTINEL : cur;
      const { files, failedGlob } = await includeFiles(rawValue);
      if (failedGlob) ctx.hasUnresolvedInclude = true;
      for (const f of files) {
        let included = null;
        try {
          included = await readTextFile(f);
        } catch {
          ctx.hasUnresolvedInclude = true;
          continue;
        }
        if (included == null) {
          ctx.hasUnresolvedInclude = true;
          continue;
        }
        await parseSshLines(included, ctx, template, depth + 1);
      }
      if (cur && cur !== MATCH_SENTINEL) {
        cur = { isGlobal: cur.isGlobal, patterns: [...cur.patterns], directives: [] };
        curPushed = false;
      }
    } else {
      pushDirective(key, stripQuotes(rawValue));
    }
  }
}

export async function parseConfig(text) {
  const ctx = { blocks: [], aliases: [], hasMatch: false, hasUnresolvedInclude: false };
  await parseSshLines(text, ctx, null, 0);
  return ctx.aliases.map((alias) => {
    let hostname = null;
    let user = null;
    let port = null;
    let rawPort = null;
    let portInvalid = false;
    const identityFiles = [];
    let identityNone = false;
    const unsupportedDirectives = [];

    for (const block of ctx.blocks) {
      if (!block.isGlobal && !matchesHostPatterns(block.patterns, alias)) continue;
      for (const { key, value } of block.directives) {
        if (!ALLOWED_SSH_CONFIG_DIRECTIVES.has(key)) {
          if (!unsupportedDirectives.includes(key)) unsupportedDirectives.push(key);
          continue;
        }
        if (key === "hostname" && hostname === null) hostname = value;
        else if (key === "user" && user === null) user = value;
        else if (key === "port" && port === null && !portInvalid) {
          rawPort = value;
          if (/^\d+$/.test(value) && Number(value) >= 1 && Number(value) <= 65535) {
            port = Number(value);
          } else {
            portInvalid = true;
          }
        } else if (key === "identityfile") {
          if (value.toLowerCase() === "none") identityNone = true;
          else if (value && !identityFiles.includes(value)) identityFiles.push(value);
        }
      }
    }

    return {
      alias,
      hostname,
      host: hostname ?? alias,
      user,
      port: portInvalid ? null : (port ?? 22),
      rawPort,
      portInvalid,
      identityFiles,
      identityNone,
      unsupportedDirectives,
      hasMatch: ctx.hasMatch,
      hasUnresolvedInclude: ctx.hasUnresolvedInclude,
    };
  });
}

export function assessHost(h) {
  if (h.hasUnresolvedInclude) {
    return { ok: false, focus: "target", reason: "SSH config has an unresolved Include; confirm fields before adding." };
  }
  if (h.hasMatch) {
    return { ok: false, focus: "target", reason: "SSH config contains Match blocks; confirm fields before adding." };
  }
  if (Array.isArray(h.unsupportedDirectives) && h.unsupportedDirectives.length > 0) {
    return {
      ok: false,
      focus: "target",
      reason: `SSH config uses directives outside {HostName, User, Port, IdentityFile} (${h.unsupportedDirectives.join(", ")}); confirm fields before adding.`,
    };
  }
  if (!h.user || !h.user.trim()) {
    return { ok: false, focus: "target", reason: "Missing SSH User; enter account@IP:port before adding." };
  }
  if (h.portInvalid) {
    return { ok: false, focus: "target", reason: `Invalid Port "${h.rawPort}"; enter a port from 1 to 65535.` };
  }
  if (hasTokenOrEnv(h.hostname) || hasTokenOrEnv(h.host) || hasTokenOrEnv(h.user)) {
    return { ok: false, focus: "target", reason: "SSH config uses % tokens or ${VAR} expansions; enter literal values." };
  }
  if (h.host.startsWith("[")) {
    return { ok: false, focus: "target", reason: "Bracketed IPv6 targets are not supported by SSH transport." };
  }
  if (h.identityNone) {
    return { ok: false, focus: "key", reason: "IdentityFile is set to none; confirm SSH key settings." };
  }
  if (h.identityFiles.length > 1) {
    return { ok: false, focus: "key", reason: `Multiple IdentityFile entries (${h.identityFiles.length}); confirm which key file to use.` };
  }
  if (h.identityFiles.length === 1 && hasTokenOrEnv(h.identityFiles[0])) {
    return { ok: false, focus: "key", reason: "IdentityFile uses % tokens or ${VAR} expansions; enter a literal path." };
  }
  const entry = {
    kind: "ssh",
    name: h.alias,
    host: h.host,
    port: h.port ?? 22,
    user: h.user,
    ...(h.identityFiles.length === 1 ? { key: h.identityFiles[0] } : {}),
  };
  const err = validateRemoteEntry(entry);
  if (err) return { ok: false, focus: "target", reason: err };
  return { ok: true, entry };
}

function rgb(hex) {
  const value = hex.slice(1, 7);
  return [0, 2, 4].map((offset) => parseInt(value.slice(offset, offset + 2), 16));
}

function mix(from, to, amount) {
  const end = rgb(to);
  return "#" + rgb(from).map((value, i) =>
    Math.round(value + (end[i] - value) * amount).toString(16).padStart(2, "0")
  ).join("");
}

function luminance(color) {
  const [r, g, b] = rgb(color).map((value) => {
    const channel = value / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a, b) {
  const light = Math.max(a, b);
  const dark = Math.min(a, b);
  return (light + 0.05) / (dark + 0.05);
}

export function surfaces(t) {
  const foregroundLuminance = luminance(t.foreground);
  const base = [t.background, t.popover, t.surface].find((color) =>
    color && contrast(foregroundLuminance, luminance(color)) >= 4.5
  ) ?? t.background;
  const dark = luminance(base) < 0.179;
  const tintInk = contrast(foregroundLuminance, luminance(base)) >= 4.5
    ? t.foreground : dark ? "#ffffff" : "#000000";
  const tint = (amount) => mix(base, tintInk, amount);
  const canvas = dark ? base : tint(0.033);
  const card = dark ? tint(0.055) : base;
  const canvasLuminance = luminance(canvas);
  const cardLuminance = luminance(card);
  const ink = cardLuminance < 0.179 ? "#ffffff" : "#000000";
  const readable = (color) => {
    if (!color) return ink;
    for (let step = 0; step < 10; step++) {
      const candidate = step === 0 ? color : mix(color, ink, step / 10);
      const light = luminance(candidate);
      if (contrast(light, canvasLuminance) >= 4.5 && contrast(light, cardLuminance) >= 4.5) return candidate;
    }
    return ink;
  };
  return {
    canvas,
    card,
    control: tint(dark ? 0.11 : 0.055),
    controlHover: tint(dark ? 0.17 : 0.095),
    foreground: readable(t.foreground),
    muted: readable(t.muted),
    dim: readable(tint(dark ? 0.55 : 0.61)),
    danger: readable(t.blocked),
    border: tint(dark ? 0.13 : 0.15),
    subtleBorder: tint(dark ? 0.08 : 0.10),
  };
}

export default class RemoteAdd extends View {
  init(_props, cx) {
    const options = props();
    this.fromSettings = options?.from === "settings";
    this.tab = options?.tab === "docker" || options?.tab === "ssh_docker" ? options.tab : "ssh";

    this.discoveryOwner = remote.newDiscoveryOwner?.() ?? "0";
    this.discoverySeq = 0;
    this.testOwner = remote.newDiscoveryOwner?.() ?? this.discoveryOwner;
    this.testSeq = 0;
    this.preCommitGen = 0;

    this.hosts = null;
    this.containers = null;
    this.dockerLoading = false;
    this.dockerError = null;
    this.dockerProbe = {};
    this.containerState = {};
    this.dockerAddedInSession = new Set();
    this.dockerGeneration = 0;

    // SSH + Docker tab state
    this.sdHostSelection = null; // { source: "saved" | "ssh_config" | "custom", id: string, label: string }
    this.sdCustomOpen = false;
    this.sdTarget = "";
    this.sdKeyValue = "";
    this.sdContainerValue = "";
    this.sdContainerUserValue = "";
    this.sdNameValue = "";
    this.sdNameEdited = false;
    this.sdTargetSnapshot = null; // frozen { label, host, port, user, key }
    this.sdContainers = null;
    this.sdLoading = false;
    this.sdVerifying = false;
    this.sdError = null;
    this.sdProbe = {}; // containerName -> "checking" | { ok: true, version } | { ok: false, error }
    this.sdContainerState = {}; // containerName -> "adding" | error string
    this.sdAddedInSession = new Set();

    this.remoteData = emptyRemoteData();
    this.lastDoneReconcileRevision = 0;
    this.refreshingDone = false;
    this.addedInSession = new Set();
    this.hostState = {};
    this.busy = false;
    this.saving = false;
    this.dismissing = false;
    this.loadError = null;
    this.formError = null;
    this.formHint = null;
    this.testResult = null;
    this.focused = null;

    this.target = "";
    this.keyValue = "";
    this.nameValue = "";
    this.nameEdited = false;

    this.containerValue = "";
    this.dockerUserValue = "";
    this.dockerNameValue = "";
    this.dockerNameEdited = false;

    this.targetInput = InputState.new({ placeholder: "alice@example.com:22" });
    this.keyInput = InputState.new({ placeholder: "Optional (uses ssh-agent / default keys)" });
    this.nameInput = InputState.new({ placeholder: "prod" });
    this.containerInput = InputState.new({ placeholder: "dev-box" });
    this.dockerUserInput = InputState.new({ placeholder: "alice or 1000:1000" });
    this.dockerNameInput = InputState.new({ placeholder: "dev-box" });

    this.sdTargetInput = InputState.new({ placeholder: "alice@example.com:22" });
    this.sdKeyInput = InputState.new({ placeholder: "Optional (uses ssh-agent / default keys)" });
    this.sdContainerInput = InputState.new({ placeholder: "dev-box" });
    this.sdContainerUserInput = InputState.new({ placeholder: "alice or 1000:1000" });
    this.sdNameInput = InputState.new({ placeholder: "prod/dev-box" });

    // SSH tab inputs
    this.targetInput.on("focus", (_e, cx) => { this.focused = "target"; cx.notify(); });
    this.targetInput.on("blur", (_e, cx) => { if (this.focused === "target") this.focused = null; cx.notify(); });
    this.targetInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.target = this.targetInput.value();
      this.invalidatePreCommit();
      if (!this.nameEdited) {
        const parsed = parseTarget(this.target);
        if (!parsed.error && parsed.host) {
          this.nameValue = parsed.host;
          this.nameInput.set_value(parsed.host);
        } else if (!this.target.trim()) {
          this.nameValue = "";
          this.nameInput.set_value("");
        }
      }
      cx.notify();
    });
    this.targetInput.on("submit", (_e, cx) => this.submitManual(cx));

    this.keyInput.on("focus", (_e, cx) => { this.focused = "key"; cx.notify(); });
    this.keyInput.on("blur", (_e, cx) => { if (this.focused === "key") this.focused = null; cx.notify(); });
    this.keyInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.keyValue = this.keyInput.value();
      this.invalidatePreCommit();
      cx.notify();
    });
    this.keyInput.on("submit", (_e, cx) => this.submitManual(cx));

    this.nameInput.on("focus", (_e, cx) => { this.focused = "name"; cx.notify(); });
    this.nameInput.on("blur", (_e, cx) => { if (this.focused === "name") this.focused = null; cx.notify(); });
    this.nameInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.nameValue = this.nameInput.value();
      this.nameEdited = true;
      this.invalidatePreCommit();
      cx.notify();
    });
    this.nameInput.on("submit", (_e, cx) => this.submitManual(cx));

    // Docker tab inputs
    this.containerInput.on("focus", (_e, cx) => { this.focused = "container"; cx.notify(); });
    this.containerInput.on("blur", (_e, cx) => { if (this.focused === "container") this.focused = null; cx.notify(); });
    this.containerInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.containerValue = this.containerInput.value();
      this.invalidatePreCommit();
      if (!this.dockerNameEdited) {
        const next = this.containerValue.trim();
        this.dockerNameValue = next;
        this.dockerNameInput.set_value(next);
      }
      cx.notify();
    });
    this.containerInput.on("submit", (_e, cx) => this.submitDockerManual(cx));

    this.dockerUserInput.on("focus", (_e, cx) => { this.focused = "dockerUser"; cx.notify(); });
    this.dockerUserInput.on("blur", (_e, cx) => { if (this.focused === "dockerUser") this.focused = null; cx.notify(); });
    this.dockerUserInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.dockerUserValue = this.dockerUserInput.value();
      this.invalidatePreCommit();
      cx.notify();
    });
    this.dockerUserInput.on("submit", (_e, cx) => this.submitDockerManual(cx));

    this.dockerNameInput.on("focus", (_e, cx) => { this.focused = "dockerName"; cx.notify(); });
    this.dockerNameInput.on("blur", (_e, cx) => { if (this.focused === "dockerName") this.focused = null; cx.notify(); });
    this.dockerNameInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.dockerNameValue = this.dockerNameInput.value();
      this.dockerNameEdited = true;
      this.invalidatePreCommit();
      cx.notify();
    });
    this.dockerNameInput.on("submit", (_e, cx) => this.submitDockerManual(cx));

    // SSH + Docker tab inputs
    const updateSdDefaultName = () => {
      if (this.sdNameEdited) return;
      const parsed = parseTarget(this.sdTarget);
      const container = this.sdContainerValue.trim();
      const hostLabel = this.sdHostSelection?.source !== "custom" && this.sdHostSelection?.label
        ? this.sdHostSelection.label
        : (!parsed.error ? parsed.host : "");
      const next = hostLabel && container ? `${hostLabel}/${container}` : "";
      this.sdNameValue = next;
      this.sdNameInput.set_value(next);
    };

    this.sdTargetInput.on("focus", (_e, cx) => { this.focused = "sdTarget"; cx.notify(); });
    this.sdTargetInput.on("blur", (_e, cx) => { if (this.focused === "sdTarget") this.focused = null; cx.notify(); });
    this.sdTargetInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.sdTarget = this.sdTargetInput.value();
      this.sdHostSelection = { source: "custom", id: "custom", label: "" };
      this.clearSshDockerDiscovery();
      this.invalidatePreCommit();
      updateSdDefaultName();
      cx.notify();
    });
    this.sdTargetInput.on("submit", (_e, cx) => this.submitSshDockerManual(cx));

    this.sdKeyInput.on("focus", (_e, cx) => { this.focused = "sdKey"; cx.notify(); });
    this.sdKeyInput.on("blur", (_e, cx) => { if (this.focused === "sdKey") this.focused = null; cx.notify(); });
    this.sdKeyInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.sdKeyValue = this.sdKeyInput.value();
      this.sdHostSelection = { source: "custom", id: "custom", label: "" };
      this.clearSshDockerDiscovery();
      this.invalidatePreCommit();
      cx.notify();
    });
    this.sdKeyInput.on("submit", (_e, cx) => this.submitSshDockerManual(cx));

    this.sdContainerInput.on("focus", (_e, cx) => { this.focused = "sdContainer"; cx.notify(); });
    this.sdContainerInput.on("blur", (_e, cx) => { if (this.focused === "sdContainer") this.focused = null; cx.notify(); });
    this.sdContainerInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.sdContainerValue = this.sdContainerInput.value();
      this.invalidatePreCommit();
      updateSdDefaultName();
      cx.notify();
    });
    this.sdContainerInput.on("submit", (_e, cx) => this.submitSshDockerManual(cx));

    this.sdContainerUserInput.on("focus", (_e, cx) => { this.focused = "sdContainerUser"; cx.notify(); });
    this.sdContainerUserInput.on("blur", (_e, cx) => { if (this.focused === "sdContainerUser") this.focused = null; cx.notify(); });
    this.sdContainerUserInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.sdContainerUserValue = this.sdContainerUserInput.value();
      this.invalidatePreCommit();
      cx.notify();
    });
    this.sdContainerUserInput.on("submit", (_e, cx) => this.submitSshDockerManual(cx));

    this.sdNameInput.on("focus", (_e, cx) => { this.focused = "sdName"; cx.notify(); });
    this.sdNameInput.on("blur", (_e, cx) => { if (this.focused === "sdName") this.focused = null; cx.notify(); });
    this.sdNameInput.on("change", (_e, cx) => {
      if (this.saving) return;
      this.sdNameValue = this.sdNameInput.value();
      this.sdNameEdited = true;
      this.invalidatePreCommit();
      cx.notify();
    });
    this.sdNameInput.on("submit", (_e, cx) => this.submitSshDockerManual(cx));

    this.handle = cx.focus_handle();
    this.handle.focus();
    cx.timer.after(150, () => {
      if (!this.focused && !this.dismissing) {
        if (this.tab === "docker") this.containerInput.focus();
        else if (this.tab === "ssh_docker" && this.sdCustomOpen) this.sdTargetInput.focus();
        else if (this.tab === "ssh") this.targetInput.focus();
      }
    });
    cx.spawn(async (cx) => {
      try {
        this.hosts = await parseConfig(await readTextFile(`${home()}/.ssh/config`).catch(() => null));
      } catch {
        this.hosts = [];
      }
      if (this.dismissing) return;
      try {
        await this.refresh();
      } catch (e) {
        this.loadError = String(e?.message || e);
      }
      cx.notify();
    });
    if (this.tab === "docker") {
      this.loadDockerContainers(cx);
    }
  }

  async close() {
    this.dismissing = true;
    this.dockerGeneration++;
    this.preCommitGen++;
    remote.cancelDiscovery?.(this.discoveryOwner);
    if (this.testOwner && this.testOwner !== this.discoveryOwner) {
      remote.cancelDiscovery?.(this.testOwner);
    }
  }

  nextTestSeq() {
    if (this.testSeq > 0) {
      remote.cancelDiscovery?.(this.testOwner, this.testSeq);
    }
    this.testSeq += 1;
    return this.testSeq;
  }

  cancelTestDiscovery() {
    if (this.testSeq > 0) {
      remote.cancelDiscovery?.(this.testOwner, this.testSeq);
    }
    this.testSeq += 1;
  }

  nextDiscoverySeq() {
    if (this.discoverySeq > 0) {
      remote.cancelDiscovery?.(this.discoveryOwner, this.discoverySeq);
    }
    this.discoverySeq += 1;
    return this.discoverySeq;
  }

  cancelCurrentDiscovery() {
    if (this.discoverySeq > 0) {
      remote.cancelDiscovery?.(this.discoveryOwner, this.discoverySeq);
    }
    this.discoverySeq += 1;
    this.sdLoading = false;
    this.sdVerifying = false;
  }

  clearSshDockerDiscovery() {
    this.cancelCurrentDiscovery();
    this.sdTargetSnapshot = null;
    this.sdContainers = null;
    this.sdProbe = {};
    this.sdContainerState = {};
    this.sdError = null;
  }

  invalidatePreCommit() {
    this.preCommitGen += 1;
    this.cancelTestDiscovery();
    this.testResult = null;
    this.formError = null;
  }

  async refresh() {
    const data = await remote.load();
    this.remoteData = data ?? emptyRemoteData();
    this.loadError = null;
    const rev = this.remoteData?.reconcile_state?.revision ?? 0;
    if (this.remoteData?.reconcile_state?.status === "done" && rev > this.lastDoneReconcileRevision) {
      this.lastDoneReconcileRevision = rev;
    }
    return this.remoteData;
  }

  retryRefresh(cx) {
    if (this.busy || this.saving) return;
    this.busy = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        await this.refresh();
      } catch (e) {
        this.loadError = String(e?.message || e);
      } finally {
        this.busy = false;
        cx.notify();
      }
    });
  }

  retryReconcile(revision, cx) {
    if (this.busy || this.saving) return;
    this.busy = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        await remote.reconcileRetry(revision);
        await this.refresh().catch(() => {});
      } catch (e) {
        this.loadError = `Retry failed: ${String(e?.message || e)}`;
      } finally {
        this.busy = false;
        cx.notify();
      }
    });
  }

  selectTab(tab, cx) {
    if (this.saving || this.tab === tab) return;
    this.cancelCurrentDiscovery();
    this.dockerGeneration++;
    this.invalidatePreCommit();
    this.tab = tab;
    this.formHint = null;
    this.hostState = {};
    if (tab === "ssh") {
      this.containerInput.blur();
      this.dockerUserInput.blur();
      this.dockerNameInput.blur();
      this.sdTargetInput.blur();
      this.sdKeyInput.blur();
      this.sdContainerInput.blur();
      this.sdContainerUserInput.blur();
      this.sdNameInput.blur();
      this.focused = "target";
      this.targetInput.focus(cx);
    } else if (tab === "docker") {
      this.targetInput.blur();
      this.keyInput.blur();
      this.nameInput.blur();
      this.sdTargetInput.blur();
      this.sdKeyInput.blur();
      this.sdContainerInput.blur();
      this.sdContainerUserInput.blur();
      this.sdNameInput.blur();
      this.focused = "container";
      this.containerInput.focus(cx);
      if (this.containers === null && !this.dockerLoading) {
        this.loadDockerContainers(cx);
      }
    } else {
      this.targetInput.blur();
      this.keyInput.blur();
      this.nameInput.blur();
      this.containerInput.blur();
      this.dockerUserInput.blur();
      this.dockerNameInput.blur();
      this.focused = null;
      if (this.sdCustomOpen) {
        this.focused = "sdTarget";
        this.sdTargetInput.focus(cx);
      }
    }
    cx.notify();
  }

  loadDockerContainers(cx) {
    if (this.saving) return;
    const gen = ++this.dockerGeneration;
    this.dockerLoading = true;
    this.dockerError = null;
    cx.notify();

    cx.spawn(async (cx) => {
      let list;
      try {
        list = await remote.listDockerContainers();
      } catch (e) {
        if (this.dismissing || gen !== this.dockerGeneration) return;
        this.containers = [];
        this.dockerProbe = {};
        this.dockerError = String(e?.message || e);
        this.dockerLoading = false;
        cx.notify();
        return;
      }

      if (this.dismissing || gen !== this.dockerGeneration) return;
      this.containers = Array.isArray(list) ? list : [];
      this.dockerError = null;
      this.dockerProbe = Object.fromEntries(this.containers.map((c) => [c.name, "checking"]));
      this.dockerLoading = false;
      cx.notify();

      const queue = [...this.containers];
      const workerCount = Math.min(DOCKER_PROBE_CONCURRENCY, queue.length);
      const workers = Array.from({ length: workerCount }, async () => {
        while (queue.length > 0) {
          if (this.dismissing || gen !== this.dockerGeneration) return;
          const c = queue.shift();
          if (!c) return;
          const probeEntry = { kind: "docker", name: c.name, container: c.name };
          const validErr = validateRemoteEntry(probeEntry);
          if (validErr) {
            if (this.dismissing || gen !== this.dockerGeneration) return;
            this.dockerProbe[c.name] = { ok: false, error: validErr };
            cx.notify();
            continue;
          }
          try {
            const res = await remote.testConnection(probeEntry, { timeoutMs: DOCKER_PROBE_TIMEOUT_MS });
            if (this.dismissing || gen !== this.dockerGeneration) return;
            this.dockerProbe[c.name] = res?.ok
              ? { ok: true, version: res.version }
              : { ok: false, error: res?.error || "hc unavailable" };
          } catch (e) {
            if (this.dismissing || gen !== this.dockerGeneration) return;
            this.dockerProbe[c.name] = { ok: false, error: String(e?.message || e) };
          }
          cx.notify();
        }
      });
      await Promise.all(workers);
    });
  }

  dismiss(_cx) {
    if (this.dismissing || this.saving) return;
    this.dismissing = true;
    this.dockerGeneration++;
    this.preCommitGen++;
    remote.cancelDiscovery?.(this.discoveryOwner);
    if (this.testOwner && this.testOwner !== this.discoveryOwner) {
      remote.cancelDiscovery?.(this.testOwner);
    }
    closeOverlay(props().overlay);
    if (this.fromSettings) run("app.settings", { section: "remote" });
  }

  onKey(e, cx) {
    if (e.key === "escape") {
      if (!this.saving) this.dismiss(cx);
      cx.stop_propagation();
    }
  }

  // ---- SSH tab --------------------------------------------------------------

  prefillManual(h, reason, focusField, cx) {
    const port = h.portInvalid ? (h.rawPort ?? "") : String(h.port ?? 22);
    const target = `${h.user ?? ""}@${h.host ?? h.alias}${port ? `:${port}` : ""}`;
    const key = h.identityFiles?.[0] ?? "";
    const name = h.alias ?? "";

    this.invalidatePreCommit();
    this.target = target;
    this.keyValue = key;
    this.nameValue = name;
    this.nameEdited = true;
    this.targetInput.set_value(target);
    this.keyInput.set_value(key);
    this.nameInput.set_value(name);
    this.formHint = reason;
    this.formError = null;
    this.testResult = null;
    this.focused = focusField || "target";

    if (this.focused === "key") this.keyInput.focus(cx);
    else if (this.focused === "name") this.nameInput.focus(cx);
    else this.targetInput.focus(cx);
    cx.notify();
  }

  selectHost(h, cx) {
    if (this.saving || this.busy || this.hostState[h.alias] === "adding" || this.hostState[h.alias] === "verifying") return;
    const check = assessHost(h);
    if (!check.ok) {
      this.prefillManual(h, check.reason, check.focus, cx);
      return;
    }

    const seq = this.nextDiscoverySeq();
    const gen = this.preCommitGen;
    this.hostState[h.alias] = "verifying";
    cx.notify();

    cx.spawn(async (cx) => {
      // Layer 2: off-UI-thread ordered full `ssh -G` equivalence verification
      const spec = {
        host: check.entry.host,
        port: check.entry.port,
        user: check.entry.user,
        ...(check.entry.key ? { key: check.entry.key } : {}),
      };
      let eq;
      try {
        eq = await remote.checkSshConfigEquivalence(h.alias, spec, { owner: this.discoveryOwner, seq });
      } catch (e) {
        if (this.dismissing || seq !== this.discoverySeq || gen !== this.preCommitGen || this.tab !== "ssh") {
          delete this.hostState[h.alias];
          return;
        }
        delete this.hostState[h.alias];
        this.prefillManual(h, `Could not verify SSH config equivalence: ${String(e?.message || e)}`, "target", cx);
        return;
      }

      if (this.dismissing || eq?.cancelled || seq !== this.discoverySeq || gen !== this.preCommitGen || this.tab !== "ssh") {
        delete this.hostState[h.alias];
        cx.notify();
        return;
      }

      if (!eq?.equivalent) {
        delete this.hostState[h.alias];
        this.prefillManual(h, eq?.reason || "Effective SSH config differs from literal target; confirm fields before adding.", "target", cx);
        return;
      }

      let fresh;
      try {
        fresh = await remote.load();
      } catch (e) {
        if (this.dismissing || seq !== this.discoverySeq || gen !== this.preCommitGen) return;
        this.hostState[h.alias] = `Failed to verify existing remotes: ${String(e?.message || e)}`;
        cx.notify();
        return;
      }

      if (this.dismissing || seq !== this.discoverySeq || gen !== this.preCommitGen || this.tab !== "ssh") {
        delete this.hostState[h.alias];
        cx.notify();
        return;
      }

      if (findDuplicateName(fresh, check.entry.name)) {
        delete this.hostState[h.alias];
        this.prefillManual(h, `A remote named "${check.entry.name}" already exists; choose a different name.`, "name", cx);
        return;
      }

      this.hostState[h.alias] = "adding";
      this.saving = true;
      this.busy = true;
      cx.notify();

      try {
        const res = await remote.saveRemote(check.entry, null, { createOnly: true, reconcile: true });
        if (res && res.error) throw new Error(res.error);
      } catch (e) {
        this.hostState[h.alias] = String(e?.message || e);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      delete this.hostState[h.alias];
      this.addedInSession.add(h.alias);
      this.saving = false;
      this.busy = false;
      try {
        await this.refresh();
      } catch (e) {
        this.loadError = `Saved, but failed to reload remotes: ${String(e?.message || e)}`;
      }
      cx.notify();
    });
  }

  browseKey(cx, forSshDocker = false) {
    if (this.saving) return;
    const gen = this.preCommitGen;
    const tab = this.tab;
    cx.spawn(async (cx) => {
      try {
        const picked = await pickFiles({ prompt: "Select SSH key" });
        if (this.dismissing || this.saving || gen !== this.preCommitGen || this.tab !== tab) return;
        if (picked && picked.length) {
          this.invalidatePreCommit();
          if (forSshDocker) {
            this.sdKeyValue = picked[0];
            this.sdKeyInput.set_value(picked[0]);
            this.sdHostSelection = { source: "custom", id: "custom", label: "" };
            this.clearSshDockerDiscovery();
          } else {
            this.keyValue = picked[0];
            this.keyInput.set_value(picked[0]);
          }
          cx.notify();
        }
      } catch (e) {
        if (this.dismissing || this.saving || gen !== this.preCommitGen || this.tab !== tab) return;
        this.formError = `File picker failed: ${String(e?.message || e)}`;
        cx.notify();
      }
    });
  }

  buildManualEntry({ allowDefaultName = true } = {}) {
    const parsed = parseTarget(this.target);
    if (parsed.error) return { error: parsed.error };
    const rawKey = String(this.keyValue ?? "");
    if (rawKey !== "" && !rawKey.trim()) return { error: "key must not be whitespace-only" };
    const rawName = String(this.nameValue ?? "");
    if (rawName !== rawName.trim()) return { error: "name must not have leading/trailing whitespace" };
    const name = rawName.trim() || (allowDefaultName ? parsed.host : "");
    const entry = {
      kind: "ssh",
      name,
      host: parsed.host,
      port: parsed.port,
      user: parsed.user,
      ...(rawKey ? { key: rawKey } : {}),
    };
    const err = validateRemoteEntry(entry);
    if (err) return { error: err };
    return { entry };
  }

  testManual(cx) {
    if (this.saving || this.busy || this.testResult?.status === "testing") return;
    const { entry, error } = this.buildManualEntry();
    if (error) {
      this.formError = error;
      cx.notify();
      return;
    }
    const gen = this.preCommitGen;
    const tab = this.tab;
    const seq = this.nextTestSeq();
    this.formError = null;
    this.testResult = { status: "testing" };
    cx.notify();

    cx.spawn(async (cx) => {
      try {
        const result = await remote.testConnection(entry, {
          timeoutMs: SSH_DOCKER_PROBE_TIMEOUT_MS,
          discovery: { owner: this.testOwner, seq },
        });
        if (this.dismissing || result?.cancelled || seq !== this.testSeq || gen !== this.preCommitGen || this.tab !== tab) return;
        this.testResult = result?.ok
          ? { status: "ok", message: `Connected (${result.version})` }
          : { status: "error", message: result?.error || "Connection failed" };
      } catch (e) {
        if (this.dismissing || seq !== this.testSeq || gen !== this.preCommitGen || this.tab !== tab) return;
        this.testResult = { status: "error", message: String(e?.message || e) };
      }
      cx.notify();
    });
  }

  submitManual(cx) {
    if (this.saving || this.busy) return;
    const { entry, error } = this.buildManualEntry();
    if (error) {
      this.formError = error;
      cx.notify();
      return;
    }

    this.cancelCurrentDiscovery();
    this.saving = true;
    this.busy = true;
    this.formError = null;
    cx.notify();

    cx.spawn(async (cx) => {
      let fresh;
      try {
        fresh = await remote.load();
      } catch (e) {
        this.formError = `Failed to verify existing remotes: ${String(e?.message || e)}`;
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      if (findDuplicateName(fresh, entry.name)) {
        this.formError = `A remote named "${entry.name}" already exists`;
        this.focused = "name";
        this.nameInput.focus(cx);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      try {
        const res = await remote.saveRemote(entry, null, { createOnly: true, reconcile: true });
        if (res && res.error) throw new Error(res.error);
      } catch (e) {
        this.formError = String(e?.message || e);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      this.addedInSession.add(entry.name);
      this.formHint = null;
      this.formError = null;
      this.testResult = null;
      this.target = "";
      this.keyValue = "";
      this.nameValue = "";
      this.nameEdited = false;
      this.targetInput.set_value("");
      this.keyInput.set_value("");
      this.nameInput.set_value("");
      this.saving = false;
      this.busy = false;

      try {
        await this.refresh();
      } catch (e) {
        this.loadError = `Saved, but failed to reload remotes: ${String(e?.message || e)}`;
      }
      cx.notify();
    });
  }

  // ---- Docker tab -----------------------------------------------------------

  selectContainer(c, cx) {
    const probe = this.dockerProbe[c.name];
    if (this.saving || this.busy || this.containerState[c.name] === "adding" || !probe?.ok) return;

    this.containerState[c.name] = "adding";
    this.saving = true;
    this.busy = true;
    cx.notify();

    cx.spawn(async (cx) => {
      let fresh;
      try {
        fresh = await remote.load();
      } catch (e) {
        this.containerState[c.name] = `Failed to verify existing remotes: ${String(e?.message || e)}`;
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      if (findDuplicateName(fresh, c.name)) {
        this.containerState[c.name] = `A remote named "${c.name}" already exists`;
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      const entry = { kind: "docker", name: c.name, container: c.name };
      try {
        const res = await remote.saveRemote(entry, null, { createOnly: true, reconcile: true });
        if (res && res.error) throw new Error(res.error);
      } catch (e) {
        this.containerState[c.name] = String(e?.message || e);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      delete this.containerState[c.name];
      this.dockerAddedInSession.add(c.name);
      this.saving = false;
      this.busy = false;

      try {
        await this.refresh();
      } catch (e) {
        this.loadError = `Saved, but failed to reload remotes: ${String(e?.message || e)}`;
      }
      cx.notify();
    });
  }

  buildDockerManualEntry() {
    const rawContainer = String(this.containerValue ?? "");
    const rawUser = String(this.dockerUserValue ?? "");
    const rawName = String(this.dockerNameValue ?? "");
    if (rawContainer !== rawContainer.trim()) return { error: "container must not have leading/trailing whitespace" };
    if (rawUser !== "" && rawUser !== rawUser.trim()) return { error: "user must not have leading/trailing whitespace" };
    if (rawName !== rawName.trim()) return { error: "name must not have leading/trailing whitespace" };
    const container = rawContainer.trim();
    const name = rawName.trim() || container;
    const entry = {
      kind: "docker",
      name,
      container,
      ...(rawUser ? { user: rawUser } : {}),
    };
    const err = validateRemoteEntry(entry);
    if (err) return { error: err };
    return { entry };
  }

  testDockerManual(cx) {
    if (this.saving || this.busy || this.testResult?.status === "testing") return;
    const { entry, error } = this.buildDockerManualEntry();
    if (error) {
      this.formError = error;
      cx.notify();
      return;
    }
    const gen = this.preCommitGen;
    const tab = this.tab;
    const seq = this.nextTestSeq();
    this.formError = null;
    this.testResult = { status: "testing" };
    cx.notify();

    cx.spawn(async (cx) => {
      try {
        const result = await remote.testConnection(entry, {
          timeoutMs: DOCKER_PROBE_TIMEOUT_MS,
          discovery: { owner: this.testOwner, seq },
        });
        if (this.dismissing || result?.cancelled || seq !== this.testSeq || gen !== this.preCommitGen || this.tab !== tab) return;
        this.testResult = result?.ok
          ? { status: "ok", message: `Connected (${result.version})` }
          : { status: "error", message: result?.error || "Connection failed" };
      } catch (e) {
        if (this.dismissing || seq !== this.testSeq || gen !== this.preCommitGen || this.tab !== tab) return;
        this.testResult = { status: "error", message: String(e?.message || e) };
      }
      cx.notify();
    });
  }

  submitDockerManual(cx) {
    if (this.saving || this.busy) return;
    const { entry, error } = this.buildDockerManualEntry();
    if (error) {
      this.formError = error;
      cx.notify();
      return;
    }

    this.saving = true;
    this.busy = true;
    this.formError = null;
    cx.notify();

    cx.spawn(async (cx) => {
      let fresh;
      try {
        fresh = await remote.load();
      } catch (e) {
        this.formError = `Failed to verify existing remotes: ${String(e?.message || e)}`;
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      if (findDuplicateName(fresh, entry.name)) {
        this.formError = `A remote named "${entry.name}" already exists`;
        this.focused = "dockerName";
        this.dockerNameInput.focus(cx);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      try {
        const res = await remote.saveRemote(entry, null, { createOnly: true, reconcile: true });
        if (res && res.error) throw new Error(res.error);
      } catch (e) {
        this.formError = String(e?.message || e);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      this.dockerAddedInSession.add(entry.name);
      this.formHint = null;
      this.formError = null;
      this.testResult = null;
      this.containerValue = "";
      this.dockerUserValue = "";
      this.dockerNameValue = "";
      this.dockerNameEdited = false;
      this.containerInput.set_value("");
      this.dockerUserInput.set_value("");
      this.dockerNameInput.set_value("");
      this.saving = false;
      this.busy = false;

      try {
        await this.refresh();
      } catch (e) {
        this.loadError = `Saved, but failed to reload remotes: ${String(e?.message || e)}`;
      }
      cx.notify();
    });
  }

  // ---- SSH + Docker tab -----------------------------------------------------

  savedSshRemotes() {
    return remoteEntries(this.remoteData).filter((r) => !r.kind || r.kind === "ssh");
  }

  prefillSshDockerCustom(h, reason, focusField, cx) {
    this.clearSshDockerDiscovery();
    this.invalidatePreCommit();
    this.sdCustomOpen = true;
    this.sdHostSelection = { source: "custom", id: "custom", label: h?.alias ?? "" };
    if (h) {
      const port = h.portInvalid ? (h.rawPort ?? "") : String(h.port ?? 22);
      const target = `${h.user ?? ""}@${h.host ?? h.alias}${port ? `:${port}` : ""}`;
      const key = h.identityFiles?.[0] ?? "";
      this.sdTarget = target;
      this.sdKeyValue = key;
      this.sdTargetInput.set_value(target);
      this.sdKeyInput.set_value(key);
    }
    this.formHint = reason;
    this.formError = null;
    this.focused = focusField === "key" ? "sdKey" : "sdTarget";
    if (this.focused === "sdKey") this.sdKeyInput.focus(cx);
    else this.sdTargetInput.focus(cx);
    cx.notify();
  }

  selectSshDockerSavedHost(r, cx) {
    if (this.saving) return;
    this.invalidatePreCommit();
    this.formHint = null;
    this.sdCustomOpen = false;
    this.sdHostSelection = { source: "saved", id: `saved:${r.name}`, label: r.name };
    const target = `${r.user}@${r.host}:${r.port ?? 22}`;
    this.sdTarget = target;
    this.sdKeyValue = r.key ?? "";
    this.sdTargetInput.set_value(target);
    this.sdKeyInput.set_value(r.key ?? "");

    const snapshot = Object.freeze({
      label: r.name,
      host: r.host,
      port: r.port ?? 22,
      user: r.user,
      ...(r.key ? { key: r.key } : {}),
    });
    this.discoverSshDockerContainers(snapshot, cx);
  }

  selectSshDockerConfigHost(h, cx) {
    if (this.saving) return;
    const check = assessHost(h);
    if (!check.ok) {
      this.prefillSshDockerCustom(h, check.reason, check.focus, cx);
      return;
    }

    this.invalidatePreCommit();
    this.formHint = null;
    this.sdCustomOpen = false;
    this.sdHostSelection = { source: "ssh_config", id: `cfg:${h.alias}`, label: h.alias };
    const target = `${check.entry.user}@${check.entry.host}:${check.entry.port ?? 22}`;
    this.sdTarget = target;
    this.sdKeyValue = check.entry.key ?? "";
    this.sdTargetInput.set_value(target);
    this.sdKeyInput.set_value(check.entry.key ?? "");

    const seq = this.nextDiscoverySeq();
    this.sdVerifying = true;
    this.sdLoading = false;
    this.sdContainers = null;
    this.sdProbe = {};
    this.sdError = null;
    this.sdTargetSnapshot = null;
    cx.notify();

    const spec = {
      host: check.entry.host,
      port: check.entry.port,
      user: check.entry.user,
      ...(check.entry.key ? { key: check.entry.key } : {}),
    };

    cx.spawn(async (cx) => {
      let eq;
      try {
        eq = await remote.checkSshConfigEquivalence(h.alias, spec, { owner: this.discoveryOwner, seq });
      } catch (e) {
        if (this.dismissing || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
        this.sdVerifying = false;
        this.prefillSshDockerCustom(h, `Could not verify SSH config equivalence: ${String(e?.message || e)}`, "target", cx);
        return;
      }

      if (this.dismissing || eq?.cancelled || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
      this.sdVerifying = false;

      if (!eq?.equivalent) {
        this.prefillSshDockerCustom(
          h,
          eq?.reason || "Effective SSH config differs from literal target; confirm fields and click List containers.",
          "target",
          cx,
        );
        return;
      }

      const snapshot = Object.freeze({
        label: h.alias,
        host: check.entry.host,
        port: check.entry.port ?? 22,
        user: check.entry.user,
        ...(check.entry.key ? { key: check.entry.key } : {}),
      });
      this.discoverSshDockerContainers(snapshot, cx, seq);
    });
  }

  selectSshDockerCustom(cx) {
    if (this.saving) return;
    this.clearSshDockerDiscovery();
    this.invalidatePreCommit();
    this.sdCustomOpen = true;
    this.sdHostSelection = { source: "custom", id: "custom", label: "" };
    this.formHint = "Enter SSH target and optional key file, then click List containers.";
    this.focused = "sdTarget";
    this.sdTargetInput.focus(cx);
    cx.notify();
  }

  refreshSshDockerContainers(cx) {
    if (this.saving) return;
    const parsed = parseTarget(this.sdTarget);
    if (parsed.error) {
      this.formError = parsed.error;
      cx.notify();
      return;
    }
    const rawKey = String(this.sdKeyValue ?? "");
    if (rawKey !== "" && !rawKey.trim()) {
      this.formError = "key must not be whitespace-only";
      cx.notify();
      return;
    }
    const sshErr = validateSshPart({
      host: parsed.host,
      port: parsed.port,
      user: parsed.user,
      ...(rawKey ? { key: rawKey } : {}),
    });
    if (sshErr) {
      this.formError = sshErr;
      cx.notify();
      return;
    }
    this.formError = null;
    const label = (this.sdHostSelection?.source !== "custom" && this.sdHostSelection?.label)
      ? this.sdHostSelection.label
      : parsed.host;
    const snapshot = Object.freeze({
      label,
      host: parsed.host,
      port: parsed.port,
      user: parsed.user,
      ...(rawKey ? { key: rawKey } : {}),
    });
    this.discoverSshDockerContainers(snapshot, cx);
  }

  discoverSshDockerContainers(snapshot, cx, reuseSeq = null) {
    const seq = reuseSeq ?? this.nextDiscoverySeq();
    this.sdTargetSnapshot = snapshot;
    this.sdVerifying = false;
    this.sdLoading = true;
    this.sdError = null;
    this.sdContainers = null;
    this.sdProbe = {};
    this.sdContainerState = {};
    cx.notify();

    const spec = {
      host: snapshot.host,
      port: snapshot.port,
      user: snapshot.user,
      ...(snapshot.key ? { key: snapshot.key } : {}),
    };

    cx.spawn(async (cx) => {
      let list;
      try {
        list = await remote.listSshDockerContainers(spec, {
          owner: this.discoveryOwner,
          seq,
          timeoutMs: SSH_DOCKER_PROBE_TIMEOUT_MS,
        });
      } catch (e) {
        if (this.dismissing || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
        this.sdContainers = [];
        this.sdProbe = {};
        this.sdError = String(e?.message || e);
        this.sdLoading = false;
        cx.notify();
        return;
      }

      if (this.dismissing || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
      this.sdContainers = Array.isArray(list) ? list : [];
      this.sdError = null;
      this.sdProbe = Object.fromEntries(this.sdContainers.map((c) => [c.name, "checking"]));
      this.sdLoading = false;
      cx.notify();

      const queue = [...this.sdContainers];
      const workerCount = Math.min(SSH_DOCKER_PROBE_CONCURRENCY, queue.length);
      const workers = Array.from({ length: workerCount }, async () => {
        while (queue.length > 0) {
          if (this.dismissing || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
          const c = queue.shift();
          if (!c) return;
          const probeEntry = {
            kind: "ssh_docker",
            name: `${snapshot.label}/${c.name}`,
            host: snapshot.host,
            port: snapshot.port,
            user: snapshot.user,
            ...(snapshot.key ? { key: snapshot.key } : {}),
            container: c.name,
          };
          const validErr = validateRemoteEntry(probeEntry);
          if (validErr) {
            if (this.dismissing || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
            this.sdProbe[c.name] = { ok: false, error: validErr };
            cx.notify();
            continue;
          }
          try {
            const res = await remote.testConnection(probeEntry, {
              timeoutMs: SSH_DOCKER_PROBE_TIMEOUT_MS,
              discovery: { owner: this.discoveryOwner, seq },
            });
            if (this.dismissing || res?.cancelled || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
            this.sdProbe[c.name] = res?.ok
              ? { ok: true, version: res.version }
              : { ok: false, error: res?.error || "hc unavailable" };
          } catch (e) {
            if (this.dismissing || seq !== this.discoverySeq || this.tab !== "ssh_docker") return;
            this.sdProbe[c.name] = { ok: false, error: String(e?.message || e) };
          }
          cx.notify();
        }
      });
      await Promise.all(workers);
    });
  }

  selectSshDockerContainer(c, snapshot, cx) {
    const probe = this.sdProbe[c.name];
    if (this.saving || this.busy || !snapshot || this.sdContainerState[c.name] === "adding" || !probe?.ok) return;

    const defaultName = `${snapshot.label}/${c.name}`;
    const entry = {
      kind: "ssh_docker",
      name: defaultName,
      host: snapshot.host,
      port: snapshot.port,
      user: snapshot.user,
      ...(snapshot.key ? { key: snapshot.key } : {}),
      container: c.name,
    };

    const seq = this.discoverySeq;
    const gen = this.preCommitGen;
    this.sdContainerState[c.name] = "adding";
    this.saving = true;
    this.busy = true;
    cx.notify();

    cx.spawn(async (cx) => {
      let fresh;
      try {
        fresh = await remote.load();
      } catch (e) {
        this.sdContainerState[c.name] = `Failed to verify existing remotes: ${String(e?.message || e)}`;
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      if (this.dismissing || seq !== this.discoverySeq || gen !== this.preCommitGen) {
        delete this.sdContainerState[c.name];
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      if (findDuplicateName(fresh, entry.name)) {
        delete this.sdContainerState[c.name];
        this.saving = false;
        this.busy = false;
        this.sdCustomOpen = true;
        const targetStr = `${snapshot.user}@${snapshot.host}:${snapshot.port}`;
        this.sdTarget = targetStr;
        this.sdKeyValue = snapshot.key ?? "";
        this.sdContainerValue = c.name;
        this.sdContainerUserValue = "";
        this.sdNameValue = entry.name;
        this.sdNameEdited = true;
        this.sdTargetInput.set_value(targetStr);
        this.sdKeyInput.set_value(snapshot.key ?? "");
        this.sdContainerInput.set_value(c.name);
        this.sdContainerUserInput.set_value("");
        this.sdNameInput.set_value(entry.name);
        this.formHint = `A remote named "${entry.name}" already exists; choose a different name.`;
        this.focused = "sdName";
        this.sdNameInput.focus(cx);
        cx.notify();
        return;
      }

      try {
        const res = await remote.saveRemote(entry, null, { createOnly: true, reconcile: true });
        if (res && res.error) throw new Error(res.error);
      } catch (e) {
        this.sdContainerState[c.name] = String(e?.message || e);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      delete this.sdContainerState[c.name];
      this.sdAddedInSession.add(`${snapshot.label}/${c.name}`);
      this.saving = false;
      this.busy = false;

      try {
        await this.refresh();
      } catch (e) {
        this.loadError = `Saved, but failed to reload remotes: ${String(e?.message || e)}`;
      }
      cx.notify();
    });
  }

  buildSshDockerManualEntry() {
    const parsed = parseTarget(this.sdTarget);
    if (parsed.error) return { error: parsed.error };
    const rawKey = String(this.sdKeyValue ?? "");
    if (rawKey !== "" && !rawKey.trim()) return { error: "key must not be whitespace-only" };
    const rawContainer = String(this.sdContainerValue ?? "");
    const rawCu = String(this.sdContainerUserValue ?? "");
    const rawName = String(this.sdNameValue ?? "");
    if (rawContainer !== rawContainer.trim()) return { error: "container must not have leading/trailing whitespace" };
    if (rawCu !== "" && rawCu !== rawCu.trim()) return { error: "container_user must not have leading/trailing whitespace" };
    if (rawName !== rawName.trim()) return { error: "name must not have leading/trailing whitespace" };
    const container = rawContainer.trim();
    const hostLabel = (this.sdHostSelection?.source !== "custom" && this.sdHostSelection?.label)
      ? this.sdHostSelection.label
      : parsed.host;
    const name = rawName.trim() || (container ? `${hostLabel}/${container}` : "");
    const entry = {
      kind: "ssh_docker",
      name,
      host: parsed.host,
      port: parsed.port,
      user: parsed.user,
      ...(rawKey ? { key: rawKey } : {}),
      container,
      ...(rawCu ? { container_user: rawCu } : {}),
    };
    const err = validateRemoteEntry(entry);
    if (err) return { error: err };
    return { entry };
  }

  testSshDockerManual(cx) {
    if (this.saving || this.busy || this.testResult?.status === "testing") return;
    const { entry, error } = this.buildSshDockerManualEntry();
    if (error) {
      this.formError = error;
      cx.notify();
      return;
    }
    const gen = this.preCommitGen;
    const tab = this.tab;
    const seq = this.nextTestSeq();
    this.formError = null;
    this.testResult = { status: "testing" };
    cx.notify();

    cx.spawn(async (cx) => {
      try {
        const result = await remote.testConnection(entry, {
          timeoutMs: SSH_DOCKER_PROBE_TIMEOUT_MS,
          discovery: { owner: this.testOwner, seq },
        });
        if (this.dismissing || result?.cancelled || seq !== this.testSeq || gen !== this.preCommitGen || this.tab !== tab) return;
        this.testResult = result?.ok
          ? { status: "ok", message: `Connected (${result.version})` }
          : { status: "error", message: result?.error || "Connection failed" };
      } catch (e) {
        if (this.dismissing || seq !== this.testSeq || gen !== this.preCommitGen || this.tab !== tab) return;
        this.testResult = { status: "error", message: String(e?.message || e) };
      }
      cx.notify();
    });
  }

  submitSshDockerManual(cx) {
    if (this.saving || this.busy) return;
    const { entry, error } = this.buildSshDockerManualEntry();
    if (error) {
      this.formError = error;
      cx.notify();
      return;
    }

    this.cancelCurrentDiscovery();
    this.saving = true;
    this.busy = true;
    this.formError = null;
    cx.notify();

    cx.spawn(async (cx) => {
      let fresh;
      try {
        fresh = await remote.load();
      } catch (e) {
        this.formError = `Failed to verify existing remotes: ${String(e?.message || e)}`;
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      if (findDuplicateName(fresh, entry.name)) {
        this.formError = `A remote named "${entry.name}" already exists`;
        this.focused = "sdName";
        this.sdNameInput.focus(cx);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      try {
        const res = await remote.saveRemote(entry, null, { createOnly: true, reconcile: true });
        if (res && res.error) throw new Error(res.error);
      } catch (e) {
        this.formError = String(e?.message || e);
        this.saving = false;
        this.busy = false;
        cx.notify();
        return;
      }

      this.sdAddedInSession.add(entry.name);
      this.formHint = null;
      this.formError = null;
      this.testResult = null;
      this.sdContainerValue = "";
      this.sdContainerUserValue = "";
      this.sdNameValue = "";
      this.sdNameEdited = false;
      this.sdContainerInput.set_value("");
      this.sdContainerUserInput.set_value("");
      this.sdNameInput.set_value("");
      this.saving = false;
      this.busy = false;

      try {
        await this.refresh();
      } catch (e) {
        this.loadError = `Saved, but failed to reload remotes: ${String(e?.message || e)}`;
      }
      cx.notify();
    });
  }

  // ---- Rendering ------------------------------------------------------------

  tabs(t) {
    return h_flex().gap(3).p(3).rounded(8).border_1().border_color(t.subtleBorder).bg(t.card)
      .children([["ssh", "SSH"], ["docker", "Docker"], ["ssh_docker", "SSH + Docker"]].map(([tab, label]) =>
        h_flex().id(`ra-tab-${tab}`).flex_1().h(29).gap(7).items_center().justify_center().rounded(6)
          .when(!this.saving, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectTab(tab, cx)))
          .when(this.saving && this.tab !== tab, (el) => el.opacity(0.5))
          .when(this.tab === tab, (el) => el.bg(t.control).text_color(t.foreground))
          .when(this.tab !== tab, (el) => el.text_color(t.muted))
          .child(div().text_size(13).font_medium().child(label))));
  }

  containerRow(t, c) {
    const st = this.containerState[c.name];
    const done = this.dockerAddedInSession.has(c.name);
    const probe = this.dockerProbe[c.name] ?? "checking";
    const checking = probe === "checking";
    const available = Boolean(probe && typeof probe === "object" && probe.ok);
    const sub = [c.image, c.status].filter(Boolean).join(" · ");
    const right = done
      ? h_flex().gap(5).items_center().text_size(12).text_color(t.ansi2).child(svg(I("circle-check")).size(13)).child("Added")
      : st === "adding"
        ? h_flex().gap(6).items_center().text_size(12).text_color(t.muted).child(svg(I("spinner")).size(12).text_color(t.working).spin(900)).child("Adding")
        : checking
          ? h_flex().gap(6).items_center().text_size(12).text_color(t.muted).child(svg(I("spinner")).size(12).text_color(t.working).spin(900)).child("Checking")
          : available
            ? h_flex().gap(8).items_center()
                .child(div().text_size(11.5).font_family(MONO).text_color(t.ansi2).child(probe.version))
                .child(div().id(`ra-docker-add-${c.name}`).px(10).h(26).flex().items_center().rounded(7).border_1()
                  .border_color(t.input).bg(t.control).text_size(12).font_medium()
                  .cursor_pointer().hover((s) => s.bg(t.controlHover))
                  .on_click((_e, cx) => { cx?.stop_propagation?.(); this.selectContainer(c, cx); })
                  .child("Add"))
            : div().px(8).py(2).rounded(6).bg(t.control).text_size(11.5).text_color(t.dim).child("hc unavailable");
    const clickable = available && !done && st !== "adding" && !this.busy && !this.saving;
    return v_flex().flex_none()
      .child(h_flex().id(`ra-docker-row-${c.name}`).h(40).px(10).gap(10).items_center().rounded(8)
        .when(!available && !checking && !done, (el) => el.opacity(0.65))
        .when(clickable, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectContainer(c, cx)))
        .child(svg("frame/settings/box.svg").size(15).text_color(t.muted))
        .child(div().flex_none().text_size(13).text_color(t.foreground).child(c.name))
        .child(div().flex_1().min_w(0).truncate().text_size(12).font_family(MONO).text_color(t.dim).child(sub))
        .child(right))
      .when(typeof st === "string" && st !== "adding", (el) => el.child(div().px(35).pb(6).text_size(12).text_color(t.danger).child(st)));
  }

  sshDockerContainerRow(t, c, snapshot) {
    const st = this.sdContainerState[c.name];
    const doneKey = snapshot ? `${snapshot.label}/${c.name}` : c.name;
    const done = this.sdAddedInSession.has(doneKey);
    const probe = this.sdProbe[c.name] ?? "checking";
    const checking = probe === "checking";
    const available = Boolean(probe && typeof probe === "object" && probe.ok);
    const sub = [c.image, c.status].filter(Boolean).join(" · ");
    const right = done
      ? h_flex().gap(5).items_center().text_size(12).text_color(t.ansi2).child(svg(I("circle-check")).size(13)).child("Added")
      : st === "adding"
        ? h_flex().gap(6).items_center().text_size(12).text_color(t.muted).child(svg(I("spinner")).size(12).text_color(t.working).spin(900)).child("Adding")
        : checking
          ? h_flex().gap(6).items_center().text_size(12).text_color(t.muted).child(svg(I("spinner")).size(12).text_color(t.working).spin(900)).child("Checking")
          : available
            ? h_flex().gap(8).items_center()
                .child(div().text_size(11.5).font_family(MONO).text_color(t.ansi2).child(probe.version))
                .child(div().id(`ra-sd-add-${c.name}`).px(10).h(26).flex().items_center().rounded(7).border_1()
                  .border_color(t.input).bg(t.control).text_size(12).font_medium()
                  .cursor_pointer().hover((s) => s.bg(t.controlHover))
                  .on_click((_e, cx) => { cx?.stop_propagation?.(); this.selectSshDockerContainer(c, snapshot, cx); })
                  .child("Add"))
            : div().px(8).py(2).rounded(6).bg(t.control).text_size(11.5).text_color(t.dim).child("hc unavailable");
    const clickable = available && !done && st !== "adding" && !this.busy && !this.saving;
    return v_flex().flex_none()
      .child(h_flex().id(`ra-sd-row-${c.name}`).h(40).px(10).gap(10).items_center().rounded(8)
        .when(!available && !checking && !done, (el) => el.opacity(0.65))
        .when(clickable, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectSshDockerContainer(c, snapshot, cx)))
        .child(svg("frame/settings/ssh-docker.svg").size(15).text_color(t.muted))
        .child(div().flex_none().text_size(13).text_color(t.foreground).child(c.name))
        .child(div().flex_1().min_w(0).truncate().text_size(12).font_family(MONO).text_color(t.dim).child(sub))
        .child(right))
      .when(typeof st === "string" && st !== "adding", (el) => el.child(div().px(35).pb(6).text_size(12).text_color(t.danger).child(st)));
  }

  hostRow(t, h) {
    const st = this.hostState[h.alias];
    const done = this.addedInSession.has(h.alias);
    const sub = [h.user, h.host].filter(Boolean).join("@") + (h.port && h.port !== 22 ? `:${h.port}` : "");
    const right = done
      ? h_flex().gap(5).items_center().text_size(12).text_color(t.ansi2).child(svg(I("circle-check")).size(13)).child("Added")
      : st === "verifying"
        ? h_flex().gap(6).items_center().text_size(12).text_color(t.muted).child(svg(I("spinner")).size(12).text_color(t.working).spin(900)).child("Verifying")
        : st === "adding"
          ? h_flex().gap(6).items_center().text_size(12).text_color(t.muted).child(svg(I("spinner")).size(12).text_color(t.working).spin(900)).child("Adding")
          : div().id(`ra-add-${h.alias}`).px(10).h(26).flex().items_center().rounded(7).border_1()
              .border_color(t.input).bg(t.control).text_size(12).font_medium()
              .cursor_pointer().hover((s) => s.bg(t.controlHover))
              .on_click((_e, cx) => { cx?.stop_propagation?.(); this.selectHost(h, cx); })
              .child("Add");
    const idle = !done && st !== "adding" && st !== "verifying" && !this.busy && !this.saving;
    return v_flex().flex_none()
      .child(h_flex().id(`ra-row-${h.alias}`).h(40).px(10).gap(10).items_center().rounded(8)
        .when(idle, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectHost(h, cx)))
        .child(svg("frame/settings/network.svg").size(15).text_color(t.muted))
        .child(div().flex_none().text_size(13).text_color(t.foreground).child(h.alias))
        .child(div().flex_1().min_w(0).truncate().text_size(12).font_family(MONO).text_color(t.dim).child(sub))
        .child(right))
      .when(typeof st === "string" && st !== "adding" && st !== "verifying", (el) => el.child(div().px(35).pb(6).text_size(12).text_color(t.danger).child(st)));
  }

  renderInput(t, id, state, focused) {
    return div().id(id)
      .on_mouse_down("left", (_e, cx) => { if (!this.saving) state.focus(cx); cx.stop_propagation(); })
      .child(Input.new(state).w_full().h(34).px(10).rounded(8).border_1()
        .border_color(focused ? t.accent : t.input).bg(t.canvas).text_size(13).text_color(t.foreground));
  }

  render(cx) {
    const colors = theme();
    const t = { ...colors, ...surfaces(colors) };
    const reconcile = remote.reconcileState?.() ?? this.remoteData?.reconcile_state ?? null;

    if (
      reconcile?.status === "done"
      && typeof reconcile.revision === "number"
      && reconcile.revision > (this.lastDoneReconcileRevision ?? 0)
      && !this.refreshingDone
      && !this.dismissing
      && cx?.spawn
    ) {
      this.lastDoneReconcileRevision = reconcile.revision;
      this.refreshingDone = true;
      cx.spawn(async (cx) => {
        try {
          await this.refresh();
        } catch {
          // ignore background refresh errors
        } finally {
          this.refreshingDone = false;
          cx.notify();
        }
      });
    }

    const hosts = this.hosts ?? [];
    const containers = this.containers ?? [];
    const sdContainers = this.sdContainers ?? [];
    const savedSsh = this.savedSshRemotes();
    const testing = this.testResult?.status === "testing";
    const canAddSsh = Boolean(this.target.trim()) && !this.busy && !this.saving;
    const canAddDocker = Boolean(this.containerValue.trim()) && !this.busy && !this.saving;
    const canAddSshDocker = Boolean(this.sdTarget.trim() && this.sdContainerValue.trim()) && !this.busy && !this.saving;

    const sshBody = v_flex().gap(10)
      .child(div().pt(4).pb(2).text_size(11.5).font_medium().text_color(t.dim)
        .child(hosts.length ? "From your ssh config" : "Your ssh config lists no hosts"))
      .child(v_flex().id("ra-hosts").max_h(220).min_h(0).flex_shrink(1).overflow_y_scroll().children(
        this.hosts === null
          ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("Reading ~/.ssh/config…")]
          : hosts.map((h) => this.hostRow(t, h)),
      ))
      .child(div().pt(8).pb(2).text_size(11.5).font_medium().text_color(t.dim).child("Or enter SSH target"))
      .when(Boolean(this.formHint), (form) => form.child(div().px(10).py(7).rounded(7).border_1()
        .border_color(t.accent + "45").bg(t.accent + "14").text_size(12).text_color(t.foreground).child(this.formHint)))
      .child(v_flex().gap(8)
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Target (account@IP:port)"))
          .child(this.renderInput(t, "ra-target", this.targetInput, this.focused === "target")))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Key file (optional)"))
          .child(h_flex().gap(8).items_center()
            .child(div().flex_1().min_w(0).child(this.renderInput(t, "ra-key", this.keyInput, this.focused === "key")))
            .child(div().id("ra-browse").h(34).px(12).flex().items_center().rounded(8).border_1().border_color(t.border)
              .bg(t.control).text_size(12).font_medium()
              .when(!this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.browseKey(cx, false)))
              .when(this.saving, (b) => b.opacity(0.6))
              .child("Browse"))))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Name"))
          .child(this.renderInput(t, "ra-name", this.nameInput, this.focused === "name")))
        .child(h_flex().gap(8).items_center().pt(4)
          .child(div().id("ra-test").h(34).px(12).flex().items_center().rounded(8).border_1().border_color(t.border)
            .bg(t.control).text_size(12.5).font_medium()
            .when(testing || this.busy || this.saving, (b) => b.opacity(0.6))
            .when(!testing && !this.busy && !this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.testManual(cx)))
            .child(testing ? "Testing…" : "Test connection"))
          .child(div().flex_1())
          .child(div().id("ra-add").h(34).px(14).flex().items_center().rounded(8)
            .bg(t.accent).text_color(t.accent_foreground).text_size(12.5).font_medium()
            .when(!canAddSsh, (b) => b.opacity(0.4))
            .when(canAddSsh, (b) => b.cursor_pointer().hover((s) => s.opacity(0.9)).on_click((_e, cx) => this.submitManual(cx)))
            .child(this.saving || this.busy ? "Adding…" : "Add"))));

    const dockerBody = v_flex().gap(10)
      .child(h_flex().pt(4).pb(2).items_center().justify_between()
        .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Running Docker containers"))
        .child(div().id("ra-docker-refresh").px(10).h(24).flex().items_center().rounded(6).border_1().border_color(t.border)
          .bg(t.control).text_size(11.5).font_medium()
          .when(this.dockerLoading || this.busy || this.saving, (b) => b.opacity(0.6))
          .when(!this.dockerLoading && !this.busy && !this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.loadDockerContainers(cx)))
          .child(this.dockerLoading ? "Refreshing…" : "Refresh")))
      .child(v_flex().id("ra-docker-containers").max_h(220).min_h(0).flex_shrink(1).overflow_y_scroll().children(
        this.dockerLoading && this.containers === null
          ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("Listing running containers…")]
          : this.dockerError
            ? [div().px(10).py(8).text_size(12).text_color(t.danger).child(this.dockerError)]
            : containers.length === 0
              ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("No running Docker containers found")]
              : containers.map((c) => this.containerRow(t, c)),
      ))
      .child(div().pt(8).pb(2).text_size(11.5).font_medium().text_color(t.dim).child("Or enter container details"))
      .child(v_flex().gap(8)
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Container"))
          .child(this.renderInput(t, "ra-docker-container", this.containerInput, this.focused === "container")))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("User (optional)"))
          .child(this.renderInput(t, "ra-docker-user", this.dockerUserInput, this.focused === "dockerUser")))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Name"))
          .child(this.renderInput(t, "ra-docker-name", this.dockerNameInput, this.focused === "dockerName")))
        .child(h_flex().gap(8).items_center().pt(4)
          .child(div().id("ra-test").h(34).px(12).flex().items_center().rounded(8).border_1().border_color(t.border)
            .bg(t.control).text_size(12.5).font_medium()
            .when(testing || this.busy || this.saving, (b) => b.opacity(0.6))
            .when(!testing && !this.busy && !this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.testDockerManual(cx)))
            .child(testing ? "Testing…" : "Test connection"))
          .child(div().flex_1())
          .child(div().id("ra-add").h(34).px(14).flex().items_center().rounded(8)
            .bg(t.accent).text_color(t.accent_foreground).text_size(12.5).font_medium()
            .when(!canAddDocker, (b) => b.opacity(0.4))
            .when(canAddDocker, (b) => b.cursor_pointer().hover((s) => s.opacity(0.9)).on_click((_e, cx) => this.submitDockerManual(cx)))
            .child(this.saving || this.busy ? "Adding…" : "Add"))));

    const sdHostItems = [
      ...savedSsh.map((r) => {
        const selected = this.sdHostSelection?.id === `saved:${r.name}`;
        return h_flex().id(`ra-sd-host-saved-${r.name}`).h(34).px(10).gap(8).items_center().rounded(7)
          .when(selected, (el) => el.bg(t.control))
          .when(!this.saving, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectSshDockerSavedHost(r, cx)))
          .child(svg("frame/settings/network.svg").size(14).text_color(t.muted))
          .child(div().flex_none().text_size(12.5).font_medium().text_color(t.foreground).child(r.name))
          .child(div().flex_1().min_w(0).truncate().text_size(11.5).font_family(MONO).text_color(t.dim).child(`${r.user}@${r.host}:${r.port ?? 22}`))
          .child(div().px(6).py(1).rounded(4).bg(t.canvas).text_size(10.5).text_color(t.dim).child("saved"));
      }),
      ...hosts.map((h) => {
        const selected = this.sdHostSelection?.id === `cfg:${h.alias}`;
        const sub = [h.user, h.host].filter(Boolean).join("@") + (h.port && h.port !== 22 ? `:${h.port}` : "");
        return h_flex().id(`ra-sd-host-cfg-${h.alias}`).h(34).px(10).gap(8).items_center().rounded(7)
          .when(selected, (el) => el.bg(t.control))
          .when(!this.saving, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectSshDockerConfigHost(h, cx)))
          .child(svg("frame/settings/network.svg").size(14).text_color(t.muted))
          .child(div().flex_none().text_size(12.5).font_medium().text_color(t.foreground).child(h.alias))
          .child(div().flex_1().min_w(0).truncate().text_size(11.5).font_family(MONO).text_color(t.dim).child(sub))
          .child(div().px(6).py(1).rounded(4).bg(t.canvas).text_size(10.5).text_color(t.dim).child("ssh config"));
      }),
      h_flex().id("ra-sd-host-custom").h(34).px(10).gap(8).items_center().rounded(7)
        .when(this.sdCustomOpen, (el) => el.bg(t.control))
        .when(!this.saving, (el) => el.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.selectSshDockerCustom(cx)))
        .child(svg("frame/settings/ssh-docker.svg").size(14).text_color(t.muted))
        .child(div().text_size(12.5).font_medium().text_color(t.foreground).child("Custom SSH target…")),
    ];

    const sshDockerBody = v_flex().gap(10)
      .child(div().pt(4).pb(2).text_size(11.5).font_medium().text_color(t.dim).child("Choose SSH host"))
      .child(v_flex().id("ra-sd-hosts").max_h(140).min_h(0).flex_shrink(1).overflow_y_scroll().gap(2).children(sdHostItems))
      .when(Boolean(this.formHint), (el) => el.child(div().px(10).py(7).rounded(7).border_1()
        .border_color(t.accent + "45").bg(t.accent + "14").text_size(12).text_color(t.foreground).child(this.formHint)))
      .when(this.sdCustomOpen || Boolean(this.sdTarget), (el) => el.child(v_flex().gap(8)
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("SSH Target (account@IP:port)"))
          .child(this.renderInput(t, "ra-sd-target", this.sdTargetInput, this.focused === "sdTarget")))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Key file (optional)"))
          .child(h_flex().gap(8).items_center()
            .child(div().flex_1().min_w(0).child(this.renderInput(t, "ra-sd-key", this.sdKeyInput, this.focused === "sdKey")))
            .child(div().id("ra-sd-browse").h(34).px(12).flex().items_center().rounded(8).border_1().border_color(t.border)
              .bg(t.control).text_size(12).font_medium()
              .when(!this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.browseKey(cx, true)))
              .when(this.saving, (b) => b.opacity(0.6))
              .child("Browse"))
            .child(div().id("ra-sd-list").h(34).px(12).flex().items_center().rounded(8).border_1().border_color(t.border)
              .bg(t.control).text_size(12).font_medium()
              .when(this.sdLoading || this.sdVerifying || this.saving, (b) => b.opacity(0.6))
              .when(!this.sdLoading && !this.sdVerifying && !this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.refreshSshDockerContainers(cx)))
              .child(this.sdLoading ? "Listing…" : "List containers"))))))
      .child(h_flex().pt(4).pb(2).items_center().justify_between()
        .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Remote Docker containers"))
        .when(Boolean(this.sdTargetSnapshot || this.sdTarget), (el) => el.child(div().id("ra-sd-refresh").px(10).h(24).flex().items_center().rounded(6).border_1().border_color(t.border)
          .bg(t.control).text_size(11.5).font_medium()
          .when(this.sdLoading || this.sdVerifying || this.saving, (b) => b.opacity(0.6))
          .when(!this.sdLoading && !this.sdVerifying && !this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.refreshSshDockerContainers(cx)))
          .child(this.sdLoading ? "Refreshing…" : "Refresh"))))
      .child(v_flex().id("ra-sd-containers").max_h(170).min_h(0).flex_shrink(1).overflow_y_scroll().children(
        this.sdVerifying
          ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("Verifying SSH config…")]
          : this.sdLoading && this.sdContainers === null
            ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("Listing remote containers…")]
            : this.sdError
              ? [div().px(10).py(8).text_size(12).text_color(t.danger).child(this.sdError)]
              : this.sdContainers === null
                ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("Select an SSH host above to list running containers")]
                : sdContainers.length === 0
                  ? [div().px(10).py(8).text_size(12.5).text_color(t.dim).child("No running Docker containers found on host")]
                  : sdContainers.map((c) => this.sshDockerContainerRow(t, c, this.sdTargetSnapshot)),
      ))
      .child(div().pt(6).pb(2).text_size(11.5).font_medium().text_color(t.dim).child("Or enter container details manually"))
      .child(v_flex().gap(8)
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Container"))
          .child(this.renderInput(t, "ra-sd-container", this.sdContainerInput, this.focused === "sdContainer")))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Container user (optional)"))
          .child(this.renderInput(t, "ra-sd-container-user", this.sdContainerUserInput, this.focused === "sdContainerUser")))
        .child(v_flex().gap(4)
          .child(div().text_size(11.5).font_medium().text_color(t.dim).child("Name"))
          .child(this.renderInput(t, "ra-sd-name", this.sdNameInput, this.focused === "sdName")))
        .child(h_flex().gap(8).items_center().pt(4)
          .child(div().id("ra-test").h(34).px(12).flex().items_center().rounded(8).border_1().border_color(t.border)
            .bg(t.control).text_size(12.5).font_medium()
            .when(testing || this.busy || this.saving, (b) => b.opacity(0.6))
            .when(!testing && !this.busy && !this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover)).on_click((_e, cx) => this.testSshDockerManual(cx)))
            .child(testing ? "Testing…" : "Test connection"))
          .child(div().flex_1())
          .child(div().id("ra-add").h(34).px(14).flex().items_center().rounded(8)
            .bg(t.accent).text_color(t.accent_foreground).text_size(12.5).font_medium()
            .when(!canAddSshDocker, (b) => b.opacity(0.4))
            .when(canAddSshDocker, (b) => b.cursor_pointer().hover((s) => s.opacity(0.9)).on_click((_e, cx) => this.submitSshDockerManual(cx)))
            .child(this.saving || this.busy ? "Adding…" : "Add"))));

    const body = this.tab === "docker" ? dockerBody : this.tab === "ssh_docker" ? sshDockerBody : sshBody;

    const reconcileBanner = (() => {
      if (!reconcile) return null;
      if (reconcile.status === "pending_refresh" || reconcile.status === "pending_reconnect" || reconcile.status === "reconnecting") {
        return div().id("ra-reconciling").text_size(12).text_color(t.muted).child("Reconnecting to remote core…");
      }
      if (reconcile.status === "refresh_failed") {
        return h_flex().id("ra-reconcile-error").gap(8).items_center()
          .child(div().flex_1().min_w(0).text_size(12).text_color(t.danger).child(`Saved, but failed to reload remotes: ${reconcile.error || "unknown error"}`))
          .child(div().id("ra-retry-reconcile").h(28).px(10).flex().items_center().rounded(6).border_1().border_color(t.border)
            .bg(t.control).text_size(12).font_medium().cursor_pointer().hover((s) => s.bg(t.controlHover))
            .on_click((_e, cx) => this.retryReconcile(reconcile.revision, cx)).child("Retry"));
      }
      if (reconcile.status === "reconnect_failed") {
        return h_flex().id("ra-reconcile-error").gap(8).items_center()
          .child(div().flex_1().min_w(0).text_size(12).text_color(t.danger).child(`Reconnect failed: ${reconcile.error || "unknown error"}`))
          .child(div().id("ra-retry-reconcile").h(28).px(10).flex().items_center().rounded(6).border_1().border_color(t.border)
            .bg(t.control).text_size(12).font_medium().cursor_pointer().hover((s) => s.bg(t.controlHover))
            .on_click((_e, cx) => this.retryReconcile(reconcile.revision, cx)).child("Retry reconnect"));
      }
      if (reconcile.status === "superseded") {
        return div().id("ra-reconcile-superseded").text_size(12).text_color(t.muted)
          .child(reconcile.error || "Settings changed externally; select a target to reconnect.");
      }
      return null;
    })();

    return v_flex().id("remote-add").track_focus(this.handle)
      .on_key_down((e, cx) => this.onKey(e, cx))
      .on_action("overlay.close", (_e, cx) => { if (!this.saving) this.dismiss(cx); cx.stop_propagation(); })
      .w_full().min_h(0).max_h(620).overflow_y_scroll().p(16).gap(10).bg(t.canvas).text_color(t.foreground)
      .child(h_flex().gap(10).items_center()
        .when(this.fromSettings, (el) => el.child(div().id("ra-settings-back").px(8).py(4).rounded(6)
          .text_size(12.5).text_color(t.dim)
          .when(!this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover).text_color(t.foreground)).on_click((_e, cx) => this.dismiss(cx)))
          .when(this.saving, (b) => b.opacity(0.5))
          .child("‹ Remote")))
        .when(this.fromSettings, (el) => el.child(div().text_size(13).text_color(t.dim).child("/")))
        .child(div().flex_1().min_w(0).truncate().text_size(this.fromSettings ? 16 : 20).font_semibold().child("Add a Remote"))
        .child(div().id("ra-esc").size(28).min_w(28).rounded(7).flex().items_center().justify_center().text_color(t.dim)
          .role("button").accessibility_label("Close Add a Remote")
          .when(!this.saving, (b) => b.cursor_pointer().hover((s) => s.bg(t.controlHover).text_color(t.foreground)).on_click((_e, cx) => this.dismiss(cx)))
          .when(this.saving, (b) => b.opacity(0.5))
          .child(svg(I("x")).size(15))))
      .when(this.dismissing, (el) => el.child(div().text_size(12).text_color(t.muted).child("Closing…")))
      .when(!this.dismissing, (el) => el
        .child(this.tabs(t))
        .child(body)
        .when(Boolean(this.formError), (el) => el.child(div().text_size(12).text_color(t.danger).child(this.formError)))
        .when(Boolean(this.testResult && this.testResult.status !== "testing"), (el) => el.child(
          div().text_size(12).text_color(this.testResult.status === "ok" ? t.ansi2 : t.danger).child(this.testResult.message),
        ))
        .when(Boolean(this.loadError), (el) => el.child(h_flex().gap(8).items_center()
          .child(div().flex_1().min_w(0).text_size(12).text_color(t.danger).child(this.loadError))
          .child(div().id("ra-retry-load").h(28).px(10).flex().items_center().rounded(6).border_1().border_color(t.border)
            .bg(t.control).text_size(12).font_medium().cursor_pointer().hover((s) => s.bg(t.controlHover))
            .on_click((_e, cx) => this.retryRefresh(cx)).child("Retry"))))
        .when(Boolean(reconcileBanner), (el) => el.child(reconcileBanner)));
  }
}
