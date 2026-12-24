import { test, expect, mock } from "bun:test";

// What a click in the Settings window writes to settings.json, without a window or a core.
// settings.json as the mod sees it through readTextFile / writeTextFile.
const disk: {
  raw: string | null;
  writes: number;
  fail?: string;
  readFail?: string;
  race?: string;
  beforeWrite?: () => Promise<void>;
  toasts: any[];
} = { raw: null, writes: 0, toasts: [] };

function resetDisk(raw: string | null, { fail, readFail, race }: Pick<typeof disk, "fail" | "readFail" | "race"> = {}) {
  Object.assign(disk, { raw, writes: 0, fail, readFail, race, beforeWrite: undefined, toasts: [] });
  shown.name = "example";
}

function delayNextWrite() {
  let signalStarted!: () => void;
  let release!: () => void;
  const started = new Promise<void>((resolve) => { signalStarted = resolve; });
  const released = new Promise<void>((resolve) => { release = resolve; });
  disk.beforeWrite = () => {
    disk.beforeWrite = undefined;
    signalStarted();
    return released;
  };
  return { started, release };
}
const shown = {
  name: "example",
  options: {
    zebra: { kind: "switch", label: "Zebra", default: false },
    apple: { kind: "switch", label: "Apple", default: true },
    mode: { kind: "choice", label: "Sidebar button", default: "rail", choices: [
      { value: "rail", label: "Rail" }, { value: "hide", label: "Hide" },
    ] },
  },
};
const element: any = new Proxy({}, {
  get: () => () => element,
});
type Rendered = {
  items: (Rendered | string)[];
  id?: string;
  bgColor?: string;
  click?: (event: unknown, cx: unknown) => void;
  mouseDowns?: Record<string, (event: unknown, cx: unknown) => void>;
};

function recordElement() {
  const node: Rendered = { items: [] };
  const proxy: any = new Proxy(node, {
    get(target, method) {
      if (method in target || method === "id" || method === "click" || method === "bgColor" || method === "mouseDowns") {
        if (method === "id" && !target.id) return (id: string) => { target.id = id; return proxy; };
        return Reflect.get(target, method);
      }
      if (method === "bg") return (color: string) => { target.bgColor = color; return proxy; };
      if (method === "child") return (item: Rendered | string) => { node.items.push(item); return proxy; };
      if (method === "children") return (items: Rendered[]) => { node.items.push(...items); return proxy; };
      if (method === "when") return (yes: boolean, build: (el: Rendered) => void) => { if (yes) build(proxy); return proxy; };
      if (method === "on_click") return (action: Rendered["click"]) => { node.click = action; return proxy; };
      if (method === "on_mouse_down") return (button: string, action: any) => { (node.mouseDowns ??= {})[button] = action; return proxy; };
      return () => proxy;
    },
  });
  return proxy;
}

function* renderedItems(node: Rendered | string): Iterable<Rendered | string> {
  yield node;
  if (typeof node !== "string") for (const child of node.items) yield* renderedItems(child);
}

function control(tree: Rendered | string, id: string) {
  return Array.from(renderedItems(tree)).find((item): item is Rendered => typeof item !== "string" && item.id === id);
}

function activeLayout(tree: Rendered, name: string) {
  const tile = `st-l-${name}`;
  const section = tree.items.find((item) => control(item, tile));
  expect(section).toBeDefined();
  return section!;
}

let record = false;
let platform = "linux";
let herdEnabled = true;
const overlayChanges: unknown[][] = [];
let wslList: { code: number; stdout: string; stderr: string } | Error;
const commands: string[] = [];
let otherLayouts: Record<string, { title?: string }> = {};
const makeElement = () => record ? recordElement() : element;
let unavailable: Record<string, unknown> = {};
const sharedStore: Record<string, unknown> = {};
let herdHc: ((args: string[]) => Promise<{ code: number; stdout: string; stderr: string }>) | undefined;
let remoteHandler: {
  load: () => any;
  saveRemote: (entry: any, original: string | null, opts?: any) => Promise<any>;
  removeRemote: (name: string, opts?: any) => Promise<any>;
  setActiveRemote: (name: string | null, opts?: any) => Promise<any>;
  testConnection: (entry: any, opts?: any) => Promise<any>;
  reconcileState: () => any;
  reconcileRetry: (rev: number) => Promise<any>;
  reconnectNow: () => any;
} | undefined;
let pickFilesHandler: ((opts?: any) => Promise<string[] | null>) | undefined;
mock.module("gpui-kit", () => ({ View: class {}, div: makeElement, svg: makeElement, image: makeElement, PathBuilder: {} }));
mock.module("gpui-base", () => ({
  h_flex: makeElement, v_flex: makeElement, TextView: {}, Popup: { new: makeElement },
  Scrollbar: { new: makeElement, vertical: makeElement },
  ScrollHandle: { new: () => ({ release() {} }) },
  InputState: {
    new: () => {
      let val = "";
      const listeners: Record<string, ((e: any, cx: any) => void)[]> = {};
      return {
        on(ev: string, fn: (e: any, cx: any) => void) { (listeners[ev] ??= []).push(fn); },
        set_value(next: string) { val = next; },
        value() { return val; },
        focus() {},
        blur() {},
        set_selected_range() {},
        emit(ev: string, cx: any) { for (const fn of listeners[ev] ?? []) fn({}, cx); },
      };
    },
  },
  Input: { new: makeElement },
}));
mock.module("herdr", () => ({
  theme: () => ({ background: "#17191d", foreground: "#eeeeef", border: "#ffffff18", blocked: "#f0705f", ansi2: "#4ade80", accent: "#60a5fa", input: "#ffffff30" }), themes: () => [], fonts: () => [], settings: () => ({ zoom: 1 }),
  telemetry: () => ({}), playSound: () => {}, props: () => ({ overlay: "settings" }),
  closeOverlay: (id: string) => overlayChanges.push(["close", id]),
  openOverlay: (spec: unknown) => overlayChanges.push(["open", spec]),
  nextCommand: () => new Promise(() => {}),
  window: () => ({ platform }),
  updates: () => ({ app: {}, core: { version: "0.1.22" } }),
  hc: async (args: string[]) => herdHc ? herdHc(args) : ({ code: 0, stdout: '{"machines":[]}', stderr: "" }),
  exec: async () => {
    if (wslList instanceof Error) throw wslList;
    return wslList;
  },
  layout: () => otherLayouts[shown.name] ?? shown,
  layouts: () => ["example", ...Object.keys(otherLayouts)],
  run: (cmd: string, args: { name: string }) => {
    commands.push(cmd);
    if (cmd === "layout.switch") shown.name = args.name;
  },
  layoutOptions: () => ({}),
  unavailableLayoutOptions: () => unavailable,
  shared: (key: string) => key === "herd.enabled" ? herdEnabled : key in sharedStore ? sharedStore[key] : shown.name,
  home: () => "/home", appHome: () => "/home", setShared: (key: string, val: unknown) => { sharedStore[key] = val; },
  notify: (n: any) => { disk.toasts.push(n); },
  pickFiles: async (opts?: any) => pickFilesHandler ? pickFilesHandler(opts) : null,
  remote: {
    load: () => remoteHandler ? remoteHandler.load() : { remotes: [], docker_remotes: [], ssh_docker_remotes: [], entries: [], active_remote: null, remote_errors: [], active_remote_error: null, reconcile_state: { revision: 0, status: "idle", error: null } },
    saveRemote: (entry: any, original: string | null, opts?: any) => remoteHandler!.saveRemote(entry, original, opts),
    removeRemote: (name: string, opts?: any) => remoteHandler!.removeRemote(name, opts),
    setActiveRemote: (name: string | null, opts?: any) => remoteHandler!.setActiveRemote(name, opts),
    testConnection: (entry: any, opts?: any) => remoteHandler!.testConnection(entry, opts),
    reconcileState: () => remoteHandler ? remoteHandler.reconcileState() : { revision: 0, status: "idle", error: null },
    reconcileRetry: (rev: number) => remoteHandler!.reconcileRetry(rev),
    reconnectNow: () => remoteHandler!.reconnectNow(),
  },
  readTextFile: async () => {
    if (disk.readFail) throw new Error(disk.readFail);
    return disk.raw;
  },
  writeTextFile: async (_path: string, text: string, expected: string | null) => {
    disk.writes++;
    if (disk.beforeWrite) await disk.beforeWrite();
    if (disk.fail) throw new Error(disk.fail);
    if (disk.race !== undefined) {
      disk.raw = disk.race;
      disk.race = undefined;
    }
    if (expected !== disk.raw) throw new Error("changed since read");
    disk.raw = text;
  },
}));
const { default: Settings } = await import("../defaults/frame/settings/main.js");
const { palette } = await import("../defaults/frame/settings/ui.js");
const { surfaces } = await import("../defaults/mods/machine-add/main.js");

