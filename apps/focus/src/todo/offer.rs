//! Responsibility: Draw what "할 일 받기" offers and what the user can say about it before
//! starting (the owner: "이미 처리했어요, 일이 변경되었어요, 다른 일 받기는 일을 하러 들어가서가
//! 아니라 일을 추천해줄 때 유저가 할 수 있는 일"), and the way back to it after starting.

use super::{current_time, deadline_text, minutes_text, outline_list, task_planner_label};
use crate::{FocusApp, Tab, GREEN, RED};
use agent_api::user_api::Status;
use chrono::{DateTime, Duration, Utc};
use eframe::egui;
use serde_json::json;
use std::sync::atomic::Ordering;
use task_planner::choice::Choice;
use task_planner::outline::Outline;
use task_planner::{ChangeKind, ChangeRecord, PlannerStatus};

/// The fewest characters of a reason that is asked for (the planner refuses shorter ones).
const MIN_REASON_CHARS: usize = 4;
/// How long the answer to a request stays on the screens without a task.
const ANSWER_MINUTES: i64 = 10;

/// Responsibility: Hold what the user writes about the offer, until it is taken.
pub(super) struct OfferForm {
    /// [`ChangeKind::AlreadyDone`], [`ChangeKind::Changed`] (about `todo_id`) or
    /// [`ChangeKind::Repick`], or [`ChangeKind::SwitchTodo`] ("이 일을 하고 싶어요"), whose
    /// to-do is picked in the form (empty until then).
    request: ChangeKind,
    todo_id: Option<String>,
    reason: String,
    /// It is the start screen's ("직접 고르기"), not one the user opened under an offer.
    on_start_screen: bool,
    /// When it was sent, until its answer (or error) has come.
    sent_at: Option<DateTime<Utc>>,
}

impl OfferForm {
    fn new(request: ChangeKind, todo_id: Option<&str>) -> Self {
        Self {
            request,
            todo_id: todo_id.map(str::to_string),
            reason: String::new(),
            on_start_screen: false,
            sent_at: None,
        }
    }

    fn is_about(&self, request: &ChangeKind, todo_id: Option<&str>) -> bool {
        // The kind alone: the to-do of a wish changes in the form.
        std::mem::discriminant(&self.request) == std::mem::discriminant(request)
            && self.todo_id.as_deref() == todo_id
    }
}

/// Said about the offer, not about a running task.
fn about_offer(request: &ChangeKind) -> bool {
    matches!(
        request,
        ChangeKind::AlreadyDone
            | ChangeKind::Changed
            | ChangeKind::Repick
            | ChangeKind::SwitchTodo { .. }
    )
}

/// Responsibility: Hold a to-do the user can name themselves.
pub(super) struct Wishable<'a> {
    id: &'a str,
    name: String,
    /// It starts without the AI ("언제나 허용"), for this many minutes.
    always_allowed: bool,
    minutes: u32,
}

/// The to-dos the user can name themselves: the ones that can start now and are not offered
/// already, the always allowed ones first.
fn wishable<'a>(planner: &'a PlannerStatus, choice: Option<&Choice>) -> Vec<Wishable<'a>> {
    let outline = Outline::new(&planner.open_todos);
    let mut wishable: Vec<Wishable> = outline
        .rows()
        .iter()
        .map(|row| row.todo)
        .filter(|todo| !todo.group && outline.is_ready(&todo.id))
        .filter(|todo| {
            choice.is_none_or(|choice| {
                choice
                    .candidates
                    .iter()
                    .all(|candidate| candidate.todo_id != todo.id)
            })
        })
        .map(|todo| {
            let path = outline.path_text(&todo.id);
            let mut name = if path.is_empty() {
                todo.title.clone()
            } else {
                format!("{path} › {}", todo.title)
            };
            let always_allowed = planner.always_allowed.contains(&todo.id);
            if always_allowed {
                name.push_str(" (언제나 허용)");
            }
            Wishable {
                id: &todo.id,
                name,
                always_allowed,
                minutes: task_planner::minutes_without_the_ai(todo),
            }
        })
        .collect();
    wishable.sort_by_key(|todo| !todo.always_allowed);
    wishable
}

