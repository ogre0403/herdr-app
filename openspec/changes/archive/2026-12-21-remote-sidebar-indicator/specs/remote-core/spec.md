# Spec Delta

## MODIFIED Requirements

### Requirement: Scope of remote transport

The system SHALL remote the core RPC data plane (workspace/terminal CRUD, event subscription, terminal attach/I/O, `machine/*` mesh display) and the explicitly listed `hc` CLI/control operations (including but not limited to connection testing and update probes, plus `hc` commands from mods/programs routed through the active remote transport — SSH or Docker exec). The following operations SHALL remain local: app self-update and `mods.rs` file watching.

#### Scenario: Remote workspaces and terminals visible

- **WHEN** the app is connected to a remote or container core that has workspaces and terminals
- **THEN** they appear in the sidebar and panes including remote's own `machine/tN` terminals, while sidebar and status indicators identify the remote core by its configured name and transport icon instead of `"This computer"`

#### Scenario: Remote core's machine mesh displayed

- **WHEN** the remote core has its own `hc machine add` connections
- **THEN** those machines' terminals are displayed with qualified addresses (`machine/tN`) as in local mode

## ADDED Requirements

### Requirement: Remote core indicator in sidebar and status mods

When connected to a local core, the sidebar Spaces list, footer, machine menu, and workspace status SHALL preserve existing `"This computer"` behavior (omitting the local header when no `hc machine add` machines exist). When connected to a remote core, those surfaces SHALL display the active remote's `name` and transport icon (`network` for SSH, `box` for Docker) in place of `"This computer"`, and SHALL always render the remote core's header in the Spaces list even when no machines exist.

#### Scenario: Local core with no machines preserves flat space list

- **WHEN** the app is connected to the local core and no `hc machine add` machines exist
- **THEN** the Spaces list in `sheet-side` and `spaces` renders space rows directly without a `"This computer"` group header, while the sidebar footer and machine switcher menu display `"This computer"` with the `monitor` icon

#### Scenario: Local core with machines preserves This computer header

- **WHEN** the app is connected to the local core and one or more `hc machine add` machines exist
- **THEN** the Spaces list renders `"This computer"` with the `monitor` icon before its spaces, followed by each machine header with the `server` icon and its spaces

#### Scenario: Remote core without machines displays remote header

- **WHEN** the app is connected to an SSH remote named `"prod"` or a Docker remote named `"dev-box"` and no `hc machine add` machines exist on that remote
- **THEN** the Spaces list still renders the remote core's group header labeled `"prod"` (with `network` icon) or `"dev-box"` (with `box` icon) above its spaces, or above `"+ New space there"` when the remote core has no spaces, and collapsed rail tooltips reference the remote name instead of `"This computer"`

#### Scenario: Remote core with machines displays remote header and machine groups

- **WHEN** the app is connected to a remote core named `"prod"` that also has `hc machine add` machines (e.g. `"gpu-box"`)
- **THEN** the Spaces list renders the `"prod"` header (with `network` or `box` icon) and its spaces first, followed by `"gpu-box"` (with `server` icon) and its spaces, while new-space actions on `"prod"` still target the remote core itself (`machine: ""`)

#### Scenario: Sidebar footer, machines menu, and workspace status show remote name

- **WHEN** the app is connected to a remote core named `"prod"` and the active space lives directly on that remote core (`machine === null`)
- **THEN** the `sheet-side` footer, the `machines` popup menu item for the primary core, and the `workspace-status` mod display `"prod"` with the `network` (SSH) or `box` (Docker) icon instead of `"This computer"`; if the active space is on a sub-machine `"gpu-box"`, the footer and `workspace-status` display `"gpu-box"` with the `server` icon while the `machines` menu still labels the primary core `"prod"`

#### Scenario: Settings Remote page keeps This computer local row

- **WHEN** the user opens Settings → Remote while connected to a remote core
- **THEN** the local target option in Settings → Remote continues to display `"This computer"` so the user can switch back to the local core

### Requirement: Live connected remote mod API

The `herdr` mod API SHALL expose `remote.current()` returning `{ name: string, kind: "ssh" | "docker" } | null` reflecting the live connected core (`null` for local), backed by the reactive mod snapshot so mods reading it automatically re-render on initial connect and reconnect.

#### Scenario: Local connection reports null

- **WHEN** the app is connected to the local core
- **THEN** `remote.current()` returns `null`

#### Scenario: Remote connection reports name and kind reactively

- **WHEN** the app connects or reconnects to an SSH remote `"prod"` or Docker remote `"dev-box"`
- **THEN** `remote.current()` returns `{ name: "prod", kind: "ssh" }` or `{ name: "dev-box", kind: "docker" }` respectively, and mods that called `remote.current()` re-render automatically even when both cores have zero spaces and zero machines