function contrastRatio(a: string, b: string) {
  const luminance = (hex: string) => [0.2126, 0.7152, 0.0722].reduce((sum, weight, i) => {
    const offset = 1 + i * 2;
    const channel = parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return sum + weight * (channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4);
  }, 0);
  const [dark, light] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (light + 0.05) / (dark + 0.05);
}

const win98 = (await Bun.file(new URL("../defaults/themes/win98.json", import.meta.url)).json()).colors;
test.each([
  ["Graphite", { background: "#17191d", popover: "#25272b", foreground: "#eeeeef", muted: "#98999b", border: "#ffffff18", blocked: "#f0705f" }],
  ["Paper", { background: "#ffffff", popover: "#ffffff", foreground: "#1b1b1e", muted: "#69696b", border: "#00000017", blocked: "#c93c2c" }],
  ["Win98", win98],
])("%s keeps Settings and Add a machine readable", (name, theme) => {
  const settingsColors = palette(theme);
  const addColors = surfaces(theme);
  for (const colors of [settingsColors, addColors]) {
    for (const surface of [colors.canvas, colors.card]) {
      for (const text of [colors.foreground, colors.muted, colors.dim, colors.danger]) {
        expect(contrastRatio(text, surface)).toBeGreaterThanOrEqual(4.5);
      }
    }
  }
  expect(settingsColors).toMatchObject(addColors);
  if (name === "Win98") {
    expect(settingsColors.card).toBe(theme.popover);
    expect(settingsColors.canvas).not.toBe(settingsColors.card);
  }
});

function settled(invoke: (cx: unknown) => void) {
  return new Promise<void>((done) => {
    invoke({ spawn: (task: (cx: unknown) => Promise<void>) => task({ notify: done }) });
  });
}

async function change(raw: string | null, edit: (q: Record<string, any>) => void, fail?: string, readFail?: string) {
  resetDisk(raw, { fail, readFail });
  const view = new Settings();
  await settled((cx) => view.change(edit, cx));
  return { view, toasts: disk.toasts };
}

test("unavailable positions keep their row, explain why, and cannot be clicked", () => {
  record = true;
  unavailable = {
    zebra: { blocked: { off: ["usage"] }, active: "on" },
    mode: { blocked: { hide: ["panel"] }, active: "rail" },
  };
  try {
    const view = new Settings();
    const tree = view.layoutOptionRows({});
    const strings = [...renderedItems(tree)].filter((item) => typeof item === "string");
    expect(strings).toContain("Zebra");
    expect(strings).toContain("Requires mod: usage.");
    expect(strings).toContain("Requires mod: panel.");
    expect(control(tree, "st-opt-zebra-0")).toBeDefined();
    expect(control(tree, "st-opt-zebra-0")?.click).toBeUndefined();
    expect(control(tree, "st-opt-zebra-1")?.click).toBeFunction();
    expect(control(tree, "st-opt-mode-0")?.click).toBeFunction();
    expect(control(tree, "st-opt-mode-1")?.click).toBeUndefined();
  } finally {
    record = false;
    unavailable = {};
  }
});

test("a change writes settings.json, keeping what else it holds", async () => {
  const { view, toasts } = await change('{"font_size": 15}', (q) => { q.wsl = "Ubuntu"; });
  expect(JSON.parse(disk.raw!)).toEqual({ font_size: 15, wsl: "Ubuntu" });
  expect(view.person).toEqual({ font_size: 15, wsl: "Ubuntu" });
  expect(toasts).toEqual([]);
});

type Choice = (value: string, cx: unknown) => void;

function captureChoice(view: InstanceType<typeof Settings>, render: () => void) {
  let choose!: Choice;
  view.layoutOptionPicker = (_t: unknown, _id: string, _options: unknown, _selected: unknown, action: Choice) => {
    choose = action;
    return element;
  };
  render();
  return (value: string) => settled((cx) => choose(value, cx));
}

