//! Responsibility: Draw the reflection (돌아보기; the owner: "사용자가 주기적으로 reflection을
//! 통해서 규칙을 고치게 하고 싶은데"): the exclamation mark next to each AI decision, which
//! puts the decision and what should have happened in the reflection box; the 돌아보기 tab,
//! where the user checks a past period's timetable, sees the box, asks the AI which rules
//! need mending and writes them anew; and the reminder in the Work tab.

use crate::week_grid::{GridAction, GridBlock, GridColumn, WeekGrid, MINUTES_PER_DAY};
use crate::{FocusApp, GREEN, RED};
use agent_api::user_api::{a_rule_saves, call_value, Status};
use ai_window_check::{PassedWindow, Verdict};
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use eframe::egui;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use task_planner::reflection::{
    ProposalKind, ReflectionItem, ReflectionKind, ReflectionProposals, RuleProposal, WrittenRule,
};
use task_planner::{PlannerStatus, TimetableEntry, TimetableKind};

const ORANGE: egui::Color32 = egui::Color32::from_rgb(200, 106, 42);
const CHECKED: egui::Color32 = egui::Color32::from_rgb(200, 106, 42);
const DAYS_SHOWN: usize = 7;
/// Windows shown at once in step 4.
const WINDOWS_SHOWN: usize = 10;

/// Responsibility: Hold the usage rule the user writes for one window of step 4.
struct WindowRuleDraft {
    /// The window's id.
    id: String,
    when: String,
    rule: String,
}

/// Responsibility: Hold the "this was wrong" form while the user fills it in.
struct FlagDraft {
    key: String,
    kind: ReflectionKind,
    decided_at: DateTime<Utc>,
    decided: String,
    context: String,
    memo: String,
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
    /// What the user writes about the stretch selected.
    memo: String,
    /// The answer shown, and what the user writes for each rule in it (by proposal id).
    proposals_at: Option<DateTime<Utc>>,
    writing: BTreeMap<String, WrittenRule>,
    /// The proposal the user is refusing (by id), and the reason typed.
    refusing: Option<(String, String)>,
    window_rule: Option<WindowRuleDraft>,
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
            memo: String::new(),
            proposals_at: None,
            writing: BTreeMap::new(),
            refusing: None,
            window_rule: None,
        }
    }
}

