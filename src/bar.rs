//! The top bar: workspaces and what's on stage on the left, the clock in
//! the centre, the tray, layout and battery on the right. Matches the canvas.
//!
//! The same state, update and view run as a layer-shell surface on Wayland
//! and as a plain preview window anywhere else.

use crate::apps;
use crate::calendar;
use crate::controls;
use crate::events;
use crate::icons::{self, icon};
use crate::now::{self, Action as NowAction, Pop};
use crate::sources::{self, Battery, Compositor, Desk};
use crate::system;
use crate::tray;
use chrono::{Datelike, NaiveDate};
use iced::alignment::Horizontal;
use iced::font::Weight;
use iced::futures::channel::mpsc;
use iced::gradient::Linear;
use iced::widget::{
    Space, button, column, container, image, mouse_area, row, scrollable, svg, text,
};
use iced::{
    Alignment, Background, Border, Color, Element, Font, Length, Radians, Shadow, Subscription,
    Task, Vector,
};
use iced_layershell::to_layer_message;
use nordlys_config::{BarConfig, BarItem, Config, Gaps, Layout, Palette, Rgb};
use std::time::Duration;

pub const INTER: Font = Font::with_name("Inter");
pub(crate) const INTER_SEMIBOLD: Font = Font {
    weight: Weight::Semibold,
    ..INTER
};
pub(crate) const MONO: Font = Font::with_name("JetBrains Mono");

/// Bar height on the canvas. Above it is `gaps.topbar`, below it `bar.gap`.
pub const BAR_HEIGHT: u32 = 40;

/// The layer surface's height: the gap from the screen's top edge, the bar,
/// and the gap below it.
pub fn surface(top: u32, below: u32) -> u32 {
    top + BAR_HEIGHT + below
}

/// The space the bar reserves on screen: from the top edge through the bar.
/// The gap below belongs to the windows' and the shelf's own margin.
pub fn reserved(top: u32) -> u32 {
    top + BAR_HEIGHT
}

/// This same binary's launcher, so it works without anything on PATH.
fn launcher_command() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "nordlys-shell".into());
    format!("{} launcher", apps::shell_quote(&exe))
}

pub struct Bar {
    palette: Palette,
    /// Spacing and which parts show, from `[bar]`.
    cfg: BarConfig,
    /// The clock's strftime format, from `[clock]`.
    clock_format: String,
    /// The space from the screen's edges to the panels, from `[gaps]`.
    gaps: Gaps,
    layout: Layout,
    compositor: Compositor,
    desk: Desk,
    battery: Option<Battery>,
    clock: String,
    /// The month on show while the calendar is open.
    month: Option<NaiveDate>,
    /// Draw a stand-in wallpaper behind the bar (preview window only).
    preview: bool,
    reads: system::Reads,
    /// The screen this bar is on, when it was given one.
    screen: Option<String>,
    /// Tray icons, newest registration last.
    tray: Vec<tray::Item>,
    /// An app's tray menu, open under the bar.
    menu: Option<Menu>,
    /// The network, Bluetooth or sound panel, open under its icon.
    panel: Option<controls::Panel>,
    /// How long the screen has been recording, while it is.
    recording: Option<Duration>,
    /// Network, Bluetooth and volume, read every few seconds.
    status: system::Status,
    status_reading: bool,
    /// Now playing and notifications, read with the indicators.
    media: Option<system::NowPlaying>,
    notices: Option<system::Notices>,
    /// Newest notification the panel has shown; the bell counts what's newer.
    seen: u32,
    /// Which app groups and snooze menus are open in the notifications panel.
    notes_view: now::NotesView,
    /// The media or notifications panel, open under its chip.
    pop: Option<Pop>,
    now_reads: system::Reads,
}

/// A tray menu on show. Submenus stack on the levels; Back pops one.
struct Menu {
    service: String,
    path: String,
    title: String,
    /// Empty while it loads.
    levels: Vec<Vec<tray::Entry>>,
}

#[to_layer_message]
#[derive(Debug, Clone)]
pub enum Message {
    /// The watcher saw the clock, battery, recording, indicators or now
    /// playing change.
    Seen(Seen),
    /// nordlys.toml was saved.
    Config(Config),
    /// The compositor reported a change to workspaces or windows.
    Changed,
    Desk(Option<Desk>),
    Switch(usize),
    Launcher,
    /// Open or close the calendar under the clock.
    Calendar,
    /// Move the calendar by this many months.
    Month(i32),
    Today,
    /// A click on the calendar itself, which mustn't close it.
    Keep,
    /// The tray's icons changed.
    Tray(Vec<tray::Item>),
    TrayClick(usize),
    TrayMiddle(usize),
    /// Right click: the app's menu.
    TrayMenu(usize),
    TrayScroll(usize, i32),
    MenuLoaded(String, String, Option<Vec<tray::Entry>>),
    MenuPick(tray::Entry),
    MenuBack,
    /// A click beside an open menu.
    Dismiss,
    StopRecording,
    /// Time to read the indicators again.
    Poll,
    Status(Option<system::Status>),
    /// Open a Settings page ("network", "bluetooth", "sound").
    Settings(&'static str),
    /// An indicator was clicked: open its panel, or close it.
    Panel(controls::Kind),
    Control(controls::Msg),
    PanelData(controls::Kind, Option<Result<controls::Data, String>>),
    PanelDone(Option<Result<Option<String>, String>>),
    /// Scroll on the volume: up (+1) or down (-1).
    Volume(i32),
    /// Open or close the media or notifications panel.
    Pop(Pop),
    /// A button in the media or notifications panel.
    Now(NowAction),
    /// What the media and notifications read found.
    NowRead(Option<system::Snapshot>),
}

const CALENDAR_HEIGHT: u32 = 320;
const CALENDAR_WIDTH: f32 = 300.0;
const MENU_WIDTH: f32 = 270.0;
const MENU_ROW: u32 = 30;
const MENU_MAX: u32 = 440;

impl Bar {
    pub fn new(config: &Config, preview: bool, screen: Option<String>) -> (Self, Task<Message>) {
        let compositor = Compositor::detect();
        let mut bar = Self {
            palette: config.palette(),
            cfg: config.bar.clone(),
            clock_format: config.clock.bar_format(),
            gaps: config.gaps.clone(),
            layout: config.stage.layout,
            desk: Desk::default(),
            battery: None,
            clock: String::new(),
            month: None,
            compositor,
            preview,
            reads: system::Reads::default(),
            screen,
            tray: vec![],
            menu: None,
            recording: None,
            panel: None,
            status: system::Status::default(),
            status_reading: false,
            media: None,
            notices: None,
            seen: 0,
            notes_view: now::NotesView::default(),
            pop: None,
            now_reads: system::Reads::default(),
        };
        bar.tick();
        // The preview can start with a panel open, to look at it:
        // NORDLYS_PREVIEW_PANEL=network|bluetooth|sound|notices.
        let panel = match std::env::var("NORDLYS_PREVIEW_PANEL").as_deref() {
            Ok("network") if preview => Task::done(Message::Panel(controls::Kind::Network)),
            Ok("bluetooth") if preview => Task::done(Message::Panel(controls::Kind::Bluetooth)),
            Ok("sound") if preview => Task::done(Message::Panel(controls::Kind::Sound)),
            // NORDLYS_PREVIEW_HOVER=<app>:<id> shows that card as if hovered.
            Ok("notices") if preview => {
                let hover = std::env::var("NORDLYS_PREVIEW_HOVER").ok().and_then(|h| {
                    let (app, id) = h.split_once(':')?;
                    Some((app.to_owned(), id.parse::<u32>().ok()?))
                });
                let mut tasks = vec![Task::done(Message::Pop(Pop::Notices))];
                if let Some((app, id)) = hover {
                    tasks.push(Task::done(Message::Now(now::Action::Hover(now::Hot::App(
                        app,
                    )))));
                    tasks.push(Task::done(Message::Now(now::Action::Hover(
                        now::Hot::Note(id),
                    ))));
                }
                Task::batch(tasks)
            }
            _ => Task::none(),
        };
        let first = Task::batch([bar.read_desk(), bar.read_status(), bar.read_now(), panel]);
        (bar, first)
    }