async function clickFirstOption(raw: string, race?: string, clicks = 1) {
  resetDisk(raw, { race });
  const view = new Settings();
  const labels: string[] = [];
  const actions: ((event: unknown, cx: unknown) => void)[] = [];
  view.row = (_t: unknown, label: string) => { labels.push(label); return element; };
  view.toggle = (_t: unknown, _id: string, _on: boolean, action: (event: unknown, cx: unknown) => void) => {
    actions.push(action);
    return element;
  };
  captureChoice(view, () => view.layoutOptionRows({}));
  expect(labels).toEqual(["Zebra", "Apple", "Sidebar button"]);
  await Promise.all(Array.from({ length: clicks }, () => settled((cx) => actions[0](null, cx))));
  return view;
}

function layoutChoice(view: InstanceType<typeof Settings>) {
  view.row = () => element;
  view.toggle = () => element;
  return captureChoice(view, () => view.layoutOptionRows({}));
}

test("the Layout card follows a pick and brings its options with it", () => {
  resetDisk(null);
  otherLayouts = Object.fromEntries(Array.from({ length: 11 }, (_, i) => [
    `other-${i}`, { title: `Other ${i}` },
  ]));
  record = true;
  try {
    const view = new Settings();
    view.previews = {};
    view.layoutTitles = Object.fromEntries(Object.entries(otherLayouts).map(([name, { title }]) => [name, title]));
    const cx = { spawn() {}, notify() {} };
    const first = view.layoutPicker({}, cx);
    const firstActive = activeLayout(first, "example");
    expect(Array.from(renderedItems(firstActive))).toContain("Zebra");
    expect(control(firstActive, "st-opt-zebra")).toBeDefined();
    expect(control(firstActive, "st-l-other-0")).toBeUndefined();
    expect(Array.from(renderedItems(first))).toContain("11");
    const next = control(first, "st-l-other-0");
    expect(next).toBeDefined();
    next!.click!(null, cx);

    const second = view.layoutPicker({}, cx);
    const active = activeLayout(second, "other-0");
    expect(Array.from(renderedItems(active))).toContain("Other 0");
    expect(Array.from(renderedItems(active))).toContain("This layout has no options.");
    expect(control(second, "st-opt-zebra")).toBeUndefined();
    expect(control(active, "st-l-example")).toBeUndefined();
    expect(Array.from(renderedItems(second))).toContain("11");

    otherLayouts = { "other-0": otherLayouts["other-0"], "other-1": otherLayouts["other-1"] };
    const third = Array.from(renderedItems(view.layoutPicker({}, cx)));
    expect(third).toContain("2");
  } finally {
    record = false;
    otherLayouts = {};
  }
});

test("an option click can save when settings.json is empty", async () => {
  resetDisk("");
  await layoutChoice(new Settings())("hide");
  expect(JSON.parse(disk.raw!)).toEqual({ layouts: { example: { mode: "hide" } } });
  expect(disk.toasts).toEqual([]);
});

test("overlapping clicks keep the layout each control was rendered for", async () => {
  resetDisk('{"layouts":{"example":{"mode":"rail"},"other":{"mode":"hide"}},"keep":1}');
  const view = new Settings();
  const example = layoutChoice(view);
  const write = delayNextWrite();
  const pending = example("hide");
  await write.started;
  shown.name = "other";
  const other = layoutChoice(view);
  const second = other("rail");
  write.release();
  await Promise.all([pending, second]);
  expect(JSON.parse(disk.raw!)).toEqual({ layouts: { example: { mode: "hide" }, other: { mode: "rail" } }, keep: 1 });
  expect(disk.toasts).toEqual([]);
});

test("an option click retries a conflict and preserves unrelated choices", async () => {
  const raw = '{"layouts":{"example":{"retired":"keep"},"other":{"mode":"full"}},"outside":1}';
  const raced = '{"layouts":{"example":{"retired":"keep"},"other":{"mode":"full"}},"outside":2}';
  await clickFirstOption(raw, raced);
  expect(disk.writes).toBe(2);
  expect(JSON.parse(disk.raw!)).toEqual({
    layouts: { example: { retired: "keep", zebra: true }, other: { mode: "full" } },
    outside: 2,
  });
  expect(disk.toasts).toEqual([]);
});

test("two switch clicks before reload flip the latest saved value twice", async () => {
  await clickFirstOption('{"layouts":{"example":{"zebra":"retired","keep":1}}}', undefined, 2);
  expect(JSON.parse(disk.raw!)).toEqual({ layouts: { example: { zebra: false, keep: 1 } } });
  expect(disk.writes).toBeGreaterThanOrEqual(2);
  expect(disk.toasts).toEqual([]);
});

test("an option click leaves malformed settings maps alone", async () => {
  for (const raw of ['{"layouts":[]}', '{"layouts":{"example":[]}}']) {
    const view = await clickFirstOption(raw);
    expect(disk.raw).toBe(raw);
    expect(disk.writes).toBe(0);
    expect(view.settingsErrors["layout:example:zebra"]).toContain("must be an object");
  }
});

test("a broken settings.json is never written over, and says so", async () => {
  for (const raw of ['{"font_size": 15, "theme": "x",}', "null", "[]", "42", "{broken"]) {
    const { toasts } = await change(raw, (q) => { q.wsl = "Ubuntu"; });
    expect(disk.writes).toBe(0);
    expect(toasts).toEqual([{ title: "settings.json has errors: fix it first", level: "error" }]);
  }
});

test("a write that keeps failing is reported, not dropped", async () => {
  const { view, toasts } = await change("{}", (q) => { q.wsl = "Ubuntu"; }, "disk full");
  expect(disk.writes).toBe(3);
  expect(toasts).toEqual([{ title: "Not saved to settings.json", body: "disk full", level: "error" }]);
  expect(view.person?.wsl).toBeUndefined();
});

test("a settings.json that can't be read, or an edit that throws, says why", async () => {
  const unread = await change("{}", (q) => { q.wsl = "Ubuntu"; }, undefined, "permission denied");
  expect(disk.writes).toBe(0);
  expect(unread.toasts).toEqual([{ title: "Cannot read settings.json", body: "permission denied", level: "error" }]);

  const thrown = await change("{}", () => { throw new Error("no such section"); });
  expect(disk.writes).toBe(0);
  expect(thrown.toasts).toEqual([{ title: "Cannot read settings.json", body: "no such section", level: "error" }]);
});