/// What was decided, and what should have been for an entry made when the form still offered
/// answers (until rc.156; now the user only writes a memo).
fn corrected(item: &ReflectionItem) -> String {
    if item.should.is_empty() {
        item.decided.clone()
    } else {
        format!("{} → {}", item.decided, item.should)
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

impl ReflectionState {
    /// Is the user writing down that this decision was wrong?
    pub(crate) fn is_flagging(&self, key: &str) -> bool {
        self.flagging.as_ref().is_some_and(|draft| draft.key == key)
    }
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
                    memo: String::new(),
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
                ui.add(
                    egui::TextEdit::multiline(&mut draft.memo)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(
                            "무엇이 잘못되었고 어떻게 했어야 했는지, 예: 점심 직후엔 머리 쓰는 일이 안 됨",
                        ),
                );
                ui.horizontal(|ui| {
                    let ready = !draft.memo.trim().is_empty();
                    if ui
                        .add_enabled(ready, crate::style::primary("돌아보기 함에 담기", ready))
                        .clicked()
                    {
                        send = Some(json!({
                            "decided_at": draft.decided_at,
                            "kind": draft.kind,
                            "decided": draft.decided,
                            "context": draft.context,
                            "note": draft.memo.trim(),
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
    pub(crate) fn reflection_banner_ui(
        &mut self,
        ui: &mut egui::Ui,
        planner: &PlannerStatus,
        passed_up: &[PassedWindow],
    ) {
        if planner.reflection_due.is_none() {
            return;
        }
        let mut text = "돌아보기 할 때입니다.".to_string();
        if !planner.reflections.is_empty() {
            text.push_str(&format!(
                " 돌아보기 함에 {}개가 담겨 있습니다. 지난 시간표를 보며 메모를 적으면 AI가 고쳐야 할 규칙을 찾아 줍니다.",
                planner.reflections.len()
            ));
        }
        let windows = passed_up
            .iter()
            .filter(|window| a_rule_saves(window))
            .count();
        if windows > 0 {
            text.push_str(&format!(
                " 비싼 모델까지 넘어간 창이 {windows}개 있습니다. 프로그램 사용 규칙을 적어 두면 창 검사 비용이 줄 수 있습니다."
            ));
        }
        crate::style::notice(ui, crate::style::Tone::Information, text);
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
            "AI의 판단 옆에 있는 느낌표 아이콘을 누르거나 지난 시간표에서 다르게 했어야 할 시간의 칸을 눌러 메모를 적으면, 돌아보기 함에 \
             담깁니다. 담긴 것을 보고 AI가 생활 규칙, 할 일 조건, 프로그램 사용 규칙, AI 지시문 가운데 고쳐야 할 것을 \
             찾아 줍니다. 새 규칙의 글은 사용자가 직접 씁니다. 엄격 모드에서는 고쳐 쓴 규칙이 설정 탭의 변경처럼 예약되어 \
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
        self.reflection_refusals_ui(ui, &planner);
        self.passed_up_ui(ui, &status.passed_up, status.settings_protected);
    }

    /// The rules the user will not write; the AI does not point at them again.
    fn reflection_refusals_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        if planner.reflection_refusals.is_empty() {
            return;
        }
        let idle = !self.pending.load(Ordering::SeqCst);
        let mut forget = None;
        egui::CollapsingHeader::new(format!(
            "고치지 않기로 한 규칙 ({})",
            planner.reflection_refusals.len()
        ))
        .id_salt("reflection_refusals")
        .show(ui, |ui| {
            ui.small("AI가 같은 문제로 이 규칙을 다시 짚지 않습니다. 생각이 바뀌면 \"다시 짚어도 됨\"을 누르세요.");
            for refusal in planner.reflection_refusals.iter().rev() {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(local_text(refusal.at));
                    ui.label(&refusal.title);
                    if !refusal.reason.is_empty() {
                        ui.small(format!("\"{}\"", refusal.reason));
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("다시 짚어도 됨").small())
                        .clicked()
                    {
                        forget = Some(refusal.id.clone());
                    }
                });
            }
        });
        if let Some(id) = forget {
            self.send("reflection_refusal_remove", json!({ "id": id }));
        }
    }

    /// Step 4: the windows a larger model was asked about, for which the user may write a usage
    /// rule (the owner: "돌아보기에 이런 걸 쓰도록 유도할 수 있나").
    fn passed_up_ui(&mut self, ui: &mut egui::Ui, windows: &[PassedWindow], protected: bool) {
        let (saving, off_task): (Vec<&PassedWindow>, Vec<&PassedWindow>) =
            windows.iter().partition(|window| a_rule_saves(window));
        crate::style::section(ui, format!("4. 비싼 모델까지 넘어간 창 ({})", saving.len()));
        ui.small(
            "창 검사는 가장 싼 Haiku에게 먼저 묻고, Haiku가 딴짓으로 본 창만 더 비싼 Sonnet과 Opus에게 다시 묻습니다. \
             아래는 지난 14일 동안 다시 물어본 끝에 딴짓이 아니라고 나온 창입니다. 이런 창을 허용하는 프로그램 사용 규칙을 \
             직접 적어 두면 Haiku에서 바로 통과해서 비용이 줄 수 있습니다.",
        );
        if saving.is_empty() {
            ui.label("규칙을 적을 창이 없습니다.");
        }
        for window in saving.iter().take(WINDOWS_SHOWN) {
            self.passed_window_ui(ui, window, protected);
        }
        if saving.len() > WINDOWS_SHOWN {
            ui.small(format!(
                "{}개가 더 있습니다. 위의 창을 처리하면 나옵니다.",
                saving.len() - WINDOWS_SHOWN
            ));
        }
        if !off_task.is_empty() {
            egui::CollapsingHeader::new(format!(
                "Sonnet과 Opus도 딴짓으로 본 창 ({})",
                off_task.len()
            ))
            .id_salt("passed_up_off_task")
            .show(ui, |ui| {
                ui.small(
                    "막는 규칙을 적어도 비용은 줄지 않습니다. 창을 막기 전에는 늘 Opus까지 확인하기 때문입니다. \
                     AI가 잘못 막은 창이 있으면 허용하는 규칙을 적으세요.",
                );
                for window in off_task.iter().take(WINDOWS_SHOWN) {
                    self.passed_window_ui(ui, window, protected);
                }
            });
        }
    }

    /// One window of step 4, with the form for its rule once it is open.
    fn passed_window_ui(&mut self, ui: &mut egui::Ui, window: &PassedWindow, protected: bool) {
        let idle = !self.pending.load(Ordering::SeqCst);
        let mut settle = None;
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.strong(format!("{} — {}", window.process_name, window.title));
            ui.label(format!("하던 일: {}", window.task));
            let mut asked = format!("Sonnet {}번", window.to_sonnet);
            if window.to_opus > 0 {
                asked.push_str(&format!(", Opus {}번", window.to_opus));
            }
            let verdict = match window.verdict {
                Verdict::OnTask => "할 일에 맞음",
                Verdict::OffTask => "딴짓",
                Verdict::Unsure => "애매함",
                Verdict::NotRelated => "관계없음(통과)",
            };
            ui.weak(format!(
                "{asked} · 마지막 {} · {verdict}: {}",
                local_text(window.last_at),
                window.reason
            ));
            let state = &mut self.reflection;
            match &mut state.window_rule {
                Some(draft) if draft.id == window.id => {
                    ui.label("적용할 때");
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.when)
                            .desired_width(f32::INFINITY)
                            .hint_text("어떤 할 일에 쓰는 규칙인지, 예: 논문을 쓰는 경우"),
                    );
                    ui.label("규칙");
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.rule)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("무엇을 허용할지, 예: 논문 자료를 찾는 유튜브 강연은 허용"),
                    );
                    let ready =
                        idle && !draft.when.trim().is_empty() && !draft.rule.trim().is_empty();
                    let mut close = false;
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(ready, crate::style::primary("이 규칙 더하기", ready))
                            .clicked()
                        {
                            settle = Some(json!({
                                "ids": [window.id], "when": draft.when, "rule": draft.rule,
                            }));
                            close = true;
                        }
                        close |= ui.button("취소").clicked();
                        if protected {
                            ui.colored_label(ORANGE, "엄격 모드라서 예약됩니다(확인 질문 뒤 적용)");
                        } else {
                            ui.colored_label(GREEN, "바로 적용됩니다");
                        }
                    });
                    if close {
                        state.window_rule = None;
                    }
                }
                _ => {
                    ui.horizontal(|ui| {
                        if ui.button("규칙 쓰기").clicked() {
                            state.window_rule = Some(WindowRuleDraft {
                                id: window.id.clone(),
                                when: String::new(),
                                rule: String::new(),
                            });
                        }
                        if ui
                            .add_enabled(idle, egui::Button::new("규칙 필요 없음"))
                            .on_hover_text("이 할 일에서 이 창은 여기에 다시 나오지 않습니다.")
                            .clicked()
                        {
                            settle = Some(json!({ "ids": [window.id] }));
                        }
                    });
                }
            }
        });
        if let Some(parameters) = settle {
            self.send("passed_up_settle", parameters);
        }
    }

    /// Step 1, the period's timetable, seven days at a time; clicking a stretch says what should
    /// have been done then.
    fn reflection_timetable_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        crate::style::section(ui, "1. 지난 시간표에서 고칠 곳 담기");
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
        ui.small("칸을 누르면 그 시간에 대한 메모를 적습니다. 담은 칸은 주황색입니다.");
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
                self.reflection.memo.clear();
            }
        }
        self.reflection_selected_ui(ui);
    }

    /// The stretch clicked, and the user's words about it.
    fn reflection_selected_ui(&mut self, ui: &mut egui::Ui) {
        let Some(entry) = self.reflection.selected.clone() else {
            return;
        };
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
            ui.add(
                egui::TextEdit::multiline(&mut state.memo)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text(
                        "이 시간에 무엇을 했어야 했는지와 까닭, 예: 오전에 집중이 제일 잘 되는데 메일 정리로 날림. 논문을 썼어야 함",
                    ),
            );
            ui.horizontal(|ui| {
                let ready = !state.memo.trim().is_empty();
                if ui
                    .add_enabled(ready, crate::style::primary("돌아보기 함에 담기", ready))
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
                        "note": state.memo.trim(),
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
            ui.label(
                "비어 있습니다. AI 판단 옆의 느낌표 아이콘이나 위의 시간표 칸을 눌러 담습니다.",
            );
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
                ui.label(corrected(item));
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

    /// Step 3: the AI points at the rules that need mending, and the user writes them (the
    /// owner: "AI가 규칙 자체를 제안하기 보다는 \"고쳐야할 규칙\"을 제안하고 유저가 작성하도록
    /// 만들자"); then what applying them did.
    fn reflection_proposals_ui(
        &mut self,
        ui: &mut egui::Ui,
        planner: &PlannerStatus,
        protected: bool,
    ) {
        crate::style::section(ui, "3. 고쳐야 할 규칙");
        let idle = !self.pending.load(Ordering::SeqCst);
        let period = (
            self.reflection.from.trim().to_string(),
            self.reflection.to.trim().to_string(),
        );
        ui.horizontal_wrapped(|ui| {
            let ready = idle && !planner.reflections.is_empty();
            let label = if planner.reflection_proposals.is_some() {
                "고칠 규칙 다시 찾기"
            } else {
                "AI로 고칠 규칙 찾기"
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
            ui.small("AI를 한 번 부릅니다. AI는 어떤 규칙을 고쳐야 하는지만 찾고, 바로 바뀌는 것은 없습니다.");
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
            ui.label("AI가 고쳐야 할 규칙을 찾지 못했습니다.");
        }
        let evidence_text = |ids: &[String]| -> String {
            ids.iter()
                .filter_map(|id| planner.reflections.iter().find(|item| &item.id == id))
                .map(|item| {
                    // A timetable check's text starts with its time already.
                    let decided = if item.kind == ReflectionKind::Timetable {
                        corrected(item)
                    } else {
                        format!("{} {}", local_text(item.decided_at), corrected(item))
                    };
                    if item.note.is_empty() {
                        decided
                    } else {
                        format!("{decided} \"{}\"", item.note)
                    }
                })
                .collect::<Vec<_>>()
                .join(" · ")
        };
        let mut written = Vec::new();
        let mut refuse = None;
        for proposal in &answer.proposals {
            let before = as_it_is(planner, proposal);
            let rule = self
                .reflection
                .writing
                .entry(proposal.id.clone())
                .or_insert_with(|| before.clone());
            let refusing = &mut self.reflection.refusing;
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.strong(&proposal.title);
                ui.small(where_to(planner, proposal, &before));
                if !proposal.why.is_empty() {
                    ui.label(format!("왜: {}", proposal.why));
                }
                let evidence = evidence_text(&proposal.evidence);
                if !evidence.is_empty() {
                    ui.weak(format!("근거: {evidence}"));
                }
                write_rule_ui(ui, proposal.kind, &before, rule);
                // Always one line here, so the fields below stay in place while the user types.
                if is_written(proposal.kind, &before, rule) {
                    let (color, badge) = match proposal.kind {
                        ProposalKind::TodoEdit => {
                            (GREEN, "할 일 고치기와 같이 심사 범위 설정을 따릅니다")
                        }
                        _ if protected => (ORANGE, "엄격 모드라서 예약됩니다(확인 질문 뒤 적용)"),
                        _ => (GREEN, "바로 적용됩니다"),
                    };
                    ui.colored_label(color, badge);
                    written.push(rule.clone());
                } else {
                    ui.weak("아직 쓰지 않음");
                }
                match refusing {
                    Some((id, reason)) if *id == proposal.id => {
                        ui.add(
                            egui::TextEdit::singleline(reason)
                                .desired_width(f32::INFINITY)
                                .hint_text("고치지 않는 까닭(비워도 됩니다). AI가 다음에 참고합니다."),
                        );
                        let mut close = false;
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(idle, egui::Button::new("고치지 않기로 하기"))
                                .clicked()
                            {
                                refuse = Some(json!({ "id": proposal.id, "reason": reason }));
                                close = true;
                            }
                            close |= ui.button("취소").clicked();
                        });
                        if close {
                            *refusing = None;
                        }
                    }
                    _ => {
                        if ui
                            .button("이 규칙은 고치지 않기")
                            .on_hover_text(
                                "이 제안과 그 근거를 치우고, AI가 같은 문제로 다시 짚지 않게 합니다.",
                            )
                            .clicked()
                        {
                            *refusing = Some((proposal.id.clone(), String::new()));
                        }
                    }
                }
            });
        }
        if let Some(parameters) = refuse {
            self.send("reflection_refuse", parameters);
        }
        if !answer.not_ruled.is_empty() {
            let lines: Vec<String> = answer
                .not_ruled
                .iter()
                .map(|entry| format!("{} ({})", evidence_text(&entry.evidence), entry.why))
                .collect();
            ui.small(format!(
                "고칠 규칙을 찾지 못한 것: {}. 함에 남아서 다음 돌아보기에서 다시 봅니다.",
                lines.join(" / ")
            ));
        }
        if answer.proposals.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let ready = idle && !written.is_empty();
            if ui
                .add_enabled(
                    ready,
                    crate::style::primary(format!("고쳐 쓴 규칙 {}개 적용", written.len()), ready),
                )
                .clicked()
            {
                self.send("reflection_apply", json!({ "written": written }));
            }
            ui.small(
                "글을 고친 것만 적용됩니다. 적용한 규칙의 근거는 함에서 빠지고, 아직 쓰지 않은 것의 근거는 함에 남아서 \
                 다음에 다시 찾을 수 있습니다. 적용한 뒤 시뮬레이션 돌려보기로 다시 돌려 볼 수 있습니다.",
            );
        });
    }

    /// A new answer: nothing is written yet.
    fn take_proposals(&mut self, answer: &ReflectionProposals) {
        if self.reflection.proposals_at == Some(answer.at) {
            return;
        }
        self.reflection.proposals_at = Some(answer.at);
        self.reflection.writing.clear();
        self.reflection.refusing = None;
    }
}

