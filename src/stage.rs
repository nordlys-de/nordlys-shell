//! Real Stage window management for the Hyprland session.
//!
//! Hyprland has no native Stage layout, so this daemon runs `nordlys_stage::Desk`
//! against Hyprland's `.socket2.sock` event stream: each workspace keeps only
//! `main` (and `side` in two-up) visible in Hyprland's `master` layout, while
//! shelved windows live silently in `special:shelf-<ws>`.
//!
//! Serves `nordlys-ipc` (`$XDG_RUNTIME_DIR/nordlys-stage.sock`) so `nordlysctl`,
//! `nordlys-shell shelf`, and `hyprland.lua` share the exact Stage state.

use nordlys_config::Config;
use nordlys_ipc::{Request, Response, ScreenState, StageState, WorkspaceState};
use nordlys_stage::{Desk, Stage};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

struct State {
    desk: Desk<String>,
    subscribers: Vec<UnixStream>,
    /// Last-known Hyprland workspace name per normalized address.
    locations: HashMap<String, String>,
    /// Floating windows (ignored by Stage).
    floating: HashMap<String, bool>,
}

impl State {
    fn snapshot(&self) -> StageState {
        let active = self.desk.active();
        let current = self.desk.stage();
        let workspaces = self
            .desk
            .workspaces()
            .map(|(n, s)| WorkspaceState {
                n,
                windows: window_count(s),
            })
            .collect();
        let focused = self.desk.focused_screen();
        let screens = self
            .desk
            .screens()
            .filter_map(|(name, ws)| {
                let s = self.desk.workspace(ws)?;
                Some(ScreenState {
                    name: name.to_owned(),
                    workspace: ws,
                    focused: focused == Some(name),
                    main: s.main().cloned(),
                    side: s.side().cloned(),
                    shelf: s.shelf().cloned().collect(),
                })
            })
            .collect();
        StageState {
            main: current.main().cloned(),
            side: current.side().cloned(),
            shelf: current.shelf().cloned().collect(),
            workspace: active,
            workspaces,
            screens,
            windows: Default::default(),
        }
    }

    fn broadcast(&mut self) {
        let line = nordlys_ipc::to_line(&Response::Ok {
            state: self.snapshot(),
        });
        let bytes = line.as_bytes();
        self.subscribers.retain_mut(|s| s.write_all(bytes).is_ok());
    }
}

fn window_count(s: &Stage<String>) -> u32 {
    let visible = usize::from(s.main().is_some()) + usize::from(s.side().is_some());
    (visible + s.shelf().count()) as u32
}

pub fn norm_addr(s: &str) -> String {
    let trimmed = s.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    format!("0x{}", hex.to_ascii_lowercase())
}

fn hypr_request_socket() -> Option<PathBuf> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let candidates = [
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .map(|r| r.join("hypr").join(&sig).join(".socket.sock")),
        Some(PathBuf::from("/tmp/hypr").join(&sig).join(".socket.sock")),
    ];
    candidates.into_iter().flatten().find(|p| p.exists())
}