test("Settings surfaces distro list failures and recovers without losing the selected distro", async () => {
  const view = new Settings();
  view.person = { wsl: "Ubuntu" };
  view.wslDistros = [];
  platform = "windows";
  try {
    wslList = new Error("wsl.exe unavailable");
    await view.loadWsl();
    expect(view.wslListError).toContain("Couldn't list WSL distros: Error: wsl.exe unavailable");
    expect(view.person.wsl).toBe("Ubuntu");
    wslList = { code: 1, stdout: "", stderr: "WSL is starting" };
    await view.loadWsl();
    expect(view.wslListError).toContain("WSL is starting");
    wslList = { code: 0, stdout: "Ubuntu\r\n日本語\r\nubuntu\r\ndocker-desktop\r\n", stderr: "" };
    await view.loadWsl();
    expect(view.wslListError).toBeNull();
    expect(view.wslDistros).toEqual(["Ubuntu", "日本語"]);
  } finally {
    platform = "linux";
  }
});

test("Settings WSL Restart runs app.restart without requesting an update", () => {
  const view = new Settings();
  view.person = { wsl: "Ubuntu" };
  view.wslDistros = ["Ubuntu"];
  view.machineList = [];
  commands.length = 0;
  record = true;
  platform = "windows";
  try {
    const restart = control(view.machines({}), "st-wsl-restart");
    expect(restart?.click).toBeFunction();
    restart!.click!(null, {});
    expect(commands).toEqual(["app.restart"]);
  } finally {
    record = false;
    platform = "linux";
  }
});

test("Settings saves the chosen distro at once and keeps what else settings.json holds", async () => {
  resetDisk('{"font":"Geist","core":"/home/Name With Space/hc"}');
  const view = new Settings();
  view.handle = { focus() {} };
  await view.load();
  await settled((cx) => view.selectWsl("Ubuntu", cx));
  const expected = { font: "Geist", core: "/home/Name With Space/hc", wsl: "Ubuntu" };
  expect(view.person).toEqual(expected);
  expect(JSON.parse(disk.raw!)).toEqual(expected);
});

test("Settings saves Windows as no distro", async () => {
  resetDisk('{"font":"Geist","wsl":"Ubuntu"}');
  const view = new Settings();
  view.handle = { focus() {} };
  await view.load();
  await settled((cx) => view.selectWsl(null, cx));
  expect(view.person).toEqual({ font: "Geist" });
  expect(JSON.parse(disk.raw!)).toEqual({ font: "Geist" });
});

test("Your herd keeps the paused cloud link and gates setup and invites by core state", () => {
  const view = new Settings();
  const t = { dim: "#aaa", working: "#aa0", border: "#333", background: "#111" };
  record = true;
  try {
    view.herd = { joined: true, admin: true, relay_state: "cut", sync_state: "connected" };
    let tree = view.herdStatus(t);
    expect(Array.from(renderedItems(tree))).toContain("Relay access paused");
    expect(control(tree, "st-herd-cloud")?.click).toBeDefined();
    expect(control(view.machineHeaderAction(t), "st-herd-invite")?.click).toBeDefined();

    view.herd = { joined: true, admin: false, mode: "hosted", sync_state: "connected" };
    tree = view.herdStatus(t);
    expect(control(view.machineHeaderAction(t), "st-herd-invite")?.click).toBeDefined();
    expect(Array.from(renderedItems(tree))).toContain("Limited access · only herd admins can invite devices and manage access.");

    view.herd.admin = true;
    expect(control(view.machineHeaderAction(t), "st-herd-invite")?.click).toBeDefined();
    view.herd = { joined: false };
    expect(control(view.machineHeaderAction(t), "st-herd-setup")?.click).toBeDefined();
  } finally { record = false; }
});

test("limited and last-admin devices cannot change the admin toggle", () => {
  const view = new Settings();
  const desktop = { key: "desktop", name: "Desktop", inbound: "everyone", outbound: "everyone", admin: true };
  const phone = { key: "phone", name: "Phone", inbound: "nobody", outbound: "desktop", expires_at: 4_000_000_000, admin: false };
  const t = { muted: "#ccc", blocked: "#f00", border: "#333", background: "#111" };
  view.herd = { admin: true, members: [desktop, phone] };
  record = true;
  try {
    const limited = view.deviceDetail(t, phone);
    expect(control(limited, "st-device-admin")?.click).toBeUndefined();
    expect(control(limited, "st-device-scope-desktop")?.click).toBeDefined();
    expect(control(limited, "st-device-extend")?.click).toBeDefined();
    expect(control(view.deviceDetail(t, desktop), "st-device-admin")?.click).toBeUndefined();

    phone.outbound = "everyone";
    phone.expires_at = 0;
    const calls: string[][] = [];
    view.herdAction = (args: string[]) => calls.push(args);
    control(view.deviceDetail(t, phone), "st-device-admin")?.click?.(null, null);
    expect(calls).toEqual([["machine", "access", "phone", "--admin", "on"]]);

    view.herd.admin = false;
    const readOnly = view.deviceDetail(t, phone);
    expect(control(readOnly, "st-device-admin")?.click).toBeUndefined();
    expect(control(readOnly, "st-herd-danger")).toBeUndefined();
  } finally { record = false; }
});

test("Your herd keeps SSH add available when it cannot offer setup or invites", () => {
  const view = new Settings();
  view.person = {};
  view.machineList = [];
  const tabs: string[] = [];
  view.openMachineAdd = (tab: string) => tabs.push(tab);
  const t = { working: "#aa0", border: "#333", background: "#111" };
  record = true;
  try {
    for (const status of [
      undefined,
      { error: { kind: "usage" } },
      { joined: true, admin: false, sync_state: "connected" },
      { joined: true, admin: true, sync_state: "offline" },
      { joined: true, admin: true, sync_state: "connected", relay_state: "cut" },
      { joined: true, admin: true, sync_state: "removed" },
      { joined: true, admin: true, sync_state: "connected", equivocated: true },
    ]) {
      view.herd = status;
      const tree = view.machines(t);
      expect(control(tree, "st-herd-setup")).toBeUndefined();
      expect(control(tree, "st-m-add-ssh")).toBeUndefined();
      const headerBtn = view.machineHeaderAction(t);
      expect(headerBtn).toBeDefined();
      headerBtn!.click!(null, {});
    }
    expect(tabs).toEqual(Array(7).fill("ssh"));

    for (const status of [{ joined: false }, { joined: true, admin: true, sync_state: "connected" }]) {
      view.herd = status;
      expect(control(view.machines(t), "st-m-add-ssh")).toBeUndefined();
    }
  } finally { record = false; }
});