/// The rule as it is now, which the user's writing starts from (empty when it is missing).
fn as_it_is(planner: &PlannerStatus, proposal: &RuleProposal) -> WrittenRule {
    let mut rule = WrittenRule {
        id: proposal.id.clone(),
        ..Default::default()
    };
    match proposal.kind {
        ProposalKind::LifeRules | ProposalKind::AppointmentRules | ProposalKind::Instruction => {
            rule.text = proposal.current.clone();
        }
        ProposalKind::UsageRule => {
            if let Some(usage_rule) = planner
                .usage_rules
                .iter()
                .find(|usage_rule| usage_rule.id == proposal.which)
            {
                rule.text = usage_rule.rule.clone();
                rule.when = usage_rule.when.clone();
            }
        }
        ProposalKind::TodoEdit => {
            if let Some(todo) = planner
                .open_todos
                .iter()
                .find(|todo| todo.id == proposal.todo_id)
            {
                rule.text = todo.constraints.clone();
                rule.estimate_minutes = todo.estimate_minutes.unwrap_or(0);
                rule.priority = todo.priority;
            }
        }
    }
    rule
}

/// Has the user written something else than what is there?
fn is_written(kind: ProposalKind, before: &WrittenRule, rule: &WrittenRule) -> bool {
    let changed = rule.text.trim() != before.text.trim()
        || rule.when.trim() != before.when.trim()
        || rule.estimate_minutes != before.estimate_minutes
        || rule.priority != before.priority;
    let complete = match kind {
        ProposalKind::UsageRule => !rule.text.trim().is_empty() && !rule.when.trim().is_empty(),
        ProposalKind::TodoEdit => true,
        _ => !rule.text.trim().is_empty(),
    };
    changed && complete
}

