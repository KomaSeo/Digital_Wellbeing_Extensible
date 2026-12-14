//! Responsibility: Show a relayed install's or uninstall's questions in a window of their own
//! (`system_care::relay`): a copy of the program's window, with the user's answer sent to the
//! service.
//!
//! The owner: "대신 눌러주기는 새창을 띄우자". The window comes up by itself, whichever tab is
//! open, while a relayed run is going on, and stays on top so the question is not missed.
//! Closing it hides it until the next question; "창 다시 열기" on the Settings tab
//! ([`ask_to_reopen`]) brings it back.

use agent_api::user_api::call_value;
use chrono::{DateTime, Local, Utc};
use eframe::egui;
use serde_json::json;
use std::time::{Duration, Instant};
use system_care::relay::{RelayAnswer, RelayItem, RelayPhase, RelayState};

/// How often the relay is looked at while one goes on, and otherwise.
const ACTIVE_REFRESH: Duration = Duration::from_secs(1);
const IDLE_REFRESH: Duration = Duration::from_secs(3);
/// The egui memory key the Settings tab sets to bring the window back.
const REOPEN_KEY: &str = "relay_window_reopen";

/// Responsibility: Hold the relay as last read, the answer being made, and whether the user
/// closed the window on this question.
pub struct RelayWindow {
    session: u32,
    state: Option<RelayState>,
    fetched_at: Option<Instant>,
    /// The answer being made, for its request id and question number.
    draft: Option<RelayAnswer>,
    /// What the last answer did.
    message: String,
    /// The question (request id, number; 0 while not asking) the window was closed on.
    closed_on: Option<(String, u64)>,
}

/// Ask the window to come back (from the Settings tab).
pub fn ask_to_reopen(context: &egui::Context) {
    context.data_mut(|data| data.insert_temp(egui::Id::new(REOPEN_KEY), true));
}

fn local(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local).format("%H:%M").to_string()
}

impl RelayWindow {
    pub fn new(session: u32) -> Self {
        RelayWindow {
            session,
            state: None,
            fetched_at: None,
            draft: None,
            message: String::new(),
            closed_on: None,
        }
    }

    /// Read the relay when due, and show the window while one goes on.
    pub fn show(&mut self, context: &egui::Context) {
        let refresh = if self.state.is_some() {
            ACTIVE_REFRESH
        } else {
            IDLE_REFRESH
        };
        if self
            .fetched_at
            .is_none_or(|fetched_at| fetched_at.elapsed() >= refresh)
        {
            self.fetched_at = Some(Instant::now());
            // An error (the agent restarting) keeps what was shown.
            if let Ok(reply) = call_value(self.session, "relay_status", json!({})) {
                self.state = serde_json::from_value(reply).ok().flatten();
            }
        }
        context.request_repaint_after(refresh);
        let Some(state) = self.state.clone() else {
            self.draft = None;
            self.closed_on = None;
            return;
        };
        let question = (
            state.request_id.clone(),
            match &state.phase {
                RelayPhase::Asking { number, .. } => *number,
                _ => 0,
            },
        );
        if context.data_mut(|data| {
            data.remove_temp::<bool>(egui::Id::new(REOPEN_KEY))
                .unwrap_or(false)
        }) {
            self.closed_on = None;
        }
        if self.closed_on.as_ref() == Some(&question) {
            return;
        }
        let mut closed = false;
        context.show_viewport_immediate(
            egui::ViewportId::from_hash_of("relay_window"),
            egui::ViewportBuilder::default()
                .with_title("대신 눌러 주기")
                .with_inner_size([640.0, 560.0])
                .with_window_level(egui::WindowLevel::AlwaysOnTop),
            |viewport, class| {
                if class == egui::ViewportClass::Embedded {
                    // A system without separate windows: a window inside the app.
                    egui::Window::new("대신 눌러 주기").show(viewport, |ui| {
                        self.contents(ui, &state);
                    });
                    return;
                }
                egui::CentralPanel::default().show(viewport, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| self.contents(ui, &state));
                });
                if viewport.input(|input| input.viewport().close_requested()) {
                    closed = true;
                }
            },
        );
        if closed {
            self.closed_on = Some(question);
        }
    }

    /// The window's inside: what runs, then the question (or what the program is doing).
    fn contents(&mut self, ui: &mut egui::Ui, relay: &RelayState) {
        ui.heading(relay.action.describe());
        ui.small(
            "서비스가 이 프로그램을 보이지 않는 화면에서 실행하고 있습니다. 프로그램이 무언가를 \
             물으면 그 창의 글자와 단추를 여기에 옮겨 보여 드리고, 고른 단추는 서비스가 대신 \
             누릅니다. 이 창을 닫으면 다음 질문 때 다시 뜹니다.",
        );
        ui.separator();
        let (number, screen, answer_by) = match &relay.phase {
            RelayPhase::Starting => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("프로그램을 띄우는 중입니다.");
                });
                return;
            }
            RelayPhase::Working => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("프로그램이 일하는 중입니다. 무언가를 물으면 여기에 나옵니다.");
                });
                if !relay.answered.is_empty() {
                    ui.small(format!("답한 창: {}", relay.answered.join(", ")));
                }
                return;
            }
            RelayPhase::Asking {
                number,
                screen,
                answer_by,
            } => (*number, screen, *answer_by),
        };
        // A new question starts from what the window shows.
        if self
            .draft
            .as_ref()
            .is_none_or(|draft| draft.request_id != relay.request_id || draft.number != number)
        {
            self.draft = Some(RelayAnswer {
                request_id: relay.request_id.clone(),
                number,
                ..RelayAnswer::default()
            });
            self.message.clear();
        }
        let Some(draft) = &mut self.draft else {
            return;
        };
        ui.strong(format!("창 {number}: {}", screen.title));
        ui.small(format!(
            "{}까지 답하지 않으면 취소합니다. 단추를 누르면 서비스가 그 창의 같은 단추를 누릅니다.",
            local(answer_by)
        ));
        ui.add_space(6.0);
        let pressed = items_ui(ui, &screen.items, screen.path_prompt, draft);
        if let Some(button) = pressed {
            // Only what the user changed goes along.
            let mut answer = draft.clone();
            answer.button = button;
            answer.fields.retain(|field, value| {
                matches!(screen.items.get(*field),
                    Some(RelayItem::Field { text, .. }) if text != value)
            });
            answer.checks.retain(|check, value| {
                matches!(screen.items.get(*check),
                    Some(RelayItem::Check { checked, .. }) if checked != value)
            });
            self.message = match call_value(
                self.session,
                "relay_answer",
                serde_json::to_value(&answer).unwrap_or_default(),
            ) {
                Ok(_) => format!(
                    "\"{}\"을(를) 눌렀습니다. 다음 창을 기다립니다.",
                    screen
                        .button_text(button)
                        .unwrap_or_default()
                        .replace('&', "")
                ),
                Err(error) => error,
            };
            // Look again soon: the next window may already be there.
            self.fetched_at = None;
        }
        if !self.message.is_empty() {
            ui.add_space(4.0);
            ui.small(&self.message);
        }
    }
}