    fn tick(&mut self) {
        self.glance(Glance::now(&self.clock_format));
    }

    fn glance(&mut self, g: Glance) {
        self.battery = g.battery;
        self.clock = g.clock;
        self.recording = g.recording.map(Duration::from_secs);
    }

    /// Take a now-playing and notifications read.
    fn take_now(&mut self, snap: system::Snapshot) -> Task<Message> {
        let listed = |n: &Option<system::Notices>| n.as_ref().is_some_and(|n| !n.recent.is_empty());
        let before = listed(&self.notices);
        self.media = snap.playing;
        self.notices = snap.notices;
        if self.pop == Some(Pop::Notices) {
            self.see_newest();
            // The panel's height depends on whether it lists any.
            if listed(&self.notices) != before {
                return self.resize();
            }
        }
        Task::none()
    }

    /// Read the indicators off the UI thread, one read at a time.
    fn read_status(&mut self) -> Task<Message> {
        if self.status_reading {
            return Task::none();
        }
        self.status_reading = true;
        Task::perform(system::background(system::Status::read), Message::Status)
    }

    /// Read now playing and notifications off the UI thread.
    fn read_now(&mut self) -> Task<Message> {
        if !self.now_reads.start() {
            return Task::none();
        }
        Task::perform(system::background(system::Snapshot::read), Message::NowRead)
    }

    /// Read the open panel again, unless something is changing it.
    fn read_panel(&self) -> Task<Message> {
        let Some(panel) = &self.panel else {
            return Task::none();
        };
        if !panel.idle() {
            return Task::none();
        }
        let kind = panel.kind;
        Task::perform(system::background(move || controls::read(kind)), move |r| {
            Message::PanelData(kind, r)
        })
    }

    fn control(&mut self, msg: controls::Msg) -> Task<Message> {
        let Some(panel) = &mut self.panel else {
            return Task::none();
        };
        match msg {
            controls::Msg::Slide(id, v) => panel.sliding = Some((id, v)),
            controls::Msg::Release => {
                if let Some((id, v)) = panel.sliding {
                    return self.control(controls::Msg::Do(controls::Action::Volume(id, v)));
                }
            }
            controls::Msg::Settings(page) => {
                self.panel = None;
                return Task::batch([self.update(Message::Settings(page)), self.resize()]);
            }
            controls::Msg::Do(action) => {
                if panel.busy {
                    return Task::none();
                }
                panel.busy = true;
                panel.status = controls::working(&action);
                let grow = self.resize();
                return Task::batch([
                    grow,
                    Task::perform(
                        system::background(move || controls::perform(action)),
                        Message::PanelDone,
                    ),
                ]);
            }
        }
        Task::none()
    }

    /// Open `item`'s menu: its dbusmenu when it has one, else the app's own.
    fn open_menu(&mut self, i: usize) -> Task<Message> {
        let Some(item) = self.tray.get(i) else {
            return Task::none();
        };
        let Some(path) = item.menu.clone() else {
            tray::context_menu(item);
            return Task::none();
        };
        let service = item.service.clone();
        self.month = None;
        self.panel = None;
        self.pop = None;
        self.menu = Some(Menu {
            service: service.clone(),
            path: path.clone(),
            title: item.title.clone(),
            levels: vec![],
        });
        Task::batch([
            self.resize(),
            Task::perform(
                system::background(move || {
                    let entries = tray::read_menu(&service, &path);
                    (service, path, entries)
                }),
                |r| match r {
                    Some((s, p, e)) => Message::MenuLoaded(s, p, e),
                    None => Message::Dismiss,
                },
            ),
        ])
    }

