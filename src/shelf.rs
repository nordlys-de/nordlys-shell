//! The left shelf as a rail (76 px by default, `stage.shelf_width`): windows
//! waiting on this workspace, most recent first, with slot numbers. Hover one
//! for its name and title; click to bring it on stage.
//!
//! On nordlys-comp the flyout shows a live picture of the window: the
//! compositor keeps drawing shelved windows small (at `stage.shelf_fps`)
//! into files beside its socket, and the flyout re-reads the hovered one's
//! a few times a second while it's open. Elsewhere it's name and title.

use crate::apps;
use crate::bar::{INTER, INTER_SEMIBOLD, color};
use crate::events;
use crate::icons::{self, icon};
use crate::sources::{Compositor, ShelfWindow};
use crate::system;
use crate::ui::{self, Rail};
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{Space, button, column, container, image, mouse_area, row, stack, text};
use iced::{Alignment, Background, Border, Color, ContentFit, Element, Length, Subscription, Task};
use iced_layershell::to_layer_message;
use nordlys_config::{BarConfig, Config, Gaps, Palette};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// The widest a slot's tile gets; narrower rails shrink it to fit.
const TILE: f32 = 56.0;
/// Space between the rail and the hover preview.
const FLYOUT_GAP: f32 = 12.0;
const GAP: f32 = 10.0;
const FLYOUT: f32 = 300.0;
const MAX_SLOTS: usize = 8;

/// Where the rail sits, as layer margins (top, right, bottom, left) and the
/// exclusive zone it asks for. It starts `bar.gap` below the top bar and is
/// indented `gaps.shelf` from the screen's left edge. `zone` is the rail's
/// own width, from `stage.shelf_width`.
///
/// The compositor adds the margin to the exclusive zone, so the zone is the
/// rail's own width: adding the indent here would reserve it twice.
pub fn placement(bar: &BarConfig, gaps: &Gaps, zone: u32) -> ((i32, i32, i32, i32), i32) {
    placement_for(bar, gaps, nordlys_config::ShelfEdge::Left, zone)
}

pub fn placement_for(
    bar: &BarConfig,
    gaps: &Gaps,
    edge: nordlys_config::ShelfEdge,
    zone: u32,
) -> ((i32, i32, i32, i32), i32) {
    let (below, side) = (bar.gap as i32, gaps.shelf as i32);
    let margin = match edge {
        nordlys_config::ShelfEdge::Left => (below, 0, 0, side),
        nordlys_config::ShelfEdge::Right => (below, side, 0, 0),
        nordlys_config::ShelfEdge::Bottom => (0, 0, side, 0),
    };
    (margin, zone as i32)
}

pub struct Shelf {
    palette: Palette,
    bar: BarConfig,
    gaps: Gaps,
    /// Width of the rail in pixels, from `stage.shelf_width`.
    width: f32,
    compositor: Compositor,
    windows: Vec<ShelfWindow>,
    hover: Option<usize>,
    preview: bool,
    reads: system::Reads,
    /// The screen this shelf is on, when it was given one.
    screen: Option<String>,
    /// The hovered window's picture: its id, the file's age, the pixels.
    picture: Option<(String, SystemTime, image::Handle)>,
    /// Peek mode: collapse to an 8 px edge strip until hovered.
    peek: bool,
    rail_hovered: bool,
    /// Unread notification counts by lowercase app name.
    unread: std::collections::HashMap<String, usize>,
    /// Pinned app ids from `stage.pinned`.
    pinned: Vec<String>,
    edge: nordlys_config::ShelfEdge,
}

/// What reading a preview file found.
#[derive(Debug, Clone)]
pub enum Picture {
    New(SystemTime, image::Handle),
    Unchanged,
    Missing,
}

#[to_layer_message]
#[derive(Debug, Clone)]
pub enum Message {
    /// The compositor reported a change (or the slow fallback timer fired).
    Changed,
    Windows(Option<(Vec<ShelfWindow>, std::collections::HashMap<String, usize>)>),
    /// nordlys.toml was saved.
    Config(Config),
    RailEnter,
    RailLeave,
    Hover(usize),
    Unhover,
    Pick(usize),
    Close(usize),
    LaunchPinned(String),
    /// Time to re-read the hovered window's picture.
    Look,
    Picture(String, Picture),
}

