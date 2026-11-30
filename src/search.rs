//! What the launcher can find (apps, Nordlys commands, files, clipboard
//! history), how a query ranks them, and what happens on Enter.

use crate::apps::{self, App};
use crate::files;
use crate::icons;
use nordlys_config::Config;
use nordlys_ipc::{Request, Response};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    App,
    Command,
    File,
    Clip,
    Calc,
    Emoji,
    Web,
    Window,
    Key,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::App => "Apps",
            Kind::Command => "Commands",
            Kind::File => "Files",
            Kind::Clip => "Clipboard",
            Kind::Calc => "Calculator",
            Kind::Emoji => "Emoji",
            Kind::Web => "Web Search",
            Kind::Window => "Open Windows",
            Kind::Key => "Keybindings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    All,
    Commands,
    Files,
    /// Only here: copied text never shows in an ordinary search.
    Clipboard,
    Calc,
    Emoji,
    Web,
    Windows,
    Keys,
}

impl Mode {
    /// `>` commands, `/` files, `#` clipboard, `=` calc, `:` emoji, `?` web, `@` windows, `!` keys.
    pub fn split(query: &str) -> (Mode, &str) {
        let q = query.trim_start();
        if let Some(rest) = q.strip_prefix('>') {
            (Mode::Commands, rest.trim())
        } else if let Some(rest) = q.strip_prefix('/') {
            (Mode::Files, rest.trim())
        } else if let Some(rest) = q.strip_prefix('#') {
            (Mode::Clipboard, rest.trim())
        } else if let Some(rest) = q.strip_prefix('=') {
            (Mode::Calc, rest.trim())
        } else if let Some(rest) = q.strip_prefix(':') {
            (Mode::Emoji, rest.trim())
        } else if let Some(rest) = q.strip_prefix('?') {
            (Mode::Web, rest.trim())
        } else if let Some(rest) = q.strip_prefix('@') {
            (Mode::Windows, rest.trim())
        } else if let Some(rest) = q.strip_prefix('!') {
            (Mode::Keys, rest.trim())
        } else {
            (Mode::All, q.trim())
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    App(usize),
    Ipc(Request),
    Group(String),
    Shell(String),
    /// A shell command that asks first: the launcher runs it on a second
    /// Enter. `verb` finishes "Press Enter again to …".
    Confirm {
        cmd: String,
        verb: &'static str,
    },
    Open(PathBuf),
    Copy(String),
    BringWindow(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    pub desc: String,
    pub key: Option<String>,
    pub action: Action,
    /// Icon for commands and files; apps get their art, else a letter tile.
    pub icon: Option<char>,
    /// The app's icon file, when its theme has one.
    pub art: Option<PathBuf>,
    /// Extra lower-case words to match on (keywords, generic name, id).
    terms: Vec<String>,
}

impl Item {
    /// Stable key for launch history.
    pub fn history_key(&self) -> String {
        match &self.action {
            Action::App(_) => format!("app:{}", self.name),
            // Copied text stays out of the launch history.
            _ if self.kind == Kind::Clip => String::new(),
            Action::Open(p) => format!("file:{}", p.display()),
            _ => format!("cmd:{}", self.name),
        }
    }
}

pub struct Catalog {
    pub apps: Vec<App>,
    items: Vec<Item>,
    files: Vec<PathBuf>,
    /// Clipboard history, newest first: cliphist's id and a preview.
    clips: Vec<(u64, String)>,
    history: HashMap<String, u32>,
    config: Config,
}

impl Catalog {
    pub fn load(config: &Config) -> Self {
        Self::new(apps::installed(), config.clone(), load_history())
    }

    pub fn new(apps: Vec<App>, config: Config, history: HashMap<String, u32>) -> Self {
        let mut items: Vec<Item> = apps
            .iter()
            .enumerate()
            .map(|(i, a)| Item {
                kind: Kind::App,
                name: a.name.clone(),
                desc: a
                    .comment
                    .clone()
                    .or_else(|| a.generic.clone())
                    .unwrap_or_default(),
                key: None,
                action: Action::App(i),
                icon: None,
                art: a.icon.clone(),
                terms: a
                    .keywords
                    .iter()
                    .cloned()
                    .chain(a.generic.clone())
                    .chain([a.short_id()])
                    .map(|s| s.to_lowercase())
                    .collect(),
            })
            .collect();
        items.extend(commands(&config));
        Self {
            apps,
            items,
            files: vec![],
            clips: vec![],
            history,
            config,
        }
    }

    pub fn set_files(&mut self, files: Vec<PathBuf>) {
        self.files = files;
    }

    pub fn files_ready(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn set_clips(&mut self, clips: Vec<(u64, String)>) {
        self.clips = clips;
    }

    /// Ranked results, grouped Apps → Commands → Files.
    pub fn search(&self, query: &str) -> Vec<Item> {
        let (mode, q) = Mode::split(query);
        let q = q.to_lowercase();
        match mode {
            Mode::Clipboard => return self.best_clips(&q, 10),
            Mode::Calc => {
                return calc_items(query.trim_start().strip_prefix('=').unwrap_or(&q).trim());
            }
            Mode::Emoji => return emoji_items(&q, 14),
            Mode::Web => {
                return web_items(query.trim_start().strip_prefix('?').unwrap_or(&q).trim());
            }
            Mode::Windows => return window_items(&q),
            Mode::Keys => return key_items(&q, 14),
            _ => {}
        }
        let (apps, cmds, file_cap) = match mode {
            Mode::All => (4, 3, if q.chars().count() >= 2 { 3 } else { 0 }),
            Mode::Commands => (0, 9, 0),
            Mode::Files => (0, 0, 9),
            Mode::Clipboard | Mode::Calc | Mode::Emoji | Mode::Web | Mode::Windows | Mode::Keys => {
                unreachable!()
            }
        };
        let mut out = self.best(Kind::App, &q, apps);
        out.extend(self.best(Kind::Command, &q, cmds));
        if file_cap > 0 {
            out.extend(self.best_files(&q, file_cap));
        }
        out
    }

    fn best(&self, kind: Kind, q: &str, cap: usize) -> Vec<Item> {
        if cap == 0 {
            return vec![];
        }
        let mut scored: Vec<(i32, &Item)> = self
            .items
            .iter()
            .filter(|it| it.kind == kind)
            .filter_map(|it| {
                let s = if q.is_empty() {
                    Some(0)
                } else {
                    item_score(q, it)
                }?;
                let used = self.history.get(&it.history_key()).copied().unwrap_or(0) as i32;
                Some((s + (used * 4).min(40), it))
            })
            .collect();
        // Higher score first; ties keep alphabetical (apps) or declared (commands) order.
        scored.sort_by_key(|s| std::cmp::Reverse(s.0));
        scored
            .into_iter()
            .take(cap)
            .map(|(_, it)| it.clone())
            .collect()
    }

    fn best_files(&self, q: &str, cap: usize) -> Vec<Item> {
        if q.is_empty() {
            return vec![];
        }
        let mut scored: Vec<(i32, &PathBuf)> = self
            .files
            .iter()
            .filter_map(|p| {
                let name = p.file_name()?.to_string_lossy().to_lowercase();
                // Shallow paths win ties: ~/notes.md before ~/a/b/c/notes.md.
                score(q, &name).map(|s| (s - p.components().count() as i32, p))
            })
            .collect();
        scored.sort_by_key(|s| std::cmp::Reverse(s.0));
        scored
            .into_iter()
            .take(cap)
            .map(|(_, p)| Item {
                kind: Kind::File,
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                desc: files::pretty_dir(p),
                key: None,
                action: Action::Open(p.clone()),
                icon: Some(icons::FILE),
                art: None,
                terms: vec![],
            })
            .collect()
    }

    /// Newest first; a query filters them, best match first.
    fn best_clips(&self, q: &str, cap: usize) -> Vec<Item> {
        let mut scored: Vec<(i32, usize)> = self
            .clips
            .iter()
            .enumerate()
            .filter_map(|(i, (_, text))| {
                let lower = text.to_lowercase();
                let s = if q.is_empty() {
                    0
                } else if lower.contains(q) {
                    100
                } else {
                    score(q, &lower)?
                };
                // Recency breaks ties.
                Some((s, i))
            })
            .collect();
        scored.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
        scored
            .into_iter()
            .take(cap)
            .map(|(_, i)| {
                let (id, text) = &self.clips[i];
                let image = text.starts_with("[[ binary data");
                Item {
                    kind: Kind::Clip,
                    name: one_line(text),
                    desc: if image {
                        "Image".into()
                    } else {
                        format!("{} characters", text.chars().count())
                    },
                    key: None,
                    // The id is a number, so it's safe in a shell command.
                    action: Action::Shell(format!(
                        "printf '%s\\t\\n' {id} | cliphist decode | wl-copy"
                    )),
                    icon: Some(if image { icons::EYE } else { icons::FILE }),
                    art: None,
                    terms: vec![],
                }
            })
            .collect()
    }

    /// Carry out an item. `alt` is Ctrl+Enter: open a file's folder instead.
    pub fn run(&mut self, item: &Item, alt: bool) -> Result<(), String> {
        let result = match &item.action {
            Action::App(i) => self.apps[*i].launch().map_err(|e| e.to_string()),
            Action::Ipc(req) => stage_request(req.clone()),
            Action::Group(name) => self.launch_group(name),
            Action::Shell(cmd) | Action::Confirm { cmd, .. } => {
                apps::spawn_shell(cmd).map_err(|e| e.to_string())
            }
            Action::Open(p) => {
                let target = if alt { p.parent().unwrap_or(p) } else { p };
                apps::open_path(target).map_err(|e| e.to_string())
            }
            Action::Copy(text) => copy_to_clipboard(text),
            Action::BringWindow(id) => {
                let comp = crate::sources::Compositor::detect();
                comp.bring(&crate::sources::ShelfWindow {
                    id: id.clone(),
                    app: String::new(),
                    title: String::new(),
                    preview: None,
                });
                Ok(())
            }
        };
        if result.is_ok() && !matches!(item.kind, Kind::Clip | Kind::Calc | Kind::Emoji | Kind::Key)
        {
            *self.history.entry(item.history_key()).or_default() += 1;
            save_history(&self.history);
        }
        result
    }

    /// Ask nordlys-comp to launch the group; without it, start the apps in order.
    fn launch_group(&self, name: &str) -> Result<(), String> {
        if ipc(Request::Group {
            name: name.to_owned(),
        })
        .is_ok()
        {
            return Ok(());
        }
        let group = self
            .config
            .group(name)
            .ok_or(format!("no group {name:?}"))?;
        // On Hyprland, a new workspace means its first empty one; the apps
        // then map there. Elsewhere they open where you are.
        if group.open_in == nordlys_config::OpenIn::NewWorkspace {
            crate::sources::Compositor::detect().go_to_empty_workspace();
        }
        let dir = group.dir_path();
        for id in &group.apps {
            let wanted = id.to_lowercase();
            match self
                .apps
                .iter()
                .find(|a| a.short_id() == wanted || a.name.to_lowercase() == wanted)
            {
                Some(app) => app.launch_in(dir.as_deref()).map_err(|e| e.to_string())?,
                None => apps::spawn_shell_in(id, dir.as_deref()).map_err(|e| e.to_string())?,
            }
        }
        Ok(())
    }
}

fn commands(config: &Config) -> Vec<Item> {
    let cmd =
        |icon: char, name: &str, desc: &str, key: &str, action: Action, terms: &[&str]| Item {
            kind: Kind::Command,
            icon: Some(icon),
            art: None,
            name: name.into(),
            desc: desc.into(),
            key: (!key.is_empty()).then(|| key.into()),
            action,
            terms: terms.iter().map(|t| t.to_string()).collect(),
        };
    let mut out: Vec<Item> = config
        .groups
        .iter()
        .map(|g| {
            let first = g.apps.first().cloned().unwrap_or_default();
            let rest = g.apps[1.min(g.apps.len())..].join(", ");
            let desc = if rest.is_empty() {
                format!("{first} on stage")
            } else {
                format!("{first} on stage · {rest} on the shelf")
            };
            let key = g
                .key
                .map(|k| format!("Super G {}", k.to_ascii_uppercase()))
                .unwrap_or_default();
            cmd(
                icons::GRID,
                &format!("Launch group: {}", g.name),
                &desc,
                &key,
                Action::Group(g.name.clone()),
                &["group", "workspace"],
            )
        })
        .collect();
    let config_path = nordlys_config::default_path();
    out.extend([
        cmd(
            icons::TWO_UP,
            "Two-up stage",
            "Pull the latest shelf window beside the stage",
            "Super T",
            Action::Ipc(Request::TwoUp),
            &["split", "side"],
        ),
        cmd(
            icons::SHELF,
            "Send window to shelf",
            "Park the stage window; it waits most-recent-first",
            "Super S",
            Action::Ipc(Request::SendToShelf),
            &["park", "hide", "minimize"],
        ),
        cmd(
            icons::HISTORY,
            "Previous window",
            "Bring back the window you just left",
            "Super K",
            Action::Ipc(Request::Previous),
            &["back", "last", "switch"],
        ),
        cmd(
            icons::SWAP,
            "Swap panes",
            "Trade places between main and side",
            "Super Tab",
            Action::Ipc(Request::Swap),
            &["switch", "two-up"],
        ),
        cmd(
            icons::HISTORY,
            "Undo stage",
            "Restore the previous stage arrangement",
            "Super Z",
            Action::Ipc(Request::Undo),
            &["undo", "restore", "back"],
        ),
        cmd(
            icons::GRID,
            "Save workspace as group",
            "Save the active workspace's apps as a reusable Context",
            "",
            Action::Shell("foot -T 'Save workspace' sh -c 'printf \"Group name: \"; read -r name; [ -n \"$name\" ] && nordlys-shell save-group \"$name\"'".into()),
            &["context", "group", "save", "workspace"],
        ),
        cmd(
            icons::REFRESH,
            "Reload config",
            "~/.config/nordlys/nordlys.toml",
            "",
            Action::Ipc(Request::Reload),
            &["refresh", "settings"],
        ),
        cmd(
            icons::SETTINGS,
            "Edit Nordlys config",
            &files::pretty_dir(&config_path.join("x")),
            "",
            Action::Open(config_path.clone()),
            &["settings", "toml", "preferences"],
        ),
        cmd(
            icons::LOCK,
            "Lock screen",
            "Lock now; your password unlocks",
            "Super L",
            Action::Shell(lock_command()),
            &["away", "screensaver"],
        ),
        cmd(
            icons::HISTORY,
            "Clipboard history",
            "Copy something you copied before",
            "Super V",
            Action::Shell(format!("{} --query '# '", launcher_command())),
            &["paste", "copy", "clipboard"],
        ),
        cmd(
            icons::MONITOR,
            "Record a region",
            "Pick part of the screen; the same key or the bar's dot stops it",
            "Super R",
            Action::Shell("nordlys-record region".into()),
            &["screen recording", "video", "capture", "screencast"],
        ),
        cmd(
            icons::MOON,
            "Night light",
            "Toggle warm screen color temperature (hyprsunset / wlsunset)",
            "",
            Action::Shell("pkill -x hyprsunset || hyprsunset -t 4500 >/dev/null 2>&1 || pkill -x wlsunset || wlsunset -T 4500 >/dev/null 2>&1".into()),
            &["blue light", "sunset", "warm", "temperature", "gamma"],
        ),
        cmd(
            icons::EYE,
            "Caffeine (keep awake)",
            "Toggle idle inhibit so the screen stays on",
            "",
            Action::Shell("pkill -f 'nordlys-caffeine' || exec -a nordlys-caffeine systemd-inhibit --what=idle --who=Nordlys --why='Caffeine mode' sleep infinity".into()),
            &["idle", "inhibit", "awake", "sleep", "prevent"],
        ),
        cmd(
            icons::REFRESH,
            "Cycle wallpaper",
            "Switch to the next wallpaper in ~/.config/nordlys/wallpapers",
            "Super Ctrl Space",
            Action::Shell("nordlys-shell wallpaper-next".into()),
            &["background", "image", "theme"],
        ),
        cmd(
            icons::SLIDERS,
            "Color picker",
            "Pick a screen color and copy its hex code",
            "Super Shift C",
            Action::Shell("if [ -n \"$NIRI_SOCKET\" ]; then niri msg pick-color | awk '/Hex:/{print $2}' | wl-copy; else hyprpicker -a; fi".into()),
            &["colour", "hex", "eyedropper", "pipette"],
        ),
        cmd(
            icons::GRID,
            "Update Nordlys",
            "Pull, build, install, and reload Nordlys",
            "",
            Action::Shell("foot -T 'Update Nordlys' sh -c 'nordlys-update; echo Press Enter to close; read _'".into()),
            &["upgrade", "pull", "migrate"],
        ),
        cmd(
            icons::SEARCH,
            "Install app",
            "Search and install packages in a terminal",
            "",
            Action::Shell("foot -T 'Install app' sh -c 'if command -v paru >/dev/null; then paru; elif command -v yay >/dev/null; then yay; else sudo pacman -Syu; fi'".into()),
            &["pacman", "yay", "paru", "package", "software"],
        ),
        cmd(
            icons::WINDOW,
            "Make a web app",
            "Turn any URL into a standalone desktop app entry",
            "",
            Action::Shell("foot -T 'Make a web app' sh -c 'printf \"App name: \"; read -r name; printf \"URL: \"; read -r url; [ -n \"$name\" ] && [ -n \"$url\" ] && nordlys-shell webapp \"$name\" \"$url\"'".into()),
            &["webapp", "site", "shortcut", "chrome", "firefox"],
        ),
        cmd(
            icons::SETTINGS,
            "Keyboard layout: next",
            "Switch to the next configured keyboard layout",
            "",
            Action::Shell("if [ -n \"$NIRI_SOCKET\" ]; then niri msg action switch-layout next; elif [ -n \"$HYPRLAND_INSTANCE_SIGNATURE\" ]; then hyprctl switchxkblayout all next; fi".into()),
            &["keymap", "language", "input"],
        ),
        cmd(
            icons::MONITOR,
            "Record the screen",
            "Saved to ~/Videos/Recordings",
            "Super Shift R",
            Action::Shell("nordlys-record screen".into()),
            &["screen recording", "video", "capture", "screencast"],
        ),
        cmd(
            icons::WINDOW,
            "Workspace overview",
            "Grid of every workspace's stage and shelf windows",
            "Super W",
            Action::Shell(format!("{} overview", shell_exe())),
            &["overview", "expose", "workspaces", "grid"],
        ),
        cmd(
            icons::WINDOW,
            "Welcome and keys",
            "The Stage, the shelf and the keys that move them",
            "Super F1",
            Action::Shell(format!("{} welcome", shell_exe())),
            &["help", "tour", "shortcuts", "keyboard", "intro"],
        ),
        cmd(
            icons::SETTINGS,
            "Settings",
            "Network, sound, display, appearance and more",
            "Super ,",
            Action::Shell(settings_command(&config_path)),
            &["preferences", "control", "system"],
        ),
    ]);
    for preset in nordlys_config::palette::PRESETS {
        out.push(cmd(
            icons::SLIDERS,
            &format!("Theme: {}", preset.name),
            &format!(
                "{} mode · {}",
                if preset.dark { "Dark" } else { "Light" },
                preset.accent
            ),
            "",
            Action::Shell(format!("nordlys-shell theme '{}'", preset.name)),
            &["theme", "palette", "preset", "color", "accent"],
        ));
    }
    let power = |icon, name: &str, desc: &str, cmd: &str, verb, terms: &[&str]| Item {
        kind: Kind::Command,
        icon: Some(icon),
        art: None,
        name: name.into(),
        desc: desc.into(),
        key: None,
        action: Action::Confirm {
            cmd: cmd.into(),
            verb,
        },
        terms: terms.iter().map(|t| t.to_string()).collect(),
    };
    out.extend([
        power(
            icons::CLOSE,
            "Clear clipboard history",
            "Forget everything copied so far",
            "cliphist wipe",
            "clear the clipboard history",
            &["wipe", "forget", "paste", "clipboard"],
        ),
        power(
            icons::ARROW_RIGHT,
            "Log out",
            "End the session; unsaved work is lost",
            LOG_OUT,
            "log out",
            &["logout", "sign out", "exit", "session"],
        ),
        power(
            icons::MOON,
            "Suspend",
            "Sleep now; the lock screen greets you",
            "systemctl suspend",
            "suspend",
            &["sleep", "power"],
        ),
        power(
            icons::RESTART,
            "Restart",
            "Reboot the computer",
            "systemctl reboot",
            "restart",
            &["reboot", "power"],
        ),
        power(
            icons::POWER,
            "Shut down",
            "Power off the computer",
            "systemctl poweroff",
            "shut down",
            &["power off", "poweroff", "halt", "turn off"],
        ),
    ]);
    out
}

/// Compositor's own exit when available, else ask logind to end the session.
const LOG_OUT: &str = "if [ -n \"$NIRI_SOCKET\" ]; \
     then niri msg action quit --skip-confirmation; \
     elif [ -n \"$HYPRLAND_INSTANCE_SIGNATURE\" ]; \
     then hyprctl eval 'hl.dispatch(hl.dsp.exit())'; \
     else loginctl terminate-session \"$XDG_SESSION_ID\"; fi";

/// The Settings app when it's installed, else the config file.
fn settings_command(config: &std::path::Path) -> String {
    apps::settings_command(
        "",
        &format!(
            "exec xdg-open {}",
            apps::shell_quote(&config.to_string_lossy())
        ),
    )
}

/// This same binary, quoted, so it works without anything on PATH.
fn shell_exe() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "nordlys-shell".into());
    apps::shell_quote(&exe)
}

fn lock_command() -> String {
    format!("{} lock", shell_exe())
}

fn launcher_command() -> String {
    format!("{} launcher", shell_exe())
}

/// Clipboard history from cliphist, newest first. Empty without it.
pub fn clip_history() -> Vec<(u64, String)> {
    let Ok(out) = std::process::Command::new("cliphist")
        .arg("list")
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return vec![];
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (id, text) = l.split_once('\t')?;
            Some((id.trim().parse().ok()?, text.to_owned()))
        })
        .take(500)
        .collect()
}