    fn read_desk(&mut self) -> Task<Message> {
        if !self.reads.start() {
            return Task::none();
        }
        let (c, screen) = (self.compositor.clone(), self.screen.clone());
        Task::perform(
            system::background(move || c.desk(screen.as_deref())),
            Message::Desk,
        )
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Seen(Seen::Glance(g)) => self.glance(g),
            Message::Seen(Seen::Status(s)) => self.status = s,
            Message::Seen(Seen::Now(snap)) => return self.take_now(snap),
            Message::Config(c) => {
                self.palette = c.palette();
                self.layout = c.stage.layout;
                self.cfg = c.bar.clone();
                self.gaps = c.gaps.clone();
                if c.clock.bar_format() != self.clock_format {
                    self.clock_format = c.clock.bar_format();
                    self.tick();
                }
                if self.preview {
                    return Task::none();
                }
                // The gap and edge change the anchor and space reserved on screen.
                let anchor = match self.cfg.edge {
                    nordlys_config::BarEdge::Top => {
                        iced_layershell::reexport::Anchor::Top
                            | iced_layershell::reexport::Anchor::Left
                            | iced_layershell::reexport::Anchor::Right
                    }
                    nordlys_config::BarEdge::Bottom => {
                        iced_layershell::reexport::Anchor::Bottom
                            | iced_layershell::reexport::Anchor::Left
                            | iced_layershell::reexport::Anchor::Right
                    }
                };
                return Task::batch([
                    Task::done(Message::AnchorChange(anchor)),
                    Task::done(Message::ExclusiveZoneChange(
                        reserved(self.gaps.topbar as u32) as i32,
                    )),
                    self.resize(),
                ]);
            }
            Message::Changed => return self.read_desk(),
            Message::Desk(desk) => {
                let again = self.reads.done();
                if let Some(d) = desk {
                    self.desk = d;
                }
                if again {
                    return self.read_desk();
                }
            }
            Message::Launcher => {
                // The preview has no layer shell to open it in.
                if !self.preview
                    && let Err(e) = apps::spawn_shell(&launcher_command())
                {
                    eprintln!("nordlys-shell: can't open the launcher: {e}");
                }
            }
            Message::Switch(i) => {
                if let Some(ws) = self.desk.workspaces.get(i) {
                    self.compositor.switch_to(ws);
                }
                return self.read_desk();
            }
            Message::Calendar => {
                self.menu = None;
                self.panel = None;
                self.pop = None;
                self.month = match self.month {
                    Some(_) => None,
                    None => Some(calendar::first_of(today())),
                };
                return self.resize();
            }
            Message::Month(by) => {
                self.month = self.month.map(|m| calendar::shift(m, by));
            }
            Message::Today => {
                self.month = self.month.map(|_| calendar::first_of(today()));
            }
            Message::Tray(items) => {
                self.tray = items;
                // The app whose menu is open went away.
                if let Some(m) = &self.menu
                    && !self.tray.iter().any(|t| t.service == m.service)
                {
                    self.menu = None;
                    return self.resize();
                }
            }
            Message::TrayClick(i) => {
                if let Some(item) = self.tray.get(i) {
                    if item.only_menu {
                        return self.open_menu(i);
                    }
                    tray::click(item, tray::Click::Primary);
                }
            }
            Message::TrayMiddle(i) => {
                if let Some(item) = self.tray.get(i) {
                    tray::click(item, tray::Click::Middle);
                }
            }
            Message::TrayMenu(i) => {
                let same = match (&self.menu, self.tray.get(i)) {
                    (Some(m), Some(t)) => m.service == t.service,
                    _ => false,
                };
                if same {
                    self.menu = None;
                    return self.resize();
                }
                return self.open_menu(i);
            }
            Message::TrayScroll(i, delta) => {
                if let Some(item) = self.tray.get(i) {
                    tray::scroll(item, delta);
                }
            }
            Message::MenuLoaded(service, path, entries) => {
                if let Some(m) = &mut self.menu
                    && m.service == service
                    && m.path == path
                {
                    match entries {
                        Some(e) if !e.is_empty() => {
                            m.levels = vec![e];
                        }
                        // No menu after all: let the app show its own.
                        _ => {
                            if let Some(item) = self.tray.iter().find(|t| t.service == service) {
                                tray::context_menu(item);
                            }
                            self.menu = None;
                        }
                    }
                    return self.resize();
                }
            }
            Message::MenuPick(entry) => {
                if let Some(m) = &mut self.menu {
                    if entry.children.is_empty() {
                        tray::menu_clicked(&m.service, &m.path, entry.id);
                        self.menu = None;
                    } else {
                        m.levels.push(entry.children);
                    }
                    return self.resize();
                }
            }
            Message::MenuBack => {
                if let Some(m) = &mut self.menu
                    && m.levels.len() > 1
                {
                    m.levels.pop();
                    return self.resize();
                }
            }
            Message::Dismiss => {
                self.menu = None;
                self.month = None;
                self.panel = None;
                self.pop = None;
                return self.resize();
            }
            Message::Poll => {
                return Task::batch([self.read_status(), self.read_panel(), self.read_now()]);
            }
            Message::Panel(kind) => {
                if self.panel.as_ref().is_some_and(|p| p.kind == kind) {
                    self.panel = None;
                    return self.resize();
                }
                self.menu = None;
                self.month = None;
                self.pop = None;
                self.panel = Some(controls::Panel::new(kind));
                return Task::batch([self.resize(), self.read_panel()]);
            }
            Message::Control(msg) => return self.control(msg),
            Message::PanelData(kind, data) => {
                if let Some(panel) = &mut self.panel
                    && panel.kind == kind
                    && panel.idle()
                {
                    let data = data.unwrap_or_else(|| Err("Couldn't read it".into()));
                    if panel.data.as_ref() != Some(&data) {
                        panel.data = Some(data);
                        return self.resize();
                    }
                }
            }
            Message::PanelDone(result) => {
                if let Some(panel) = &mut self.panel {
                    panel.busy = false;
                    panel.sliding = None;
                    panel.status = match result {
                        Some(Ok(said)) => said,
                        Some(Err(e)) => Some(e),
                        None => Some("That didn't work".into()),
                    };
                }
                // Show the change, and the icons too.
                return Task::batch([self.read_panel(), self.read_status(), self.resize()]);
            }
            Message::Pop(pop) => {
                if self.pop == Some(pop) {
                    self.pop = None;
                } else {
                    self.menu = None;
                    self.month = None;
                    self.panel = None;
                    self.pop = Some(pop);
                    self.see_newest();
                }
                return Task::batch([self.resize(), self.read_now()]);
            }
            Message::Now(action) => {
                let job: Box<dyn FnOnce() + Send> = match action {
                    // What the panel shows open: no system call.
                    NowAction::Expand(app) => {
                        if !self.notes_view.expanded.remove(&app) {
                            self.notes_view.expanded.insert(app);
                        }
                        return Task::none();
                    }
                    NowAction::Menu(id) => {
                        self.notes_view.menu = if self.notes_view.menu == Some(id) {
                            None
                        } else {
                            Some(id)
                        };
                        return Task::none();
                    }
                    NowAction::Hover(hot) => {
                        self.notes_view.hover(hot, true);
                        return Task::none();
                    }
                    NowAction::Leave(hot) => {
                        self.notes_view.hover(hot, false);
                        return Task::none();
                    }
                    NowAction::PlayPause => {
                        if let Some(np) = &mut self.media {
                            np.playing = !np.playing;
                        }
                        Box::new(system::play_pause)
                    }
                    NowAction::Next => Box::new(system::next_track),
                    NowAction::ShowLast => Box::new(system::pop_notification),
                    NowAction::Clear => Box::new(system::clear_notifications),
                    NowAction::Dnd => {
                        let Some(n) = &mut self.notices else {
                            return Task::none();
                        };
                        n.dnd = !n.dnd;
                        let on = n.dnd;
                        return Task::perform(
                            system::background(move || system::set_dnd(on)),
                            |_| Message::Poll,
                        );
                    }
                    NowAction::Invoke(id, key) => {
                        Box::new(move || system::invoke_notification(id, &key))
                    }
                    NowAction::Dismiss(id) => Box::new(move || system::dismiss_notification(id)),
                    NowAction::Snooze(id, minutes) => {
                        self.notes_view.menu = None;
                        Box::new(move || system::snooze_notification(id, minutes))
                    }
                    NowAction::Mute(app, on) => Box::new(move || system::set_app_muted(&app, on)),
                    NowAction::ClearApp(app) => {
                        Box::new(move || system::clear_app_notifications(&app))
                    }
                };
                return Task::perform(system::background(job), |_| Message::Poll);
            }
            Message::NowRead(snap) => {
                let again = self.now_reads.done();
                let mut tasks = vec![];
                if let Some(snap) = snap {
                    tasks.push(self.take_now(snap));
                }
                if again {
                    tasks.push(self.read_now());
                }
                return Task::batch(tasks);
            }
            Message::Status(status) => {
                self.status_reading = false;
                if let Some(s) = status {
                    self.status = s;
                }
            }
            Message::Settings(page) => {
                let cmd = apps::settings_command(
                    page,
                    "echo 'nordlys-shell: nordlys-settings is not installed' >&2; exit 1",
                );
                if let Err(e) = apps::spawn_shell(&cmd) {
                    eprintln!("nordlys-shell: can't open Settings: {e}");
                }
            }
            Message::Volume(dir) => {
                let way = if dir > 0 { "up" } else { "down" };
                let exe = std::env::current_exe()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| "nordlys-shell".into());
                let cmd = format!("{} osd volume {way}", apps::shell_quote(&exe));
                let _ = apps::spawn_shell(&cmd);
                // Show the new level soon, not at the next poll.
                return Task::perform(
                    system::background(|| std::thread::sleep(Duration::from_millis(250))),
                    |_| Message::Poll,
                );
            }
            Message::StopRecording => {
                if let Err(e) = apps::spawn_shell("nordlys-record stop") {
                    eprintln!("nordlys-shell: can't stop the recording: {e}");
                }
            }
            // Layer-shell control messages added by `to_layer_message`.
            _ => {}
        }
        Task::none()
    }

    /// Mark the newest notification as seen: the bell counts from here.
    fn see_newest(&mut self) {
        if let Some(newest) = self.notices.as_ref().and_then(|n| n.recent.first()) {
            self.seen = self.seen.max(newest.id);
        }
    }

    /// The media or notifications panel under its chip. A click beside it closes it.
    fn pop_layer(&self, p: &Palette, glass: Glass, pop: Pop) -> Element<'_, Message> {
        let ground = color(p.ground);
        let body = match pop {
            Pop::Media => now::media_panel(self.media.as_ref(), p).map(Message::Now),
            Pop::Notices => now::notes_panel(self.notices.as_ref(), self.seen, &self.notes_view, p)
                .map(Message::Now),
        };
        let boxed = container(body)
            .width(now::WIDTH)
            .height(now::height(pop, self.notices.as_ref()) as f32)
            .padding(16)
            .style(move |_| container::Style {
                background: Some(Background::Color(Color { a: 0.94, ..ground })),
                border: Border {
                    radius: glass.corner(14.0).into(),
                    width: 1.0,
                    color: glass.bar_border,
                },
                ..container::Style::default()
            });
        mouse_area(
            container(mouse_area(boxed).on_press(Message::Keep))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding([0.0, 12.0])
                .align_x(Horizontal::Right),
        )
        .on_press(Message::Dismiss)
        .into()
    }

    /// The surface grows to hold the calendar. The space the bar reserves
    /// stays the same, so windows don't move.
    fn resize(&self) -> Task<Message> {
        if self.preview {
            return Task::none();
        }
        let gap = self.cfg.gap as u32;
        let closed = surface(self.gaps.topbar as u32, gap);
        let height = if self.month.is_some() {
            closed + CALENDAR_HEIGHT
        } else if let Some(pop) = self.pop {
            closed + now::height(pop, self.notices.as_ref()) + gap
        } else if let Some(m) = &self.menu {
            closed + menu_height(m) + gap
        } else if let Some(panel) = &self.panel {
            closed + panel.height() + gap
        } else {
            closed
        };
        Task::done(Message::SizeChange((0, height)))
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            // Every message redraws the bar, so the watcher speaks only
            // when something it shows has changed.
            Subscription::run_with(self.clock_format.clone(), |f| watch_time(f.clone()))
                .map(Message::Seen),
            Subscription::run(watch_status).map(Message::Seen),
            events::changes(&self.compositor).map(|_| Message::Changed),
            events::config_changes().map(Message::Config),
            tray::items().map(Message::Tray),
            // In case an event is ever missed.
            iced::time::every(Duration::from_secs(15)).map(|_| Message::Changed),
        ];
        if self.panel.is_some() {
            // An open panel shows more than the watcher reads.
            subs.push(iced::time::every(Duration::from_secs(3)).map(|_| Message::Poll));
        }
        Subscription::batch(subs)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let glass = Glass::of(p);

        let workspaces = row(self.desk.workspaces.iter().enumerate().map(|(i, ws)| {
            let (bg, fg) = if ws.active {
                (color(p.accent), color(p.on_accent))
            } else {
                (glass.chip, color(p.muted))
            };
            let label = if ws.name.is_empty() || ws.name == ws.id.to_string() {
                row![text(ws.id.to_string()).font(MONO).size(12)]
            } else {
                row![
                    text(ws.id.to_string()).font(MONO).size(12),
                    text(ws.name.clone())
                        .font(if ws.active { INTER_SEMIBOLD } else { INTER })
                        .size(12)
                ]
                .spacing(5)
            };
            button(label.align_y(Alignment::Center))
                .padding([5, 10])
                .on_press(Message::Switch(i))
                .style(move |_, status| button::Style {
                    background: Some(Background::Color(match status {
                        button::Status::Hovered if !ws.active => glass.chip_hover,
                        _ => bg,
                    })),
                    text_color: fg,
                    border: Border {
                        radius: glass.corner(8.0).into(),
                        ..Border::default()
                    },
                    ..button::Style::default()
                })
                .into()
        }))
        .spacing(4);

        let apps_button = button(
            row![
                icon(icons::GRID, 13),
                text("Apps").font(INTER_SEMIBOLD).size(12)
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([5, 10])
        .on_press(Message::Launcher)
        .style(move |_, status| button::Style {
            background: Some(Background::Color(if status == button::Status::Hovered {
                glass.chip_hover
            } else {
                glass.chip
            })),
            text_color: color(p.text),
            border: Border {
                radius: glass.corner(8.0).into(),
                ..Border::default()
            },
            ..button::Style::default()
        });

        let stage = row![
            icon(icons::WINDOW, 14).color(color(p.dim)),
            text(
                self.desk
                    .stage
                    .clone()
                    .unwrap_or_else(|| "Empty stage".into())
            )
            .font(INTER)
            .size(13)
            .color(color(p.muted)),
        ]
        .spacing(7)
        .align_y(Alignment::Center);

        let open = self.month.is_some();
        let clock = button(text(self.clock.clone()).font(INTER_SEMIBOLD).size(13))
            .padding([5, 10])
            .on_press(Message::Calendar)
            .style(move |_, status| button::Style {
                background: (open || status == button::Status::Hovered)
                    .then_some(Background::Color(glass.chip_hover)),
                text_color: color(p.text),
                border: Border {
                    radius: glass.corner(8.0).into(),
                    ..Border::default()
                },
                ..button::Style::default()
            });

        let layout_label = match (self.layout, &self.compositor) {
            (_, Compositor::Demo) => "preview · no compositor".to_owned(),
            (Layout::Auto, c) => format!("auto · {}", c.label()),
            (l, c) => format!("{} · {}", layout_name(l), c.label()),
        };
        let chip_icon = match self.compositor {
            Compositor::Demo => icons::MONITOR,
            _ => layout_icon(self.layout),
        };
        let chip = container(
            row![
                icon(chip_icon, 12).color(color(p.muted)),
                text(layout_label).font(MONO).size(11).color(color(p.muted)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([4, 8])
        .style(move |_| container::Style {
            background: Some(Background::Color(glass.chip)),
            border: Border {
                radius: glass.corner(6.0).into(),
                width: 1.0,
                color: glass.chip_border,
            },
            ..container::Style::default()
        });

        // Parts the user hid in [bar] are left out, here and in the sides' rows.
        let hidden = |item: BarItem| self.cfg.hidden.contains(&item);

        let mut right = row![].spacing(12).align_y(Alignment::Center);
        if let Some(t) = self.recording.filter(|_| !hidden(BarItem::Recording)) {
            right = right.push(recording_chip(p, glass, t));
        }
        if let Some(np) = self.media.as_ref().filter(|_| !hidden(BarItem::Media)) {
            right = right.push(media_chip(p, glass, np, self.pop == Some(Pop::Media)));
        }
        if let Some(n) = self
            .notices
            .as_ref()
            .filter(|_| !hidden(BarItem::Notifications))
        {
            let unread = now::unread(n, self.seen);
            right = right.push(bell_chip(
                p,
                glass,
                unread,
                n.dnd,
                self.pop == Some(Pop::Notices),
            ));
        }
        if !self.tray.is_empty() && !hidden(BarItem::Tray) {
            right = right.push(tray_icons(p, glass, &self.tray, self.menu.as_ref()));
        }
        if !hidden(BarItem::Layout) {
            right = right.push(chip);
        }
        if let Some(ind) =
            indicators(p, glass, self.status).filter(|_| !hidden(BarItem::Indicators))
        {
            right = right.push(ind);
        }
        if let Some(b) = self.battery.filter(|_| !hidden(BarItem::Battery)) {
            right = right.push(battery(p, b));
        }

        let mut left = row![].spacing(12).align_y(Alignment::Center);
        if !hidden(BarItem::Apps) {
            left = left.push(apps_button);
        }
        if !hidden(BarItem::Workspaces) {
            left = left.push(workspaces);
        }
        if !hidden(BarItem::Stage) {
            left = left.push(stage);
        }
        let mut middle = row![container(left).width(Length::Fill)].align_y(Alignment::Center);
        if !hidden(BarItem::Clock) {
            middle = middle.push(clock);
        }
        middle = middle.push(
            container(right)
                .width(Length::Fill)
                .align_x(Horizontal::Right),
        );

        let bar = container(middle)
            .padding([0, 10])
            .width(Length::Fill)
            .height(BAR_HEIGHT as f32)
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(glass.bar)),
                border: Border {
                    radius: glass.corner(12.0).into(),
                    width: 1.0,
                    color: glass.bar_border,
                },
                shadow: Shadow {
                    color: Color::from_rgba8(0, 0, 0, 0.18),
                    offset: Vector::new(0.0, 6.0),
                    blur_radius: 24.0,
                },
                ..container::Style::default()
            });

        let framed = container(bar)
            .padding(
                iced::Padding::from([self.gaps.topbar as f32, self.cfg.side as f32])
                    .bottom(self.cfg.gap as f32),
            )
            .width(Length::Fill);
        let framed: Element<'_, Message> = match self.month {
            Some(month) => column![
                framed,
                // A click beside the calendar closes it.
                mouse_area(
                    container(
                        mouse_area(calendar_panel(p, glass, month, today()))
                            .on_press(Message::Keep)
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Horizontal::Center)
                )
                .on_press(Message::Calendar),
            ]
            .into(),
            None => match self.pop {
                Some(pop) => column![framed, self.pop_layer(p, glass, pop)].into(),
                None => match &self.menu {
                    Some(menu) => column![
                        framed,
                        mouse_area(
                            container(
                                mouse_area(menu_panel(p, glass, menu)).on_press(Message::Keep)
                            )
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .padding([0.0, 12.0])
                            .align_x(Horizontal::Right)
                        )
                        .on_press(Message::Dismiss),
                    ]
                    .into(),
                    None => match &self.panel {
                        Some(panel) => column![
                            framed,
                            mouse_area(
                                container(
                                    mouse_area(control_panel(p, glass, panel))
                                        .on_press(Message::Keep)
                                )
                                .width(Length::Fill)
                                .height(Length::Fill)
                                .padding([0.0, 12.0])
                                .align_x(Horizontal::Right)
                            )
                            .on_press(Message::Dismiss),
                        ]
                        .into(),
                        None => framed.into(),
                    },
                },
            },
        };
        if !self.preview {
            return framed;
        }
        // A stand-in for the blurred wallpaper so the glass reads in a plain window.
        let (a, b) = if p.dark {
            (
                Color::from_rgb8(0x2F, 0x4F, 0xC9),
                Color::from_rgb8(0x6D, 0x3F, 0xD9),
            )
        } else {
            (
                Color::from_rgb8(0x8F, 0xAE, 0xFF),
                Color::from_rgb8(0xC7, 0xB2, 0xFF),
            )
        };
        let ground = color(p.ground);
        container(framed)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Gradient(
                    Linear::new(Radians(1.2))
                        .add_stop(0.0, a)
                        .add_stop(0.55, ground)
                        .add_stop(1.0, b)
                        .into(),
                )),
                ..container::Style::default()
            })
            .into()
    }

    pub fn style(&self, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: if self.preview {
                color(self.palette.ground)
            } else {
                Color::TRANSPARENT
            },
            text_color: color(self.palette.text),
        }
    }
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