impl Shelf {
    pub fn new(config: &Config, preview: bool, screen: Option<String>) -> Self {
        let compositor = Compositor::detect();
        let windows = compositor.shelf(screen.as_deref());
        Self {
            palette: config.palette(),
            bar: config.bar.clone(),
            gaps: config.gaps.clone(),
            width: f32::from(config.stage.shelf_width),
            compositor,
            // The preview window opens with slot 1's flyout showing.
            hover: (preview && !windows.is_empty()).then_some(0),
            windows,
            preview,
            reads: system::Reads::default(),
            screen,
            picture: None,
            peek: config.stage.layout == nordlys_config::Layout::Peek,
            rail_hovered: false,
            unread: std::collections::HashMap::new(),
            pinned: config.stage.pinned.clone(),
            edge: config.stage.shelf_edge,
        }
    }

    /// Read the hovered window's picture, unless the file hasn't changed.
    fn look(&self) -> Task<Message> {
        let Some(w) = self.hover.and_then(|i| self.windows.get(i)) else {
            return Task::none();
        };
        let Some(path) = w.preview.clone() else {
            return Task::none();
        };
        let seen = self
            .picture
            .as_ref()
            .filter(|(id, ..)| *id == w.id)
            .map(|(_, t, _)| *t);
        let id = w.id.clone();
        Task::perform(
            system::background(move || read_picture(&path, seen)),
            move |p| Message::Picture(id.clone(), p.unwrap_or(Picture::Missing)),
        )
    }

    fn refresh(&mut self) -> Task<Message> {
        if !self.reads.start() {
            return Task::none();
        }
        let (c, screen) = (self.compositor.clone(), self.screen.clone());
        Task::perform(
            system::background(move || {
                let wins = c.shelf(screen.as_deref());
                let mut counts = std::collections::HashMap::new();
                if let Some(notices) = system::notices() {
                    for n in notices.recent {
                        *counts.entry(n.app.to_lowercase()).or_insert(0) += 1;
                    }
                }
                (wins, counts)
            }),
            Message::Windows,
        )
    }

    /// The rail's own width, the space it reserves at the screen edge.
    fn zone(&self) -> u32 {
        if self.peek {
            0
        } else {
            self.width.round().max(1.0) as u32
        }
    }

    /// A slot's tile fits the rail; a narrow rail shrinks it.
    fn tile(&self) -> f32 {
        (self.width - 20.0).clamp(24.0, TILE)
    }

