//! Responsibility: Draw the reflection (돌아보기; the owner: "사용자가 주기적으로 reflection을
//! 통해서 규칙을 고치게 하고 싶은데"): the exclamation mark next to each AI decision, which
//! puts the decision and what should have happened in the reflection box; the 돌아보기 tab,
//! where the user checks a past period's timetable, sees the box and asks the AI for rule
//! changes, then applies the ones they pick; and the reminder in the Work tab.

use crate::week_grid::{GridAction, GridBlock, GridColumn, WeekGrid, MINUTES_PER_DAY};
use crate::{FocusApp, GREEN, RED};
use agent_api::user_api::{call_value, Status};
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use eframe::egui;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use task_planner::reflection::{ProposalKind, ReflectionKind, ReflectionProposals};
use task_planner::{PlannerStatus, TimetableEntry, TimetableKind};

const ORANGE: egui::Color32 = egui::Color32::from_rgb(200, 106, 42);
const CHECKED: egui::Color32 = egui::Color32::from_rgb(200, 106, 42);
const DAYS_SHOWN: usize = 7;

/// Responsibility: Hold the "this was wrong" form while the user fills it in.
struct FlagDraft {
    key: String,
    kind: ReflectionKind,
    decided_at: DateTime<Utc>,
    decided: String,
    context: String,
    choice: usize,
    note: String,
}

/// Responsibility: Keep the reflection's screens between frames.
pub(crate) struct ReflectionState {
    flagging: Option<FlagDraft>,
    /// Decisions put in the box in this session ("담김").
    flagged: HashSet<String>,
    from: String,
    to: String,
    entries: Option<Result<Vec<TimetableEntry>, String>>,
    /// Which seven days of the period the grid shows.
    page: usize,
    grid: WeekGrid,
    selected: Option<TimetableEntry>,
    should_choice: usize,
    should_text: String,
    reason: String,
    /// The proposals shown, which of them are picked and their wording.
    proposals_at: Option<DateTime<Utc>>,
    chosen: HashSet<String>,
    wording: BTreeMap<String, String>,
}

impl Default for ReflectionState {
    fn default() -> Self {
        let today = Local::now().date_naive();
        Self {
            flagging: None,
            flagged: HashSet::new(),
            from: (today - Duration::days(6)).to_string(),
            to: today.to_string(),
            entries: None,
            page: 0,
            grid: WeekGrid::default(),
            selected: None,
            should_choice: 0,
            should_text: String::new(),
            reason: String::new(),
            proposals_at: None,
            chosen: HashSet::new(),
            wording: BTreeMap::new(),
        }
    }
}

/// What the user can say should have happened, by kind.
fn choices(kind: ReflectionKind) -> &'static [&'static str] {
    match kind {
        ReflectionKind::WindowCheck => {
            &["허용했어야", "막았어야", "다르게 판단했어야(메모에 적기)"]
        }
        ReflectionKind::AccessReview => &["허용했어야", "거절했어야", "허용 시간이 달랐어야"],
        ReflectionKind::Pick => &[
            "다른 일을 줬어야",
            "이 일을 더 짧게/길게 줬어야",
            "이 시간엔 쉬게 했어야",
        ],
        ReflectionKind::ChangeReview => &["승인했어야", "거절했어야"],
        ReflectionKind::TodoChange | ReflectionKind::Appointment => {
            &["승인했어야", "거절했어야", "채운 내용이 달랐어야"]
        }
        ReflectionKind::Timetable => &["다른 일을 했어야"],
    }
}

fn local_text(time: DateTime<Utc>) -> String {
    let local = time.with_timezone(&Local);
    format!(
        "{} ({}) {}",
        local.format("%m-%d"),
        crate::timetable::weekday_korean(local.date_naive()),
        local.format("%H:%M")
    )
}

fn midnight(day: NaiveDate) -> Option<DateTime<Utc>> {
    Local
        .from_local_datetime(&day.and_hms_opt(0, 0, 0)?)
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
}