/// The first line, trimmed and cut short, for a row.
fn one_line(s: &str) -> String {
    let line = s.trim().lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(90).collect();
    if out.chars().count() < line.chars().count() || s.trim().lines().count() > 1 {
        out.push('…');
    }
    if out.is_empty() {
        "(blank)".into()
    } else {
        out
    }
}

fn item_score(q: &str, it: &Item) -> Option<i32> {
    let name = score(q, &it.name.to_lowercase()).map(|s| s + 20);
    let terms = it.terms.iter().filter_map(|t| score(q, t)).max();
    let desc = it.desc.to_lowercase().contains(q).then_some(4);
    [name, terms, desc].into_iter().flatten().max()
}

/// Fuzzy subsequence score: every query character must appear in order.
/// Rewards exact and prefix matches, word starts and runs of adjacent hits.
pub fn score(q: &str, s: &str) -> Option<i32> {
    if q.is_empty() {
        return Some(0);
    }
    if s == q {
        return Some(200);
    }
    if s.starts_with(q) {
        return Some(150 - s.len().min(50) as i32);
    }
    let sc: Vec<char> = s.chars().collect();
    let mut total = 0;
    let mut pos = 0;
    let mut prev: Option<usize> = None;
    for qc in q.chars() {
        let found = (pos..sc.len()).find(|&i| sc[i] == qc)?;
        let word_start = found == 0 || !sc[found - 1].is_alphanumeric();
        total += 1;
        if word_start {
            total += 15;
        }
        match prev {
            Some(p) if found == p + 1 => total += 10,
            Some(p) => total -= ((found - p - 1) as i32).min(5),
            None => total -= (found as i32).min(10),
        }
        prev = Some(found);
        pos = found + 1;
    }
    Some(total)
}