    /// The layer surface widens while a flyout is open, and shrinks back after.
    fn resize(&self) -> Task<Message> {
        if self.preview {
            return Task::none();
        }
        let main_dim = if self.peek && !self.rail_hovered && self.hover.is_none() {
            8
        } else {
            self.width.round().max(1.0) as u32
        };
        let size = match self.edge {
            nordlys_config::ShelfEdge::Bottom => {
                let h = if self.hover.is_some() {
                    main_dim + FLYOUT_GAP as u32 + 160
                } else {
                    main_dim
                };
                (0, h)
            }
            nordlys_config::ShelfEdge::Left | nordlys_config::ShelfEdge::Right => {
                let w = if self.hover.is_some() {
                    main_dim + FLYOUT_GAP as u32 + FLYOUT as u32
                } else {
                    main_dim
                };
                (w, 0)
            }
        };
        Task::done(Message::SizeChange(size))
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Changed => return self.refresh(),
            Message::Config(c) => {
                self.palette = c.palette();
                self.bar = c.bar.clone();
                self.gaps = c.gaps.clone();
                self.width = f32::from(c.stage.shelf_width);
                self.peek = c.stage.layout == nordlys_config::Layout::Peek;
                self.pinned = c.stage.pinned.clone();
                self.edge = c.stage.shelf_edge;
                if !self.preview {
                    use iced_layershell::reexport::Anchor;
                    let anchor = match self.edge {
                        nordlys_config::ShelfEdge::Left => {
                            Anchor::Left | Anchor::Top | Anchor::Bottom
                        }
                        nordlys_config::ShelfEdge::Right => {
                            Anchor::Right | Anchor::Top | Anchor::Bottom
                        }
                        nordlys_config::ShelfEdge::Bottom => {
                            Anchor::Bottom | Anchor::Left | Anchor::Right
                        }
                    };
                    let (margin, exclusive) =
                        placement_for(&self.bar, &self.gaps, self.edge, self.zone());
                    return Task::batch([
                        Task::done(Message::AnchorChange(anchor)),
                        Task::done(Message::MarginChange(margin)),
                        Task::done(Message::ExclusiveZoneChange(exclusive)),
                        self.resize(),
                    ]);
                }
            }
            Message::RailEnter => {
                if !self.rail_hovered {
                    self.rail_hovered = true;
                    return self.resize();
                }
            }
            Message::RailLeave => {
                if self.rail_hovered {
                    self.rail_hovered = false;
                    self.hover = None;
                    return self.resize();
                }
            }
            Message::Windows(data) => {
                let again = self.reads.done();
                if let Some((w, counts)) = data {
                    self.windows = w;
                    self.unread = counts;
                }
                let mut tasks = vec![];
                if self.hover.is_some_and(|i| i >= self.windows.len()) {
                    self.hover = None;
                    tasks.push(self.resize());
                }
                if again {
                    tasks.push(self.refresh());
                }
                return Task::batch(tasks);
            }
            Message::Hover(i) => {
                let was = self.hover.is_some();
                self.hover = Some(i);
                let look = self.look();
                if !was {
                    return Task::batch([self.resize(), look]);
                }
                return look;
            }
            Message::Look => return self.look(),
            Message::Picture(id, p) => match p {
                Picture::New(t, h) => self.picture = Some((id, t, h)),
                Picture::Missing => {
                    if self.picture.as_ref().is_some_and(|(seen, ..)| *seen == id) {
                        self.picture = None;
                    }
                }
                Picture::Unchanged => {}
            },
            Message::Unhover => {
                self.hover = None;
                return self.resize();
            }
            Message::Close(i) => {
                if let Some(w) = self.windows.get(i) {
                    self.compositor.close(&w.id);
                }
                // The window takes a moment to go; drop its tile now.
                if i < self.windows.len() {
                    self.windows.remove(i);
                }
                self.hover = None;
                return self.resize();
            }
            Message::Pick(i) => {
                if let Some(w) = self.windows.get(i) {
                    self.compositor.bring(w);
                }
                self.hover = None;
                return Task::batch([self.resize(), self.refresh()]);
            }
            Message::LaunchPinned(id) => {
                let wanted = id.to_lowercase();
                std::thread::spawn(move || {
                    let installed = apps::installed();
                    if let Some(app) = installed
                        .iter()
                        .find(|a| a.short_id() == wanted || a.name.to_lowercase() == wanted)
                    {
                        let _ = app.launch();
                    } else {
                        let _ = apps::spawn_shell(&id);
                    }
                });
            }
            _ => {}
        }
        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            events::changes(&self.compositor).map(|_| Message::Changed),
            events::config_changes().map(Message::Config),
            // In case an event is ever missed.
            iced::time::every(Duration::from_secs(15)).map(|_| Message::Changed),
            if self.hover.is_some() && matches!(self.compositor, Compositor::Nordlys(_)) {
                iced::time::every(Duration::from_millis(250)).map(|_| Message::Look)
            } else {
                Subscription::none()
            },
        ])
    }

    pub fn view(&self) -> Element<'_, Message> {
        let r = Rail::of(&self.palette);
        if self.peek && !self.rail_hovered && self.hover.is_none() && !self.preview {
            let wrapped = match self.edge {
                nordlys_config::ShelfEdge::Bottom => container(
                    container(Space::new().width(Length::Fill).height(6))
                        .style(r.rail_style())
                        .width(Length::Fill),
                )
                .padding([0, 12])
                .width(Length::Fill)
                .height(8),
                _ => container(
                    container(Space::new().width(6).height(Length::Fill))
                        .style(r.rail_style())
                        .height(Length::Fill),
                )
                .padding([12, 0])
                .height(Length::Fill)
                .width(8),
            };
            return mouse_area(wrapped).on_enter(Message::RailEnter).into();
        }
        let tile = self.tile();
        let unpinned_open: Vec<&String> = self
            .pinned
            .iter()
            .filter(|p| {
                let low = p.to_lowercase();
                !self.windows.iter().any(|w| w.app.to_lowercase() == low)
            })
            .collect();
        let hovered_flyout = self.hover.and_then(|i| {
            let w = self.windows.get(i)?;
            let picture = self
                .picture
                .as_ref()
                .filter(|(id, ..)| *id == w.id)
                .map(|(.., h)| h.clone());
            Some(flyout(i, w, picture, r, tile))
        });

        let page: Element<'_, Message> = if self.edge == nordlys_config::ShelfEdge::Bottom {
            let mut tiles = row![ui::section_label("Shelf", r)]
                .spacing(GAP)
                .align_y(Alignment::Center);
            for (i, w) in self.windows.iter().take(MAX_SLOTS).enumerate() {
                let unread = self.unread.get(&w.app.to_lowercase()).copied().unwrap_or(0);
                tiles = tiles.push(slot(i, w, self.hover == Some(i), unread, r, tile));
            }
            if self.windows.is_empty() && unpinned_open.is_empty() {
                tiles = tiles.push(
                    container(Space::new().width(tile - 4.0).height(tile - 4.0)).style(move |_| {
                        container::Style {
                            border: Border {
                                radius: r.corner(14.0).into(),
                                width: 1.5,
                                color: r.chip_border,
                            },
                            ..container::Style::default()
                        }
                    }),
                );
            }
            if !unpinned_open.is_empty() {
                tiles = tiles.push(Space::new().width(Length::Fill));
                for id in unpinned_open {
                    tiles = tiles.push(pinned_slot(id, r, tile));
                }
            }
            let rail = container(tiles)
                .width(Length::Fill)
                .height(self.width)
                .padding([0, 12])
                .align_y(Vertical::Center)
                .style(r.rail_style());
            let mut col = column![].spacing(FLYOUT_GAP);
            if let Some(f) = hovered_flyout {
                col = col.push(f);
            }
            col = col.push(rail);
            container(col)
                .padding([0, 12])
                .align_y(Vertical::Bottom)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            let mut tiles = column![ui::section_label("Shelf", r)]
                .spacing(GAP)
                .align_x(Alignment::Center);
            for (i, w) in self.windows.iter().take(MAX_SLOTS).enumerate() {
                let unread = self.unread.get(&w.app.to_lowercase()).copied().unwrap_or(0);
                tiles = tiles.push(slot(i, w, self.hover == Some(i), unread, r, tile));
            }
            if self.windows.is_empty() && unpinned_open.is_empty() {
                tiles = tiles.push(
                    container(Space::new().width(tile - 4.0).height(tile - 4.0)).style(move |_| {
                        container::Style {
                            border: Border {
                                radius: r.corner(14.0).into(),
                                width: 1.5,
                                color: r.chip_border,
                            },
                            ..container::Style::default()
                        }
                    }),
                );
            }
            if !unpinned_open.is_empty() {
                tiles = tiles.push(Space::new().height(Length::Fill));
                for id in unpinned_open {
                    tiles = tiles.push(pinned_slot(id, r, tile));
                }
            }
            let rail = container(tiles)
                .width(self.width)
                .height(Length::Fill)
                .padding([12, 0])
                .align_x(Horizontal::Center)
                .style(r.rail_style());
            let layout = if self.edge == nordlys_config::ShelfEdge::Right {
                let mut r_row = row![].spacing(FLYOUT_GAP);
                if let Some(f) = hovered_flyout {
                    r_row = r_row.push(f);
                }
                r_row.push(rail)
            } else {
                let mut l_row = row![rail].spacing(FLYOUT_GAP);
                if let Some(f) = hovered_flyout {
                    l_row = l_row.push(f);
                }
                l_row
            };
            container(layout)
                .padding(iced::Padding {
                    left: 0.0,
                    top: 12.0,
                    bottom: 12.0,
                    right: 0.0,
                })
                .align_x(if self.edge == nordlys_config::ShelfEdge::Right {
                    Horizontal::Right
                } else {
                    Horizontal::Left
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };

        if self.preview {
            let bg = ui::wallpaper(&self.palette);
            return container(page)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(bg),
                    ..container::Style::default()
                })
                .into();
        }
        if self.peek && !self.preview {
            return mouse_area(page).on_exit(Message::RailLeave).into();
        }
        page.into()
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