/// Where the rule is, or where it is missing.
fn where_to(planner: &PlannerStatus, proposal: &RuleProposal, before: &WrittenRule) -> String {
    let place = match proposal.kind {
        ProposalKind::LifeRules => "생활 규칙".to_string(),
        ProposalKind::AppointmentRules => "약속 규칙".to_string(),
        ProposalKind::UsageRule => "프로그램 사용 규칙".to_string(),
        ProposalKind::Instruction => format!(
            "AI 지시문 \"{}\"",
            task_planner::reflection::INSTRUCTION_KEYS
                .iter()
                .find(|(key, _)| *key == proposal.which)
                .map_or(proposal.which.as_str(), |(_, label)| *label)
        ),
        ProposalKind::TodoEdit => {
            return format!(
                "고칠 곳: 할 일 \"{}\"의 조건, 예상 시간, 중요도",
                planner
                    .open_todos
                    .iter()
                    .find(|todo| todo.id == proposal.todo_id)
                    .map_or(proposal.todo_id.as_str(), |todo| todo.title.as_str())
            )
        }
    };
    if before.text.is_empty() {
        format!("{place}에 아직 없는 규칙입니다")
    } else {
        format!("고칠 곳: {place}")
    }
}

/// The fields the user writes the rule in, with the rule as it is now above them.
fn write_rule_ui(
    ui: &mut egui::Ui,
    kind: ProposalKind,
    before: &WrittenRule,
    rule: &mut WrittenRule,
) {
    let text_field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
        ui.add(
            egui::TextEdit::multiline(text)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text(hint),
        );
    };
    match kind {
        ProposalKind::LifeRules | ProposalKind::AppointmentRules | ProposalKind::Instruction => {
            if before.text.is_empty() {
                ui.label("더할 규칙");
                text_field(ui, &mut rule.text, "새 규칙을 직접 적으세요");
            } else {
                ui.label(format!("지금: {}", before.text));
                text_field(ui, &mut rule.text, "이 문장을 바꿀 글을 적으세요");
            }
        }
        ProposalKind::UsageRule => {
            if !before.text.is_empty() {
                ui.label(format!("지금: {} → {}", before.when, before.text));
            }
            ui.label("적용할 때");
            ui.add(
                egui::TextEdit::singleline(&mut rule.when)
                    .desired_width(f32::INFINITY)
                    .hint_text("어떤 할 일에 쓰는 규칙인지, 예: 공부일 경우"),
            );
            ui.label("규칙");
            text_field(
                ui,
                &mut rule.text,
                "그런 할 일을 하는 동안 무엇을 허용하거나 막을지",
            );
        }
        ProposalKind::TodoEdit => {
            ui.label("조건(비우면 그대로)");
            text_field(
                ui,
                &mut rule.text,
                "언제, 어디서, 무엇이 있어야 할 수 있는지",
            );
            ui.horizontal(|ui| {
                ui.label("예상 시간(분)");
                ui.add(egui::DragValue::new(&mut rule.estimate_minutes).range(0..=6000));
                ui.label("중요도");
                ui.add(egui::DragValue::new(&mut rule.priority).range(0..=5));
                ui.small("0 = 그대로");
            });
        }
    }
}
