//! What runs in a terminal, as people see it: a name, an icon and a tile.
//! One table for every mod: `defaults/programs.json` (built in), with the
//! person's `programs.json` in the home folder on top (entry by entry). The
//! shipped icons are written to `icons/` in the home folder (the app's;
//! rewritten when they change). Mods read the result as `program` on
//! panes, agents and terminals.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;

const BUILT_IN: &str = include_str!("../defaults/programs.json");
include!(concat!(env!("OUT_DIR"), "/default_icons.rs"));

#[derive(Deserialize, Default)]
struct Table {
    #[serde(default)]
    shells: Vec<String>,
    #[serde(default)]
    interpreters: Vec<String>,
    #[serde(default)]
    programs: BTreeMap<String, Entry>,
}

#[derive(Deserialize, Serialize, Default, Clone)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// A path in the home folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    /// A one-color glyph, drawn in `color` (or the text color); else a picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    /// Other process names (or agents' 7501 app names) for this entry.
    #[serde(default, rename = "match", skip_serializing_if = "Vec::is_empty")]
    also: Vec<String>,
    /// How to start it, for an agent people can start from a menu (`knownAgents()`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    run: Vec<String>,
}

impl Entry {
    fn over(&mut self, mine: Entry) {
        self.name = mine.name.or(self.name.take());
        self.icon = mine.icon.or(self.icon.take());
        self.tint = mine.tint.or(self.tint);
        self.tile = mine.tile.or(self.tile.take());
        self.color = mine.color.or(self.color.take());
        if !mine.also.is_empty() {
            self.also = mine.also;
        }
        if !mine.run.is_empty() {
            self.run = mine.run;
        }
    }
}

/// The agents people pick most, first in menus; the rest follow by name.
const AGENTS_FIRST: &[&str] = &["claude", "codex", "pi", "opencode", "cursor", "copilot", "amp", "gemini", "grok"];

/// Every agent the table can start (entries with `run`), most picked first:
/// `{ key, name, icon, tint, tile, color, run }`.
pub fn startable() -> Vec<Value> {
    TABLE.with(|t| {
        let t = t.borrow();
        let mut keys: Vec<&String> = t.programs.iter().filter(|(_, e)| !e.run.is_empty()).map(|(k, _)| k).collect();
        keys.sort_by_key(|k| (AGENTS_FIRST.iter().position(|f| f == k).unwrap_or(AGENTS_FIRST.len()), k.to_string()));
        keys.into_iter()
            .map(|k| {
                let e = &t.programs[k];
                let mut v = shown(k, e, None, false, true);
                v["run"] = json!(e.run);
                v
            })
            .collect()
    })
}

/// Which of `commands` this machine can start, asked of the shell agents start
/// in (so an app opened from the Dock finds what the person's terminal finds).
/// On another machine (`on`): its login/interactive shell, as remote agents start.
pub fn installed(commands: &[String], on: Option<&str>) -> Result<Vec<String>, String> {
    let (_gen, target, wsl) = crate::remote::current_installed_connection_with_generation();
    installed_for_target(&target, wsl.as_deref(), commands, on)
}

const HC_EXEC_CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
const HC_EXEC_WRAPPER_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
enum HcExecError {
    MissingSh(String),
    Other(String),
}

impl HcExecError {
    fn into_string(self) -> String {
        match self {
            Self::MissingSh(s) | Self::Other(s) => s,
        }
    }
}

fn hc_exec_args(
    machine: Option<&str>,
    command: &str,
    args: &[String],
    limit: std::time::Duration,
) -> Vec<String> {
    let mut hc_args: Vec<String> = vec!["exec".into(), "--json".into()];
    if let Some(m) = machine {
        hc_args.extend(["--on".into(), m.into()]);
    }
    hc_args.extend([
        "--timeout".into(),
        limit.as_secs_f64().to_string(),
        "--".into(),
        command.into(),
    ]);
    hc_args.extend(args.iter().cloned());
    hc_args
}

fn build_hc_exec_command(
    target: &crate::remote::ConnectedTarget,
    wsl: Option<&str>,
    hc_args: &[String],
) -> Result<std::process::Command, String> {
    match target {
        crate::remote::ConnectedTarget::Remote(entry) => {
            crate::remote::remote_command_for_containment(entry, hc_args)
        }
        crate::remote::ConnectedTarget::Local => {
            let program = crate::core_bin::path();
            if let Some(distro) = wsl.filter(|d| !d.is_empty()) {
                let mut cmd = crate::wsl::command_for_distro(distro, program, None);
                cmd.args(hc_args);
                Ok(cmd)
            } else {
                let mut cmd = crate::spawn::command(program);
                cmd.args(hc_args);
                Ok(cmd)
            }
        }
    }
}