fn slot(
    i: usize,
    w: &ShelfWindow,
    hovered: bool,
    unread: usize,
    r: Rail,
    tile: f32,
) -> Element<'static, Message> {
    let tint = ui::tint(&w.app);
    let art = apps::icon_for(&w.app);
    let initial = w
        .app
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let face: Element<'static, Message> = match &art {
        Some(path) => ui::app_art(path, tile * 0.8),
        None => text(initial)
            .font(INTER_SEMIBOLD)
            .size((tile * 0.36).max(12.0))
            .color(r.text)
            .into(),
    };
    let face_tile = container(face)
        .width(tile)
        .height(tile)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(if art.is_some() {
                Color::TRANSPARENT
            } else {
                Color { a: 0.24, ..tint }
            })),
            border: Border {
                radius: r.corner(14.0).into(),
                width: 1.5,
                color: if hovered { tint } else { Color::TRANSPARENT },
            },
            ..container::Style::default()
        });
    let badge = container(
        container(
            text((i + 1).to_string())
                .font(crate::bar::MONO)
                .size(10)
                .color(r.muted),
        )
        .width(18)
        .height(18)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(r.badge)),
            border: Border {
                radius: r.corner(9.0).into(),
                width: 1.0,
                color: r.chip_border,
            },
            ..container::Style::default()
        }),
    )
    .width(tile + 6.0)
    .height(tile + 6.0)
    .align_x(Horizontal::Right)
    .align_y(Vertical::Bottom);
    // The tile picks; the × on top closes. Hover is tracked around both, so
    // moving onto the × doesn't count as leaving.
    let pick = mouse_area(stack![container(face_tile).padding(3), badge])
        .on_press(Message::Pick(i))
        .interaction(iced::mouse::Interaction::Pointer);
    let mut layers = stack![pick];
    if unread > 0 {
        let count_text = if unread > 9 {
            "9+".to_owned()
        } else {
            unread.to_string()
        };
        layers = layers.push(
            container(
                container(
                    text(count_text)
                        .font(crate::bar::MONO)
                        .size(9)
                        .color(Color::WHITE),
                )
                .width(16)
                .height(16)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center)
                .style(move |_| container::Style {
                    background: Some(Background::Color(r.accent)),
                    border: Border {
                        radius: 8.0.into(),
                        ..Border::default()
                    },
                    ..container::Style::default()
                }),
            )
            .width(tile + 6.0)
            .align_x(Horizontal::Left),
        );
    }
    if hovered {
        layers = layers.push(
            container(close_badge(i, r))
                .width(tile + 6.0)
                .align_x(Horizontal::Right),
        );
    }
    mouse_area(layers)
        .on_enter(Message::Hover(i))
        .on_exit(Message::Unhover)
        .into()
}