test("legacy SSH remove stays compatible and switching requires a confirmed herd member", async () => {
  const view = new Settings();
  const t = { muted: "#ccc", accent: "#abc", border: "#333", background: "#111" };
  const machine = { name: "lab", target: "user@lab", state: "connected", shadows_network: "lab-peer" };
  const member = { name: "lab-peer", key: "peer" };
  view.machineBusy = {};
  view.machineResults = {};
  view.handle = { focus() {} };
  view.loadMachines = async () => {};
  let task: Promise<void> | undefined;
  const cx = { notify() {}, spawn(run: (cx: any) => Promise<void>) { task = run(cx); } };
  const calls: string[][] = [];
  herdHc = async (args) => { calls.push(args); return { code: 0, stdout: "{}", stderr: "" }; };
  record = true;
  try {
    view.herd = { joined: false };
    expect(control(view.machineRow(t, machine), "st-switch-lab")).toBeUndefined();
    view.machineAction("lab", "rm", cx);
    await task;
    expect(calls).toEqual([["machine", "rm", "lab"]]);

    view.herd = { admin: true, joined: true, members: [member] };
    const shadowed = view.machineRow(t, machine);
    expect(control(shadowed, "st-m-rm-lab")).toBeUndefined();
    control(shadowed, "st-switch-lab")?.click?.(null, cx);
    await task;
    expect(calls.at(-1)).toEqual(["--json", "machine", "rm", "--ssh", "lab"]);
  } finally { record = false; herdHc = undefined; }
});

test("Escape dismisses the picker, confirm strip, and device page before closing Settings", () => {
  const view = new Settings();
  const cx = { notify() {} };
  view.handle = { focus() {} };
  view.stack = [{ key: "desktop", name: "Desktop" }];
  view.picking = "wsl";
  view.herdConfirm = "danger:machine:rm:desktop";
  overlayChanges.length = 0;

  view.dismiss(cx);
  expect(view.picking).toBeNull();
  expect(view.herdConfirm).toBeTruthy();
  expect(view.stack).toHaveLength(1);
  view.dismiss(cx);
  expect(view.herdConfirm).toBeNull();
  expect(view.stack).toHaveLength(1);
  view.dismiss(cx);
  expect(view.stack).toHaveLength(0);
  expect(overlayChanges).toEqual([]);
  view.dismiss(cx);
  expect(overlayChanges).toEqual([["close", "settings"]]);
});

test("leaving the herd requires a separate confirmation control", () => {
  const view = new Settings();
  const cx = { notify() {} };
  const actions: string[][] = [];
  const args = ["network", "leave"];
  view.herdAction = (args: string[]) => actions.push(args);
  const render = () => view.herdDanger({ blocked: "#f00" }, "Leave this herd", "Requires a new invite.", args);
  record = true;
  try {
    const first = render();
    expect(control(first, "st-herd-confirm-confirm")).toBeUndefined();
    const trigger = control(first, "st-herd-danger")!.click!;
    trigger(null, cx);
    trigger(null, cx);
    const armed = render();
    expect(control(armed, "st-herd-danger")).toBeUndefined();
    expect(actions).toEqual([]);
    const confirm = control(armed, "st-herd-confirm-confirm")!.click!;
    control(armed, "st-herd-confirm-cancel")!.click!(null, cx);
    confirm(null, cx);
    expect(actions).toEqual([]);
    trigger(null, cx);
    control(render(), "st-herd-confirm-confirm")!.click!(null, cx);
    expect(actions).toEqual([args]);
  } finally { record = false; }
});

test("broken settings.json shows a warning with the current section", async () => {
  const view = new Settings();
  const previous = globalThis.window;
  Object.assign(globalThis, { window: { viewport_size: () => ({ width: 1280, height: 820 }) } });
  view.stack = [];
  view.section = "alerts";
  view.handle = { focus() {} };
  const cx = { notify() {} };
  record = true;
  try {
    resetDisk("{broken");
    await view.load();
    expect([...renderedItems(view.render(cx))]).toContain("settings.json has errors. Check settings.error before making changes.");
    resetDisk('{"sounds":{"enabled":false}}');
    await view.load();
    expect([...renderedItems(view.render(cx))]).not.toContain("settings.json has errors. Check settings.error before making changes.");
  } finally {
    record = false;
    Object.assign(globalThis, { window: previous });
  }
});

test("Add a machine closes Settings before opening the settings hand-off", () => {
  const view = new Settings();
  const previous = globalThis.window;
  Object.assign(globalThis, { window: { viewport_size: () => ({ width: 1280, height: 820 }) } });
  overlayChanges.length = 0;
  try {
    view.openMachineAdd("invite", { name: "lab" });
    expect(overlayChanges).toEqual([
      ["close", "settings"],
      ["open", expect.objectContaining({
        mod: "machine-add", kind: "dialog",
        props: { from: "settings", tab: "invite", herdSsh: { name: "lab" } },
      })],
    ]);
  } finally { Object.assign(globalThis, { window: previous }); }
});