fn hypr_query(sock: &Path, cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(sock).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

fn hypr_batch(sock: &Path, cmds: &[String]) {
    if cmds.is_empty() {
        return;
    }
    let payload = if cmds.len() == 1 {
        cmds[0].clone()
    } else {
        format!("[[BATCH]]{}", cmds.join(";"))
    };
    let _ = hypr_query(sock, &payload);
}

fn seed_from_hypr(state: &mut State, sock: &Path, split: f32) {
    let split = split.clamp(0.2, 0.8);
    hypr_batch(
        sock,
        &[
            "keyword general:layout master".into(),
            format!("keyword master:mfact {split:.2}"),
        ],
    );

    if let Some(raw) = hypr_query(sock, "j/monitors")
        && let Ok(Value::Array(mons)) = serde_json::from_str::<Value>(&raw)
    {
        let mut names = Vec::new();
        let mut focused_name = None;
        for m in &mons {
            if let Some(name) = m.get("name").and_then(Value::as_str) {
                names.push(name.to_owned());
                if m.get("focused").and_then(Value::as_bool) == Some(true) {
                    focused_name = Some(name.to_owned());
                }
            }
        }
        if !names.is_empty() {
            state.desk.set_screens(&names);
            for m in &mons {
                if let (Some(name), Some(ws)) = (
                    m.get("name").and_then(Value::as_str),
                    m.pointer("/activeWorkspace/id").and_then(Value::as_i64),
                ) && ws > 0
                {
                    state.desk.focus_screen(name);
                    state.desk.switch(ws as u32);
                }
            }
            if let Some(f) = focused_name {
                state.desk.focus_screen(&f);
            }
        }
    }

    if let Some(raw) = hypr_query(sock, "j/clients")
        && let Ok(Value::Array(clients)) = serde_json::from_str::<Value>(&raw)
    {
        let saved_active = state.desk.active();
        let mut list: Vec<(i64, String, u32, String)> = Vec::new();
        for c in &clients {
            if c.get("mapped").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(addr) = c.get("address").and_then(Value::as_str).map(norm_addr) else {
                continue;
            };
            let floating = c.get("floating").and_then(Value::as_bool).unwrap_or(false);
            state.floating.insert(addr.clone(), floating);
            let ws_name = c
                .pointer("/workspace/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            state.locations.insert(addr.clone(), ws_name.clone());
            if floating {
                continue;
            }
            let ws_id = c
                .pointer("/workspace/id")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let target_ws = if ws_id > 0 {
                Some(ws_id as u32)
            } else if let Some(n) = ws_name
                .strip_prefix("special:shelf-")
                .and_then(|s| s.parse::<u32>().ok())
            {
                Some(n)
            } else {
                None
            };
            if let Some(n) = target_ws {
                let order = c
                    .get("focusHistoryID")
                    .and_then(Value::as_i64)
                    .unwrap_or(999);
                list.push((order, addr, n, ws_name));
            }
        }
        // Open oldest first so focusHistoryID 0 ends up on stage.
        list.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, addr, ws, _) in list {
            state.desk.switch(ws);
            state.desk.open(addr);
        }
        state.desk.switch(saved_active);
    }
}

fn refresh_locations(state: &mut State, sock: &Path) {
    let Some(raw) = hypr_query(sock, "j/clients") else {
        return;
    };
    let Ok(Value::Array(clients)) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    state.locations.clear();
    for c in clients {
        if let (Some(addr), Some(ws_name)) = (
            c.get("address").and_then(Value::as_str).map(norm_addr),
            c.pointer("/workspace/name").and_then(Value::as_str),
        ) {
            state.locations.insert(addr, ws_name.to_owned());
        }
    }
}

fn reconcile(state: &mut State, sock: &Path, focus_main: bool) {
    refresh_locations(state, sock);
    let mut cmds = Vec::new();
    let active = state.desk.active();
    let mut active_main: Option<String> = None;
    let mut active_two_up = false;

    for (ws, stage) in state.desk.workspaces() {
        let ws_str = ws.to_string();
        let shelf_ws = format!("special:shelf-{ws}");
        for addr in [stage.main(), stage.side()].into_iter().flatten() {
            if state.locations.get(addr).map(String::as_str) != Some(ws_str.as_str()) {
                cmds.push(format!(
                    "dispatch movetoworkspacesilent {ws},address:{addr}"
                ));
                state.locations.insert(addr.clone(), ws_str.clone());
            }
        }
        for addr in stage.shelf() {
            if state.locations.get(addr).map(String::as_str) != Some(shelf_ws.as_str()) {
                cmds.push(format!(
                    "dispatch movetoworkspacesilent {shelf_ws},address:{addr}"
                ));
                state.locations.insert(addr.clone(), shelf_ws.clone());
            }
        }
        if ws == active {
            active_main = stage.main().cloned();
            active_two_up = stage.is_two_up();
        }
    }

    if focus_main && let Some(main) = active_main {
        cmds.push(format!("dispatch focuswindow address:{main}"));
        if active_two_up {
            cmds.push("dispatch layoutmsg swapwithmaster master".into());
        }
    }

    hypr_batch(sock, &cmds);
    state.broadcast();
}

fn handle_request(state: &mut State, sock: &Path, req: Request) -> Response {
    let mut changed = true;
    let mut focus = true;
    let ok = match req {
        Request::State => {
            changed = false;
            true
        }
        Request::Version => {
            return Response::Version {
                version: nordlys_ipc::VERSION,
            };
        }
        Request::Subscribe => {
            return Response::Ok {
                state: state.snapshot(),
            };
        }
        Request::Open { id } => {
            let addr = norm_addr(&id);
            state.desk.open(addr);
            true
        }
        Request::Close { id } => {
            let addr = norm_addr(&id);
            hypr_batch(sock, &[format!("dispatch closewindow address:{addr}")]);
            state.desk.close(&addr)
        }
        Request::Bring { id } => {
            let addr = norm_addr(&id);
            state.desk.bring(&addr)
        }
        Request::Previous => state.desk.stage_mut().previous(),
        Request::Cycle => state.desk.stage_mut().cycle(),
        Request::TwoUp => state.desk.stage_mut().toggle_two_up(),
        Request::Swap => state.desk.stage_mut().swap(),
        Request::SendToShelf => state.desk.stage_mut().send_to_shelf(),
        Request::Undo => state.desk.stage_mut().undo(),
        Request::Slot { n } => state.desk.stage_mut().slot(n),
        Request::Workspace { n } => {
            focus = false;
            hypr_batch(sock, &[format!("dispatch workspace {n}")]);
            state.desk.switch(n)
        }
        Request::MoveTo { n, id } => {
            let target = id
                .map(|s| norm_addr(&s))
                .or_else(|| state.desk.stage().main().cloned());
            match target {
                Some(addr) => state.desk.move_to(&addr, n),
                None => false,
            }
        }
        Request::FocusScreen { name } => {
            focus = false;
            state.desk.focus_screen(&name)
        }
        Request::Reload => {
            if let Ok(cfg) = Config::load(&nordlys_config::default_path()) {
                let split = cfg.stage.split.clamp(0.2, 0.8);
                hypr_batch(sock, &[format!("keyword master:mfact {split:.2}")]);
            }
            changed = false;
            true
        }
        Request::Group { .. } | Request::Screenshot { .. } => {
            return Response::Error {
                message: "unsupported on Hyprland stage daemon".into(),
            };
        }
    };
    if changed && ok {
        reconcile(state, sock, focus);
    }
    Response::Ok {
        state: state.snapshot(),
    }
}

fn handle_hypr_event(state: &mut State, sock: &Path, line: &str) {
    let Some((event, data)) = line.trim_end().split_once(">>") else {
        return;
    };
    let mut parts = data.split(',');
    match event {
        "openwindow" => {
            let Some(addr) = parts.next().map(norm_addr) else {
                return;
            };
            let Some(ws_str) = parts.next() else {
                return;
            };
            if let Ok(ws) = ws_str.parse::<u32>()
                && ws > 0
            {
                // Check if Hyprland opened it floating (e.g. dialogs, pavucontrol).
                let is_float = hypr_query(sock, "j/clients")
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .and_then(|v| {
                        v.as_array()?
                            .iter()
                            .find(|c| {
                                c.get("address")
                                    .and_then(Value::as_str)
                                    .is_some_and(|a| norm_addr(a) == addr)
                            })
                            .and_then(|c| c.get("floating").and_then(Value::as_bool))
                    })
                    .unwrap_or(false);
                state.floating.insert(addr.clone(), is_float);
                if !is_float {
                    state.desk.switch(ws);
                    state.desk.open(addr);
                    reconcile(state, sock, true);
                }
            }
        }
        "closewindow" => {
            let Some(addr) = parts.next().map(norm_addr) else {
                return;
            };
            state.floating.remove(&addr);
            state.locations.remove(&addr);
            if state.desk.close(&addr) {
                reconcile(state, sock, true);
            }
        }
        "workspace" | "workspacev2" => {
            let ws_str = if event == "workspacev2" {
                let _id = parts.next();
                parts.next().unwrap_or_default()
            } else {
                parts.next().unwrap_or_default()
            };
            if let Ok(ws) = ws_str.parse::<u32>()
                && ws > 0
                && state.desk.active() != ws
            {
                state.desk.switch(ws);
                state.broadcast();
            }
        }
        "focusedmon" | "focusedmonv2" => {
            let Some(mon) = parts.next() else {
                return;
            };
            let ws_str = parts.next().unwrap_or_default();
            state.desk.focus_screen(mon);
            if let Ok(ws) = ws_str.parse::<u32>()
                && ws > 0
            {
                state.desk.switch(ws);
            }
            state.broadcast();
        }
        "movewindow" | "movewindowv2" => {
            let Some(addr) = parts.next().map(norm_addr) else {
                return;
            };
            let ws_str = if event == "movewindowv2" {
                let _id = parts.next();
                parts.next().unwrap_or_default()
            } else {
                parts.next().unwrap_or_default()
            };
            if ws_str.starts_with("special:") {
                return;
            }
            if let Ok(ws) = ws_str.parse::<u32>()
                && ws > 0
                && state.floating.get(&addr).copied() != Some(true)
                && state.desk.workspace_of(&addr) != Some(ws)
            {
                state.desk.move_to(&addr, ws);
                reconcile(state, sock, false);
            }
        }
        "changefloatingmode" => {
            let Some(addr) = parts.next().map(norm_addr) else {
                return;
            };
            let floating = parts.next() == Some("1");
            state.floating.insert(addr.clone(), floating);
            if floating {
                if state.desk.close(&addr) {
                    reconcile(state, sock, false);
                }
            } else {
                state.desk.open(addr);
                reconcile(state, sock, true);
            }
        }
        "activewindowv2" => {
            let Some(addr) = parts.next().map(norm_addr) else {
                return;
            };
            if state.floating.get(&addr).copied() == Some(true) {
                return;
            }
            // If an app activated a shelved window (e.g. clicking a link in chat),
            // promote it to the stage only if it wasn't already on the shelf from our own move.
            if state.desk.stage().side() == Some(&addr) {
                state.desk.stage_mut().swap();
                state.broadcast();
            }
        }
        _ => {}
    }
}

pub fn run(config: &Config) -> ExitCode {
    if nordlys_ipc::socket_path().exists() {
        return ExitCode::SUCCESS;
    }
    let Some(hypr_sock) = hypr_request_socket() else {
        eprintln!("nordlys-shell stage: Hyprland is not running");
        return ExitCode::SUCCESS;
    };
    let events_sock = hypr_sock.with_file_name(".socket2.sock");
    let ipc_sock = nordlys_ipc::stage_socket_path();
    let _ = std::fs::remove_file(&ipc_sock);

    let listener = match UnixListener::bind(&ipc_sock) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "nordlys-shell stage: cannot bind {}: {e}",
                ipc_sock.display()
            );
            return ExitCode::FAILURE;
        }
    };

    let state = Arc::new(Mutex::new(State {
        desk: Desk::new(),
        subscribers: Vec::new(),
        locations: HashMap::new(),
        floating: HashMap::new(),
    }));
    {
        let mut s = state.lock().unwrap();
        seed_from_hypr(&mut s, &hypr_sock, config.stage.split);
        reconcile(&mut s, &hypr_sock, false);
    }

    // Hyprland event stream thread.
    let ev_state = Arc::clone(&state);
    let ev_hypr = hypr_sock.clone();
    std::thread::spawn(move || {
        let Ok(stream) = UnixStream::connect(&events_sock) else {
            return;
        };
        let reader = BufReader::new(stream);
        for line in reader.lines().map_while(Result::ok) {
            let mut s = ev_state.lock().unwrap();
            handle_hypr_event(&mut s, &ev_hypr, &line);
        }
    });

    // IPC server loop on nordlys-stage.sock.
    for conn in listener.incoming().flatten() {
        let state = Arc::clone(&state);
        let hypr = hypr_sock.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(match conn.try_clone() {
                Ok(c) => c,
                Err(_) => return,
            });
            let mut writer = conn;
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let reply = match nordlys_ipc::from_line::<Request>(&line) {
                    Ok(Request::Subscribe) => {
                        let mut s = state.lock().unwrap();
                        let resp = Response::Ok {
                            state: s.snapshot(),
                        };
                        if writer
                            .write_all(nordlys_ipc::to_line(&resp).as_bytes())
                            .is_ok()
                        {
                            s.subscribers.push(writer);
                        }
                        return;
                    }
                    Ok(req) => {
                        let mut s = state.lock().unwrap();
                        handle_request(&mut s, &hypr, req)
                    }
                    Err(e) => Response::Error {
                        message: e.to_string(),
                    },
                };
                if writer
                    .write_all(nordlys_ipc::to_line(&reply).as_bytes())
                    .is_err()
                {
                    break;
                }
                line.clear();
            }
        });
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_addr_normalizes_case_and_prefix() {
        assert_eq!(norm_addr("55ABC"), "0x55abc");
        assert_eq!(norm_addr("0x55ABC"), "0x55abc");
        assert_eq!(norm_addr(" 0X55abc "), "0x55abc");
    }
}