fn pinned_slot(id: &str, r: Rail, tile: f32) -> Element<'static, Message> {
    let art = apps::icon_for(id);
    let initial = id
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let face: Element<'static, Message> = match &art {
        Some(path) => ui::app_art(path, tile * 0.72),
        None => text(initial)
            .font(INTER_SEMIBOLD)
            .size((tile * 0.34).max(12.0))
            .color(r.muted)
            .into(),
    };
    let box_tile = container(face)
        .width(tile)
        .height(tile)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.14, ..r.muted })),
            border: Border {
                radius: r.corner(14.0).into(),
                width: 1.0,
                color: r.chip_border,
            },
            ..container::Style::default()
        });
    mouse_area(container(box_tile).padding(3))
        .on_press(Message::LaunchPinned(id.to_owned()))
        .interaction(iced::mouse::Interaction::Pointer)
        .into()
}

fn close_badge(i: usize, r: Rail) -> Element<'static, Message> {
    button(
        container(icon(icons::CLOSE, 12))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
    )
    .width(20)
    .height(20)
    .padding(0)
    .on_press(Message::Close(i))
    .style(move |_, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => Color::from_rgb8(0xE0, 0x5A, 0x6D),
            _ => r.badge,
        })),
        text_color: r.text,
        border: Border {
            radius: r.corner(10.0).into(),
            width: 1.0,
            color: r.chip_border,
        },
        ..button::Style::default()
    })
    .into()
}