/// A Stage command: for nordlys-comp, or on Hyprland for the session's
/// own Lua functions (session/hyprland.lua).
fn stage_request(req: Request) -> Result<(), String> {
    let lua = hyprland_stage(&req);
    match (ipc(req), lua) {
        (Err(_), Some(lua)) if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() => {
            hyprctl(&lua)
        }
        (result, _) => result,
    }
}

/// The `hyprctl` arguments that do the same as `req`.
fn hyprland_stage(req: &Request) -> Option<[&'static str; 2]> {
    let call = match req {
        Request::TwoUp => "nordlys_stage.two_up()",
        Request::SendToShelf => "nordlys_stage.send_to_shelf()",
        Request::Previous => "nordlys_stage.previous()",
        Request::Swap => "nordlys_stage.swap()",
        Request::Reload => return Some(["reload", "config-only"]),
        _ => return None,
    };
    Some(["eval", call])
}

fn hyprctl(args: &[&str; 2]) -> Result<(), String> {
    let out = std::process::Command::new("hyprctl")
        .args(args)
        .output()
        .map_err(|e| format!("hyprctl: {e}"))?;
    let reply = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && (reply.is_empty() || reply == "ok") {
        Ok(())
    } else {
        Err(format!("Hyprland said: {reply}"))
    }
}