/// A small round button with an exclamation mark (the owner: "틀렸어요 문구 대신 느낌표
/// 아이콘으로 바꿔줘"), filled while its form is `open`. Drawn, so it does not depend on the
/// glyphs of the font.
fn exclamation_button(ui: &mut egui::Ui, open: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "AI의 판단이 틀렸다고 적기")
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let highlighted = response.hovered() || response.has_focus();
        let (circle, mark) = match (open, highlighted) {
            (true, _) => (ORANGE, egui::Color32::WHITE),
            (false, true) => (ORANGE, ORANGE),
            (false, false) => {
                let color = ui.visuals().text_color();
                (color, color)
            }
        };
        let center = rect.center();
        let painter = ui.painter();
        if open {
            painter.circle_filled(center, 8.0, circle);
        } else {
            painter.circle_stroke(center, 7.5, egui::Stroke::new(1.4_f32, circle));
        }
        painter.line_segment(
            [
                center + egui::vec2(0.0, -4.0),
                center + egui::vec2(0.0, 1.0),
            ],
            egui::Stroke::new(1.8_f32, mark),
        );
        painter.circle_filled(center + egui::vec2(0.0, 3.8), 1.1, mark);
    }
    response
}

impl FocusApp {
    /// The exclamation mark next to an AI decision (in its row); [`Self::flag_form_ui`] after the row
    /// draws the form once it is open. `key` names the decision so one is put in the box once.
    pub(crate) fn flag_button_ui(
        &mut self,
        ui: &mut egui::Ui,
        key: String,
        kind: ReflectionKind,
        decided_at: DateTime<Utc>,
        decided: String,
        context: String,
    ) {
        let state = &mut self.reflection;
        if state.flagged.contains(&key) {
            ui.weak("돌아보기 함에 담김");
            return;
        }
        let open = state
            .flagging
            .as_ref()
            .is_some_and(|draft| draft.key == key);
        let clicked = exclamation_button(ui, open)
            .on_hover_text(if open {
                "적던 것을 닫습니다."
            } else {
                "AI의 판단이 틀렸으면 누르세요. 이 판단을 돌아보기 함에 담습니다. 판단은 바뀌지 않고, 나중에 돌아보기 탭에서 규칙을 고칠 때 씁니다."
            })
            .clicked();
        if clicked {
            if open {
                state.flagging = None;
            } else {
                state.flagging = Some(FlagDraft {
                    key,
                    kind,
                    decided_at,
                    decided,
                    context,
                    choice: 0,
                    note: String::new(),
                });
            }
        }
    }