fn parse_hc_exec_json(
    out: &str,
    err: &str,
    command: &str,
    target_label: &str,
    limit: std::time::Duration,
) -> Result<(i32, String, String), HcExecError> {
    use base64::Engine;
    let v: Value = serde_json::from_str(out.trim())
        .or_else(|_| serde_json::from_str(err.trim()))
        .map_err(|_| HcExecError::Other(format!("hc exec: {}", err.trim())))?;
    if let Some(e) = v.get("error") {
        let msg = e
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("hc exec failed")
            .to_owned();
        if msg.contains("cannot start sh: program not found") {
            return Err(HcExecError::MissingSh(msg));
        }
        return Err(HcExecError::Other(msg));
    }
    if v.get("timed_out").and_then(Value::as_bool) == Some(true) {
        return Err(HcExecError::Other(format!(
            "{command} took longer than {} s on {target_label} and was stopped",
            limit.as_secs_f64()
        )));
    }
    let decode = |k: &str| -> Result<String, HcExecError> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(v.get(k).and_then(Value::as_str).unwrap_or_default())
            .map_err(|e| HcExecError::Other(e.to_string()))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let code = v.get("code").and_then(Value::as_i64).map_or(-1, |c| c as i32);
    Ok((code, decode("stdout")?, decode("stderr")?))
}

fn run_hc_exec_json_for_target(
    target: &crate::remote::ConnectedTarget,
    wsl: Option<&str>,
    machine: Option<&str>,
    command: &str,
    args: &[String],
    limit: std::time::Duration,
) -> Result<(i32, String, String), HcExecError> {
    let hc_args = hc_exec_args(machine, command, args, limit);
    let cmd = build_hc_exec_command(target, wsl, &hc_args).map_err(HcExecError::Other)?;
    let target_label = machine.unwrap_or_else(|| match target {
        crate::remote::ConnectedTarget::Remote(entry) => entry.name(),
        crate::remote::ConnectedTarget::Local => "local",
    });
    let wrapper_limit = limit + HC_EXEC_WRAPPER_GRACE;
    let label = format!("hc exec on {target_label}");
    let out = crate::remote::run_contained_command_with_timeout(cmd, wrapper_limit, &label, 8 << 20)
        .map_err(|e| {
            if e == "not_found" {
                HcExecError::Other(format!("cannot run {label}: program not found"))
            } else {
                HcExecError::Other(e)
            }
        })?;
    parse_hc_exec_json(&out.stdout, &out.stderr, command, target_label, limit)
}

fn installed_local_desktop(commands: &[String], wsl: Option<&str>) -> Result<Vec<String>, String> {
    if cfg!(windows) && wsl.is_none() {
        // The core refreshes user/system PATH; the app may have inherited only the system PATH.
        let mut args = vec!["exec".into(), "--".into(), crate::window::shell()];
        args.extend(installed_powershell(commands));
        return installed_result(
            commands,
            crate::mods::run_blocking(
                &crate::core_bin::path().to_string_lossy(),
                &args,
                None,
                HC_EXEC_CHECK_LIMIT,
            ),
        );
    }
    installed_here(&crate::window::shell(), commands)
}

/// Runs installed-program detection explicitly bound to the atomically captured
/// `(target, wsl)` pair without ever re-reading the global installed target.
pub fn installed_for_target(
    target: &crate::remote::ConnectedTarget,
    wsl: Option<&str>,
    commands: &[String],
    machine: Option<&str>,
) -> Result<Vec<String>, String> {
    installed_for_target_with(
        target,
        wsl,
        commands,
        machine,
        cfg!(windows),
        run_hc_exec_json_for_target,
        installed_local_desktop,
    )
}

fn installed_for_target_with<R, L>(
    target: &crate::remote::ConnectedTarget,
    wsl: Option<&str>,
    commands: &[String],
    machine: Option<&str>,
    desktop_is_windows: bool,
    mut run_exec: R,
    local_fallback: L,
) -> Result<Vec<String>, String>
where
    R: FnMut(
        &crate::remote::ConnectedTarget,
        Option<&str>,
        Option<&str>,
        &str,
        &[String],
        std::time::Duration,
    ) -> Result<(i32, String, String), HcExecError>,
    L: FnOnce(&[String], Option<&str>) -> Result<Vec<String>, String>,
{
    if commands.is_empty() {
        return Ok(Vec::new());
    }
    match machine {
        Some(m) => {
            let argv = crate::remote_shell::check(commands);
            let result = match run_exec(target, wsl, Some(m), &argv[0], &argv[1..], HC_EXEC_CHECK_LIMIT) {
                Err(HcExecError::MissingSh(_)) => {
                    run_exec(target, wsl, Some(m), "powershell.exe", &installed_powershell(commands), HC_EXEC_CHECK_LIMIT)
                }
                other => other,
            };
            installed_result(commands, result.map_err(HcExecError::into_string))
        }
        None => match target {
            // Checked BEFORE the Windows local branch so Windows desktops connected
            // to a remote core run detection inside the remote host/container.
            crate::remote::ConnectedTarget::Remote(entry) => {
                let argv = crate::remote_shell::check(commands);
                match run_exec(target, wsl, None, &argv[0], &argv[1..], HC_EXEC_CHECK_LIMIT) {
                    Ok(out) => installed_result(commands, Ok(out)),
                    Err(HcExecError::MissingSh(msg)) => {
                        tracing::warn!(
                            "remote core '{}' lacks POSIX sh ({msg}); falling back to local desktop detection",
                            entry.name()
                        );
                        local_fallback(commands, wsl)
                    }
                    Err(HcExecError::Other(msg)) => Err(msg),
                }
            }
            crate::remote::ConnectedTarget::Local => {
                let _ = desktop_is_windows;
                local_fallback(commands, wsl)
            }
        },
    }
}