/// Send one request to nordlys-comp.
fn ipc(req: Request) -> Result<(), String> {
    let path = nordlys_ipc::socket_path();
    let stage = nordlys_ipc::stage_socket_path();
    let mut s = UnixStream::connect(&path)
        .or_else(|_| {
            if stage.exists() {
                UnixStream::connect(&stage)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "no socket",
                ))
            }
        })
        .map_err(|_| "nordlys-comp isn't running".to_owned())?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok();
    s.write_all(nordlys_ipc::to_line(&req).as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    match nordlys_ipc::from_line::<Response>(&line).map_err(|e| e.to_string())? {
        Response::Ok { .. } | Response::Version { .. } => Ok(()),
        Response::Error { message } => Err(message),
    }
}

fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("wl-copy")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("wl-copy: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    Ok(())
}

fn calc_items(expr: &str) -> Vec<Item> {
    if expr.is_empty() {
        return vec![Item {
            kind: Kind::Calc,
            name: "Type an expression (e.g. 2 + 3 * 4, sqrt(144))".into(),
            desc: "Supports +, -, *, /, %, ^, parentheses, sqrt(), pi, e".into(),
            key: None,
            action: Action::Copy(String::new()),
            icon: Some(icons::SLIDERS),
            art: None,
            terms: vec![],
        }];
    }
    match eval_math(expr) {
        Some(v) => {
            let formatted = if (v - v.round()).abs() < 1e-10 && v.abs() < 1e15 {
                format!("{}", v.round() as i64)
            } else {
                format!("{v:.6}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_owned()
            };
            vec![Item {
                kind: Kind::Calc,
                name: formatted.clone(),
                desc: format!("{expr} = {formatted}  (Enter to copy)"),
                key: None,
                action: Action::Copy(formatted),
                icon: Some(icons::SLIDERS),
                art: None,
                terms: vec![],
            }]
        }
        None => vec![],
    }
}

pub fn eval_math(expr: &str) -> Option<f64> {
    let bytes = expr.as_bytes();
    let mut pos = 0usize;
    let val = parse_expr(bytes, &mut pos)?;
    skip_ws(bytes, &mut pos);
    if pos == bytes.len() && val.is_finite() {
        Some(val)
    } else {
        None
    }
}

fn skip_ws(b: &[u8], p: &mut usize) {
    while *p < b.len() && b[*p].is_ascii_whitespace() {
        *p += 1;
    }
}

fn parse_expr(b: &[u8], p: &mut usize) -> Option<f64> {
    let mut left = parse_term(b, p)?;
    loop {
        skip_ws(b, p);
        match b.get(*p) {
            Some(b'+') => {
                *p += 1;
                left += parse_term(b, p)?;
            }
            Some(b'-') => {
                *p += 1;
                left -= parse_term(b, p)?;
            }
            _ => break,
        }
    }
    Some(left)
}

fn parse_term(b: &[u8], p: &mut usize) -> Option<f64> {
    let mut left = parse_pow(b, p)?;
    loop {
        skip_ws(b, p);
        match b.get(*p) {
            Some(b'*') => {
                *p += 1;
                left *= parse_pow(b, p)?;
            }
            Some(b'/') => {
                *p += 1;
                let r = parse_pow(b, p)?;
                if r == 0.0 {
                    return None;
                }
                left /= r;
            }
            Some(b'%') => {
                *p += 1;
                let r = parse_pow(b, p)?;
                if r == 0.0 {
                    return None;
                }
                left %= r;
            }
            _ => break,
        }
    }
    Some(left)
}

fn parse_pow(b: &[u8], p: &mut usize) -> Option<f64> {
    let base = parse_unary(b, p)?;
    skip_ws(b, p);
    if b.get(*p) == Some(&b'^') {
        *p += 1;
        let exp = parse_pow(b, p)?;
        Some(base.powf(exp))
    } else {
        Some(base)
    }
}

fn parse_unary(b: &[u8], p: &mut usize) -> Option<f64> {
    skip_ws(b, p);
    match b.get(*p) {
        Some(b'-') => {
            *p += 1;
            Some(-parse_unary(b, p)?)
        }
        Some(b'+') => {
            *p += 1;
            parse_unary(b, p)
        }
        _ => parse_primary(b, p),
    }
}

fn parse_primary(b: &[u8], p: &mut usize) -> Option<f64> {
    skip_ws(b, p);
    if b.get(*p) == Some(&b'(') {
        *p += 1;
        let v = parse_expr(b, p)?;
        skip_ws(b, p);
        if b.get(*p) == Some(&b')') {
            *p += 1;
            return Some(v);
        }
        return None;
    }
    if b.get(*p).is_some_and(|c| c.is_ascii_alphabetic()) {
        let start = *p;
        while *p < b.len() && b[*p].is_ascii_alphanumeric() {
            *p += 1;
        }
        let ident = std::str::from_utf8(&b[start..*p]).ok()?.to_lowercase();
        skip_ws(b, p);
        if b.get(*p) == Some(&b'(') {
            *p += 1;
            let arg = parse_expr(b, p)?;
            skip_ws(b, p);
            if b.get(*p) != Some(&b')') {
                return None;
            }
            *p += 1;
            return match ident.as_str() {
                "sqrt" => Some(arg.sqrt()),
                "sin" => Some(arg.sin()),
                "cos" => Some(arg.cos()),
                "tan" => Some(arg.tan()),
                "abs" => Some(arg.abs()),
                "ln" => Some(arg.ln()),
                "log" => Some(arg.log10()),
                _ => None,
            };
        }
        return match ident.as_str() {
            "pi" => Some(std::f64::consts::PI),
            "e" => Some(std::f64::consts::E),
            _ => None,
        };
    }
    let start = *p;
    while *p < b.len() && (b[*p].is_ascii_digit() || b[*p] == b'.') {
        *p += 1;
    }
    if *p == start {
        return None;
    }
    std::str::from_utf8(&b[start..*p]).ok()?.parse().ok()
}

fn emoji_items(q: &str, cap: usize) -> Vec<Item> {
    const EMOJIS: &[(&str, &str)] = &[
        ("😀", "grinning smile happy face"),
        ("😂", "joy laugh tears funny"),
        ("🥹", "holding back tears touched"),
        ("😍", "heart eyes love"),
        ("🤔", "thinking hmm wonder"),
        ("😎", "cool sunglasses"),
        ("🥳", "party celebrate"),
        ("😴", "sleep tired zzz"),
        ("🤯", "mind blown shocked"),
        ("😭", "cry sob sad"),
        ("😡", "angry mad"),
        ("👍", "thumbs up yes ok approve"),
        ("👎", "thumbs down no"),
        ("👏", "clap applause"),
        ("🙌", "hands celebrate hooray"),
        ("🙏", "pray thanks please"),
        ("🤝", "handshake deal agree"),
        ("💪", "muscle strong flex"),
        ("❤️", "red heart love"),
        ("🔥", "fire hot lit"),
        ("✨", "sparkles magic stars"),
        ("🎉", "tada party confetti"),
        ("🚀", "rocket launch ship"),
        ("⚡", "lightning bolt fast"),
        ("💡", "bulb idea"),
        ("🐛", "bug issue"),
        ("🔧", "wrench tool fix"),
        ("⚙️", "gear settings config"),
        ("🔒", "lock secure"),
        ("🔑", "key password"),
        ("📌", "pin"),
        ("📝", "memo note edit"),
        ("📁", "folder directory"),
        ("🔍", "search magnifier"),
        ("✅", "check done ok"),
        ("❌", "cross x cancel no"),
        ("⚠️", "warning alert"),
        ("🛑", "stop"),
        ("☕", "coffee caffeine"),
        ("🌙", "moon night"),
        ("☀️", "sun light day"),
        ("🌈", "rainbow"),
        ("🎵", "music note"),
        ("🎧", "headphones audio"),
        ("💻", "laptop computer code"),
        ("🐧", "penguin linux"),
        ("🦀", "crab rust"),
    ];
    let mut out: Vec<(i32, &str, &str)> = EMOJIS
        .iter()
        .filter_map(|&(glyph, desc)| {
            let s = if q.is_empty() {
                0
            } else if desc.contains(q) {
                100
            } else {
                score(q, desc)?
            };
            Some((s, glyph, desc))
        })
        .collect();
    out.sort_by_key(|x| std::cmp::Reverse(x.0));
    out.into_iter()
        .take(cap)
        .map(|(_, glyph, desc)| Item {
            kind: Kind::Emoji,
            name: format!("{glyph}  {desc}"),
            desc: "Enter to copy emoji".into(),
            key: None,
            action: Action::Copy(glyph.into()),
            icon: None,
            art: None,
            terms: vec![],
        })
        .collect()
}

fn web_items(q: &str) -> Vec<Item> {
    let encoded: String = q
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let engines = [
        ("DuckDuckGo", "https://duckduckgo.com/?q="),
        ("Google", "https://www.google.com/search?q="),
        ("GitHub", "https://github.com/search?q="),
        ("Arch Wiki", "https://wiki.archlinux.org/index.php?search="),
    ];
    engines
        .into_iter()
        .map(|(name, base)| {
            let url = format!("{base}{encoded}");
            Item {
                kind: Kind::Web,
                name: if q.is_empty() {
                    format!("Search {name}")
                } else {
                    format!("{name}: {q}")
                },
                desc: url.clone(),
                key: None,
                action: Action::Shell(format!("xdg-open '{url}'")),
                icon: Some(icons::SEARCH),
                art: None,
                terms: vec![],
            }
        })
        .collect()
}

fn window_items(q: &str) -> Vec<Item> {
    let mut items = Vec::new();
    for w in crate::sources::Compositor::detect().all_windows() {
        let hay = format!("{} {} {}", w.app, w.title, w.workspace_name).to_lowercase();
        if !q.is_empty() && score(q, &hay).is_none() {
            continue;
        }
        let name = if w.title.is_empty() {
            w.app.clone()
        } else {
            format!("{} — {}", w.app, w.title)
        };
        items.push(Item {
            kind: Kind::Window,
            name,
            desc: format!("Workspace {}", w.workspace_name),
            key: None,
            action: Action::BringWindow(w.id),
            icon: Some(icons::WINDOW),
            art: apps::icon_for(&w.app),
            terms: vec![],
        });
    }
    items
}

fn key_items(q: &str, cap: usize) -> Vec<Item> {
    const KEYS: &[(&str, &str)] = &[
        ("Super Space", "Open launcher"),
        ("Super Shift Space", "Open commands"),
        ("Super Enter", "Open terminal"),
        ("Super E / N / B", "Editor / Files / Browser"),
        ("Super ,", "Open Settings"),
        ("Super K / J", "Previous window / Cycle shelf"),
        ("Super Alt 1–9", "Bring shelf slot 1–9"),
        ("Super T / Tab / S", "Two-up / Swap panes / Send to shelf"),
        ("Super F / Shift F", "Float / Fullscreen"),
        (
            "Super - / Shift -",
            "Toggle scratchpad / Send to scratchpad",
        ),
        ("Super Shift ← / →", "Resize two-up split"),
        ("Super G", "App groups"),
        ("Super Q", "Close focused window"),
        ("Super 1–9 / Shift 1–9", "Switch workspace / Move window"),
        ("Super [ / ]", "Previous / Next workspace"),
        ("Super V", "Clipboard history"),
        ("Super Shift S / Print", "Screenshot region / full screen"),
        ("Super Shift C", "Color picker"),
        ("Super R / Shift R", "Record region / screen"),
        ("Super L / Esc", "Lock screen"),
        ("Super F1", "Welcome & keybindings"),
        ("Super Shift Esc (×2)", "Log out"),
    ];
    KEYS.iter()
        .filter(|(k, desc)| {
            q.is_empty() || score(q, &format!("{k} {desc}").to_lowercase()).is_some()
        })
        .take(cap)
        .map(|(k, desc)| Item {
            kind: Kind::Key,
            name: (*desc).to_owned(),
            desc: (*k).to_owned(),
            key: Some((*k).to_owned()),
            action: Action::Copy((*k).to_owned()),
            icon: Some(icons::SLIDERS),
            art: None,
            terms: vec![],
        })
        .collect()
}

fn history_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("nordlys").join("launcher-history"))
}