    /// The "this was wrong" form of the decision `key`, when it is open.
    pub(crate) fn flag_form_ui(&mut self, ui: &mut egui::Ui, key: &str) {
        let state = &mut self.reflection;
        if !state
            .flagging
            .as_ref()
            .is_some_and(|draft| draft.key == key)
        {
            return;
        }
        let mut send = None;
        let mut close = false;
        if let Some(draft) = &mut state.flagging {
            ui.group(|ui| {
                ui.label("어떻게 했어야 했나요?");
                ui.horizontal_wrapped(|ui| {
                    for (index, choice) in choices(draft.kind).iter().enumerate() {
                        ui.radio_value(&mut draft.choice, index, *choice);
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("한 줄 메모(선택)");
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.note)
                            .hint_text("예: 점심 직후엔 머리 쓰는 일이 안 됨")
                            .desired_width(360.0),
                    );
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(crate::style::primary("돌아보기 함에 담기", true))
                        .clicked()
                    {
                        send = Some(json!({
                            "decided_at": draft.decided_at,
                            "kind": draft.kind,
                            "decided": draft.decided,
                            "context": draft.context,
                            "should": choices(draft.kind)[draft.choice],
                            "note": draft.note.trim(),
                        }));
                    }
                    if ui.button("취소").clicked() {
                        close = true;
                    }
                    ui.small("판단은 바뀌지 않습니다. 기록만 남습니다.");
                });
            });
        }
        if let Some(item) = send {
            if let Some(draft) = state.flagging.take() {
                state.flagged.insert(draft.key);
            }
            self.send("reflection_add", json!({ "item": item }));
        } else if close {
            state.flagging = None;
        }
    }

    /// The Work tab's reminder: the reminder came and the box has something.
    pub(crate) fn reflection_banner_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        if planner.reflection_due.is_none() {
            return;
        }
        crate::style::notice(
            ui,
            crate::style::Tone::Information,
            format!(
                "돌아보기 할 때입니다. 돌아보기 함에 {}개가 담겨 있습니다. 지난 시간표를 보며 고칠 곳을 체크하면 AI가 규칙을 고칠 제안을 만듭니다.",
                planner.reflections.len()
            ),
        );
        ui.horizontal(|ui| {
            if ui.button("돌아보기 탭 열기").clicked() {
                self.open_reflection_tab();
            }
            if ui
                .button("나중에")
                .on_hover_text("다음 알림 때 다시 알립니다.")
                .clicked()
            {
                self.send("reflection_put_off", json!({}));
            }
        });
    }

    /// The 돌아보기 tab.
    pub(crate) fn reflection_tab(&mut self, ui: &mut egui::Ui, status: &Status) {
        let Some(planner) = status.planner.clone() else {
            ui.label("agent에 연결하는 중…");
            return;
        };
        crate::style::section(ui, "돌아보기");
        ui.label(
            "AI의 판단 옆에 있는 느낌표 아이콘을 누르거나 지난 시간표에서 다르게 했어야 할 시간을 체크하면, 돌아보기 함에 \
             담깁니다. 담긴 것을 보고 AI가 생활 규칙, 할 일 조건, 프로그램 사용 규칙, AI 지시문을 어떻게 고칠지 \
             제안하고, 고른 제안만 적용됩니다. 엄격 모드에서는 규칙의 글을 바꾸는 제안이 설정 탭의 변경처럼 예약되어 \
             확인 질문을 거칩니다.",
        );
        match planner.reflection_next {
            Some(next) => ui.small(format!(
                "다음 알림: {} (설정 탭 → AI 규칙 → 돌아보기 알림에서 바꿉니다)",
                local_text(next)
            )),
            None => ui.small("알림이 꺼져 있습니다(설정 탭 → AI 규칙 → 돌아보기 알림)."),
        };
        self.reflection_timetable_ui(ui, &planner);
        self.reflection_box_ui(ui, &planner);
        self.reflection_proposals_ui(ui, &planner, status.settings_protected);
    }

    /// Step 1, the period's timetable, seven days at a time; clicking a stretch says what should
    /// have been done then.
    fn reflection_timetable_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        crate::style::section(ui, "1. 지난 시간표에서 고칠 곳 체크");
        let today = Local::now().date_naive();
        let mut fetch = self.reflection.entries.is_none();
        ui.horizontal_wrapped(|ui| {
            ui.label("기간");
            for (label, back, length) in [("어제", 1, 0), ("지난 7일", 6, 6), ("지난 30일", 29, 29)]
            {
                if ui.button(label).clicked() {
                    let first = today - Duration::days(back);
                    self.reflection.from = first.to_string();
                    self.reflection.to = (first + Duration::days(length)).to_string();
                    fetch = true;
                }
            }
            ui.label("직접");
            ui.add(egui::TextEdit::singleline(&mut self.reflection.from).desired_width(90.0));
            ui.label("~");
            ui.add(egui::TextEdit::singleline(&mut self.reflection.to).desired_width(90.0));
            fetch |= ui.button("보기").clicked();
        });
        let period = self
            .reflection
            .from
            .trim()
            .parse::<NaiveDate>()
            .ok()
            .zip(self.reflection.to.trim().parse::<NaiveDate>().ok())
            .filter(|(from, to)| from <= to && (*to - *from).num_days() < 62);
        let Some((from, to)) = period else {
            ui.colored_label(
                RED,
                "날짜는 2026-12-01처럼 적고, 기간은 62일 안으로 고르세요.",
            );
            return;
        };
        if fetch {
            self.reflection.page = 0;
            self.reflection.entries = Some(
                call_value(
                    self.session,
                    "timetable",
                    json!({ "from": from.to_string(), "to": to.to_string() }),
                )
                .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string())),
            );
        }
        let entries = match &self.reflection.entries {
            Some(Ok(entries)) => entries.clone(),
            Some(Err(error)) => {
                ui.colored_label(RED, error);
                return;
            }
            None => return,
        };
        let days: Vec<NaiveDate> = from.iter_days().take_while(|day| *day <= to).collect();
        let pages = days.len().div_ceil(DAYS_SHOWN).max(1);
        let page = self.reflection.page.min(pages - 1);
        let shown: Vec<NaiveDate> = days
            .iter()
            .copied()
            .skip(page * DAYS_SHOWN)
            .take(DAYS_SHOWN)
            .collect();
        if pages > 1 {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(page > 0, egui::Button::new("◀ 앞 7일"))
                    .clicked()
                {
                    self.reflection.page = page - 1;
                }
                ui.label(format!("{} / {}", page + 1, pages));
                if ui
                    .add_enabled(page + 1 < pages, egui::Button::new("다음 7일 ▶"))
                    .clicked()
                {
                    self.reflection.page = page + 1;
                }
            });
        }
        let checked: Vec<DateTime<Utc>> = planner
            .reflections
            .iter()
            .filter(|item| item.kind == ReflectionKind::Timetable)
            .map(|item| item.decided_at)
            .collect();
        let columns: Vec<GridColumn> = shown
            .iter()
            .map(|day| GridColumn {
                title: crate::timetable::weekday_korean(*day).to_string(),
                subtitle: day.format("%m-%d").to_string(),
                today: *day == today,
            })
            .collect();
        let mut blocks = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            for (column, day) in shown.iter().enumerate() {
                let (Some(day_start), Some(day_end)) =
                    (midnight(*day), midnight(*day + Duration::days(1)))
                else {
                    continue;
                };
                let start = entry.start.max(day_start);
                let end = entry.end.min(day_end);
                if end <= start {
                    continue;
                }
                let minutes = |time: DateTime<Utc>| {
                    (time - day_start)
                        .num_minutes()
                        .clamp(0, i64::from(MINUTES_PER_DAY)) as u32
                };
                let color = if checked.contains(&entry.start) {
                    CHECKED
                } else {
                    match entry.kind {
                        TimetableKind::Appointment => egui::Color32::from_rgb(160, 115, 42),
                        TimetableKind::Unknown => egui::Color32::from_rgb(90, 90, 90),
                        TimetableKind::Cheat => egui::Color32::from_rgb(130, 90, 170),
                        _ => egui::Color32::from_rgb(70, 110, 190),
                    }
                };
                blocks.push(GridBlock {
                    key: format!("e{index}"),
                    column,
                    start: minutes(start),
                    end: minutes(end),
                    label: entry.task.clone(),
                    color,
                    movable: false,
                });
            }
        }
        ui.small("칸을 누르면 그 시간에 했어야 할 일을 적습니다. 체크한 칸은 주황색입니다.");
        if let Some(GridAction::Open { key }) =
            self.reflection
                .grid
                .ui(ui, "reflection_grid", &columns, &blocks, 8, None)
        {
            if let Some(entry) = key
                .strip_prefix('e')
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| entries.get(index))
            {
                self.reflection.selected = Some(entry.clone());
                self.reflection.should_choice = 0;
                self.reflection.should_text.clear();
                self.reflection.reason.clear();
            }
        }
        self.reflection_selected_ui(ui, planner);
    }

    /// The stretch clicked: what should have been done instead, and why.
    fn reflection_selected_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let Some(entry) = self.reflection.selected.clone() else {
            return;
        };
        let mut options: Vec<String> = planner
            .open_todos
            .iter()
            .filter(|todo| !todo.group && todo.title != entry.task)
            .map(|todo| todo.title.clone())
            .collect();
        options.push("쉬기".into());
        options.push("목록에 없는 일(직접 적기)".into());
        let custom = options.len() - 1;
        let mut send = None;
        let mut close = false;
        let state = &mut self.reflection;
        ui.group(|ui| {
            ui.strong(format!(
                "{}~{} {}",
                local_text(entry.start),
                entry.end.with_timezone(&Local).format("%H:%M"),
                entry.task
            ));
            ui.horizontal_wrapped(|ui| {
                ui.label("이 시간에 했어야 할 일");
                let selected = options
                    .get(state.should_choice)
                    .cloned()
                    .unwrap_or_default();
                egui::ComboBox::from_id_salt("reflection_should")
                    .selected_text(selected)
                    .width(320.0)
                    .show_ui(ui, |ui| {
                        for (index, option) in options.iter().enumerate() {
                            ui.selectable_value(&mut state.should_choice, index, option);
                        }
                    });
            });
            if state.should_choice == custom {
                ui.add(
                    egui::TextEdit::singleline(&mut state.should_text)
                        .hint_text("했어야 할 일")
                        .desired_width(360.0),
                );
            }
            ui.label("왜 그래야 했나요? (규칙의 근거가 됩니다)");
            ui.add(
                egui::TextEdit::multiline(&mut state.reason)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("예: 오전에 집중이 제일 잘 되는데 메일 정리로 날림"),
            );
            let should = if state.should_choice == custom {
                state.should_text.trim().to_string()
            } else {
                options
                    .get(state.should_choice)
                    .cloned()
                    .unwrap_or_default()
            };
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !should.is_empty(),
                        crate::style::primary("체크하기", !should.is_empty()),
                    )
                    .clicked()
                {
                    send = Some(json!({
                        "decided_at": entry.start,
                        "kind": ReflectionKind::Timetable,
                        "decided": format!(
                            "{}~{} {}",
                            local_text(entry.start),
                            entry.end.with_timezone(&Local).format("%H:%M"),
                            entry.task
                        ),
                        "context": "",
                        "should": should,
                        "note": state.reason.trim(),
                    }));
                }
                if ui.button("닫기").clicked() {
                    close = true;
                }
            });
        });
        if let Some(item) = send {
            self.reflection.selected = None;
            self.send("reflection_add", json!({ "item": item }));
        } else if close {
            self.reflection.selected = None;
        }
    }

    /// Step 2, what is in the box.
    fn reflection_box_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        crate::style::section(
            ui,
            format!("2. 돌아보기 함 ({})", planner.reflections.len()),
        );
        if planner.reflections.is_empty() {
            ui.label("비어 있습니다. AI 판단 옆의 느낌표 아이콘이나 위의 시간표 체크로 담습니다.");
            return;
        }
        let idle = !self.pending.load(Ordering::SeqCst);
        let mut remove = None;
        for item in planner.reflections.iter().rev() {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!(
                    "{} · {}",
                    local_text(item.decided_at),
                    item.kind.label()
                ));
                ui.label(format!("{} → {}", item.decided, item.should));
                if !item.note.is_empty() {
                    ui.small(format!("\"{}\"", item.note));
                }
                if ui
                    .add_enabled(idle, egui::Button::new("빼기").small())
                    .clicked()
                {
                    remove = Some(item.id.clone());
                }
            });
        }
        if let Some(id) = remove {
            self.send("reflection_remove", json!({ "id": id }));
        }
    }

    /// Step 3, asking the AI, its proposals, applying the picked ones, and what that did.
    fn reflection_proposals_ui(
        &mut self,
        ui: &mut egui::Ui,
        planner: &PlannerStatus,
        protected: bool,
    ) {
        crate::style::section(ui, "3. AI가 제안한 규칙");
        let idle = !self.pending.load(Ordering::SeqCst);
        let period = (
            self.reflection.from.trim().to_string(),
            self.reflection.to.trim().to_string(),
        );
        ui.horizontal_wrapped(|ui| {
            let ready = idle && !planner.reflections.is_empty();
            let label = if planner.reflection_proposals.is_some() {
                "다시 제안받기"
            } else {
                "AI에게 규칙 제안 받기"
            };
            if ui
                .add_enabled(ready, crate::style::primary(label, ready))
                .clicked()
            {
                self.send(
                    "reflection_propose",
                    json!({ "from": period.0, "to": period.1 }),
                );
            }
            if !idle {
                ui.spinner();
            }
            ui.small("AI를 한 번 부릅니다. 바로 바뀌는 것은 없습니다.");
        });
        if !planner.reflection_result.is_empty() && planner.reflection_proposals.is_none() {
            ui.label("지난번에 적용한 것:");
            for line in &planner.reflection_result {
                ui.label(format!("• {line}"));
            }
        }
        let Some(answer) = planner.reflection_proposals.clone() else {
            return;
        };
        self.take_proposals(&answer);
        if answer.proposals.is_empty() {
            ui.label("AI가 규칙으로 만들 것을 찾지 못했습니다.");
        }
        let evidence_text = |ids: &[String]| -> String {
            ids.iter()
                .filter_map(|id| planner.reflections.iter().find(|item| &item.id == id))
                .map(|item| {
                    // A timetable check's text starts with its time already.
                    if item.kind == ReflectionKind::Timetable {
                        format!("{} → {}", item.decided, item.should)
                    } else {
                        format!(
                            "{} {} → {}",
                            local_text(item.decided_at),
                            item.decided,
                            item.should
                        )
                    }
                })
                .collect::<Vec<_>>()
                .join(" · ")
        };
        for proposal in &answer.proposals {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let mut picked = self.reflection.chosen.contains(&proposal.id);
                    if ui
                        .checkbox(&mut picked, egui::RichText::new(&proposal.title).strong())
                        .changed()
                    {
                        if picked {
                            self.reflection.chosen.insert(proposal.id.clone());
                        } else {
                            self.reflection.chosen.remove(&proposal.id);
                        }
                    }
                    let (where_to, how) = match proposal.kind {
                        ProposalKind::LifeRules => ("생활 규칙에 더하기".to_string(), None),
                        ProposalKind::AppointmentRules => ("약속 규칙에 더하기".to_string(), None),
                        ProposalKind::UsageRule => (
                            format!("프로그램 사용 규칙 더하기 (적용할 때: {})", proposal.when),
                            None,
                        ),
                        ProposalKind::Instruction => (
                            format!(
                                "AI 지시문에 더하기: {}",
                                task_planner::reflection::INSTRUCTION_KEYS
                                    .iter()
                                    .find(|(key, _)| *key == proposal.which)
                                    .map_or(proposal.which.as_str(), |(_, label)| *label)
                            ),
                            None,
                        ),
                        ProposalKind::TodoEdit => (
                            format!(
                                "할 일 고치기: {}",
                                planner
                                    .open_todos
                                    .iter()
                                    .find(|todo| todo.id == proposal.todo_id)
                                    .map_or(proposal.todo_id.as_str(), |todo| todo.title.as_str())
                            ),
                            Some("할 일 고치기와 같이 심사 범위 설정을 따릅니다"),
                        ),
                    };
                    ui.small(where_to);
                    let badge = how.unwrap_or(if protected {
                        "엄격 모드라서 예약됩니다(확인 질문 뒤 적용)"
                    } else {
                        "바로 적용됩니다"
                    });
                    ui.colored_label(
                        if protected && how.is_none() {
                            ORANGE
                        } else {
                            GREEN
                        },
                        badge,
                    );
                });
                let wording = self
                    .reflection
                    .wording
                    .entry(proposal.id.clone())
                    .or_insert_with(|| {
                        if proposal.kind == ProposalKind::TodoEdit {
                            proposal.constraints.clone()
                        } else {
                            proposal.text.clone()
                        }
                    });
                if proposal.kind == ProposalKind::TodoEdit {
                    ui.label("새 조건(비우면 그대로)");
                }
                ui.add(
                    egui::TextEdit::multiline(wording)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
                if proposal.kind == ProposalKind::TodoEdit {
                    let mut more = Vec::new();
                    if proposal.estimate_minutes > 0 {
                        more.push(format!("예상 시간 {}분", proposal.estimate_minutes));
                    }
                    if proposal.priority > 0 {
                        more.push(format!("중요도 {}", proposal.priority));
                    }
                    if !more.is_empty() {
                        ui.small(format!("함께 바뀌는 것: {}", more.join(", ")));
                    }
                }
                ui.small(format!("왜: {}", proposal.why));
                let evidence = evidence_text(&proposal.evidence);
                if !evidence.is_empty() {
                    ui.weak(format!("근거: {evidence}"));
                }
            });
        }
        if !answer.not_ruled.is_empty() {
            let lines: Vec<String> = answer
                .not_ruled
                .iter()
                .map(|entry| format!("{} ({})", evidence_text(&entry.evidence), entry.why))
                .collect();
            ui.small(format!(
                "규칙으로 만들지 않은 것: {}. 함에 남아서 다음 돌아보기에서 다시 봅니다.",
                lines.join(" / ")
            ));
        }
        let picked: Vec<_> = answer
            .proposals
            .iter()
            .filter(|proposal| self.reflection.chosen.contains(&proposal.id))
            .map(|proposal| {
                json!({
                    "id": proposal.id,
                    "text": self.reflection.wording.get(&proposal.id).cloned().unwrap_or_default(),
                })
            })
            .collect();
        ui.horizontal_wrapped(|ui| {
            let ready = idle && !picked.is_empty();
            if ui
                .add_enabled(ready, crate::style::primary(format!("고른 제안 {}개 적용", picked.len()), ready))
                .clicked()
            {
                self.send("reflection_apply", json!({ "chosen": picked }));
            }
            ui.small("적용하면 제안의 근거가 된 것은 함에서 빠집니다. 적용한 뒤 시뮬레이션 돌려보기로 다시 돌려 볼 수 있습니다.");
        });
    }

    /// New proposals: every one picked, in the AI's wording.
    fn take_proposals(&mut self, answer: &ReflectionProposals) {
        if self.reflection.proposals_at == Some(answer.at) {
            return;
        }
        self.reflection.proposals_at = Some(answer.at);
        self.reflection.chosen = answer
            .proposals
            .iter()
            .map(|proposal| proposal.id.clone())
            .collect();
        self.reflection.wording.clear();
    }
}
