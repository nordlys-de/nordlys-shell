//! nordlys-shell: the Nordlys top bar (with now playing and notifications
//! on its right), launcher, shelf, notifications and lock screen.
//!
//! Usage:
//!   nordlys-shell [bar] [--window] [--output NAME]
//!   nordlys-shell launcher [--window] [--query TEXT]
//!   nordlys-shell shelf [--window] [--output NAME]
//!   nordlys-shell notify [--window]
//!   nordlys-shell lock [--window | --check]
//!   nordlys-shell osd volume|brightness up|down|show
//!   nordlys-shell tray
//!   nordlys-shell welcome [--first-run] [--window]
//!
//! On Wayland each piece is a layer-shell surface, so it runs on Hyprland
//! today and on nordlys-comp later. Elsewhere, or with `--window`, it opens
//! as an ordinary preview window.

mod apps;
mod bar;
mod calendar;
mod closer;
mod controls;
mod dbus;
mod events;
mod files;
mod gpu;
mod icons;
mod launcher;
mod lock;
mod notify;
mod now;
mod osd;
mod overview;
mod screens;
mod search;
mod shelf;
mod sources;
mod stage;
mod system;
mod tray;
mod ui;
mod welcome;

use bar::Bar;
use launcher::Launcher;
use lock::Lock;
use nordlys_config::Config;
use notify::Toasts;
use shelf::Shelf;
use std::process::ExitCode;

const USAGE: &str = "\
usage: nordlys-shell [bar] [--window] [--output NAME]
       nordlys-shell launcher [--window] [--query TEXT]
       nordlys-shell shelf [--window] [--output NAME]
       nordlys-shell notify [--window]
       nordlys-shell close-button [--output NAME]
       nordlys-shell lock [--window | --check]
       nordlys-shell osd volume|brightness up|down|show · osd volume|mic mute
       nordlys-shell tray                 (print the tray's icons and menus)
       nordlys-shell stage                (Stage window daemon on Hyprland)
       nordlys-shell theme NAME           (apply a built-in theme preset)
       nordlys-shell save-group NAME      (save active workspace apps as a group)
       nordlys-shell overview [--window]  (workspace & shelf overview)
       nordlys-shell wallpaper-next       (cycle wallpaper)
       nordlys-shell webapp NAME URL      (create a web app launcher entry)
       nordlys-shell welcome [--first-run] [--window]

On Hyprland, bar, shelf and close-button without --output run
one copy per screen, following screens as they come and go.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    // The first bare word that is not the value of an option.
    let piece = args
        .iter()
        .enumerate()
        .find(|(i, a)| {
            !a.starts_with("--")
                && (*i == 0 || !matches!(args[i - 1].as_str(), "--output" | "--query"))
        })
        .map(|(_, a)| a.as_str());
    let query = args
        .iter()
        .position(|a| a == "--query")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    let output = args
        .iter()
        .position(|a| a == "--output")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let window = args.iter().any(|a| a == "--window") || !wayland;

    let config = match Config::load(&nordlys_config::default_path()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("nordlys-shell: {e}");
            return ExitCode::FAILURE;
        }
    };
    // A hidden shelf starts nothing. It exits cleanly, so systemd doesn't restart it.
    if piece == Some("shelf") && !config.stage.shelf {
        return ExitCode::SUCCESS;
    }
    if piece == Some("stage") {
        return stage::run(&config);
    }
    if piece == Some("wallpaper-next") {
        return match cycle_wallpaper() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nordlys-shell wallpaper-next: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if piece == Some("theme") {
        let name = args
            .iter()
            .skip_while(|a| a.as_str() != "theme")
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        return match apply_theme_preset(&name) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nordlys-shell theme: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if piece == Some("save-group") {
        let name = args
            .iter()
            .skip_while(|a| a.as_str() != "save-group")
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        return match save_workspace_group(&name) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nordlys-shell save-group: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if piece == Some("webapp") {
        let rest: Vec<&str> = args
            .iter()
            .skip_while(|a| a.as_str() != "webapp")
            .skip(1)
            .map(String::as_str)
            .collect();
        return match (rest.first(), rest.get(1)) {
            (Some(name), Some(url)) => match create_webapp(name, url) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("nordlys-shell webapp: {e}");
                    ExitCode::FAILURE
                }
            },
            _ => {
                eprintln!("usage: nordlys-shell webapp NAME URL");
                ExitCode::from(2)
            }
        };
    }
    if window && !wayland {
        eprintln!("nordlys-shell: not on Wayland, opening a preview window");
    }

    // One per screen: this process only watches the screens.
    let per_screen = matches!(piece, None | Some("bar" | "shelf" | "close-button"));
    if per_screen && !window && output.is_none() {
        let name = piece.unwrap_or("bar");
        match screens::supervise(&sources::Compositor::detect(), name) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(e) if e == screens::NO_SCREENS => {}
            Err(e) => eprintln!("nordlys-shell {name}: {e}; running on the active screen only"),
        }
    }

    // The pieces that stay running. The lock screen is left as it was: it
    // must not depend on one driver.
    if !window
        && matches!(
            piece,
            None | Some("bar" | "shelf" | "close-button" | "notify")
        )
    {
        // SAFETY: nothing has started a thread yet.
        unsafe { gpu::prefer_intel() };
    }

    let result = match (piece, window) {
        (None | Some("bar"), false) => bar_layer(config, output),
        (None | Some("bar"), true) => bar_window(config),
        (Some("launcher"), false) => launcher_layer(config, query),
        (Some("launcher"), true) => launcher_window(config, query),
        (Some("shelf"), false) => shelf_layer(config, output),
        (Some("shelf"), true) => shelf_window(config),
        (Some("close-button"), false) => close_button_layer(output),
        (Some("close-button"), true) => Err("the close button needs Hyprland".into()),
        (Some("notify"), false) => notify_layer(config),
        (Some("notify"), true) => notify_window(config),
        (Some("osd"), _) => osd_show(config, &args, window),
        (Some("tray"), _) => tray::print(),
        // Only once, at the first login.
        (Some("welcome"), _) if args.iter().any(|a| a == "--first-run") && welcome::seen() => {
            Ok(())
        }
        (Some("welcome"), false) => welcome_layer(config),
        (Some("welcome"), true) => welcome_window(config),
        (Some("overview"), false) => overview_layer(config),
        (Some("overview"), true) => overview_window(config),
        (Some("lock"), _) if args.iter().any(|a| a == "--check") => lock_check(),
        (Some("lock"), false) => lock_session(config),
        (Some("lock"), true) => lock_window(config),
        (Some(other), _) => {
            eprintln!("unknown piece {other:?}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nordlys-shell: {e}");
            ExitCode::FAILURE
        }
    }
}

