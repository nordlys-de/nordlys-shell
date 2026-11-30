//! Workspace Overview (`Super+W`): a frosted grid of every workspace's
//! stage and shelf windows. Click a window to bring it on stage, or click
//! a workspace header to switch to it.

use crate::apps;
use crate::bar::{INTER, INTER_SEMIBOLD, MONO};
use crate::sources::{Compositor, ShelfWindow};
use crate::ui::{self, Rail};
use iced::alignment::Horizontal;
use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Length, Subscription, Task, event,
};
use iced_layershell::to_layer_message;
use nordlys_config::{Config, Palette};
use std::collections::BTreeMap;

pub struct Overview {
    palette: Palette,
    workspaces: Vec<(u32, bool, Vec<OverviewWin>)>,
    preview: bool,
}

#[derive(Debug, Clone)]
pub struct OverviewWin {
    id: String,
    app: String,
    title: String,
    on_stage: bool,
}

#[to_layer_message]
#[derive(Debug, Clone)]
pub enum Message {
    PickWindow(String),
    PickWorkspace(u32),
    Close,
    Event(Event),
}

impl Overview {
    pub fn new(config: &Config, preview: bool) -> Self {
        Self {
            palette: config.palette(),
            workspaces: load_workspaces(),
            preview,
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::PickWindow(id) => {
                Compositor::detect().bring(&ShelfWindow {
                    id,
                    app: String::new(),
                    title: String::new(),
                    preview: None,
                });
                return iced::exit();
            }
            Message::PickWorkspace(n) => {
                Compositor::detect().switch_to(&crate::sources::Workspace {
                    id: i64::from(n),
                    name: n.to_string(),
                    active: true,
                    windows: 0,
                });
                return iced::exit();
            }
            Message::Close => return iced::exit(),
            Message::Event(Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })) => return iced::exit(),
            _ => {}
        }
        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        event::listen().map(Message::Event)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let r = Rail::of(&self.palette);
        let mut grid = column![].spacing(16);
        let mut current_row = row![].spacing(16);
        for (idx, (ws, active, wins)) in self.workspaces.iter().enumerate() {
            let header = button(
                row![
                    text(format!("Workspace {ws}"))
                        .font(INTER_SEMIBOLD)
                        .size(13)
                        .color(if *active { r.accent } else { r.text }),
                    Space::new().width(Length::Fill),
                    text(format!("{} windows", wins.len()))
                        .font(MONO)
                        .size(11)
                        .color(r.muted),
                ]
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([6, 8])
            .on_press(Message::PickWorkspace(*ws))
            .style(move |_, _| button::Style {
                background: Some(Background::Color(Color::TRANSPARENT)),
                text_color: r.text,
                ..button::Style::default()
            });

            let mut items = column![header].spacing(6);
            for w in wins {
                let id = w.id.clone();
                let label = if w.on_stage {
                    format!("● {}", w.app)
                } else {
                    format!("  {}", w.app)
                };
                let art = apps::icon_for(&w.app);
                let icon_el: Element<'_, Message> = match art {
                    Some(path) => ui::app_art(&path, 18.0),
                    None => Space::new().width(18).height(18).into(),
                };
                items = items.push(
                    button(
                        row![
                            icon_el,
                            column![
                                text(label).font(INTER_SEMIBOLD).size(12).color(r.text),
                                text(w.title.clone()).font(INTER).size(11).color(r.muted),
                            ]
                            .spacing(1),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding([6, 8])
                    .on_press(Message::PickWindow(id))
                    .style(move |_, status| button::Style {
                        background: Some(Background::Color(match status {
                            button::Status::Hovered => Color {
                                a: 0.25,
                                ..r.accent
                            },
                            _ => Color { a: 0.12, ..r.muted },
                        })),
                        border: Border {
                            radius: r.corner(8.0).into(),
                            ..Border::default()
                        },
                        text_color: r.text,
                        ..button::Style::default()
                    }),
                );
            }

            let card = container(items)
                .width(260)
                .padding(12)
                .style(move |_| container::Style {
                    background: Some(Background::Color(r.badge)),
                    border: Border {
                        radius: r.corner(12.0).into(),
                        width: if *active { 1.5 } else { 1.0 },
                        color: if *active { r.accent } else { r.chip_border },
                    },
                    ..container::Style::default()
                });
            current_row = current_row.push(card);
            if idx % 3 == 2 {
                grid = grid.push(current_row);
                current_row = row![].spacing(16);
            }
        }
        if !self.workspaces.is_empty() && !self.workspaces.len().is_multiple_of(3) {
            grid = grid.push(current_row);
        }

        let body = container(
            column![
                row![
                    text("Workspace Overview")
                        .font(INTER_SEMIBOLD)
                        .size(16)
                        .color(r.text),
                    Space::new().width(Length::Fill),
                    ui::kbd("Esc", r),
                ]
                .align_y(Alignment::Center),
                scrollable(grid).height(Length::Shrink),
            ]
            .spacing(16),
        )
        .max_width(880)
        .max_height(600)
        .padding(20)
        .style(r.panel_style());

        let backdrop = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .padding([60, 24]);

        if self.preview {
            let bg = ui::wallpaper(&self.palette);
            return container(backdrop)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(bg),
                    ..container::Style::default()
                })
                .into();
        }
        backdrop.into()
    }

    pub fn style(&self, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: Color::WHITE,
        }
    }
}

fn load_workspaces() -> Vec<(u32, bool, Vec<OverviewWin>)> {
    let mut map: BTreeMap<u32, (bool, Vec<OverviewWin>)> = BTreeMap::new();
    for w in Compositor::detect().all_windows() {
        let entry = map
            .entry(w.workspace)
            .or_insert((w.active_workspace, Vec::new()));
        if w.active_workspace {
            entry.0 = true;
        }
        entry.1.push(OverviewWin {
            id: w.id,
            app: w.app,
            title: w.title,
            on_stage: w.on_stage,
        });
    }
    map.into_iter().map(|(n, (a, w))| (n, a, w)).collect()
}