/// The parts of the copied window, top to bottom, with the user's changes kept in `draft`:
/// the index of the button pressed, if one was.
fn items_ui(
    ui: &mut egui::Ui,
    items: &[RelayItem],
    path_prompt: bool,
    draft: &mut RelayAnswer,
) -> Option<usize> {
    let mut pressed = None;
    let mut index = 0;
    while index < items.len() {
        match &items[index] {
            RelayItem::Text { text } => {
                ui.label(text);
            }
            RelayItem::LongText { text } => {
                egui::ScrollArea::vertical()
                    .id_salt(("relay_long_text", index))
                    .max_height(200.0)
                    .show(ui, |ui| {
                        ui.small(text);
                    });
            }
            RelayItem::Field {
                text,
                password,
                enabled,
            } => {
                let value = draft.fields.entry(index).or_insert_with(|| text.clone());
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        *enabled,
                        egui::TextEdit::singleline(value)
                            .password(*password)
                            .desired_width(360.0),
                    );
                    if path_prompt && crate::path_picker::AVAILABLE {
                        if ui.button("파일 고르기…").clicked() {
                            if let Some(path) = crate::path_picker::pick(false) {
                                *value = path;
                            }
                        }
                        if ui.button("폴더 고르기…").clicked() {
                            if let Some(path) = crate::path_picker::pick(true) {
                                *value = path;
                            }
                        }
                    }
                });
            }
            RelayItem::Check {
                text,
                checked,
                enabled,
            } => {
                let value = draft.checks.entry(index).or_insert(*checked);
                ui.add_enabled(*enabled, egui::Checkbox::new(value, text));
            }
            RelayItem::Radio {
                text,
                checked,
                enabled,
            } => {
                let chosen = match draft.radio {
                    Some(radio) => radio == index,
                    None => *checked,
                };
                if ui
                    .add_enabled(*enabled, egui::RadioButton::new(chosen, text))
                    .clicked()
                {
                    draft.radio = Some(index);
                }
            }
            RelayItem::Choice {
                options,
                selected,
                enabled,
            } => {
                let mut choice = draft
                    .choices
                    .get(&index)
                    .copied()
                    .or(*selected)
                    .unwrap_or(0);
                ui.add_enabled_ui(*enabled, |ui| {
                    egui::ComboBox::from_id_salt(("relay_choice", index))
                        .selected_text(options.get(choice).cloned().unwrap_or_default())
                        .show_ui(ui, |ui| {
                            for (position, option) in options.iter().enumerate() {
                                ui.selectable_value(&mut choice, position, option);
                            }
                        });
                });
                if Some(choice) != *selected {
                    draft.choices.insert(index, choice);
                }
            }
            RelayItem::Button { .. } => {
                // Buttons side by side, as a window has them.
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    while let Some(RelayItem::Button {
                        text,
                        enabled,
                        blocked,
                    }) = items.get(index)
                    {
                        let button = ui.add_enabled(
                            *enabled && !*blocked,
                            egui::Button::new(text.replace('&', "")),
                        );
                        let button = if *blocked {
                            button.on_disabled_hover_text(
                                "다른 창(파일 고르기 등)을 여는 단추는 누를 수 없습니다. 관리자 \
                                 권한으로 다른 프로그램을 여는 길이 되기 때문입니다.",
                            )
                        } else {
                            button
                        };
                        if button.clicked() {
                            pressed = Some(index);
                        }
                        index += 1;
                    }
                });
                continue;
            }
        }
        index += 1;
    }
    pressed
}