fn bar_layer(config: Config, output: Option<String>) -> Result<(), String> {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};

    let (top, below) = (config.gaps.topbar as u32, config.bar.gap as u32);
    let height = bar::surface(top, below);
    let anchor = match config.bar.edge {
        nordlys_config::BarEdge::Top => Anchor::Top | Anchor::Left | Anchor::Right,
        nordlys_config::BarEdge::Bottom => Anchor::Bottom | Anchor::Left | Anchor::Right,
    };
    let screen = output.clone();
    iced_layershell::application(
        move || Bar::new(&config, false, screen.clone()),
        || "nordlys-bar".to_owned(),
        Bar::update,
        Bar::view,
    )
    .style(Bar::style)
    .subscription(Bar::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            anchor,
            layer: Layer::Top,
            size: Some((0, height)),
            // Reserve the top gap and the bar; the gap below belongs to
            // whatever sits under the bar (windows, the shelf).
            exclusive_zone: bar::reserved(top) as i32,
            keyboard_interactivity: KeyboardInteractivity::None,
            start_mode: output
                .map(StartMode::TargetScreen)
                .unwrap_or(StartMode::Active),
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

/// Change a level, then show it: in the pill that's already up, else in
/// a new one (or, without Wayland, on stdout).
fn osd_show(config: Config, args: &[String], window: bool) -> Result<(), String> {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};

    let rest: Vec<String> = args
        .iter()
        .skip_while(|a| *a != "osd")
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect();
    let (kind, change) = osd::parse(&rest)?;
    let level = osd::apply(kind, change).ok_or("couldn't read the level back")?;
    if window {
        println!(
            "{kind:?} {}%{}",
            level.percent,
            if level.muted { " (muted)" } else { "" }
        );
        return Ok(());
    }
    if osd::tell_running(level) {
        return Ok(());
    }
    osd::claim()?;
    iced_layershell::application(
        move || osd::Osd::new(&config, level),
        || "nordlys-osd".to_owned(),
        osd::Osd::update,
        osd::Osd::view,
    )
    .style(osd::Osd::style)
    .subscription(osd::Osd::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            anchor: Anchor::Bottom,
            layer: Layer::Overlay,
            size: Some((osd::WIDTH, osd::HEIGHT)),
            margin: (0, 0, osd::LIFT, 0),
            exclusive_zone: -1,
            keyboard_interactivity: KeyboardInteractivity::None,
            start_mode: StartMode::Active,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn close_button_layer(output: Option<String>) -> Result<(), String> {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings};

    let compositor = sources::Compositor::detect();
    if !matches!(compositor, sources::Compositor::Hyprland(_)) {
        // Exit cleanly when not on Hyprland so systemd units don't restart-loop.
        return Ok(());
    }
    let screen = output.clone();
    iced_layershell::application(
        move || closer::Closer::new(compositor.clone(), screen.clone()),
        || "nordlys-close".to_owned(),
        closer::Closer::update,
        closer::Closer::view,
    )
    .style(closer::Closer::style)
    .subscription(closer::Closer::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            // Placed by margins from the screen's top left, ignoring the
            // bar's and rails' zones, so window coordinates work as is.
            anchor: Anchor::Top | Anchor::Left,
            layer: Layer::Top,
            size: Some((1, 1)),
            exclusive_zone: -1,
            keyboard_interactivity: KeyboardInteractivity::None,
            start_mode: screen_mode(output.clone()),
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn screen_mode(output: Option<String>) -> iced_layershell::settings::StartMode {
    use iced_layershell::settings::StartMode;
    output
        .map(StartMode::TargetScreen)
        .unwrap_or(StartMode::Active)
}

fn bar_window(config: Config) -> Result<(), String> {
    iced::application(
        move || Bar::new(&config, true, None),
        Bar::update,
        Bar::view,
    )
    .title("Nordlys bar · preview")
    .style(Bar::style)
    .subscription(Bar::subscription)
    .default_font(bar::INTER)
    .font(icons::FONT_BYTES)
    .window_size((1440.0, 700.0))
    .resizable(false)
    .run()
    .map_err(|e| e.to_string())
}

fn launcher_layer(config: Config, query: String) -> Result<(), String> {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};

    iced_layershell::application(
        move || Launcher::new(&config, false, query.clone()),
        || "nordlys-launcher".to_owned(),
        Launcher::update,
        Launcher::view,
    )
    .style(Launcher::style)
    .subscription(Launcher::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            // Cover the whole output: the scrim dims everything, the panel
            // sits near the top, and clicking the scrim closes it.
            anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
            layer: Layer::Overlay,
            size: Some((0, 0)),
            exclusive_zone: -1,
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            start_mode: StartMode::Active,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn welcome_layer(config: Config) -> Result<(), String> {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};

    iced_layershell::application(
        move || welcome::Welcome::new(&config, false),
        || "nordlys-welcome".to_owned(),
        welcome::Welcome::update,
        welcome::Welcome::view,
    )
    .style(welcome::Welcome::style)
    .subscription(welcome::Welcome::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
            layer: Layer::Overlay,
            size: Some((0, 0)),
            exclusive_zone: -1,
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            start_mode: StartMode::Active,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn welcome_window(config: Config) -> Result<(), String> {
    iced::application(
        move || welcome::Welcome::new(&config, true),
        welcome::Welcome::update,
        welcome::Welcome::view,
    )
    .title("Welcome to Nordlys · preview")
    .style(welcome::Welcome::style)
    .subscription(welcome::Welcome::subscription)
    .default_font(bar::INTER)
    .font(icons::FONT_BYTES)
    .window_size((1000.0, 760.0))
    .run()
    .map_err(|e| e.to_string())
}

fn launcher_window(config: Config, query: String) -> Result<(), String> {
    iced::application(
        move || Launcher::new(&config, true, query.clone()),
        Launcher::update,
        Launcher::view,
    )
    .title("Nordlys launcher · preview")
    .style(Launcher::style)
    .subscription(Launcher::subscription)
    .default_font(bar::INTER)
    .font(icons::FONT_BYTES)
    .window_size((1440.0, 840.0))
    .resizable(false)
    .run()
    .map_err(|e| e.to_string())
}

/// Layer settings shared by the two rails: a full-height strip on one edge
/// that reserves its width, so the stage sits between them.
fn rail_settings(
    edge: nordlys_config::ShelfEdge,
    output: Option<String>,
    margin: (i32, i32, i32, i32),
    exclusive: i32,
    width: u32,
) -> iced_layershell::settings::Settings {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};

    let (anchor, size) = match edge {
        nordlys_config::ShelfEdge::Left => (Anchor::Left | Anchor::Top | Anchor::Bottom, (width, 0)),
        nordlys_config::ShelfEdge::Right => {
            (Anchor::Right | Anchor::Top | Anchor::Bottom, (width, 0))
        }
        nordlys_config::ShelfEdge::Bottom => {
            (Anchor::Bottom | Anchor::Left | Anchor::Right, (0, width))
        }
    };
    Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            anchor,
            layer: Layer::Top,
            size: Some(size),
            margin,
            exclusive_zone: exclusive,
            keyboard_interactivity: KeyboardInteractivity::None,
            start_mode: output
                .map(StartMode::TargetScreen)
                .unwrap_or(StartMode::Active),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn shelf_layer(config: Config, output: Option<String>) -> Result<(), String> {
    let width = u32::from(config.stage.shelf_width);
    let edge = config.stage.shelf_edge;
    let zone = if config.stage.layout == nordlys_config::Layout::Peek {
        0
    } else {
        width
    };
    let (margin, exclusive) = shelf::placement_for(&config.bar, &config.gaps, edge, zone);
    let initial = if zone == 0 { 8 } else { width };
    let screen = output.clone();
    iced_layershell::application(
        move || Shelf::new(&config, false, screen.clone()),
        || "nordlys-shelf".to_owned(),
        Shelf::update,
        Shelf::view,
    )
    .style(Shelf::style)
    .subscription(Shelf::subscription)
    .settings(rail_settings(edge, output, margin, exclusive, initial))
    .run()
    .map_err(|e| e.to_string())
}

fn shelf_window(config: Config) -> Result<(), String> {
    iced::application(
        move || Shelf::new(&config, true, None),
        Shelf::update,
        Shelf::view,
    )
    .title("Nordlys shelf · preview")
    .style(Shelf::style)
    .subscription(Shelf::subscription)
    .default_font(bar::INTER)
    .font(icons::FONT_BYTES)
    .window_size((520.0, 720.0))
    .resizable(false)
    .run()
    .map_err(|e| e.to_string())
}

fn notify_layer(config: Config) -> Result<(), String> {
    use iced_layershell::reexport::{KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};

    let anchor = notify::anchor(config.notifications.position);
    iced_layershell::application(
        move || Toasts::new(&config, false),
        || "nordlys-notify".to_owned(),
        Toasts::update,
        Toasts::view,
    )
    .style(Toasts::style)
    .subscription(Toasts::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            // From `[notifications] position`. The surface is resized to
            // fit the toasts and shrinks to a pixel when there are none.
            anchor,
            layer: Layer::Overlay,
            size: Some((1, 1)),
            exclusive_zone: 0,
            keyboard_interactivity: KeyboardInteractivity::None,
            start_mode: StartMode::Active,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn notify_window(config: Config) -> Result<(), String> {
    iced::application(
        move || Toasts::new(&config, true),
        Toasts::update,
        Toasts::view,
    )
    .title("Nordlys notifications · preview")
    .style(Toasts::style)
    .subscription(Toasts::subscription)
    .default_font(bar::INTER)
    .font(icons::FONT_BYTES)
    .window_size((520.0, 560.0))
    .resizable(false)
    .run()
    .map_err(|e| e.to_string())
}

fn lock_session(config: Config) -> Result<(), String> {
    use iced_sessionlock::settings::Settings;

    iced_sessionlock::application(
        move || (Lock::new(&config, false), iced::Task::none()),
        Lock::update,
        Lock::view_output,
    )
    .style(Lock::style)
    .subscription(Lock::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn lock_window(config: Config) -> Result<(), String> {
    eprintln!(
        "nordlys-shell lock: preview, nothing is locked; the password is {:?}",
        lock::PREVIEW_PASSWORD
    );
    iced::application(move || Lock::new(&config, true), Lock::update, Lock::view)
        .title("Nordlys lock · preview")
        .style(Lock::style)
        .subscription(Lock::subscription)
        .default_font(bar::INTER)
        .font(icons::FONT_BYTES)
        .window_size((1280.0, 800.0))
        .resizable(false)
        .run()
        .map_err(|e| e.to_string())
}

/// Try a password against PAM from the terminal, to know the lock screen
/// will accept it before relying on it.
fn lock_check() -> Result<(), String> {
    use std::io::{BufRead, Write};
    use std::process::{Command, Stdio};

    let (login, _) = lock::pam::current_user();
    println!(
        "Checking {login}'s password with PAM service {:?}.",
        lock::pam::service()
    );
    print!("Password: ");
    let _ = std::io::stdout().flush();
    let stty = |arg: &str| {
        Command::new("stty")
            .arg(arg)
            .stdin(Stdio::inherit())
            .status()
    };
    let _ = stty("-echo");
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    let _ = stty("echo");
    println!();
    read.map_err(|e| e.to_string())?;
    let password = lock::pam::Secret::new(line.trim_end_matches(['\n', '\r']).to_owned());
    // SAFETY: zero bytes keep the String valid.
    unsafe { line.as_mut_vec().fill(0) };
    match lock::pam::authenticate(&login, password) {
        Ok(()) => {
            println!("Accepted. The lock screen will unlock with this password.");
            Ok(())
        }
        Err(e) if e == "wrong" => Err("PAM did not accept that password".into()),
        Err(e) => Err(e),
    }
}

fn cycle_wallpaper() -> Result<(), String> {
    let conf_dir = nordlys_config::default_path()
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or("no config dir")?;
    let mut list: Vec<std::path::PathBuf> = Vec::new();
    let dir = conf_dir.join("wallpapers");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if let Some(ext) = p.extension().and_then(|s| s.to_str())
                && matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "jpg" | "jpeg" | "png" | "webp"
                )
            {
                list.push(p);
            }
        }
    }
    list.sort();
    let default_wp = std::path::PathBuf::from(
        std::env::var("NORDLYS_DATA").unwrap_or_else(|_| "/usr/local/share/nordlys".into()),
    )
    .join("wallpaper.jpg");
    if default_wp.exists() {
        list.push(default_wp);
    }
    if list.is_empty() {
        return Err("no wallpapers found in ~/.config/nordlys/wallpapers".into());
    }
    let current_link = conf_dir.join("wallpaper");
    let current = std::fs::read_link(&current_link).ok();
    let next_idx = current
        .as_ref()
        .and_then(|c| list.iter().position(|p| p == c))
        .map(|i| (i + 1) % list.len())
        .unwrap_or(0);
    let next = &list[next_idx];
    std::fs::create_dir_all(&conf_dir).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&current_link);
    std::os::unix::fs::symlink(next, &current_link).map_err(|e| e.to_string())?;
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "restart", "nordlys-wallpaper.service"])
        .status();
    let _ = std::process::Command::new("pkill")
        .args(["-x", "swaybg"])
        .status();
    let _ = std::process::Command::new("swaybg")
        .args(["-m", "fill", "-i"])
        .arg(&current_link)
        .spawn();
    Ok(())
}

fn apply_theme_preset(name: &str) -> Result<(), String> {
    let preset = nordlys_config::palette::PRESETS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("unknown theme preset {name:?}"))?;
    let path = nordlys_config::default_path();
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    let mode_val = if preset.dark { "dark" } else { "light" };
    text = set_toml_key(&text, "theme", "schedule", "\"manual\"");
    text = set_toml_key(&text, "theme", "mode", &format!("\"{mode_val}\""));
    text = set_toml_key(&text, "theme", "accent", &format!("\"{}\"", preset.accent));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    let _ = std::process::Command::new("nordlys-theme")
        .arg("--quiet")
        .status();
    Ok(())
}

fn set_toml_key(doc: &str, section: &str, key: &str, value: &str) -> String {
    let mut out = Vec::new();
    let mut in_section = false;
    let mut replaced = false;
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_section && !replaced {
                out.push(format!("{key} = {value}"));
                replaced = true;
            }
            in_section = trimmed == format!("[{section}]");
            out.push(line.to_owned());
            continue;
        }
        if in_section {
            let uncommented = trimmed.trim_start_matches('#').trim();
            if uncommented.starts_with(&format!("{key} "))
                || uncommented.starts_with(&format!("{key}="))
            {
                if !replaced {
                    out.push(format!("{key} = {value}"));
                    replaced = true;
                }
                continue;
            }
        }
        out.push(line.to_owned());
    }
    if !replaced {
        if !in_section {
            out.push(format!("[{section}]"));
        }
        out.push(format!("{key} = {value}"));
    }
    let mut res = out.join("\n");
    res.push('\n');
    res
}