fn flyout(
    i: usize,
    w: &ShelfWindow,
    picture: Option<image::Handle>,
    r: Rail,
    tile: f32,
) -> Element<'static, Message> {
    // Line the flyout up with its tile: rail padding, header, then one tile pitch per slot.
    let top = 12.0 + 12.0 + GAP + i as f32 * (tile + 6.0 + GAP) - 4.0;
    let shot = picture.map(|h| {
        container(
            image(h)
                .width(Length::Fill)
                .height(Length::Shrink)
                .content_fit(ContentFit::Contain),
        )
        .width(Length::Fill)
        .max_height(FLYOUT * 0.75)
        .align_x(Horizontal::Center)
    });
    let card = container(
        column![
            row![
                container(Space::new().width(8).height(8)).style({
                    let t = ui::tint(&w.app);
                    move |_| container::Style {
                        background: Some(Background::Color(t)),
                        border: Border {
                            radius: r.corner(4.0).into(),
                            ..Border::default()
                        },
                        ..container::Style::default()
                    }
                }),
                text(w.app.clone())
                    .font(INTER_SEMIBOLD)
                    .size(13)
                    .color(r.text),
                Space::new().width(Length::Fill),
                ui::kbd(&format!("Super Alt {}", i + 1), r),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(w.title.clone()).font(INTER).size(12).color(r.muted),
            text("Click to bring it on stage")
                .font(INTER)
                .size(11)
                .color(r.dim),
        ]
        .push(shot)
        .spacing(8),
    )
    .width(FLYOUT)
    .padding([12, 14])
    .style(r.panel_style());
    column![Space::new().height(top.max(0.0)), card].into()
}

/// The picture at `path` as pixels, if it changed since `seen`.
fn read_picture(path: &PathBuf, seen: Option<SystemTime>) -> Picture {
    let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return Picture::Missing;
    };
    if seen == Some(modified) {
        return Picture::Unchanged;
    }
    match std::fs::read(path)
        .ok()
        .and_then(|b| nordlys_ipc::decode_preview(&b))
    {
        Some((w, h, px)) => Picture::New(modified, image::Handle::from_rgba(w, h, px)),
        None => Picture::Missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_read_once_until_the_file_changes() {
        let dir = std::env::temp_dir().join(format!("nordlys-shelf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("term.rgba");
        assert!(matches!(read_picture(&path, None), Picture::Missing));

        std::fs::write(&path, nordlys_ipc::encode_preview(2, 1, &[9; 8])).unwrap();
        let Picture::New(t, _) = read_picture(&path, None) else {
            panic!("a fresh picture should be read");
        };
        assert!(matches!(read_picture(&path, Some(t)), Picture::Unchanged));

        std::fs::write(&path, b"junk").unwrap();
        assert!(matches!(read_picture(&path, None), Picture::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_indent_is_reserved_once() {
        let gaps = Gaps {
            shelf: 40,
            ..Gaps::default()
        };
        let ((_, _, _, left), zone) = placement(&BarConfig::default(), &gaps, 76);
        // What windows are kept clear of: the zone plus the margin.
        assert_eq!(zone, 76);
        assert_eq!(zone + left, 76 + 40);
    }
}