fn calendar_panel<'a>(
    p: &Palette,
    glass: Glass,
    month: NaiveDate,
    today: NaiveDate,
) -> Element<'a, Message> {
    let (accent, on_accent) = (color(p.accent), color(p.on_accent));
    let (ink, dim) = (color(p.text), color(p.dim));
    let step = move |label: &'static str, message: Message| {
        button(text(label).font(INTER_SEMIBOLD).size(14))
            .padding([2, 10])
            .on_press(message)
            .style(move |_, status| button::Style {
                background: Some(Background::Color(if status == button::Status::Hovered {
                    glass.chip_hover
                } else {
                    glass.chip
                })),
                text_color: ink,
                border: Border {
                    radius: glass.corner(7.0).into(),
                    ..Border::default()
                },
                ..button::Style::default()
            })
    };
    let title = button(
        text(month.format("%B %Y").to_string())
            .font(INTER_SEMIBOLD)
            .size(14),
    )
    .padding(0)
    .on_press(Message::Today)
    .style(move |_, _| button::Style {
        text_color: ink,
        ..button::Style::default()
    });
    let cell = |content: Element<'a, Message>| {
        container(content)
            .width(Length::Fill)
            .height(30)
            .align_x(Horizontal::Center)
            .align_y(iced::alignment::Vertical::Center)
    };
    let names = row(["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .map(|d| cell(text(d).font(INTER).size(11).color(dim).into()).into()));
    let mut grid = column![
        row![
            container(title).width(Length::Fill),
            step("‹", Message::Month(-1)),
            step("›", Message::Month(1)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
        names,
    ]
    .spacing(6);
    for week in calendar::weeks(month) {
        grid = grid.push(row(week.map(|day| {
            let is_today = day == today;
            let ink = if is_today {
                on_accent
            } else if day.month() == month.month() {
                ink
            } else {
                dim
            };
            let number = container(text(day.day().to_string()).font(INTER).size(12).color(ink))
                .width(28)
                .height(28)
                .align_x(Horizontal::Center)
                .align_y(iced::alignment::Vertical::Center)
                .style(move |_| container::Style {
                    background: is_today.then_some(Background::Color(accent)),
                    border: Border {
                        radius: glass.corner(14.0).into(),
                        ..Border::default()
                    },
                    ..container::Style::default()
                });
            cell(number.into()).into()
        })));
    }
    let ground = color(p.ground);
    container(grid)
        .width(CALENDAR_WIDTH)
        .padding(14)
        .style(move |_| container::Style {
            // Darker than the bar: it sits over windows, not just wallpaper.
            background: Some(Background::Color(Color { a: 0.94, ..ground })),
            border: Border {
                radius: glass.corner(14.0).into(),
                width: 1.0,
                color: glass.bar_border,
            },
            ..container::Style::default()
        })
        .into()
}

/// The tray's icons, each a little button: left click activates, middle
/// is the app's second action, right opens the menu, scroll scrolls.
fn tray_icons<'a>(
    p: &Palette,
    glass: Glass,
    items: &'a [tray::Item],
    open: Option<&Menu>,
) -> Element<'a, Message> {
    let ink = color(p.text);
    let alert = color(p.ansi[1]);
    row(items.iter().enumerate().map(|(i, item)| {
        let size = f32::from(tray::SIZE);
        let face: Element<'a, Message> = match &item.icon {
            tray::Icon::Image(h) => image(h.clone()).width(size).height(size).into(),
            tray::Icon::Svg(h, symbolic) => {
                let tint = *symbolic;
                svg(h.clone())
                    .width(size)
                    .height(size)
                    .style(move |_, _| svg::Style {
                        color: tint.then_some(ink),
                    })
                    .into()
            }
            tray::Icon::Letter(c) => text(c.to_string())
                .font(INTER_SEMIBOLD)
                .size(12)
                .color(ink)
                .into(),
        };
        let lit = open.is_some_and(|m| m.service == item.service);
        let attention = item.attention;
        mouse_area(
            container(face)
                .width(26)
                .height(26)
                .align_x(Horizontal::Center)
                .align_y(iced::alignment::Vertical::Center)
                .style(move |_| container::Style {
                    background: lit.then_some(Background::Color(glass.chip_hover)),
                    border: Border {
                        radius: glass.corner(7.0).into(),
                        width: if attention { 1.0 } else { 0.0 },
                        color: alert,
                    },
                    ..container::Style::default()
                }),
        )
        .on_press(Message::TrayClick(i))
        .on_middle_press(Message::TrayMiddle(i))
        .on_right_press(Message::TrayMenu(i))
        .on_scroll(move |d| {
            let y = match d {
                iced::mouse::ScrollDelta::Lines { y, .. } => y * 120.0,
                iced::mouse::ScrollDelta::Pixels { y, .. } => y,
            };
            Message::TrayScroll(i, -y.round() as i32)
        })
        .interaction(iced::mouse::Interaction::Pointer)
        .into()
    }))
    .spacing(2)
    .align_y(Alignment::Center)
    .into()
}