fn installed_here(shell: &str, commands: &[String]) -> Result<Vec<String>, String> {
    let limit = std::time::Duration::from_secs(30);
    let mode = if cfg!(target_os = "macos") || crate::wsl::active().is_some() { "-lic" } else { "-ic" };
    let line = installed_line(commands, base(shell) == "fish");
    installed_result(commands, crate::mods::run_blocking(shell, &[mode.into(), line], None, limit)).or_else(|err| {
        // A shell that can't run the check (nushell): sh searches the runtime PATH,
        // which is where agents for such shells start (`window::unix_agent_argv`).
        let sh = crate::mods::run_blocking("/bin/sh", &["-c".into(), installed_line(commands, false)], None, limit);
        installed_result(commands, sh).map_err(|_| err)
    })
}

fn installed_result(commands: &[String], result: Result<(i32, String, String), String>) -> Result<Vec<String>, String> {
    let (code, out, err) = result?;
    if code != 0 || !out.lines().any(|line| line == "herdr-check-complete") {
        return Err(format!("could not check installed agents (exit {code}): {}", err.trim()));
    }
    let found: std::collections::HashSet<&str> = out.split("herdr-has:").skip(1).filter_map(|s| s.split_whitespace().next()).collect();
    Ok(commands.iter().filter(|c| found.contains(c.as_str())).cloned().collect())
}