fn load_history() -> HashMap<String, u32> {
    let Some(text) = history_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|l| {
            let (n, key) = l.split_once('\t')?;
            Some((key.to_owned(), n.parse().ok()?))
        })
        .collect()
}

fn save_history(h: &HashMap<String, u32>) {
    let Some(path) = history_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut rows: Vec<_> = h.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    let body: String = rows
        .iter()
        .take(500)
        .map(|(k, n)| format!("{n}\t{k}\n"))
        .collect();
    let _ = std::fs::write(path, body);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, id: &str, keywords: &[&str]) -> App {
        App {
            id: format!("{id}.desktop"),
            name: name.into(),
            generic: None,
            comment: Some(format!("{name} app")),
            keywords: keywords.iter().map(|s| s.to_string()).collect(),
            exec: id.into(),
            terminal: false,
            path: None,
            icon: None,
        }
    }

    fn catalog() -> Catalog {
        let config = Config::from_toml(nordlys_config::EXAMPLE_TOML).unwrap();
        let apps = vec![
            app("Files", "org.gnome.Nautilus", &["folder", "explorer"]),
            app("Firefox", "firefox", &["browser", "web"]),
            app("foot", "foot", &["terminal"]),
            app("Helix", "helix", &["editor", "text"]),
        ];
        Catalog::new(apps, config, HashMap::new())
    }

    fn names(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn prefix_beats_scattered() {
        assert!(score("fi", "firefox") > score("fi", "nautilus files"));
        assert!(score("ff", "firefox").is_some());
        assert_eq!(score("zz", "firefox"), None);
    }

    #[test]
    fn keywords_find_apps() {
        let c = catalog();
        assert_eq!(names(&c.search("browser"))[0], "Firefox");
        assert_eq!(names(&c.search("terminal"))[0], "foot");
        assert_eq!(names(&c.search("nautilus"))[0], "Files");
    }

    #[test]
    fn prefixes_pick_a_mode() {
        let c = catalog();
        let r = c.search("> two");
        assert!(r.iter().all(|i| i.kind == Kind::Command));
        assert_eq!(r[0].name, "Two-up stage");
        assert_eq!(Mode::split(" / notes"), (Mode::Files, "notes"));
    }

    #[test]
    fn clipboard_only_in_its_mode() {
        let mut c = catalog();
        c.set_clips(vec![
            (3, "https://example.org".into()),
            (2, "firefox config".into()),
        ]);
        assert!(c.search("firefox").iter().all(|i| i.kind != Kind::Clip));
        let r = c.search("#");
        assert_eq!(names(&r), vec!["https://example.org", "firefox config"]);
        let r = c.search("# fire");
        assert_eq!(r[0].name, "firefox config");
        assert_eq!(
            r[0].action,
            Action::Shell("printf '%s\\t\\n' 2 | cliphist decode | wl-copy".into())
        );
        assert_eq!(r[0].history_key(), "");
    }

    #[test]
    fn groups_become_commands_with_their_keys() {
        let c = catalog();
        let g = c.search("> nordlys dev").into_iter().next().unwrap();
        assert_eq!(g.name, "Launch group: Nordlys dev");
        assert_eq!(g.key.as_deref(), Some("Super G D"));
        assert_eq!(g.desc, "helix on stage · kitty, nautilus on the shelf");
    }

    #[test]
    fn history_lifts_favourites() {
        let mut c = catalog();
        assert_eq!(names(&c.search("fi"))[0], "Files");
        c.history.insert("app:Firefox".into(), 9);
        assert_eq!(names(&c.search("fi"))[0], "Firefox");
    }

    #[test]
    fn files_need_two_letters_in_all_mode() {
        let mut c = catalog();
        c.set_files(vec![
            PathBuf::from("/home/u/notes.md"),
            PathBuf::from("/home/u/a/b/notes.md"),
        ]);
        assert!(c.search("n").iter().all(|i| i.kind != Kind::File));
        let r = c.search("/ notes");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].action, Action::Open(PathBuf::from("/home/u/notes.md")));
    }

    #[test]
    fn power_commands_ask_before_they_run() {
        let config = Config::from_toml(nordlys_config::EXAMPLE_TOML).unwrap();
        let all = commands(&config);
        for name in ["Log out", "Suspend", "Restart", "Shut down"] {
            let it = all.iter().find(|i| i.name == name).expect(name);
            assert!(
                matches!(it.action, Action::Confirm { .. }),
                "{name} runs without asking"
            );
        }
        let settings = all.iter().find(|i| i.name == "Settings").unwrap();
        assert!(matches!(&settings.action, Action::Shell(c) if c.contains("nordlys-settings")));
    }
}