/// Network, Bluetooth and volume, each a click from its Settings page.
/// Scrolling on the volume changes it. None when there's nothing to show.
fn indicators<'a>(p: &Palette, glass: Glass, s: system::Status) -> Option<Element<'a, Message>> {
    let (ink, dim, alert) = (color(p.text), color(p.dim), color(p.ansi[1]));
    let mut cells: Vec<Element<'a, Message>> = vec![];
    let cell = |glyph: icons::Face, tone: Color, message: Message| {
        mouse_area(
            container(icons::draw(glyph, 15.0, tone))
                .width(24)
                .height(26)
                .align_x(Horizontal::Center)
                .align_y(iced::alignment::Vertical::Center),
        )
        .on_press(message)
        .interaction(iced::mouse::Interaction::Pointer)
    };
    if let Some(link) = s.link {
        let (glyph, tone): (icons::Face, Color) = match link {
            system::Link::Wifi => (icons::Symbol::Wifi.into(), ink),
            // Lucide's ethernet icon isn't in the bundled set yet.
            system::Link::Wired | system::Link::Other => (icons::SWAP.into(), ink),
            system::Link::Limited => (icons::Symbol::WifiLow.into(), dim),
            system::Link::Offline => (icons::Symbol::WifiOff.into(), alert),
        };
        cells.push(cell(glyph, tone, Message::Panel(controls::Kind::Network)).into());
    }
    if let Some(on) = s.bluetooth {
        let (glyph, tone): (icons::Face, Color) = if on {
            (icons::Symbol::Bluetooth.into(), ink)
        } else {
            (icons::Symbol::BluetoothOff.into(), dim)
        };
        cells.push(cell(glyph, tone, Message::Panel(controls::Kind::Bluetooth)).into());
    }
    if let Some(v) = s.volume {
        let tone = if v.muted { dim } else { ink };
        cells.push(
            cell(
                icons::Face::Font(icons::volume(v.level, v.muted)),
                tone,
                Message::Panel(controls::Kind::Sound),
            )
            .on_scroll(|d| {
                let y = match d {
                    iced::mouse::ScrollDelta::Lines { y, .. }
                    | iced::mouse::ScrollDelta::Pixels { y, .. } => y,
                };
                Message::Volume(if y > 0.0 { 1 } else { -1 })
            })
            .into(),
        );
    }
    if cells.is_empty() {
        return None;
    }
    Some(
        container(row(cells).spacing(2).align_y(Alignment::Center))
            .padding([0, 4])
            .style(move |_| container::Style {
                background: Some(Background::Color(glass.chip)),
                border: Border {
                    radius: glass.corner(8.0).into(),
                    ..Border::default()
                },
                ..container::Style::default()
            })
            .into(),
    )
}