fn create_webapp(name: &str, url: &str) -> Result<(), String> {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let dir = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })
        .ok_or("no data dir")?
        .join("applications");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let desktop = dir.join(format!("nordlys-webapp-{slug}.desktop"));
    let body = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec=sh -c 'for b in chromium google-chrome-stable brave; do command -v \"$b\" >/dev/null && exec \"$b\" --app=\"{url}\"; done; exec xdg-open \"{url}\"'\nTerminal=false\nCategories=Network;\n"
    );
    std::fs::write(&desktop, body).map_err(|e| e.to_string())?;
    Ok(())
}

fn overview_layer(config: Config) -> Result<(), String> {
    use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
    use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};
    iced_layershell::application(
        move || overview::Overview::new(&config, false),
        || "nordlys-overview".to_owned(),
        overview::Overview::update,
        overview::Overview::view,
    )
    .style(overview::Overview::style)
    .subscription(overview::Overview::subscription)
    .settings(Settings {
        default_font: bar::INTER,
        fonts: vec![icons::FONT_BYTES.into()],
        layer_settings: LayerShellSettings {
            anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
            layer: Layer::Overlay,
            exclusive_zone: -1,
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            start_mode: StartMode::Active,
            ..LayerShellSettings::default()
        },
        ..Settings::default()
    })
    .run()
    .map_err(|e| e.to_string())
}

fn overview_window(config: Config) -> Result<(), String> {
    iced::application(
        move || overview::Overview::new(&config, true),
        overview::Overview::update,
        overview::Overview::view,
    )
    .title("Nordlys Overview")
    .default_font(bar::INTER)
    .font(icons::FONT_BYTES)
    .window_size((960.0, 640.0))
    .run()
    .map_err(|e| e.to_string())
}

fn save_workspace_group(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("group name cannot be empty".into());
    }
    let mut apps: Vec<String> = Vec::new();
    for w in sources::Compositor::detect().all_windows() {
        if w.active_workspace {
            let app = w.app.split('#').next().unwrap_or(&w.app).to_owned();
            if !app.is_empty() {
                apps.push(app);
            }
        }
    }
    if apps.is_empty() {
        return Err("no open apps on the active workspace".into());
    }
    let path = nordlys_config::default_path();
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if !text.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
    let quoted: Vec<String> = apps.iter().map(|a| format!("\"{a}\"")).collect();
    text.push_str(&format!(
        "\n[[group]]\nname = \"{name}\"\napps = [{}]\nopen_in = \"new-workspace\"\n",
        quoted.join(", ")
    ));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(())
}