fn installed_powershell(commands: &[String]) -> Vec<String> {
    let list = commands.iter().map(|c| powershell_quote(c)).collect::<Vec<_>>().join(",");
    let script = format!(
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); foreach($c in @({list})){{ if(Get-Command $c -ErrorAction SilentlyContinue){{ \"herdr-has:$c\" }} }}; \"herdr-check-complete\""
    );
    vec!["-NoLogo".into(), "-Command".into(), script]
}

/// Check in the shell itself for functions, but not aliases (`"$@"` cannot run them).
fn installed_line(commands: &[String], fish: bool) -> String {
    let checks = commands
        .iter()
        .map(|c| {
            let word = format!("'{}'", c.replace('\'', "'\\''"));
            let unalias = if fish { String::new() } else { format!("unalias -- {word} 2>/dev/null; ") };
            format!("{unalias}command -v {word} >/dev/null 2>&1 && printf 'herdr-has:%s\\n' {word};")
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("{checks} printf '\\nherdr-check-complete\\n'")
}

thread_local! {
    static TABLE: RefCell<Table> = RefCell::new(serde_json::from_str(BUILT_IN).expect("defaults/programs.json"));
}

pub fn path() -> std::path::PathBuf {
    crate::mods::app_dir().join("programs.json")
}

/// Writes the shipped icons into the home folder.
pub fn install_icons() {
    let dir = crate::mods::app_dir().join("icons");
    let _ = std::fs::create_dir_all(&dir);
    for (name, bytes) in DEFAULT_ICONS {
        let file = dir.join(name);
        if std::fs::read(&file).ok().as_deref() != Some(*bytes) {
            let _ = crate::persist::write_atomic(&file, bytes);
        }
    }
}

/// Reads the person's table on top of the built-in one. Err: what's wrong with their file.
pub fn load() -> Result<(), String> {
    let mut table: Table = serde_json::from_str(BUILT_IN).expect("defaults/programs.json");
    let result = match std::fs::read_to_string(path()) {
        Err(_) => Ok(()),
        Ok(text) => match serde_json::from_str::<Table>(&text) {
            Err(e) => Err(format!("programs.json: {e}")),
            Ok(mine) => {
                table.shells.extend(mine.shells);
                table.interpreters.extend(mine.interpreters);
                for (key, entry) in mine.programs {
                    table.programs.entry(key).or_default().over(entry);
                }
                Ok(())
            }
        },
    };
    TABLE.with(|t| *t.borrow_mut() = table);
    result
}

/// How a terminal shows: from the agent's own report (`app`), else the
/// program it runs (`argv`). `{ key, name, icon, tint, tile, color, shell, agent }`.
pub fn of(app: Option<&str>, argv: &[String]) -> Value {
    TABLE.with(|t| resolve(&t.borrow(), app, argv))
}

/// How the app calls an agent ("Kiro finished"), from its 7501 `app`: the
/// name `of` shows for it (the person's `programs.json` included), else the `app`.
pub fn name(app: &str) -> String {
    TABLE.with(|t| find(&t.borrow(), app).map(|(key, e)| e.name.clone().unwrap_or_else(|| key.to_owned()))).unwrap_or_else(|| app.to_owned())
}

/// An agent's 7501 `app` as a name Herdr ships (`claude` for `claude-code`),
/// else `other` (`unknown` when it gave none): never the person's own words.
pub fn agent_name(app: Option<&str>) -> String {
    static NAMES: std::sync::OnceLock<BTreeMap<String, String>> = std::sync::OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let table: Table = serde_json::from_str(BUILT_IN).expect("defaults/programs.json");
        let mut names = BTreeMap::new();
        for (key, e) in &table.programs {
            for alias in &e.also {
                names.insert(alias.to_lowercase(), key.clone());
            }
            names.insert(key.to_lowercase(), key.clone());
        }
        // Cursor's CLI is `agent`; keep that alias over the generic `agent` key.
        if let Some(cursor) = table.programs.get("cursor") {
            for alias in &cursor.also {
                names.insert(alias.to_lowercase(), "cursor".into());
            }
        }
        names
    });
    match app.map(str::trim).filter(|a| !a.is_empty()) {
        None => "unknown".into(),
        Some(a) => names.get(&a.to_lowercase()).cloned().unwrap_or_else(|| "other".into()),
    }
}

fn base(s: &str) -> &str {
    let s = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let s = s.trim_start_matches('-');
    // Windows: `pwsh.exe` is `pwsh`.
    match s.len().checked_sub(4) {
        Some(i) if s.is_char_boundary(i) && s[i..].eq_ignore_ascii_case(".exe") => &s[..i],
        _ => s,
    }
}

/// PowerShell's single quotes, which include the curly ones.
const PS_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];

/// `& 'prog' 'arg 1'`: a command for PowerShell's `-Command`, each word quoted.
pub fn powershell_line(cmd: &[String]) -> String {
    format!("& {}", cmd.iter().map(|w| powershell_quote(w)).collect::<Vec<_>>().join(" "))
}

pub(crate) fn powershell_quote(word: &str) -> String {
    let mut s = String::from("'");
    for ch in word.chars() {
        if PS_QUOTES.contains(&ch) {
            s.push(ch);
        }
        s.push(ch);
    }
    s + "'"
}

/// The words back from `powershell_line`.
fn powershell_words(line: &str) -> Option<Vec<String>> {
    let mut chars = line.strip_prefix("& ")?.chars().peekable();
    let mut words = Vec::new();
    while let Some(c) = chars.next() {
        if c == ' ' {
            continue;
        }
        if !PS_QUOTES.contains(&c) {
            return None;
        }
        let mut w = String::new();
        while let Some(ch) = chars.next() {
            if PS_QUOTES.contains(&ch) {
                if chars.peek().is_some_and(|n| PS_QUOTES.contains(n)) {
                    w.push(chars.next().unwrap_or(ch));
                    continue;
                }
                break;
            }
            w.push(ch);
        }
        words.push(w);
    }
    Some(words)
}

fn find<'a>(t: &'a Table, name: &str) -> Option<(&'a str, &'a Entry)> {
    let lower = name.to_lowercase();
    let by_key = t.programs.iter().find(|(k, _)| k.as_str() == name || k.to_lowercase() == lower);
    let by_match = t.programs.iter().find(|(_, e)| e.also.iter().any(|a| a == name || a.to_lowercase() == lower));
    // An explicit key wins — including a person's own `programs.json` entry —
    // except the generic `agent` fallback, which yields to a `match` (Cursor's
    // CLI process is named `agent`).
    match (by_key, by_match) {
        (Some((k, _)), Some((mk, me))) if k.as_str() == "agent" => Some((mk.as_str(), me)),
        (Some((k, e)), _) => Some((k.as_str(), e)),
        (None, Some((k, e))) => Some((k.as_str(), e)),
        (None, None) => None,
    }
}

fn resolve(t: &Table, app: Option<&str>, argv: &[String]) -> Value {
    if let Some(app) = app.filter(|a| !a.is_empty()) {
        return match find(t, app) {
            Some((key, e)) => shown(key, e, None, false, true),
            None => shown("agent", t.programs.get("agent").unwrap_or(&Entry::default()), Some(app), false, true),
        };
    }
    // The app starts commands in the person's shell: `zsh -ic '"$@"; exec "$0" -i' zsh <cmd>...`,
    // or fish's `command $argv[2..]; exec $argv[1] -i`; on macOS both as login shells (`-lic`, `-li`).
    if argv.len() > 4
        && t.shells.iter().any(|s| s == base(&argv[0]))
        && argv[1].starts_with('-')
        && argv[1].ends_with('c')
        && (argv[2].contains("\"$@\"") || matches!(argv[2].as_str(), "command $argv[2..]; exec $argv[1] -i" | "command $argv[2..]; exec $argv[1] -li"))
    {
        return resolve(t, None, &argv[4..]);
    }
    // On Windows: `pwsh -NoExit -Command "& 'codex' ..."`.
    if argv.len() == 4
        && t.shells.iter().any(|s| s == base(&argv[0]))
        && argv[1] == "-NoExit"
        && argv[2] == "-Command"
        && let Some(words) = powershell_words(&argv[3])
    {
        return resolve(t, None, &words);
    }
    let Some(first) = argv.first().map(|a| base(a)) else {
        return shown("shell", t.programs.get("shell").unwrap_or(&Entry::default()), None, true, false);
    };
    // `node .../vite.js dev`, `npx vite`, `uv run pytest`: the program they run, when it's known.
    if t.interpreters.iter().any(|i| i == first) {
        for arg in argv[1..].iter().filter(|a| !a.starts_with('-')) {
            // A script's name without its extension (`vite.js`), never a module path (`http.server`).
            let name = base(arg);
            let stem = [".js", ".mjs", ".cjs", ".ts", ".py", ".rb"].iter().find_map(|x| name.strip_suffix(x)).unwrap_or(name);
            if let Some((key, e)) = find(t, stem).filter(|(k, _)| !t.interpreters.iter().any(|i| i == k)) {
                return shown(key, e, None, false, false);
            }
        }
    }
    if let Some((key, e)) = find(t, first) {
        return shown(key, e, None, false, false);
    }
    if t.shells.iter().any(|s| s == first) {
        return shown("shell", t.programs.get("shell").unwrap_or(&Entry::default()), Some(first), true, false);
    }
    let mut e = t.programs.get("program").cloned().unwrap_or_default();
    e.tile = Some(hash_color(first).into());
    e.color = Some("#ffffff".into());
    shown("program", &e, Some(first), false, false)
}

fn shown(key: &str, e: &Entry, name: Option<&str>, shell: bool, agent: bool) -> Value {
    json!({
        "key": key,
        "name": name.map(str::to_owned).or_else(|| e.name.clone()).unwrap_or_else(|| key.to_owned()),
        "icon": e.icon,
        "tint": e.tint.unwrap_or(true),
        "tile": e.tile,
        "color": e.color,
        "shell": shell,
        "agent": agent,
    })
}

/// A color for a program nobody listed, the same every time.
fn hash_color(s: &str) -> &'static str {
    const PALETTE: [&str; 8] = ["#6d5bd0", "#2f80ed", "#0f9d8a", "#d9822b", "#c2417d", "#3a7d44", "#8a5a44", "#4e5d94"];
    let h = s.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    PALETTE[(h % PALETTE.len() as u32) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Table {
        serde_json::from_str(BUILT_IN).unwrap()
    }
    fn key(app: Option<&str>, argv: &[&str]) -> String {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        resolve(&t(), app, &argv)["key"].as_str().unwrap().to_owned()
    }

    #[test]
    fn powershell_words_survive_quotes() {
        let words: Vec<String> = ["pi", "it's \u{2019}fine\u{2019}", "", "a  b"].map(String::from).to_vec();
        let line = powershell_line(&words);
        assert_eq!(line, "& 'pi' 'it''s \u{2019}\u{2019}fine\u{2019}\u{2019}' '' 'a  b'");
        assert_eq!(powershell_words(&line), Some(words));
    }

    #[test]
    fn powershell_checks_keep_command_names_literal() {
        let argv = installed_powershell(&["claude".into(), "missing'command; $x".into(), "O’Brien".into()]);
        assert_eq!(argv[..2], ["-NoLogo", "-Command"]);
        assert!(argv[2].contains("@('claude','missing''command; $x','O’’Brien')"));
        assert!(argv[2].contains("[Console]::OutputEncoding"));
    }

    #[cfg(windows)]
    #[test]
    fn powershell_finds_installed_commands() {
        let commands = ["cmd.exe".into(), "herdr_missing_agent_440".into()];
        let result = crate::mods::run_blocking("powershell.exe", &installed_powershell(&commands), None, std::time::Duration::from_secs(30));
        assert_eq!(installed_result(&commands, result).unwrap(), ["cmd.exe"]);
    }

    #[test]
    fn agents_shells_tools_and_what_interpreters_run() {
        assert_eq!(key(Some("claude-code"), &["/bin/zsh"]), "claude");
        assert_eq!(key(Some("grok-build"), &["/bin/zsh"]), "grok");
        assert_eq!(key(Some("dsh-tui"), &["/bin/zsh"]), "dsh-tui");
        assert_eq!(key(None, &["dsh-tui"]), "dsh-tui");
        assert_eq!(key(Some("goose"), &["/bin/zsh"]), "goose");
        assert_eq!(key(None, &["goose"]), "goose");
        assert_eq!(key(None, &["agent"]), "cursor");
        assert_eq!(key(Some("agent"), &[]), "cursor");
        assert_eq!(key(Some("cursor-agent"), &[]), "cursor");
        assert_eq!(key(Some("newagent"), &[]), "agent");
        assert!(startable().iter().any(|a| a["key"] == "cursor" && a["run"] == json!(["agent"])));
        // A person's own key still beats a built-in `match` (python matches python3).
        let mut personal = t();
        personal.programs.insert(
            "python3".into(),
            Entry { name: Some("Project Python".into()), ..Entry::default() },
        );
        assert_eq!(resolve(&personal, None, &["python3".into()])["key"], "python3");
        assert_eq!(resolve(&personal, None, &["python3".into()])["name"], "Project Python");
        assert_eq!(key(None, &["/bin/zsh"]), "shell");
        assert_eq!(key(None, &["-zsh"]), "shell");
        assert_eq!(key(None, &["nvim", "x.rs"]), "nvim");
        assert_eq!(key(None, &["vi"]), "vim");
        assert_eq!(key(None, &["node", "/x/node_modules/.bin/vite", "dev"]), "vite");
        assert_eq!(key(None, &["npx", "vitest"]), "vitest");
        assert_eq!(key(None, &["node", "server.js"]), "node");
        assert_eq!(key(None, &["python3", "-m", "http.server", "8799"]), "python");
        assert_eq!(key(None, &["uv", "run", "pytest"]), "pytest");
        assert_eq!(key(None, &["mytool"]), "program");
        assert_eq!(key(None, &["/bin/zsh", "-ic", "\"$@\"; exec \"$0\" -i", "/bin/zsh", "vi", "x"]), "vim");
        assert_eq!(key(None, &["/usr/bin/fish", "-ic", "command $argv[2..]; exec $argv[1] -i", "/usr/bin/fish", "vi", "x"]), "vim");
        // macOS starts agents from a login shell (`-lic`, then `exec fish -li`).
        assert_eq!(key(None, &["/bin/zsh", "-lic", "\"$@\"; exec \"$0\" -li", "/bin/zsh", "cursor-agent"]), "cursor");
        assert_eq!(key(None, &["/opt/homebrew/bin/fish", "-lic", "command $argv[2..]; exec $argv[1] -li", "/opt/homebrew/bin/fish", "cursor-agent"]), "cursor");
        let line = powershell_line(&["codex".into(), "fix it".into()]);
        assert_eq!(key(None, &["pwsh.exe", "-NoExit", "-Command", &line]), "codex");
        assert_eq!(key(None, &[r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoExit", "-Command", &line]), "codex");
        assert_eq!(key(None, &[r"C:\Program Files\PowerShell\7\pwsh.exe"]), "shell");
        assert_eq!(key(None, &[r"C:\Windows\powershell.exe"]), "shell");
    }

    #[cfg(unix)]
    #[test]
    fn installed_checks_functions_and_quoted_names_but_not_aliases() {
        let commands = ["issue57_function", "issue57_alias", "printf", "missing'command; false"].map(String::from);
        let line = installed_line(&commands, false);
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("issue57_function() {{ :; }}; alias issue57_alias='printf alias'; {line}")])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(installed_result(&commands, Ok((0, String::from_utf8(out.stdout).unwrap(), String::new()))).unwrap(), ["issue57_function", "printf"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_check_runs_in_the_persons_shell_and_falls_back_to_sh_only_when_it_cannot() {
        use std::os::unix::fs::PermissionsExt;
        let temp = if cfg!(target_os = "linux") { std::path::PathBuf::from("/var/tmp") } else { std::env::temp_dir() };
        let dir = temp.join(format!("herdr-other-shell-check-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("rc")).unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().into_owned()
        };
        // Only the person's shell can find it: its rc adds `rc` to PATH.
        script("rc/issue240-rc-agent", "");
        // A sh-compatible shell under a name nothing knows; and nushell, which rejects sh syntax.
        let posix = script("mksh-custom", &format!("PATH={}:$PATH exec /bin/sh \"$@\"", dir.join("rc").display()));
        let nu = script("nu", "echo \"Error: nu::parser::shell_outerr\" >&2\nexit 1");
        let commands = ["sh", "issue240-rc-agent", "issue240-missing-agent"].map(String::from);
        let (posix, nu) = (installed_here(&posix, &commands), installed_here(&nu, &commands));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(posix.unwrap(), ["sh", "issue240-rc-agent"]);
        assert_eq!(nu.unwrap(), ["sh"]);
    }

    #[test]
    fn installed_check_failures_are_not_missing_agents() {
        let commands = ["claude".into()];
        assert_eq!(installed_result(&commands, Ok((0, "\nherdr-check-complete\n".into(), String::new()))).unwrap(), Vec::<String>::new());
        assert!(installed_result(&commands, Err("machine offline".into())).unwrap_err().contains("machine offline"));
        for (code, output) in [(1, "herdr-check-complete\n"), (0, ""), (0, "herdr-has:claude\n")] {
            assert!(installed_result(&commands, Ok((code, output.into(), "shell failed".into()))).is_err());
        }
    }

    #[test]
    fn every_entry_has_its_icon() {
        for (k, e) in t().programs {
            let icon = e.icon.unwrap_or_else(|| panic!("{k} has no icon"));
            let file = icon.strip_prefix("icons/").unwrap();
            assert!(DEFAULT_ICONS.iter().any(|(n, _)| *n == file), "{k}: {icon} not shipped");
        }
    }

    #[test]
    fn installed_for_target_routes_primary_remote_and_sub_machine_explicitly_without_global_reread() {
        use crate::remote::ConnectedTarget;
        use crate::settings::RemoteEntry;

        let remote_a = RemoteEntry::SshDocker {
            name: "prod/dev".into(),
            host: "10.0.0.1".into(),
            port: 22,
            user: "alice".into(),
            key: None,
            container: "dev-box".into(),
            container_user: None,
        };
        let remote_b = RemoteEntry::Docker {
            name: "other".into(),
            container: "other-box".into(),
            user: None,
        };
        let target_a = ConnectedTarget::Remote(remote_a.clone());

        // Switch global target to remote_b right before calling installed_for_target with captured target_a
        let core = crate::hc::offline();
        crate::remote::set_installed_connection(&core, ConnectedTarget::Remote(remote_b));

        let commands = vec!["remote_only_tool".into(), "desktop_only_tool".into()];

        // 1. Primary remote check (even on Windows desktop) executes on captured target_a, isolated from desktop PATH
        let mut seen = Vec::new();
        let found = installed_for_target_with(
            &target_a,
            None,
            &commands,
            None,
            true, // simulate Windows desktop
            |t, wsl, m, cmd, _args, limit| {
                seen.push((t.clone(), wsl.map(str::to_owned), m.map(str::to_owned), cmd.to_owned(), limit));
                Ok((0, "herdr-has:remote_only_tool\nherdr-check-complete\n".into(), String::new()))
            },
            |_, _| panic!("local fallback must not run on successful remote check"),
        )
        .unwrap();
        assert_eq!(found, vec!["remote_only_tool"]);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, target_a);
        assert_eq!(seen[0].2, None);
        assert_eq!(seen[0].3, "sh");
        assert_eq!(seen[0].4, HC_EXEC_CHECK_LIMIT);

        // 2. Sub-machine check on captured target_a never executes on newly switched global remote_b,
        //    and preserves Windows sub-machine powershell.exe fallback over captured target_a!
        let mut sub_calls = Vec::new();
        let sub_found = installed_for_target_with(
            &target_a,
            None,
            &commands,
            Some("win-box"),
            false,
            |t, wsl, m, cmd, _args, _| {
                sub_calls.push((t.clone(), wsl.map(str::to_owned), m.map(str::to_owned), cmd.to_owned()));
                if cmd == "sh" {
                    Err(HcExecError::MissingSh("cannot start sh: program not found".into()))
                } else {
                    Ok((0, "herdr-has:remote_only_tool\nherdr-check-complete\n".into(), String::new()))
                }
            },
            |_, _| panic!("sub-machine must never fall back to local desktop"),
        )
        .unwrap();
        assert_eq!(sub_found, vec!["remote_only_tool"]);
        assert_eq!(sub_calls.len(), 2);
        assert_eq!(sub_calls[0], (target_a.clone(), None, Some("win-box".into()), "sh".into()));
        assert_eq!(sub_calls[1], (target_a.clone(), None, Some("win-box".into()), "powershell.exe".into()));

        // 3. Local primary core with captured WSL distro + Windows sub-machine preserves captured wsl + powershell fallback
        let mut wsl_calls = Vec::new();
        let wsl_found = installed_for_target_with(
            &ConnectedTarget::Local,
            Some("Ubuntu"),
            &commands,
            Some("win-worker"),
            true,
            |t, wsl, m, cmd, _args, _| {
                wsl_calls.push((t.clone(), wsl.map(str::to_owned), m.map(str::to_owned), cmd.to_owned()));
                if cmd == "sh" {
                    Err(HcExecError::MissingSh("cannot start sh: program not found".into()))
                } else {
                    Ok((0, "herdr-has:desktop_only_tool\nherdr-check-complete\n".into(), String::new()))
                }
            },
            |_, _| panic!("sub-machine must not use local fallback"),
        )
        .unwrap();
        assert_eq!(wsl_found, vec!["desktop_only_tool"]);
        assert_eq!(wsl_calls[0], (ConnectedTarget::Local, Some("Ubuntu".into()), Some("win-worker".into()), "sh".into()));
        assert_eq!(wsl_calls[1], (ConnectedTarget::Local, Some("Ubuntu".into()), Some("win-worker".into()), "powershell.exe".into()));

        // Verify build_hc_exec_command routes Local+WSL via wsl.exe -d Ubuntu without reading global target
        let wsl_cmd = build_hc_exec_command(&ConnectedTarget::Local, Some("Ubuntu"), &["exec".into(), "--json".into()]).unwrap();
        assert_eq!(wsl_cmd.get_program(), "wsl.exe");
        let wsl_argv: Vec<String> = wsl_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(wsl_argv.windows(2).any(|w| w == ["-d", "Ubuntu"]), "argv: {wsl_argv:?}");

        // Verify build_hc_exec_command routes Remote via remote_command (ssh + docker exec)
        let rem_cmd = build_hc_exec_command(&target_a, None, &["exec".into(), "--json".into()]).unwrap();
        assert_eq!(rem_cmd.get_program(), "ssh");
        let rem_argv: Vec<String> = rem_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(rem_argv.last().unwrap().contains("docker exec -i dev-box hc exec --json"));

        // 4. Primary remote falls back to local ONLY on structured MissingSh, NEVER on transport/timeout/malformed errors
        let mut fallback_ran = false;
        let fallback_res = installed_for_target_with(
            &target_a,
            None,
            &commands,
            None,
            false,
            |_, _, _, _, _, _| Err(HcExecError::MissingSh("cannot start sh: program not found".into())),
            |_, _| {
                fallback_ran = true;
                Ok(vec!["desktop_only_tool".into()])
            },
        )
        .unwrap();
        assert!(fallback_ran);
        assert_eq!(fallback_res, vec!["desktop_only_tool"]);

        let err = installed_for_target_with(
            &target_a,
            None,
            &commands,
            None,
            false,
            |_, _, _, _, _, _| Err(HcExecError::Other("ssh transport failed".into())),
            |_, _| panic!("transport error must never fall back to local desktop"),
        )
        .unwrap_err();
        assert!(err.contains("ssh transport failed"));

        // Restore local target
        crate::remote::set_installed_connection(&core, ConnectedTarget::Local);
    }

    #[test]
    fn parse_hc_exec_json_distinguishes_missing_sh_timeout_and_malformed() {
        use base64::Engine;
        let limit = std::time::Duration::from_secs(30);

        // Core-enforced timeout
        let timed = parse_hc_exec_json(r#"{"timed_out":true}"#, "", "sh", "prod", limit).unwrap_err();
        assert!(matches!(timed, HcExecError::Other(ref m) if m.contains("took longer than 30 s")));

        // Structured missing sh
        let miss = parse_hc_exec_json(
            "",
            r#"{"error":{"message":"cannot start sh: program not found"}}"#,
            "sh",
            "prod",
            limit,
        )
        .unwrap_err();
        assert!(matches!(miss, HcExecError::MissingSh(_)));

        // Malformed output is Other (never MissingSh)
        let bad = parse_hc_exec_json("not json", "ssh: broken pipe", "sh", "prod", limit).unwrap_err();
        assert!(matches!(bad, HcExecError::Other(ref m) if m.contains("broken pipe")));

        // Valid base64 stdout/stderr
        let out_b64 = base64::engine::general_purpose::STANDARD.encode("herdr-has:claude\nherdr-check-complete\n");
        let ok = parse_hc_exec_json(&format!(r#"{{"code":0,"stdout":"{out_b64}","stderr":""}}"#), "", "sh", "prod", limit).unwrap();
        assert_eq!(ok.0, 0);
        assert!(ok.1.contains("herdr-has:claude"));
    }

    #[cfg(unix)]
    #[test]
    fn program_detection_wrapper_bounds_pipe_draining_and_kills_descendants() {
        let root = crate::test_tmp().join(format!("herdr-prog-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let pid_file = root.join("child.pid");

        // Wrapper exits immediately with status 0 while a descendant retains stdout open.
        let mut cmd = std::process::Command::new("sh");
        cmd.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}'; exit 0", pid_file.display()),
        ]);

        let start = std::time::Instant::now();
        let err = crate::remote::run_contained_command_with_timeout(
            cmd,
            std::time::Duration::from_millis(120),
            "hc exec on prod",
            8 << 20,
        )
        .err()
        .unwrap();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));

        let desc_pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while unsafe { libc::kill(desc_pid, 0) } == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_ne!(
            unsafe { libc::kill(desc_pid, 0) },
            0,
            "pipe-holding descendant must be terminated when wrapper deadline expires"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