impl FocusApp {
    /// "직접 고르기" on the start screen: the user names the to-do from the beginning (the
    /// owner: "일하기 처음 시작할 때부터 AI에게 추천받는 것과 내가 할 일 고르는 걸 하게
    /// 해줄래? … 내가 할 일을 모를 때 추천받는 거니까"). The form is always open.
    pub(super) fn own_choice_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        self.close_answered_offer_form(idle);
        let wishable = wishable(planner, None);
        if wishable.is_empty() {
            ui.label("지금 시작할 수 있는 할 일이 없습니다. 할 일 탭에서 할 일을 추가하세요.");
            return;
        }
        let wish = ChangeKind::SwitchTodo {
            todo_id: String::new(),
        };
        if !self
            .todo_ui
            .offer_form
            .as_ref()
            .is_some_and(|form| form.on_start_screen)
        {
            self.todo_ui.offer_form = Some(OfferForm {
                on_start_screen: true,
                ..OfferForm::new(wish, None)
            });
        }
        self.offer_form_ui(ui, idle, None, &wishable, false);
    }

    /// Was a to-do of the user's own sent, and is its answer still to come?
    pub(super) fn own_choice_sent(&self) -> bool {
        self.todo_ui
            .offer_form
            .as_ref()
            .is_some_and(|form| form.sent_at.is_some())
    }

    /// What "할 일 받기" offers: a card for each candidate, also when there is only one (the
    /// owner: "해야할 일이 하나일 때도 고르는 창이 나오도록 통일하고"), with the AI's reason. No
    /// time runs until one is started.
    pub(super) fn choice_ui(
        &mut self,
        ui: &mut egui::Ui,
        status: &Status,
        planner: &PlannerStatus,
        choice: &Choice,
    ) {
        let idle = !self.pending.load(Ordering::SeqCst);
        self.close_answered_offer_form(idle);
        // The start screen's form does not lie open under the offer.
        self.todo_ui.offer_form.take_if(|form| form.on_start_screen);
        let single = choice.candidates.len() == 1 && !choice.narrowed;
        ui.heading(if choice.candidates.len() == 1 {
            "지금은 이 일을 하세요"
        } else {
            "지금은 이 중 하나를 골라 하세요"
        });
        // The answer to the last thing said about the offer; a rejection stays by its form.
        if self.todo_ui.offer_form.is_none() {
            if let Some(decision) = self
                .fresh_decision()
                .filter(|decision| about_offer(&decision.request))
            {
                self.decision_ui(ui, &decision);
            }
        }
        if single {
            crate::style::notice(
                ui,
                crate::style::Tone::Warning,
                format!("하나만 추천하는 이유: {}", choice.why),
            );
        } else {
            ui.label(format!("AI의 말: {}", choice.why));
        }
        let outline = Outline::new(&planner.open_todos);
        let mut picked = None;
        for candidate in &choice.candidates {
            let Some(todo) = planner
                .open_todos
                .iter()
                .find(|todo| todo.id == candidate.todo_id)
            else {
                continue;
            };
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                let path = outline.path_text(&todo.id);
                if !path.is_empty() {
                    ui.colored_label(outline_list::BLUE, path);
                }
                ui.strong(&todo.title);
                ui.label(&candidate.task);
                if !single {
                    ui.small(&candidate.why);
                }
                let left = match current_time(planner, todo).remaining {
                    Some(remaining) => minutes_text(remaining),
                    None => "없음".into(),
                };
                ui.small(format!(
                    "마감 {} · 중요도 {} · 남은 예상 {left}",
                    deadline_text(todo).unwrap_or_else(|| "없음".into()),
                    todo.priority,
                ));
                ui.horizontal_wrapped(|ui| {
                    let label = format!("이걸로 하기 ({})", minutes_text(candidate.minutes.into()));
                    if ui
                        .add_enabled(idle, crate::style::primary(label, idle))
                        .clicked()
                    {
                        picked = Some(json!({ "todo_id": candidate.todo_id }));
                    }
                    self.offer_button(
                        ui,
                        idle,
                        "이미 처리했어요",
                        ChangeKind::AlreadyDone,
                        Some(&candidate.todo_id),
                    );
                    if self.todo_ui.without_review {
                        // Outside strict mode a changed to-do is simply edited in the form.
                        if ui
                            .add_enabled(idle, egui::Button::new("일이 변경되었어요"))
                            .on_hover_text(
                                "할 일 탭에서 이 할 일을 고치는 양식을 엽니다. 고친 뒤 \"다른 일 \
                                 받기\"를 보내면, AI가 바뀐 목록에서 다시 고릅니다.",
                            )
                            .clicked()
                        {
                            self.open_edit_form(todo);
                            self.tab = Tab::Todo;
                        }
                    } else {
                        self.offer_button(
                            ui,
                            idle,
                            "일이 변경되었어요",
                            ChangeKind::Changed,
                            Some(&candidate.todo_id),
                        );
                    }
                });
                self.offer_form_ui(ui, idle, Some(&candidate.todo_id), &[], true);
            });
        }
        let others = wishable(planner, Some(choice));
        ui.horizontal_wrapped(|ui| {
            self.offer_button(ui, idle, "다른 일 받기", ChangeKind::Repick, None);
            if !others.is_empty() {
                let wish = ChangeKind::SwitchTodo {
                    todo_id: String::new(),
                };
                self.offer_button(ui, idle, "이 일을 하고 싶어요", wish, None);
            }
            if choice.candidates.len() > 1
                && ui
                    .add_enabled(idle, egui::Button::new("AI가 하나 골라 주기"))
                    .on_hover_text("AI가 가장 먼저 꼽은 맨 위의 일을 시작합니다.")
                    .clicked()
            {
                picked = Some(json!({}));
            }
            if !idle && self.todo_ui.offer_form.is_none() {
                ui.spinner();
                ui.label("시작하는 중…");
            }
        });
        self.offer_form_ui(ui, idle, None, &others, true);
        let covered = status.lockdown.is_some();
        ui.small(if covered {
            "고를 때까지 시간은 흐르지 않고, 이 앱이 화면을 덮습니다."
        } else {
            "고를 때까지 시간은 흐르지 않습니다."
        });
        if let Some(params) = picked {
            self.todo_ui.offer_form = None;
            self.send("choose", params);
        }
    }

    /// A button that opens (or shuts) the form for `request`.
    fn offer_button(
        &mut self,
        ui: &mut egui::Ui,
        idle: bool,
        label: &str,
        request: ChangeKind,
        todo_id: Option<&str>,
    ) {
        if !ui.add_enabled(idle, egui::Button::new(label)).clicked() {
            return;
        }
        let open_already = self
            .todo_ui
            .offer_form
            .as_ref()
            .is_some_and(|form| form.is_about(&request, todo_id));
        self.todo_ui.offer_form = (!open_already).then(|| OfferForm::new(request, todo_id));
    }

    /// The open form, when it is about `todo_id` (`None`: about the offer as a whole).
    /// `others`: the to-dos the user can ask for ([`wishable`]). `over_an_offer`: it lies
    /// under an offer and can be shut.
    fn offer_form_ui(
        &mut self,
        ui: &mut egui::Ui,
        idle: bool,
        todo_id: Option<&str>,
        others: &[Wishable],
        over_an_offer: bool,
    ) {
        let without_review = self.todo_ui.without_review;
        let done_reviewed = self.todo_ui.ai_reviews.todo_done;
        let Some(form) = self
            .todo_ui
            .offer_form
            .as_mut()
            .filter(|form| form.todo_id.as_deref() == todo_id)
        else {
            return;
        };
        // Outside strict mode, or with this review turned off, "이미 처리했어요" is taken at
        // once, with no reason needed.
        let wished = match &form.request {
            ChangeKind::SwitchTodo { todo_id } => others.iter().find(|todo| todo.id == todo_id),
            _ => None,
        };
        let always_allowed = wished.is_some_and(|todo| todo.always_allowed);
        let start_label = wished.map_or_else(String::new, |todo| {
            format!("바로 시작 ({})", minutes_text(todo.minutes.into()))
        });
        let at_once = always_allowed || (!done_reviewed && form.request == ChangeKind::AlreadyDone);
        let (explanation, label, hint, send) = match form.request {
            ChangeKind::AlreadyDone => (
                "이미 끝낸 일로 기록합니다. 다른 후보가 있으면 그대로 남고, 없으면 AI가 다시 고릅니다.",
                if at_once {
                    "언제, 어디서 했는지(선택)"
                } else {
                    "언제, 어디서 했는지(4글자 이상)"
                },
                if at_once {
                    super::done_at_once_hint(without_review)
                } else {
                    "증거는 필요 없고, AI는 이 말을 믿습니다"
                },
                "이미 처리했다고 보내기",
            ),
            ChangeKind::Changed => (
                "마감, 범위, 내용이 바뀌었거나 더는 필요 없으면, 무엇이 바뀌었는지 적으세요. AI가 그에 \
                 맞게 할 일을 고치거나 지우고, 바뀐 목록에서 다시 고릅니다.",
                "무엇이 바뀌었는지(4글자 이상)",
                "예: 마감이 다음 주 금요일로 미뤄짐",
                "변경 내용 보내기",
            ),
            ChangeKind::SwitchTodo { .. } if always_allowed => (
                "\"언제나 허용\"으로 정해 둔 할 일이라서 AI 심사 없이 바로 시작합니다. 시작한 뒤의 \
                 창 검사는 그대로 합니다.",
                "",
                "",
                start_label.as_str(),
            ),
            ChangeKind::SwitchTodo { .. } if !over_an_offer => (
                "하고 싶은 할 일을 고르고 이유를 적으세요. AI가 생활 규칙, 마감, 다른 할 일을 보고 해도 \
                 되는지 정합니다. 통과하면 그 일이 바로 시작합니다. \"언제나 허용\"인 할 일은 심사 없이 \
                 시작합니다.",
                "이유(4글자 이상)",
                "예: 운동하고 와서 먼저 씻어야 함",
                "AI에게 물어보고 시작",
            ),
            ChangeKind::SwitchTodo { .. } => (
                "할 일 목록에서 지금 하고 싶은 일을 고르고 이유를 적으세요. AI가 생활 규칙, 마감, 추천한 \
                 일을 보고 해도 되는지 정합니다. 통과하면 그 일이 바로 시작하고, 거절되면 추천이 그대로 \
                 남습니다.",
                "이유(4글자 이상)",
                "예: 운동하고 와서 먼저 씻어야 함",
                "AI에게 물어보기",
            ),
            _ => (
                "왜 다른 일이 필요한지 적으세요. AI가 그 이유를 보고 다시 고릅니다. 이유가 약하면 같은 \
                 일이 다시 나올 수 있습니다.",
                "이유(4글자 이상)",
                "예: 밖이라 노트북이 없음, 자료를 기다리는 중",
                "이유 보내기",
            ),
        };
        ui.small(explanation);
        let mut chosen = true;
        if let ChangeKind::SwitchTodo { todo_id: wished } = &mut form.request {
            let current = others.iter().find(|todo| todo.id == wished);
            chosen = current.is_some();
            egui::ComboBox::from_id_salt("offer_wished_todo")
                .selected_text(current.map_or("할 일 고르기", |todo| todo.name.as_str()))
                .width(ui.available_width().min(420.0))
                .truncate()
                .show_ui(ui, |ui| {
                    for todo in others {
                        ui.selectable_value(wished, todo.id.to_string(), &todo.name);
                    }
                });
        }
        if !always_allowed {
            ui.label(label);
            ui.add(
                egui::TextEdit::multiline(&mut form.reason)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text(hint),
            );
        }
        let enough = at_once || form.reason.trim().chars().count() >= MIN_REASON_CHARS;
        let (mut sent, mut closed) = (None, false);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    idle && enough && chosen,
                    crate::style::primary(send, idle && enough && chosen),
                )
                .clicked()
            {
                form.sent_at = Some(Utc::now());
                sent = Some(json!({
                    "request": form.request,
                    "todo_id": form.todo_id,
                    // Not shown for one that is always allowed, so not sent.
                    "reason": if always_allowed { "" } else { form.reason.as_str() },
                }));
            }
            closed = over_an_offer
                && ui
                    .add_enabled(idle, egui::Button::new("그만두기"))
                    .clicked();
            if !idle && form.sent_at.is_some() {
                ui.spinner();
                ui.label(if always_allowed {
                    "시작하는 중…"
                } else if at_once {
                    "기록하는 중…"
                } else {
                    "AI가 보는 중…"
                });
            }
        });
        if idle && !chosen {
            ui.small("하고 싶은 일을 먼저 골라야 보낼 수 있습니다.");
        } else if idle && !enough {
            ui.small("4글자 이상 적어야 보낼 수 있습니다.");
        }
        // Why the AI said no, next to what it said no to.
        let request = form.request.clone();
        if let Some(decision) = self
            .fresh_decision()
            .filter(|decision| decision.request == request && !decision.approved)
        {
            self.decision_ui(ui, &decision);
        }
        if closed {
            self.todo_ui.offer_form = None;
        }
        if let Some(params) = sent {
            self.send("request_change", params);
        }
    }

    /// Shut the form once what it sent was taken; after a refusal or an error it stays, with
    /// its text.
    fn close_answered_offer_form(&mut self, idle: bool) {
        let Some(form) = self.todo_ui.offer_form.as_mut().filter(|_| idle) else {
            return;
        };
        let Some(sent_at) = form.sent_at.take() else {
            return;
        };
        let taken = self
            .shared
            .lock()
            .decision
            .as_ref()
            .is_some_and(|decision| decision.at >= sent_at && decision.approved);
        if taken {
            self.todo_ui.offer_form = None;
        }
    }

    /// The answer to the last request, while it is fresh.
    pub(super) fn fresh_decision(&self) -> Option<ChangeRecord> {
        self.shared
            .lock()
            .decision
            .clone()
            .filter(|decision| Utc::now() - decision.at < Duration::minutes(ANSWER_MINUTES))
    }

    /// The answer to a request, what it changed in the list, and the button that puts it into
    /// the reflection box.
    pub(super) fn decision_ui(&mut self, ui: &mut egui::Ui, decision: &ChangeRecord) {
        let (color, label) = match (&decision.request, decision.approved) {
            // Nobody approves this one: the AI that picks weighed the reason.
            (ChangeKind::Repick, true) => (GREEN, "다시 고름"),
            (_, true) => (GREEN, "승인"),
            (_, false) => (RED, "거절"),
        };
        let decision_key = format!("d{}", decision.at.timestamp());
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(color, label);
            ui.label(&decision.reply);
            self.flag_button_ui(
                ui,
                decision_key.clone(),
                task_planner::reflection::ReflectionKind::ChangeReview,
                decision.at,
                format!(
                    "{label}: {} ({})",
                    task_planner_label(decision),
                    decision.from_task
                ),
                format!("이유: {} / AI 답: {}", decision.reason, decision.reply),
            );
        });
        self.flag_form_ui(ui, &decision_key);
        for line in &decision.list_summary {
            ui.small(format!("할 일 목록: {line}"));
        }
    }

    /// The running task came from an offer: who picked it when there were several, and the way
    /// back to the offer in the first minutes ("다시 고르기").
    pub(super) fn choose_again_ui(
        &mut self,
        ui: &mut egui::Ui,
        planner: &PlannerStatus,
        choice: &Choice,
    ) {
        let count = choice.candidates.len();
        if choice.without_offer {
            ui.colored_label(GREEN, "직접 고른 일입니다.");
        }
        if count > 1 {
            ui.colored_label(
                GREEN,
                if choice.by_user {
                    format!("후보 {count}개 가운데 직접 고른 일입니다.")
                } else {
                    format!("후보 {count}개 가운데 AI가 고른 일입니다.")
                },
            );
        }
        let seconds = planner
            .choose_again_until
            .map_or(0, |until| (until - Utc::now()).num_seconds());
        if seconds <= 0 {
            return;
        }
        let idle = !self.pending.load(Ordering::SeqCst);
        if ui
            .add_enabled(
                idle,
                egui::Button::new(format!("다시 고르기 ({}분 남음)", (seconds + 59) / 60)),
            )
            .on_hover_text(
                "고르던 화면으로 돌아갑니다. 추천 화면에서는 이미 처리했거나 바뀐 일을 알리거나 다른 일을 \
                 받을 수 있습니다. 지금까지 이 일에 쓴 시간은 그대로 기록됩니다. 처음 고른 뒤 5분 동안만 \
                 할 수 있습니다.",
            )
            .clicked()
        {
            self.send("choose_again", json!({}));
        }
    }
}