/// Height of a menu's panel: a title row, its rows, capped (it scrolls).
fn menu_height(m: &Menu) -> u32 {
    let rows: u32 = match m.levels.last() {
        Some(level) => {
            level
                .iter()
                .map(|e| if e.separator { 9 } else { MENU_ROW })
                .sum::<u32>()
                + if m.levels.len() > 1 { MENU_ROW } else { 0 }
        }
        None => MENU_ROW,
    };
    (rows + MENU_ROW + 20).min(MENU_MAX)
}

/// The network, Bluetooth or sound panel, on the same glass as menus.
fn control_panel<'a>(
    p: &Palette,
    glass: Glass,
    panel: &'a controls::Panel,
) -> Element<'a, Message> {
    let ground = color(p.ground);
    container(controls::view(p, panel).map(Message::Control))
        .width(controls::WIDTH)
        .height(panel.height() as f32)
        .padding(8)
        .style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.94, ..ground })),
            border: Border {
                radius: glass.corner(14.0).into(),
                width: 1.0,
                color: glass.bar_border,
            },
            ..container::Style::default()
        })
        .into()
}

fn menu_panel<'a>(p: &Palette, glass: Glass, m: &Menu) -> Element<'a, Message> {
    let (ink, dim, muted) = (color(p.text), color(p.dim), color(p.muted));
    let row_button = |label: Element<'a, Message>, message: Option<Message>| {
        button(label)
            .width(Length::Fill)
            .height(MENU_ROW as f32)
            .padding([6, 10])
            .on_press_maybe(message)
            .style(move |_, status| button::Style {
                background: (status == button::Status::Hovered)
                    .then_some(Background::Color(glass.chip_hover)),
                text_color: if status == button::Status::Disabled {
                    dim
                } else {
                    ink
                },
                border: Border {
                    radius: glass.corner(7.0).into(),
                    ..Border::default()
                },
                ..button::Style::default()
            })
    };
    let mut list = column![
        container(
            text(m.title.clone())
                .font(INTER_SEMIBOLD)
                .size(11)
                .color(muted)
        )
        .height(MENU_ROW as f32)
        .padding([8, 10])
    ];
    if m.levels.len() > 1 {
        list = list.push(row_button(
            text("‹  Back").font(INTER).size(13).into(),
            Some(Message::MenuBack),
        ));
    }
    match m.levels.last() {
        None => {
            list = list
                .push(container(text("Loading…").font(INTER).size(13).color(dim)).padding([6, 10]));
        }
        Some(level) => {
            for e in level {
                if e.separator {
                    list = list.push(
                        container(
                            container(Space::new().width(Length::Fill).height(1.0)).style(
                                move |_| container::Style {
                                    background: Some(Background::Color(glass.chip_border)),
                                    ..container::Style::default()
                                },
                            ),
                        )
                        .padding([4, 8]),
                    );
                    continue;
                }
                let mark = match e.toggle {
                    Some(true) => "✓",
                    _ => "",
                };
                let label = row![
                    text(mark).font(INTER).size(12).width(14),
                    text(e.label.clone())
                        .font(INTER)
                        .size(13)
                        .width(Length::Fill)
                        .wrapping(iced::widget::text::Wrapping::None),
                    text(if e.children.is_empty() { "" } else { "›" })
                        .font(INTER)
                        .size(13),
                ]
                .spacing(6)
                .align_y(Alignment::Center);
                list = list.push(row_button(
                    label.into(),
                    e.enabled.then(|| Message::MenuPick(e.clone())),
                ));
            }
        }
    }
    let ground = color(p.ground);
    container(scrollable(list.spacing(1)).height(Length::Fill))
        .width(MENU_WIDTH)
        .height(menu_height(m) as f32)
        .padding(8)
        .style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.94, ..ground })),
            border: Border {
                radius: glass.corner(14.0).into(),
                width: 1.0,
                color: glass.bar_border,
            },
            ..container::Style::default()
        })
        .into()
}