function createRemoteHarness(initial: {
  remotes?: any[];
  docker_remotes?: any[];
  ssh_docker_remotes?: any[];
  entries?: any[];
  active_remote?: string | null;
  remote_errors?: any[];
  active_remote_error?: any;
  reconcile_state?: { revision: number; status: string; error: string | null };
} = {}) {
  const initialEntries = initial.entries
    ? initial.entries.map((r) => ({ ...r }))
    : [
        ...(initial.remotes ?? []).map((r) => ({ kind: r.kind ?? "ssh", ...r })),
        ...(initial.docker_remotes ?? []).map((r) => ({ kind: "docker", ...r })),
        ...(initial.ssh_docker_remotes ?? []).map((r) => ({ kind: "ssh_docker", ...r })),
      ];
  const state = {
    entries: initialEntries,
    get remotes() {
      return this.entries
        .filter((r) => !r.kind || r.kind === "ssh")
        .map(({ kind: _kind, ...rest }) => ({ ...rest, key: rest.key ?? "" }));
    },
    active_remote: initial.active_remote ?? null,
    remote_errors: (initial.remote_errors ?? []).map((e) => ({ ...e })),
    active_remote_error: initial.active_remote_error ?? null,
    reconcile_state: initial.reconcile_state
      ? { ...initial.reconcile_state }
      : { revision: 0, status: "idle", error: null as string | null },
  };
  const calls: string[] = [];
  const mutOpts: any[] = [];
  const failures: {
    load?: string;
    save?: string;
    remove?: string;
    setActive?: string;
    reconnect?: string;
    reconcileRetry?: string;
  } = {};
  const tasks: Promise<void>[] = [];
  let stopped = 0;
  const cx: any = {
    notify() {},
    stop_propagation() { stopped++; },
    spawn(fn: (cx: any) => Promise<void>) {
      tasks.push(fn(cx));
    },
  };
  remoteHandler = {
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
    saveRemote: async (entry, original, opts) => {
      calls.push(`save:${original ?? ""}:${entry.name}`);
      mutOpts.push(opts);
      if (failures.save) throw new Error(failures.save);
      if (original) {
        state.entries = state.entries.filter((r) => r.name !== original);
        state.remote_errors = state.remote_errors.filter((e) => e.raw_name !== original);
      }
      state.entries = state.entries.filter((r) => r.name !== entry.name);
      state.remote_errors = state.remote_errors.filter((e) => e.raw_name !== entry.name);
      state.entries.push({ kind: entry.kind ?? "ssh", ...entry });
      state.active_remote = entry.name;
      if (opts?.reconcile) {
        state.reconcile_state = {
          revision: state.reconcile_state.revision + 1,
          status: failures.reconnect ? "reconnect_failed" : "reconnecting",
          error: failures.reconnect ?? null,
        };
      }
      return { revision: state.reconcile_state.revision, reconcile_state: { ...state.reconcile_state } };
    },
    removeRemote: async (name, opts) => {
      calls.push(`remove:${name}`);
      mutOpts.push(opts);
      if (failures.remove) throw new Error(failures.remove);
      const wasActive = state.active_remote === name;
      state.entries = state.entries.filter((r) => r.name !== name);
      if (wasActive) state.active_remote = null;
      if (opts?.reconcile) {
        state.reconcile_state = {
          revision: state.reconcile_state.revision + 1,
          status: wasActive ? (failures.reconnect ? "reconnect_failed" : "reconnecting") : "done",
          error: wasActive ? (failures.reconnect ?? null) : null,
        };
      }
      return opts?.reconcile ? { revision: state.reconcile_state.revision, reconcile_state: { ...state.reconcile_state } } : null;
    },
    setActiveRemote: async (name, opts) => {
      calls.push(`setActive:${name ?? "null"}`);
      mutOpts.push(opts);
      if (failures.setActive) throw new Error(failures.setActive);
      state.active_remote = name;
      if (opts?.reconcile) {
        state.reconcile_state = {
          revision: state.reconcile_state.revision + 1,
          status: failures.reconnect ? "reconnect_failed" : "reconnecting",
          error: failures.reconnect ?? null,
        };
      }
      return opts?.reconcile ? { revision: state.reconcile_state.revision, reconcile_state: { ...state.reconcile_state } } : null;
    },
    testConnection: async (entry) => {
      if (entry.kind === "docker") {
        calls.push(`test:docker://${entry.user ? `${entry.user}@` : ""}${entry.container}`);
      } else if (entry.kind === "ssh_docker") {
        calls.push(`test:ssh+docker://${entry.user}@${entry.host}:${entry.port}/${entry.container_user ? `${entry.container_user}@` : ""}${entry.container}`);
      } else {
        calls.push(`test:${entry.user}@${entry.host}:${entry.port}`);
      }
      return { ok: true, version: "hc 0.1.22" };
    },
    reconcileState: () => ({ ...state.reconcile_state }),
    reconcileRetry: async (rev) => {
      calls.push(`reconcileRetry:${rev}`);
      if (failures.reconcileRetry) throw new Error(failures.reconcileRetry);
      state.reconcile_state = { revision: rev, status: "reconnecting", error: null };
      return { outcome: "started", state: { ...state.reconcile_state } };
    },
    reconnectNow: () => {
      calls.push("reconnectNow");
      if (failures.reconnect) throw new Error(failures.reconnect);
      return null;
    },
  };
  const view = new Settings();
  view.initRemote(cx);
  view.handle = { focus() {}, is_focused: () => false };
  view.section = "remote";
  const t = { ...palette({ background: "#17191d", foreground: "#eeeeef", border: "#ffffff18", blocked: "#f0705f" }), ansi2: "#4ade80", accent: "#60a5fa", input: "#ffffff30" };
  return {
    view, state, calls, mutOpts, failures, cx, t,
    get stopped() { return stopped; },
    resetStopped() { stopped = 0; },
    async settle() {
      while (tasks.length) await Promise.all(tasks.splice(0));
    },
    render() {
      return view.remote(t, cx);
    },
  };
}

test("Settings Remote renders full-row radio switching with green dot, optional SSH key subtitle, and no restart text", async () => {
  const h = createRemoteHarness({
    remotes: [
      { name: "prod", host: "10.0.0.1", port: 22, user: "alice", key: "~/.ssh/id_prod" },
      { name: "keyless", host: "10.0.0.2", port: 2222, user: "bob" },
    ],
    active_remote: null,
    remote_errors: [{ raw_name: "broken", detail: "host is required", raw_value: {} }],
  });
  record = true;
  try {
    await h.view.refreshRemote();
    let tree = h.render();
    const strings = [...renderedItems(tree)].filter((x): x is string => typeof x === "string");
    expect(strings.some((s) => /restart/i.test(s))).toBe(false);
    expect(strings).toContain("alice@10.0.0.1:22 · ~/.ssh/id_prod");
    expect(strings).toContain("bob@10.0.0.2:2222");
    expect(strings.some((s) => s.startsWith("bob@10.0.0.2:2222 ·"))).toBe(false);
    expect(control(tree, "st-remote-local-dot")?.bgColor).toBe("#4ade80");
    expect(control(tree, "st-remote-dot-prod")?.bgColor).toBe(h.t.dim);
    expect(control(tree, "st-remote-err-broken")?.click).toBeUndefined();

    // Header action renders + Add a Remote and opens frame-remote-add
    const previous = globalThis.window;
    Object.assign(globalThis, { window: { viewport_size: () => ({ width: 1280, height: 820 }) } });
    overlayChanges.length = 0;
    try {
      const headerBtn = h.view.remoteHeaderAction(h.t);
      expect(control(headerBtn, "st-remote-add")).toBeDefined();
      headerBtn.click!(null, h.cx);
      expect(overlayChanges).toEqual([
        ["close", "settings"],
        ["open", expect.objectContaining({ mod: "frame-remote-add", kind: "dialog", props: { from: "settings" } })],
      ]);
    } finally {
      Object.assign(globalThis, { window: previous });
    }

    // Full-row click switches to prod using opt-in { reconcile: true } without manual reconnectNow
    control(tree, "st-remote-prod")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["load", "setActive:prod", "load"]);
    expect(h.mutOpts.at(-1)).toEqual({ reconcile: true });
    expect(h.state.active_remote).toBe("prod");
    tree = h.render();
    expect(control(tree, "st-remote-dot-prod")?.bgColor).toBe("#4ade80");
    expect(control(tree, "st-remote-local-dot")?.bgColor).toBe(h.t.dim);

    // Full-row click on This computer switches back to local
    h.calls.length = 0;
    control(tree, "st-remote-local")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["setActive:null", "load"]);
    expect(h.state.active_remote).toBeNull();
  } finally {
    record = false;
    remoteHandler = undefined;
  }
});