/// While `nordlys-record` runs: its pid file, and how long ago it started.
/// What the watcher found changed.
#[derive(Debug, Clone)]
pub enum Seen {
    Glance(Glance),
    Status(system::Status),
    Now(system::Snapshot),
}

/// What the bar shows that changes with time: read once a second.
#[derive(Debug, Clone, PartialEq)]
pub struct Glance {
    battery: Option<Battery>,
    clock: String,
    /// Whole seconds, as the chip shows it.
    recording: Option<u64>,
}

impl Glance {
    fn now(clock_format: &str) -> Self {
        Glance {
            battery: sources::battery(),
            clock: sources::clock_text(chrono::Local::now(), clock_format),
            recording: recording().map(|d| d.as_secs()),
        }
    }
}

/// How often the indicators, now playing and notifications are read.
const STATUS_EVERY: Duration = Duration::from_secs(3);

/// Read the clock, battery and recording once a second, on the second,
/// off the UI thread, and say only what changed. Ends when the bar does,
/// or the clock's format changes (a new one starts).
fn watch_time(clock_format: String) -> mpsc::UnboundedReceiver<Seen> {
    let (tx, rx) = mpsc::unbounded();
    std::thread::spawn(move || {
        let mut last = None;
        while !tx.is_closed() {
            let g = Glance::now(&clock_format);
            if last.as_ref() != Some(&g) {
                if tx.unbounded_send(Seen::Glance(g.clone())).is_err() {
                    return;
                }
                last = Some(g);
            }
            let into = chrono::Local::now().timestamp_subsec_millis().min(999);
            std::thread::sleep(Duration::from_millis(u64::from(1000 - into)));
        }
    });
    rx
}

/// Read the indicators, now playing and notifications every few seconds
/// and say only what changed: a thread of its own, so a slow tool doesn't
/// hold the clock up.
fn watch_status() -> mpsc::UnboundedReceiver<Seen> {
    let (slow, rx) = mpsc::unbounded();
    std::thread::spawn(move || {
        let (mut status, mut now) = (None, None);
        while !slow.is_closed() {
            let s = system::Status::read();
            if status != Some(s) {
                if slow.unbounded_send(Seen::Status(s)).is_err() {
                    return;
                }
                status = Some(s);
            }
            let n = system::Snapshot::read();
            if now.as_ref() != Some(&n) {
                if slow.unbounded_send(Seen::Now(n.clone())).is_err() {
                    return;
                }
                now = Some(n);
            }
            std::thread::sleep(STATUS_EVERY);
        }
    });
    rx
}

fn recording() -> Option<Duration> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let file = std::path::Path::new(&dir).join("nordlys-record.pid");
    let pid = std::fs::read_to_string(&file).ok()?;
    let pid = pid.trim();
    if pid.is_empty() || !std::path::Path::new("/proc").join(pid).exists() {
        return None;
    }
    let started = std::fs::metadata(&file).ok()?.modified().ok()?;
    Some(started.elapsed().unwrap_or_default())
}

/// A red dot and the time; a click stops the recording.
fn recording_chip<'a>(p: &Palette, glass: Glass, t: Duration) -> Element<'a, Message> {
    let red = color(p.ansi[1]);
    let ink = color(p.text);
    let secs = t.as_secs();
    button(
        row![
            text("●").font(INTER).size(11).color(red),
            text(format!("{}:{:02}", secs / 60, secs % 60))
                .font(MONO)
                .size(11),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([4, 9])
    .on_press(Message::StopRecording)
    .style(move |_, status| button::Style {
        background: Some(Background::Color(if status == button::Status::Hovered {
            glass.chip_hover
        } else {
            glass.chip
        })),
        text_color: ink,
        border: Border {
            radius: glass.corner(7.0).into(),
            width: 1.0,
            color: Color { a: 0.6, ..red },
        },
        ..button::Style::default()
    })
    .into()
}

/// Translucent fills from the canvas. The compositor supplies the blur.
#[derive(Clone, Copy)]
struct Glass {
    /// Multiplies corner radii drawn at the default roundness.
    scale: f32,
    bar: Color,
    bar_border: Color,
    chip: Color,
    chip_hover: Color,
    chip_border: Color,
}

impl Glass {
    fn corner(&self, base: f32) -> f32 {
        base * self.scale
    }

    fn of(p: &Palette) -> Self {
        let scale = p.corner(1.0);
        if p.dark {
            Glass {
                scale,
                bar: Color::from_rgba8(18, 22, 30, 0.50),
                bar_border: Color::from_rgba8(255, 255, 255, 0.08),
                chip: Color::from_rgba8(255, 255, 255, 0.07),
                chip_hover: Color::from_rgba8(255, 255, 255, 0.13),
                chip_border: Color::from_rgba8(255, 255, 255, 0.10),
            }
        } else {
            Glass {
                scale,
                bar: Color::from_rgba8(255, 255, 255, 0.50),
                bar_border: Color::from_rgba8(255, 255, 255, 0.75),
                chip: Color::from_rgba8(20, 24, 33, 0.06),
                chip_hover: Color::from_rgba8(20, 24, 33, 0.11),
                chip_border: Color::from_rgba8(20, 24, 33, 0.12),
            }
        }
    }
}

/// A chip in the top right. It is lit while its panel is open.
fn chip_button<'a>(
    glass: Glass,
    open: bool,
    content: impl Into<Element<'a, Message>>,
    msg: Message,
) -> Element<'a, Message> {
    button(content)
        .padding([4, 8])
        .on_press(msg)
        .style(move |_, status| button::Style {
            background: Some(Background::Color(
                if open || status == button::Status::Hovered {
                    glass.chip_hover
                } else {
                    glass.chip
                },
            )),
            border: Border {
                radius: glass.corner(6.0).into(),
                width: 1.0,
                color: glass.chip_border,
            },
            ..button::Style::default()
        })
        .into()
}

/// The track now playing, shortened. Amber while it plays.
fn media_chip<'a>(
    p: &Palette,
    glass: Glass,
    np: &system::NowPlaying,
    open: bool,
) -> Element<'a, Message> {
    let amber = Color::from_rgb8(0xF6, 0xC1, 0x77);
    let (glyph, label) = if np.playing {
        (amber, color(p.text))
    } else {
        (color(p.dim), color(p.muted))
    };
    let content: iced::widget::Row<'a, Message> = row![
        icon(icons::MUSIC, 12).color(glyph),
        text(now::chip_title(np)).font(INTER).size(12).color(label),
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    chip_button(glass, open, content, Message::Pop(Pop::Media))
}

/// The bell, with a badge for what arrived since the panel was last open.
fn bell_chip<'a>(
    p: &Palette,
    glass: Glass,
    unread: u32,
    dnd: bool,
    open: bool,
) -> Element<'a, Message> {
    let mut content: iced::widget::Row<'a, Message> = row![icons::symbol(
        if dnd {
            icons::Symbol::BellOff
        } else {
            icons::Symbol::Bell
        },
        13.0,
        color(p.muted),
    ),]
    .spacing(6)
    .align_y(Alignment::Center);
    if unread > 0 {
        let accent = color(p.accent);
        content = content.push(
            container(
                text(unread.min(99).to_string())
                    .font(INTER_SEMIBOLD)
                    .size(10)
                    .color(color(p.on_accent)),
            )
            .padding([1, 6])
            .style(move |_| container::Style {
                background: Some(Background::Color(accent)),
                border: Border {
                    radius: glass.corner(9.0).into(),
                    ..Border::default()
                },
                ..container::Style::default()
            }),
        );
    }
    chip_button(glass, open, content, Message::Pop(Pop::Notices))
}

fn battery<'a>(p: &Palette, b: Battery) -> Element<'a, Message> {
    let tone = if b.charging {
        color(p.accent)
    } else if b.percent <= 15 {
        color(p.ansi[1])
    } else {
        color(p.text)
    };
    row![
        icons::symbol(icons::battery(b.percent, b.charging), 16.0, tone),
        text(format!("{}%", b.percent))
            .font(INTER)
            .size(12)
            .color(color(p.muted)),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .into()
}

fn layout_icon(l: Layout) -> char {
    match l {
        Layout::Auto => icons::GRID,
        Layout::Ultrawide => icons::MONITOR,
        Layout::Rails => icons::TWO_UP,
        Layout::Peek => icons::WINDOW,
    }
}

fn layout_name(l: Layout) -> &'static str {
    match l {
        Layout::Auto => "auto",
        Layout::Ultrawide => "ultrawide",
        Layout::Rails => "rails",
        Layout::Peek => "peek",
    }
}

pub(crate) fn color(c: Rgb) -> Color {
    Color::from_rgb8(c.0, c.1, c.2)
}