test("Settings Remote isolates nested Edit, Delete, inline form, and confirmStrip clicks and cancels on Escape", async () => {
  const h = createRemoteHarness({
    remotes: [{ name: "prod", host: "10.0.0.1", port: 22, user: "alice", key: "~/.ssh/id_prod" }],
    active_remote: null,
  });
  record = true;
  try {
    await h.view.refreshRemote();
    let tree = h.render();

    const editBtn = control(tree, "st-remote-edit-prod")!;
    h.resetStopped();
    editBtn.mouseDowns?.left?.(null, h.cx);
    editBtn.click!(null, h.cx);
    expect(h.stopped).toBeGreaterThanOrEqual(2);
    expect(h.calls).toEqual(["load"]);
    expect(h.view.remoteEdit?.mode).toBe("edit");

    tree = h.render();
    for (const id of ["st-remote-edit-form-prod", "st-remote-target-input", "st-remote-key-input", "st-remote-name-input", "st-remote-browse", "st-remote-test", "st-remote-cancel", "st-remote-save"]) {
      const node = control(tree, id)!;
      expect(node).toBeDefined();
      h.resetStopped();
      node.mouseDowns?.left?.(null, h.cx);
      expect(h.stopped).toBeGreaterThanOrEqual(1);
    }

    overlayChanges.length = 0;
    h.view.dismiss(h.cx);
    expect(h.view.remoteEdit).toBeNull();
    expect(overlayChanges).toEqual([]);

    tree = h.render();
    const delBtn = control(tree, "st-remote-delete-prod")!;
    h.resetStopped();
    delBtn.mouseDowns?.left?.(null, h.cx);
    delBtn.click!(null, h.cx);
    expect(h.stopped).toBeGreaterThanOrEqual(2);
    expect(h.view.remoteEdit?.mode).toBe("delete");

    tree = h.render();
    expect(control(tree, "st-remote-rm-prod-strip")).toBeDefined();
    expect(control(tree, "st-remote-rm-prod-strip-cancel")).toBeDefined();
    expect(control(tree, "st-remote-rm-prod-strip-confirm")).toBeDefined();

    h.view.dismiss(h.cx);
    expect(h.view.remoteEdit).toBeNull();
    expect(h.state.remotes).toHaveLength(1);
    expect(overlayChanges).toEqual([]);
  } finally {
    record = false;
    remoteHandler = undefined;
  }
});

test("Settings Remote coordinates deletion via { reconcile: true } and never triggers duplicate reconnects", async () => {
  const h = createRemoteHarness({
    remotes: [
      { name: "prod", host: "10.0.0.1", port: 22, user: "alice", key: "~/.ssh/id_prod" },
      { name: "staging", host: "10.0.0.2", port: 22, user: "bob", key: "~/.ssh/id_stg" },
    ],
    active_remote: "prod",
  });
  record = true;
  try {
    await h.view.refreshRemote();
    h.calls.length = 0;

    // Delete inactive remote staging -> host marks done without reconnecting
    control(h.render(), "st-remote-delete-staging")!.click!(null, h.cx);
    control(h.render(), "st-remote-rm-staging-strip-confirm")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["remove:staging", "load"]);
    expect(h.state.active_remote).toBe("prod");
    expect(h.state.reconcile_state.status).toBe("done");

    // Delete active remote prod -> resets active_remote to null and host transitions to reconnecting
    h.calls.length = 0;
    control(h.render(), "st-remote-delete-prod")!.click!(null, h.cx);
    control(h.render(), "st-remote-rm-prod-strip-confirm")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["remove:prod", "load"]);
    expect(h.state.active_remote).toBeNull();
    expect(h.state.reconcile_state.status).toBe("reconnecting");
  } finally {
    record = false;
    remoteHandler = undefined;
  }
});

test("Settings Remote inline edit supports keyless SSH, duplicate checks, IPv6 compatibility, and pre-commit guards", async () => {
  const h = createRemoteHarness({
    remotes: [
      { name: "prod", host: "10.0.0.1", port: 22, user: "alice", key: "~/.ssh/id_prod" },
      { name: "staging", host: "10.0.0.2", port: 22, user: "bob", key: "~/.ssh/id_stg" },
      { name: "v6legacy", host: "[::1]", port: 2222, user: "carol", key: "~/.ssh/id_v6" },
    ],
    active_remote: "prod",
    remote_errors: [{ raw_name: "broken", detail: "bad", raw_value: {} }],
  });
  record = true;
  try {
    await h.view.refreshRemote();
    h.calls.length = 0;

    // 1. Edit SSH remote to clear key (keyless SSH) -> saves cleanly with { reconcile: true }
    control(h.render(), "st-remote-edit-staging")!.click!(null, h.cx);
    h.view.remoteTargetInput.set_value("bob@10.0.0.99:2200");
    h.view.remoteTargetInput.emit("change", h.cx);
    h.view.remoteKeyInput.set_value("");
    h.view.remoteKeyInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["load", "save:staging:staging", "load"]);
    expect(h.state.entries.find((r) => r.name === "staging")).toMatchObject({ host: "10.0.0.99", port: 2200 });
    expect(h.state.entries.find((r) => r.name === "staging").key).toBeUndefined();
    expect(h.state.active_remote).toBe("staging");

    // 2. Reject duplicate name against remotes & remote_errors without calling saveRemote
    h.calls.length = 0;
    control(h.render(), "st-remote-edit-staging")!.click!(null, h.cx);
    h.view.remoteNameInput.set_value("prod");
    h.view.remoteNameInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["load"]);
    expect(h.view.remoteFormError).toContain("already exists");

    h.calls.length = 0;
    h.view.remoteNameInput.set_value("broken");
    h.view.remoteNameInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["load"]);
    expect(h.view.remoteFormError).toContain("already exists");
    h.view.cancelRemoteEdit();

    // 3. Reject whitespace-only key
    h.calls.length = 0;
    control(h.render(), "st-remote-edit-prod")!.click!(null, h.cx);
    h.view.remoteKeyInput.set_value("   ");
    h.view.remoteKeyInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual([]);
    expect(h.view.remoteFormError).toContain("whitespace");
    h.view.cancelRemoteEdit();

    // 4. Reject newly introduced bracketed IPv6, preserve existing IPv6 edit
    h.calls.length = 0;
    control(h.render(), "st-remote-edit-prod")!.click!(null, h.cx);
    h.view.remoteTargetInput.set_value("alice@[::1]:22");
    h.view.remoteTargetInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual([]);
    expect(h.view.remoteFormError).toContain("Bracketed IPv6");
    h.view.cancelRemoteEdit();

    h.calls.length = 0;
    control(h.render(), "st-remote-edit-v6legacy")!.click!(null, h.cx);
    h.view.remoteTargetInput.set_value("carol@[::1]:2223");
    h.view.remoteTargetInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["load", "save:v6legacy:v6legacy", "load"]);

    // 5. Generation-guarded Browse and Test connection discard stale results after edit/cancel
    let resolvePick!: (v: string[] | null) => void;
    pickFilesHandler = () => new Promise((r) => { resolvePick = r; });
    control(h.render(), "st-remote-edit-prod")!.click!(null, h.cx);
    control(h.render(), "st-remote-browse")!.click!(null, h.cx);
    // Cancel edit before picker resolves
    h.view.cancelRemoteEdit();
    resolvePick(["/stale/key"]);
    await h.settle();
    expect(h.view.remoteEdit).toBeNull();
    pickFilesHandler = undefined;
  } finally {
    record = false;
    remoteHandler = undefined;
    pickFilesHandler = undefined;
  }
});

test("Settings Remote renders reactive reconcileState() transitions and invokes reconcileRetry(revision)", async () => {
  const h = createRemoteHarness({
    remotes: [{ name: "prod", host: "10.0.0.1", port: 22, user: "alice", key: "~/.ssh/id_prod" }],
    active_remote: null,
  });
  record = true;
  try {
    await h.view.refreshRemote();

    // 1. Reconnecting state renders indicator
    h.state.reconcile_state = { revision: 3, status: "reconnecting", error: null };
    let tree = h.render();
    expect(control(tree, "st-remote-reconciling")).toBeDefined();

    // 2. Async transition to reconnect_failed renders Retry reconnect calling reconcileRetry(3)
    h.state.reconcile_state = { revision: 3, status: "reconnect_failed", error: "Host unreachable" };
    tree = h.render();
    const retryBtn = control(tree, "st-remote-retry-reconcile");
    expect(retryBtn).toBeDefined();
    h.calls.length = 0;
    retryBtn!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["reconcileRetry:3", "load"]);

    // 3. Refresh failure renders Retry calling reconcileRetry(4)
    h.state.reconcile_state = { revision: 4, status: "refresh_failed", error: "disk error" };
    tree = h.render();
    expect(control(tree, "st-remote-retry-reconcile")).toBeDefined();

    // 4. Superseded renders notice without retry button
    h.state.reconcile_state = { revision: 5, status: "superseded", error: "Settings changed externally; select a target to reconnect." };
    tree = h.render();
    expect(control(tree, "st-remote-reconcile-superseded")).toBeDefined();
    expect(control(tree, "st-remote-retry-reconcile")).toBeUndefined();

    // 5. Async transition to newer done revision automatically refreshes list
    h.calls.length = 0;
    h.state.reconcile_state = { revision: 6, status: "done", error: null };
    h.render();
    await h.settle();
    expect(h.calls).toEqual(["load"]);
  } finally {
    record = false;
    remoteHandler = undefined;
  }
});

test("Settings Remote renders Docker and SSH + Docker rows and supports inline Edit, Test connection, and Delete", async () => {
  const h = createRemoteHarness({
    entries: [
      { kind: "ssh", name: "prod", host: "10.0.0.1", port: 22, user: "alice", key: "~/.ssh/id_prod" },
      { kind: "docker", name: "dev", container: "dev-box" },
      { kind: "ssh_docker", name: "prod/dev", host: "10.0.0.1", port: 2222, user: "alice", container: "dev-box", container_user: "1000:1000" },
    ],
    active_remote: "prod/dev",
  });
  record = true;
  try {
    await h.view.refreshRemote();
    let tree = h.render();
    const strings = [...renderedItems(tree)].filter((x): x is string => typeof x === "string");
    expect(strings).toContain("docker://dev-box");
    expect(strings).toContain("ssh+docker://alice@10.0.0.1:2222/1000:1000@dev-box");
    expect(control(tree, "st-remote-dot-prod/dev")?.bgColor).toBe("#4ade80");

    // Inline edit SSH + Docker row -> Test connection & Save with cleared container_user
    h.calls.length = 0;
    control(tree, "st-remote-edit-prod/dev")!.click!(null, h.cx);
    tree = h.render();
    expect(control(tree, "st-remote-target-input")).toBeDefined();
    expect(control(tree, "st-remote-key-input")).toBeDefined();
    expect(control(tree, "st-remote-container-input")).toBeDefined();
    expect(control(tree, "st-remote-user-input")).toBeDefined();

    control(tree, "st-remote-test")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["test:ssh+docker://alice@10.0.0.1:2222/1000:1000@dev-box"]);
    expect(h.view.remoteTest).toEqual({ status: "ok", message: "Connected (hc 0.1.22)" });

    h.calls.length = 0;
    h.view.remoteContainerInput.set_value("dev-box-2");
    h.view.remoteContainerInput.emit("change", h.cx);
    h.view.remoteUserInput.set_value("");
    h.view.remoteUserInput.emit("change", h.cx);
    control(h.render(), "st-remote-save")!.click!(null, h.cx);
    await h.settle();
    expect(h.calls).toEqual(["load", "save:prod/dev:prod/dev", "load"]);
    expect(h.state.entries.find((r) => r.name === "prod/dev")).toEqual({
      kind: "ssh_docker",
      name: "prod/dev",
      host: "10.0.0.1",
      port: 2222,
      user: "alice",
      container: "dev-box-2",
    });
  } finally {
    record = false;
    remoteHandler = undefined;
  }
});
