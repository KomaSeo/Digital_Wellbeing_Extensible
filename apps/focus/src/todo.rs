//! Responsibility: Draw the To-do tab: what to do now (progress, notes and steps, asking for a
//! change), the to-do list (details, adding, editing and removing through the AI), the
//! appointments (added through the AI, fixed at their time), today's plan and summary,
//! finished to-dos, and the log of requests.
//!
//! The app runs all day; the user-facing name of the AI checks is "daily wellbeing".
//! Every change of the list goes to the planner's AI (`todo_change`); when it says no or
//! cannot answer, the user may schedule the change anyway (`todo_change_schedule`), which
//! takes effect after the to-do change confirmations set in the Settings tab (by default three,
//! two hours apart). Notes and steps
//! change nothing the rules depend on and are saved at once (`task_notes_put`).

mod appointment_calendar;
mod graph;
mod outline_list;
mod split;

use crate::{ChangeChoice, FocusApp, Tab, GREEN, RED};
use agent_api::user_api::{call, Status};
use chrono::{DateTime, Local, NaiveDate, NaiveTime, Utc};
use eframe::egui;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use task_planner::outline::Outline;
use task_planner::time::{todo_time, TodoTime};
use task_planner::{
    AppointmentInput, ChangeKind, CheatMode, MissCause, PlannerStatus, TaskNotes, TaskStep,
    TodoChange, TodoChangeRecord, TodoItem, WhenTimeIsUp,
};

/// Shown while there are to-dos but nothing is assigned.
const WAITING_TEXT: &str =
    "지금 할 일이 없습니다. 준비되면 \"할 일 받기\"를 누르세요. AI가 지금 맞는 할 일을 \
     하나 또는 여러 개 보여 주고, 하나를 시작할 때부터 시간이 갑니다.";

const YELLOW: egui::Color32 = egui::Color32::from_rgb(200, 150, 40);

/// Where the thread asking for "빈칸 자동 채우기" leaves the agent's answer.
type FillAnswer = std::sync::Arc<parking_lot::Mutex<Option<Result<serde_json::Value, String>>>>;

/// Responsibility: Name the pages of the To-do tab (the owner: "할일 탭의 할일 목록, 약속,
/// 기다리는 일을 서로 다른 탭으로 만들어줘").
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum TodoPage {
    #[default]
    List,
    Appointments,
    Waiting,
}

/// Responsibility: Keep what the user types into the To-do tab's forms.
#[derive(Default)]
pub struct TodoUiState {
    /// The page of the To-do tab in view.
    page: TodoPage,
    /// "빈칸 자동 채우기": the AI's answer while it is coming (the request runs on its own
    /// thread so the window keeps drawing), and the last error.
    fill: Option<FillAnswer>,
    fill_message: Option<(bool, String)>,
    /// The to-do whose edit form asked (`None`: the add form): the answer goes nowhere else.
    fill_for: Option<String>,
    /// What the user writes about their situation next to "할 일 받기"; `None` until it is
    /// filled from the last one the planner kept.
    situation: Option<String>,
    /// The to-do whose details are open in the list.
    expanded: Option<String>,
    /// Groups folded shut in the list.
    collapsed: BTreeSet<String>,
    /// Show only the to-dos that can start now (and the groups holding them).
    ready_only: bool,
    /// The list as a graph (boxes and arrows) instead of an outline.
    graph_view: bool,
    /// The arrow the user clicked in the graph, to take away: what waits, and what it waits
    /// for.
    removing_order: Option<(String, String)>,
    /// How tall the opened box in the graph was last time it was drawn.
    opened_box_height: f32,
    /// The part of the graph's canvas in view.
    graph: graph::GraphView,
    /// What the user is dragging in the graph.
    graph_drag: Option<graph::GraphDrag>,
    /// Boxes the user just put somewhere: shown there until the planner has the place.
    graph_moved: BTreeMap<String, task_planner::GraphPlace>,
    /// Places not sent to the agent yet (one request at a time).
    graph_unsent: BTreeMap<String, task_planner::GraphPlace>,
    /// Add (when `editing` is `None`) or edit form.
    form: TodoForm,
    form_open: bool,
    /// The to-do the form edits; `None` = adding.
    editing: Option<String>,
    /// The to-do the user is asking to remove, and why.
    removing: Option<String>,
    remove_reason: String,
    /// The change whose answer has its window open, and since when; and the last one whose
    /// window was closed.
    answer_shown: Option<(String, std::time::Instant)>,
    answer_closed: Option<String>,
    /// The settings are not protected yet: editing and removing a to-do take effect at once,
    /// without the AI (set each frame from the status).
    without_review: bool,
    /// Which kinds of to-do change the AI reviews now: in strict mode the owner's switches,
    /// in the setup stage none.
    ai_reviews: task_planner::TodoReviews,
    /// Adding an appointment goes to the AI (the owner's switch; on by default, and in force
    /// outside strict mode too).
    appointment_reviewed: bool,
    /// Notes and steps being edited, for this to-do.
    notes_for: Option<String>,
    notes: TaskNotes,
    /// The notes as the agent had them when they were loaded or last saved: when the agent's
    /// change (a split took steps away) and nothing is being edited, they are loaded again.
    notes_base: TaskNotes,
    /// The notes last sent to the agent and when, until the agent's copy shows them: meanwhile
    /// its older copy is not an agent's change (it used to bring the old steps back for up to
    /// two status polls, so a ticked step looked unticked for seconds).
    notes_sent: Option<(TaskNotes, std::time::Instant)>,
    new_step: String,
    appointment_form: AppointmentForm,
    appointment_form_open: bool,
    /// The appointment the form edits; `None` = adding.
    appointment_editing: Option<String>,
    /// Why the current to-do went over its estimate, chosen with "다 못 했다".
    miss_cause: Option<MissCause>,
    /// With "그 밖의 이유": how many more minutes it needs (0: not given).
    more_minutes: u32,
    /// With "잘 몰랐다": put an "알아보기" to-do in front of it, of this many minutes.
    look_into: bool,
    look_into_minutes: u32,
    /// The Work tab's "예상 다시 적기": the new estimate, in minutes.
    new_estimate: u32,
    /// The form for something to wait for, added by hand.
    waiting_form_open: bool,
    waiting_title: String,
    waiting_check_on: String,
    /// The "할 일로 나누기" window, while it is open.
    split: Option<split::SplitWindow>,
    /// The appointments' calendar: its grid, its first day (`None`: today), and the
    /// appointment clicked in it; or the list instead.
    appointment_grid: crate::week_grid::WeekGrid,
    appointment_first_day: Option<NaiveDate>,
    appointment_opened: Option<String>,
    appointment_list_view: bool,
    /// The form was just opened from the calendar: scroll to it once.
    appointment_scroll_to_form: bool,
}

/// Responsibility: Hold the fields of an appointment as the user types them.
#[derive(Default, Clone)]
struct AppointmentForm {
    title: String,
    notes: String,
    /// "오늘", "금요일", "11/5" (as for deadlines).
    date: String,
    /// "14:00", "오후 2시", "2시 30분".
    start: String,
    end: String,
    reason: String,
    /// The weekdays it repeats on (index 0 = Monday); none: it takes place once.
    repeat: [bool; 7],
}

impl AppointmentForm {
    /// The form filled with `appointment`, for editing it or sending it again.
    fn filled(appointment: &AppointmentInput, reason: &str) -> Self {
        let start = appointment.start.with_timezone(&Local);
        let end = appointment.end.with_timezone(&Local);
        Self {
            title: appointment.title.clone(),
            notes: appointment.notes.clone(),
            date: start.format("%Y-%m-%d").to_string(),
            start: start.format("%H:%M").to_string(),
            end: end.format("%H:%M").to_string(),
            reason: reason.to_string(),
            repeat: std::array::from_fn(|weekday| {
                appointment.repeat_weekdays.contains(&(weekday as u8))
            }),
        }
    }

    /// The checked weekdays (0 = Monday).
    fn repeat_weekdays(&self) -> Vec<u8> {
        (0..7u8)
            .filter(|weekday| self.repeat[usize::from(*weekday)])
            .collect()
    }

    /// Start and end in UTC; an end earlier than the start is on the next day.
    fn times(&self) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let date = task_planner::parse_deadline(&self.date, Local::now().date_naive())?;
        let start = parse_clock(&self.start)?;
        let end = parse_clock(&self.end)?;
        let local = |time: NaiveTime, day: NaiveDate| {
            day.and_time(time)
                .and_local_timezone(Local)
                .earliest()
                .map(|local_time| local_time.with_timezone(&Utc))
        };
        let end_day = if end <= start { date.succ_opt()? } else { date };
        Some((local(start, date)?, local(end, end_day)?))
    }
}

/// A clock time as written: "14:00", "14시", "2시 30분", "오후 2시", "오전 9시 반".
pub(crate) fn parse_clock(text: &str) -> Option<NaiveTime> {
    task_planner::parse_clock(text)
}

/// "AI가 정함" / "예" / "아니요" for whether something is done away from the computer.
/// Responsibility: Name a step being dragged to another place in its to-do's list.
#[derive(Clone)]
struct DraggedStep {
    todo_id: String,
    index: usize,
}

/// Responsibility: Hold the fields of a to-do as the user types them; empty ones take the
/// defaults (adding) or stay as they are (editing). "빈칸 자동 채우기" asks the AI for them.
#[derive(Default, Clone)]
struct TodoForm {
    title: String,
    notes: String,
    /// What matters for picking it (when, where, with what).
    constraints: String,
    deadline: String,
    /// 0 = the default (adding) / keep (editing).
    priority: u8,
    /// 0 = none (adding) / keep (editing).
    estimate_minutes: u32,
    /// A routine: it stays on the list when finished.
    repeat: bool,
    reason: String,
    /// A group ("묶음") rather than a to-do; set when it is added.
    group: bool,
    /// The group it goes in (`None`: at the top) and what it waits for.
    parent: Option<String>,
    after: Vec<String>,
    /// Editing: where it was and what it waited for, so only a change of them is sent.
    original_parent: Option<String>,
    original_after: Vec<String>,
}

impl TodoForm {
    /// The deadline as written ("이틀 뒤", "금요일 18시", "11/5 14:00", "2026-11-05"), read as
    /// a date and, when one is written, a time of day.
    fn deadline_at(&self) -> Option<(NaiveDate, Option<NaiveTime>)> {
        task_planner::parse_deadline_at(&self.deadline, Local::now().date_naive())
    }

    fn deadline_date(&self) -> Option<NaiveDate> {
        self.deadline_at().map(|(date, _)| date)
    }

    /// What the deadline was read as: "2026-11-05 (목)", "2026-11-05 (목) 18:00".
    fn deadline_preview(&self) -> Option<String> {
        self.deadline_at().map(|(date, time)| {
            let day = format!(
                "{} ({})",
                date.format("%Y-%m-%d"),
                crate::timetable::weekday_korean(date)
            );
            match time {
                Some(time) => format!("{day} {}", time.format("%H:%M")),
                None => day,
            }
        })
    }

    /// The to-do as the planner's `ProposalInput`. Editing sends the group and what it waits
    /// for only when they changed (`""`: to the top).
    fn draft(&self, editing: bool) -> serde_json::Value {
        let mut draft = json!({
            "title": self.title.trim(),
            "notes": self.notes.trim(),
            "constraints": self.constraints.trim(),
            "deadline": self.deadline_date(),
            "deadline_time": self.deadline_at().and_then(|(_, time)| time),
            "priority": (self.priority > 0).then_some(self.priority),
            "estimate_minutes": (self.estimate_minutes > 0).then_some(self.estimate_minutes),
            "repeat": self.repeat,
            "group": self.group,
        });
        if !editing {
            draft["parent"] = json!(self.parent);
            draft["after"] = json!(self.after);
        } else {
            if self.parent != self.original_parent {
                draft["parent"] = json!(self.parent.clone().unwrap_or_default());
            }
            if self.after != self.original_after {
                draft["after"] = json!(self.after);
            }
        }
        draft
    }
}

impl FocusApp {
    /// What both tabs show first: a scheduled update waiting for an answer, and the setup
    /// stage's notice.
    fn planner_header_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        self.todo_ui.without_review = !status.settings_protected;
        self.todo_ui.ai_reviews = match &status.planner {
            Some(planner) if status.settings_protected => planner.todo_reviews,
            _ => task_planner::TodoReviews::default(),
        };
        self.todo_ui.appointment_reviewed = status
            .planner
            .as_ref()
            .is_none_or(|planner| planner.todo_reviews.appointment_add);
        if status.settings_questions_due > 0 {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    RED,
                    "예약된 업데이트가 답을 기다립니다: 이 업데이트가 정말 맞나요?",
                );
                if ui.link("설정 탭에서 답하기").clicked() {
                    self.tab = Tab::Settings;
                }
            });
            ui.separator();
        }
        if !status.settings_protected {
            // Setup: anyone can change anything at once until the settings are protected.
            let scheduled = status.settings_protection_scheduled.as_ref();
            let paused = scheduled.is_some_and(|scheduled| scheduled.paused_at.is_some());
            let banner = match scheduled.and_then(|scheduled| scheduled.since) {
                Some(again) if paused => format!(
                    "엄격 모드 일시 정지 중: {}에 저절로 다시 켜집니다. 그때까지는 어떤 변경이든 바로 \
                     적용됩니다.",
                    again.with_timezone(&Local).format("%m-%d %H:%M")
                ),
                Some(start) => format!(
                    "설정 단계: 엄격 모드가 {}에 켜집니다. 그때까지는 어떤 변경이든 바로 적용됩니다.",
                    start.with_timezone(&Local).format("%m-%d %H:%M")
                ),
                None => "설정 단계: 아직 엄격 모드를 켜지 않아서, 어떤 변경이든 바로 적용됩니다."
                    .to_string(),
            };
            crate::style::notice(ui, crate::style::Tone::Warning, &banner);
            let link = if paused {
                "설정 탭에서 지금 다시 켜기"
            } else {
                "설정 탭에서 엄격 모드 켜기"
            };
            if ui.link(link).clicked() {
                self.tab = Tab::Settings;
                self.settings.show_protection();
            }
        }
    }

    /// The Work tab ("일하기"): the task the AI picked, its notes and asking for a change. The
    /// list itself is managed in the To-do tab (the owner's request: "할 일 목록 관리와 일 하기를
    /// 분리").
    pub(crate) fn work_tab(&mut self, ui: &mut egui::Ui, status: &Status) {
        self.planner_header_ui(ui, status);
        let planner = status.planner.clone();
        crate::style::section(ui, "데일리 웰빙");
        self.split_window_ui(ui.ctx());
        if let Some(planner) = &planner {
            self.reflection_banner_ui(ui, planner);
            self.cheat_ui(ui, planner);
            off_strict_hours_ui(ui, planner);
        }
        // An appointment runs even when the list is empty.
        match planner
            .clone()
            .filter(|planner| planner.active || planner.assignment.is_some())
        {
            Some(planner) => self.now_ui(ui, status, &planner),
            None => self.empty_list_ui(ui, status),
        }
        self.states_ui(ui, status);
        if !status.blocked.is_empty() {
            ui.horizontal(|ui| {
                ui.label(format!(
                    "지금 {}개가 차단되어 있습니다.",
                    status.blocked.len()
                ));
                if ui.link("차단 탭 보기").clicked() {
                    self.tab = Tab::Blocking;
                }
            });
        }
    }

    /// Cheat time while it runs: what is left and a button to end it early. It is started in
    /// the Settings tab, not here (the owner: "치팅 버튼을 일하기가 아니라 설정 창에 추가해줄래?
    /// 뭔가 치팅을 권장하는 느낌이 드네"), so nothing shows when it does not run.
    fn cheat_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let cheat = &planner.cheat;
        let idle = !self.pending.load(Ordering::SeqCst);
        if let Some(running) = &cheat.running {
            let minutes_left = (running.until - Utc::now()).num_minutes().max(0) + 1;
            crate::style::notice(
                ui,
                crate::style::Tone::Information,
                format!(
                    "비상 사용 중입니다. {}에 끝납니다({} 남음). 비상 사용 중에는 AI의 창 검사와 AI가 건 \
                     차단이 쉬고, 엄격 모드에서도 화면을 덮지 않습니다.{}",
                    local_time(running.until),
                    minutes_text(minutes_left),
                    if running.paused_task {
                        " 하던 일은 일시 정지했고, 비상 사용이 끝나면 저절로 다시 시작합니다."
                    } else if planner
                        .assignment
                        .as_ref()
                        .is_some_and(|assignment| assignment.appointment_id.is_some())
                    {
                        " 약속은 멈추지 않으므로 끝나는 시각이 늦춰지지 않습니다."
                    } else {
                        ""
                    }
                ),
            );
            if ui
                .add_enabled(idle, egui::Button::new("비상 사용 끝내기"))
                .on_hover_text(if cheat.mode == CheatMode::Times {
                    "이 시간대의 비상 사용이 지금 끝납니다. 다음 시간대에 다시 저절로 시작합니다."
                } else {
                    "쓰지 않은 비상 사용 시간은 그대로 남습니다."
                })
                .clicked()
            {
                self.send("cheat_end", json!({}));
            }
            ui.separator();
        }
    }

    /// The To-do tab: the to-do list (adding, editing, removing), the appointments and what the
    /// user waits for, each on a page of its own.
    pub(crate) fn todo_tab(&mut self, ui: &mut egui::Ui, status: &Status) {
        self.planner_header_ui(ui, status);
        let Some(planner) = status.planner.clone() else {
            ui.label("할 일 플래너에 연결하는 중…");
            return;
        };
        self.split_window_ui(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            let todo_count = planner.open_todos.iter().filter(|todo| !todo.group).count();
            for (page, label) in [
                (TodoPage::List, format!("할 일 목록 ({todo_count})")),
                (
                    TodoPage::Appointments,
                    format!("약속 ({})", planner.appointment_list.len()),
                ),
                (
                    TodoPage::Waiting,
                    format!("기다리는 일 ({})", planner.waiting.len()),
                ),
            ] {
                ui.selectable_value(&mut self.todo_ui.page, page, label);
            }
        });
        ui.add_space(4.0);
        match self.todo_ui.page {
            TodoPage::List => self.list_ui(ui, &planner),
            TodoPage::Appointments => self.appointments_ui(ui, &planner),
            TodoPage::Waiting => self.waiting_ui(ui, &planner),
        }
        self.closed_answer_ui(ui);
        self.answer_window_ui(ui.ctx());
    }

    /// Nothing on the to-do list: the AI has nothing to pick from. The user adds to-dos; they
    /// never type what to do themselves.
    fn empty_list_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        ui.label(
            "할 일 목록이 비어 있습니다. 할 일 탭의 \"+ 할 일 추가\"로 할 일을 넣으세요. 쉬기와 놀기도 할 \
             일로 넣을 수 있습니다. 할 일이 생기면 AI가 생활 규칙에 맞춰 지금 할 일을 고릅니다.",
        );
        if ui.link("할 일 탭 열기").clicked() {
            self.tab = Tab::Todo;
            self.todo_ui.page = TodoPage::List;
        }
        // A task typed in an older version may still be running.
        if status.session_active && !status.task.trim().is_empty() {
            let idle = !self.pending.load(Ordering::SeqCst);
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(GREEN, "AI 검사 켜짐");
                ui.label(format!("지금 하는 일: {}", status.task));
                if ui
                    .add_enabled(idle, egui::Button::new("AI 검사 멈추기"))
                    .clicked()
                {
                    self.send("stop_session", json!({}));
                }
            });
        }
    }

    /// What "할 일 받기" offers: a card for each candidate, also when there is only one, with
    /// the AI's reason (the owner: "해야할 일이 하나일 때도 고르는 창이 나오도록 통일하고,
    /// 하나만 추천하는 이유 … 가 나오도록 해줘").
    fn choice_ui(
        &mut self,
        ui: &mut egui::Ui,
        status: &Status,
        planner: &PlannerStatus,
        choice: &task_planner::choice::Choice,
    ) {
        let idle = !self.pending.load(Ordering::SeqCst);
        let single = choice.candidates.len() == 1;
        ui.heading(if single {
            "지금은 이 일을 하세요"
        } else {
            "지금은 이 중 하나를 골라 하세요"
        });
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
                let label = format!("이걸로 하기 ({})", minutes_text(candidate.minutes.into()));
                if ui
                    .add_enabled(idle, crate::style::primary(label, idle))
                    .clicked()
                {
                    picked = Some(json!({ "todo_id": candidate.todo_id }));
                }
            });
        }
        ui.horizontal(|ui| {
            if !single
                && ui
                    .add_enabled(idle, egui::Button::new("AI가 하나 골라 주기"))
                    .on_hover_text("AI가 가장 먼저 꼽은 맨 위의 일을 시작합니다.")
                    .clicked()
            {
                picked = Some(json!({}));
            }
            if !idle {
                ui.spinner();
                ui.label("시작하는 중…");
            }
        });
        let covered = status.lockdown.is_some();
        ui.small(if covered {
            "고를 때까지 시간은 흐르지 않고, 이 앱이 화면을 덮습니다."
        } else {
            "고를 때까지 시간은 흐르지 않습니다."
        });
        if let Some(params) = picked {
            self.send("choose", params);
        }
    }

    /// The running task came from an offer of several: who picked it, and "다시 고르기" in the
    /// first minutes.
    fn choose_again_ui(
        &mut self,
        ui: &mut egui::Ui,
        planner: &PlannerStatus,
        choice: &task_planner::choice::Choice,
    ) {
        let count = choice.candidates.len();
        if count < 2 {
            return;
        }
        ui.colored_label(
            GREEN,
            if choice.by_user {
                format!("후보 {count}개 가운데 직접 고른 일입니다.")
            } else {
                format!("후보 {count}개 가운데 AI가 고른 일입니다.")
            },
        );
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
                "같은 후보가 다시 나옵니다. 지금까지 이 일에 쓴 시간은 그대로 기록됩니다. 처음 고른 \
                 뒤 5분 동안만 할 수 있습니다.",
            )
            .clicked()
        {
            self.send("choose_again", json!({}));
        }
    }

    /// What the planner assigned, its progress, notes and steps, and asking for a change.
    fn now_ui(&mut self, ui: &mut egui::Ui, status: &Status, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        // A paused task is shown too: the window check rests while it is paused.
        let assignment = planner
            .assignment
            .as_ref()
            .filter(|assignment| status.session_active || assignment.paused_since.is_some());
        let Some(assignment) = assignment else {
            if let Some(choice) = &planner.choice {
                self.choice_ui(ui, status, planner, choice);
                return;
            }
            crate::style::notice(ui, crate::style::Tone::Information, WAITING_TEXT);
            let off_strict_hours = planner.strict_hours.limited && !planner.strict_hours.strict_now;
            if status.settings_protected && planner.cheat.running.is_none() && !off_strict_hours {
                ui.colored_label(
                    RED,
                    "할 일을 받기 전까지는 이 앱이 화면을 덮습니다. 다른 앱은 닫지 않고 그대로 둡니다.",
                );
            }
            // The user's situation in their own words, for the AI that picks (kept until
            // changed, and used again by "다른 일 받기").
            let situation = self
                .todo_ui
                .situation
                .get_or_insert_with(|| planner.situation.clone());
            ui.label("지금 상황(선택)");
            ui.add(
                egui::TextEdit::multiline(situation)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("예: 카페에서 노트북만 있음, 1시간 뒤 약속, 조금 피곤함"),
            );
            ui.small("적은 상황은 AI가 할 일을 고를 때 함께 보고, 바꿀 때까지 남습니다.");
            ui.horizontal(|ui| {
                let ready = idle;
                if ui
                    .add_enabled(ready, crate::style::primary("할 일 받기", ready))
                    .clicked()
                {
                    let situation = self.todo_ui.situation.clone().unwrap_or_default();
                    self.send("assign", json!({ "situation": situation }));
                }
                if !idle {
                    ui.spinner();
                    ui.label("AI가 할 일을 고르는 중…");
                }
            });
            return;
        };
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            if let Some(todo_id) = assignment.todo_id.as_deref() {
                let outline = Outline::new(&planner.open_todos);
                let path = outline.path_text(todo_id);
                if !path.is_empty() {
                    ui.colored_label(outline_list::BLUE, path);
                }
            }
            ui.strong(&assignment.task);
            let assignment_key = format!("a{}", assignment.at.timestamp());
            ui.horizontal_wrapped(|ui| {
                ui.small(format!(
                    "{} — {}부터",
                    assignment.why,
                    local_time(assignment.at)
                ));
                self.flag_button_ui(
                    ui,
                    assignment_key.clone(),
                    task_planner::reflection::ReflectionKind::Pick,
                    assignment.at,
                    match assignment.until {
                        Some(until) => format!(
                            "{} ({}분)",
                            assignment.task,
                            (until - assignment.at).num_minutes()
                        ),
                        None => assignment.task.clone(),
                    },
                    format!("AI 이유: {}", assignment.why),
                );
            });
            self.flag_form_ui(ui, &assignment_key);
            if let Some(choice) = &assignment.choice {
                self.choose_again_ui(ui, planner, choice);
            }
            // What the window check follows while this task runs, chosen when it started (the
            // owner: "할 일을 시작할 때 이 프로그램 사용 규칙이 해당되는지 판단").
            if !planner.usage_rules.is_empty() {
                match &assignment.usage_rules {
                    Some(chosen) => ui.small(format!(
                        "이 일에 적용되는 프로그램 사용 규칙: {}",
                        usage_rules_text(chosen, &planner.usage_rules)
                    )),
                    None => ui.small(
                        "이 일에 적용되는 프로그램 사용 규칙: AI가 아직 고르지 못해서 어느 규칙도 적용하지 않습니다. 2분마다 다시 묻습니다.",
                    ),
                };
            }
            // The to-do as the user wrote it, under what the AI made of it (the owner: "일 하기
            // 창에서 AI 지시문 및 판단 결과만 나오는 데 할 일의 원문도 뜨게 만들어줘").
            if let Some(todo) = assignment.todo_id.as_deref().and_then(|todo_id| {
                planner.open_todos.iter().find(|todo| todo.id == todo_id)
            }) {
                egui::CollapsingHeader::new(format!("할 일 원문: {}", todo.title))
                    .id_salt(("todo_original", &todo.id))
                    .default_open(true)
                    .show(ui, |ui| {
                        if !todo.notes.is_empty() {
                            ui.label(format!("메모: {}", todo.notes));
                        }
                        if !todo.constraints.is_empty() {
                            ui.label(format!("조건: {}", todo.constraints));
                        }
                        let time = current_time(planner, todo);
                        let left = match time.remaining {
                            Some(remaining) if time.from_steps => {
                                format!(" · 남은 예상 {}(단계 기준)", minutes_text(remaining))
                            }
                            _ => String::new(),
                        };
                        ui.small(format!(
                            "마감 {} · 중요도 {} · 예상 {} · 들인 시간 {}{left}",
                            deadline_text(todo).unwrap_or_else(|| "없음".into()),
                            todo.priority,
                            todo.estimate_minutes
                                .map_or("없음".into(), |minutes| minutes_text(minutes as i64)),
                            minutes_text(time.spent),
                        ));
                    });
                self.over_estimate_ui(ui, planner, todo);
            }
            if let Some(todo_id) = assignment.todo_id.as_deref() {
                let unlocked = unlocked_by(&planner.open_todos, todo_id);
                if !unlocked.is_empty() {
                    ui.small(format!(
                        "이 일이 끝나면 {}을(를) 받을 수 있게 됩니다.",
                        unlocked.join(", ")
                    ));
                }
            }
            if let Some(until) = assignment.until {
                // A paused task's time stands still.
                let clock = assignment.paused_since.unwrap_or_else(Utc::now);
                let total = (until - assignment.at).num_seconds().max(1) as f32;
                let elapsed = (clock - assignment.at).num_seconds().max(0) as f32;
                let minutes_left = (until - clock).num_minutes();
                // Up the moment `until` passes (whole minutes alone would say "0분 남음" for the
                // first minute after it, while the agent already asks for the report).
                let running = clock < until;
                ui.add(egui::ProgressBar::new((elapsed / total).min(1.0)).text(
                    if running {
                        format!(
                            "{}까지 · {} 남음",
                            local_time(until),
                            minutes_text(minutes_left)
                        )
                    } else {
                        format!("{}에 시간이 다 되었습니다", local_time(until))
                    },
                ));
                if running {
                    ui.small(
                        "시간이 다 되면 끝냈는지 보고합니다. 다음 할 일은 보고한 뒤 \"할 일 받기\"로 \
                         받습니다.",
                    );
                } else {
                    ui.colored_label(
                        RED,
                        "시간이 다 되었습니다. 아래 \"변경 요청\"에서 끝냈는지, 다 못 했는지, 시간이 더 \
                         필요한지 알려 주세요. 보낼 때까지 다음 할 일을 받지 않고, 엄격 모드에서는 이 앱이 \
                         화면을 덮습니다.",
                    );
                }
            }
            // The user may pause the task (not an appointment, nor a task whose time is up).
            if assignment.appointment_id.is_none() {
                let ready = !self.pending.load(Ordering::SeqCst);
                match assignment.paused_since {
                    Some(_) if planner.cheat.running.is_some() => {
                        ui.colored_label(
                            YELLOW,
                            "비상 사용 동안 일시 정지했습니다. 비상 사용이 끝나면 저절로 다시 \
                             시작하고, 멈춘 만큼 끝나는 시각이 늦춰집니다.",
                        );
                        if ui
                            .add_enabled(ready, egui::Button::new("비상 사용 끝내고 다시 시작"))
                            .clicked()
                        {
                            self.send("unpause_task", json!({}));
                        }
                    }
                    Some(_)
                        if planner.strict_hours.limited && !planner.strict_hours.strict_now =>
                    {
                        ui.colored_label(
                            YELLOW,
                            "엄격 시간대 밖이라서 일시 정지했습니다. 엄격 시간대가 다시 시작하면 \
                             저절로 다시 시작하고, 멈춘 만큼 끝나는 시각이 늦춰집니다.",
                        );
                        if ui
                            .add_enabled(ready, egui::Button::new("지금 다시 시작"))
                            .clicked()
                        {
                            self.send("unpause_task", json!({}));
                        }
                    }
                    Some(since) => {
                        ui.colored_label(
                            YELLOW,
                            format!(
                                "{}부터 일시 정지 중입니다. 다시 시작하면 멈춘 만큼 끝나는 시각이 \
                                 늦춰집니다. 일시 정지 중에는 창 검사도 쉬고, 이미 걸린 차단은 \
                                 남습니다. 엄격 모드에서는 일시 정지 중에 Focus 앱이 화면을 덮어 \
                                 컴퓨터를 쓸 수 없습니다.",
                                local_time(since)
                            ),
                        );
                        if ui
                            .add_enabled(ready, egui::Button::new("다시 시작"))
                            .clicked()
                        {
                            self.send("unpause_task", json!({}));
                        }
                    }
                    None if !assignment.time_is_up(Utc::now()) => {
                        let pause = ui
                            .add_enabled(ready, egui::Button::new("일시 정지"))
                            .on_hover_text(
                                "할 일의 시간과 창 검사를 멈춥니다. 다시 시작하면 멈춘 만큼 끝나는 \
                                 시각이 늦춰집니다. 엄격 모드에서는 일시 정지 중에 Focus 앱이 \
                                 화면을 덮어 컴퓨터를 쓸 수 없습니다.",
                            );
                        if pause.clicked() {
                            self.send("pause_task", json!({}));
                        }
                    }
                    None => {}
                }
            }
            if assignment.appointment_id.is_some() {
                ui.colored_label(
                    YELLOW,
                    "약속입니다. 정해진 시간에 저절로 시작했고, 끝나는 시각에 저절로 끝납니다. \
                     일찍 끝나면 \"끝냈다\"를 보내세요. 다른 일로 바꾸려면 급한 이유가 필요합니다.",
                );
            }
            if let Some(todo_id) = &assignment.todo_id {
                if let Some(minutes) = planner.minutes_today.get(todo_id) {
                    ui.small(format!(
                        "오늘 이 할 일에 들인 시간: {}",
                        minutes_text(*minutes)
                    ));
                }
            }
        });

        if let Some(todo_id) = assignment.todo_id.clone() {
            self.notes_ui(ui, &todo_id, planner);
        }

        // The to-do from the list the task is (none for an appointment or a free task).
        let current_todo = assignment
            .todo_id
            .as_ref()
            .and_then(|todo_id| planner.open_todos.iter().find(|todo| &todo.id == todo_id))
            .cloned();
        let over_estimate = current_todo
            .as_ref()
            .map(|todo| current_time(planner, todo))
            .filter(|time| time.over_by.is_some());
        self.change_ui(ui, current_todo.as_ref(), over_estimate);
    }

    /// The current to-do went over its estimate: say so, and let the user write a new one
    /// (no AI review, in strict mode too: the owner, "심사 없이 바로 적용해").
    fn over_estimate_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus, todo: &TodoItem) {
        let time = current_time(planner, todo);
        let (Some(over), Some(estimate)) = (time.over_by, time.estimate) else {
            return;
        };
        crate::style::notice(
            ui,
            crate::style::Tone::Warning,
            format!(
                "이 할 일은 예상 시간을 넘었습니다. 예상 {}, 지금까지 들인 시간 {}({} 초과). 단계를 \
                 더 잘게 나누고 단계마다 시간을 적거나, 예상을 다시 적으세요.",
                minutes_text(i64::from(estimate)),
                minutes_text(time.spent),
                minutes_text(over)
            ),
        );
        if self.todo_ui.new_estimate == 0 {
            self.todo_ui.new_estimate = u32::try_from(time.spent + 30).unwrap_or(u32::MAX);
        }
        let idle = !self.pending.load(Ordering::SeqCst);
        ui.horizontal_wrapped(|ui| {
            ui.label("예상 다시 적기");
            ui.add(
                egui::DragValue::new(&mut self.todo_ui.new_estimate)
                    .range(1..=6000)
                    .suffix("분"),
            );
            ui.small(format!(
                "= {} (지금까지 들인 시간 포함)",
                minutes_text(i64::from(self.todo_ui.new_estimate))
            ));
            if ui.add_enabled(idle, egui::Button::new("적용")).clicked() {
                self.send(
                    "todo_change",
                    json!({
                        "change": {
                            "kind": "edit",
                            "todo_id": todo.id,
                            "todo": { "estimate_minutes": self.todo_ui.new_estimate },
                        },
                        "reason": "",
                    }),
                );
                self.todo_ui.new_estimate = 0;
            }
        });
    }

    /// What the user waits for from others: when it comes, dealing with it becomes a to-do
    /// ("답이 왔다"); on its day to check, it becomes a to-do to check on it by itself.
    fn waiting_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        ui.small(
            "남에게서 기다리는 것(답장, 택배, 결재)입니다. AI는 이것을 할 일로 고르지 않습니다. 오면 \
             \"답이 왔다\"를 누르세요. 그 처리가 할 일이 됩니다. 확인할 날이 되면 \"확인하기\" 할 일로 \
             바뀝니다.",
        );
        for item in &planner.waiting {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{} 확인", item.check_on.format("%m-%d")));
                ui.strong(&item.title);
                if !item.notes.is_empty() {
                    ui.small(&item.notes);
                }
                if ui
                    .add_enabled(idle, egui::Button::new("답이 왔다").small())
                    .clicked()
                {
                    self.send("waiting_end", json!({ "id": item.id, "arrived": true }));
                }
                if ui
                    .add_enabled(idle, egui::Button::new("지우기").small())
                    .clicked()
                {
                    self.send("waiting_end", json!({ "id": item.id, "arrived": false }));
                }
            });
        }
        if !self.todo_ui.waiting_form_open {
            if ui.button("+ 기다리는 일 추가").clicked() {
                self.todo_ui.waiting_form_open = true;
                self.todo_ui.waiting_title.clear();
                self.todo_ui.waiting_check_on = "3일 뒤".to_string();
            }
            return;
        }
        let check_on =
            task_planner::parse_deadline(&self.todo_ui.waiting_check_on, Local::now().date_naive());
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("무엇을");
                ui.add(
                    egui::TextEdit::singleline(&mut self.todo_ui.waiting_title)
                        .desired_width(260.0)
                        .hint_text("예: 집주인 답장"),
                );
                ui.label("확인할 날");
                ui.add(
                    egui::TextEdit::singleline(&mut self.todo_ui.waiting_check_on)
                        .desired_width(100.0)
                        .hint_text("3일 뒤, 11/20"),
                );
                if let Some(day) = check_on {
                    ui.small(format!("→ {day}"));
                }
            });
            ui.horizontal(|ui| {
                let ready = idle
                    && check_on.is_some()
                    && self.todo_ui.waiting_title.trim().chars().count() >= 2;
                if ui.add_enabled(ready, egui::Button::new("넣기")).clicked() {
                    self.send(
                        "waiting_add",
                        json!({
                            "title": self.todo_ui.waiting_title.trim(),
                            "check_on": check_on.map(|day| day.to_string()),
                        }),
                    );
                    self.todo_ui.waiting_form_open = false;
                }
                if ui.button("취소").clicked() {
                    self.todo_ui.waiting_form_open = false;
                }
            });
        });
    }

    /// The user's own notes and steps for a to-do (the current one in the Work tab, the
    /// opened one in the To-do tab); the AI sees them when it reviews "I finished it". A step's
    /// text is edited in place and saved when the field loses focus. A step is dragged by its
    /// handle to another place in the list (the owner: "일하기 창에서 단계의 순서를 바꿀 수
    /// 있도록 해야할듯").
    fn notes_ui(&mut self, ui: &mut egui::Ui, todo_id: &str, planner: &PlannerStatus) {
        let at_the_agent = planner.task_notes.get(todo_id).cloned().unwrap_or_default();
        let other_to_do = self.todo_ui.notes_for.as_deref() != Some(todo_id);
        if other_to_do
            || self
                .todo_ui
                .notes_sent
                .as_ref()
                .is_some_and(|(sent, at)| save_arrived(sent, *at, &at_the_agent))
        {
            self.todo_ui.notes_sent = None;
        }
        // Changed by the agent (a split), with nothing typed meanwhile: shown as it is now.
        let changed_there = self.todo_ui.notes_sent.is_none()
            && at_the_agent != self.todo_ui.notes_base
            && self.todo_ui.notes == self.todo_ui.notes_base;
        if other_to_do || changed_there {
            if other_to_do {
                self.todo_ui.new_step.clear();
            }
            self.todo_ui.notes_for = Some(todo_id.to_string());
            self.todo_ui.notes = at_the_agent.clone();
            self.todo_ui.notes_base = at_the_agent;
        }
        let mut save = false;
        let steps = &self.todo_ui.notes.steps;
        let header = if steps.is_empty() {
            "메모와 단계".to_string()
        } else {
            format!(
                "메모와 단계 (단계 {}개 중 {}개 끝남)",
                steps.len(),
                steps.iter().filter(|step| step.done).count()
            )
        };
        // A to-do of two steps or more can be cut into to-dos at their boundaries.
        let splittable = planner
            .open_todos
            .iter()
            .find(|todo| todo.id == todo_id)
            .filter(|todo| !todo.group && !todo.repeat && steps.len() >= 2)
            .cloned();
        let idle = !self.pending.load(Ordering::SeqCst);
        let mut open_split = false;
        egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            ui.make_persistent_id(("task_notes", todo_id)),
            true,
        )
        .show_header(ui, |ui| {
            ui.label(header);
            if splittable.is_some()
                && ui
                    .add_enabled(idle, egui::Button::new("할 일로 나누기").small())
                    .on_hover_text(
                        "단계 사이에 경계를 넣어 이 할 일을 여러 할 일로 나눕니다. 엄격 모드에서도 \
                         AI 심사 없이 바로 적용됩니다.",
                    )
                    .clicked()
            {
                open_split = true;
            }
        })
        .body(|ui| {
            let mut remove = None;
            let dragged: Option<DraggedStep> = egui::DragAndDrop::payload::<DraggedStep>(ui.ctx())
                .map(|payload| (*payload).clone())
                .filter(|payload| payload.todo_id == todo_id);
            let pointer = ui.input(|input| input.pointer.latest_pos());
            // Where the dragged step would go: the index it is inserted before.
            let mut insert_at: Option<usize> = None;
            let step_count = self.todo_ui.notes.steps.len();
            for (index, step) in self.todo_ui.notes.steps.iter_mut().enumerate() {
                let row = ui.horizontal(|ui| {
                    let handle = outline_list::handle_ui(ui, step_count > 1);
                    handle.dnd_set_drag_payload(DraggedStep {
                        todo_id: todo_id.to_string(),
                        index,
                    });
                    handle.on_hover_text("끌어서 단계의 순서를 바꿉니다");
                    save |= ui
                        .checkbox(&mut step.done, "")
                        .on_hover_text("끝낸 단계에 표시합니다")
                        .changed();
                    save |= ui
                        .add(egui::TextEdit::singleline(&mut step.text).desired_width(260.0))
                        .lost_focus();
                    let mut minutes = step.minutes.unwrap_or(0);
                    let response = ui
                        .add(
                            egui::DragValue::new(&mut minutes)
                                .range(0..=600)
                                .custom_formatter(|value, _| {
                                    if value <= 0.0 {
                                        "–분".to_string()
                                    } else {
                                        format!("{value}분")
                                    }
                                })
                                .custom_parser(|text| {
                                    let digits: String =
                                        text.chars().filter(char::is_ascii_digit).collect();
                                    Some(digits.parse::<f64>().unwrap_or(0.0))
                                }),
                        )
                        .on_hover_text("이 단계의 예상 시간(분). 눌러서 적거나 좌우로 끕니다");
                    if response.changed() {
                        step.minutes = (minutes > 0).then_some(minutes);
                    }
                    save |= response.drag_stopped() || response.lost_focus();
                    if ui
                        .small_button("x")
                        .on_hover_text("이 단계를 지웁니다")
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
                if let (Some(dragged), Some(pointer)) = (&dragged, pointer) {
                    let rect = row.response.rect;
                    if rect.y_range().contains(pointer.y) {
                        let after = pointer.y > rect.center().y;
                        let insertion = index + usize::from(after);
                        // Dropped just before or after itself, it would not move.
                        if insertion != dragged.index && insertion != dragged.index + 1 {
                            let line = if after {
                                rect.bottom() + 1.0
                            } else {
                                rect.top() - 1.0
                            };
                            ui.painter().hline(
                                rect.left()..=rect.right(),
                                line,
                                egui::Stroke::new(2.5_f32, outline_list::BLUE),
                            );
                            insert_at = Some(insertion);
                        }
                    }
                }
            }
            if let Some(dragged) = &dragged {
                if let (Some(pointer), Some(step)) =
                    (pointer, self.todo_ui.notes.steps.get(dragged.index))
                {
                    outline_list::paint_at_pointer(ui, pointer, &step.text, outline_list::BLUE);
                }
                if ui.input(|input| input.pointer.any_released()) {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    if let Some(insertion) = insert_at {
                        let steps = &mut self.todo_ui.notes.steps;
                        if dragged.index < steps.len() {
                            let step = steps.remove(dragged.index);
                            let target = if insertion > dragged.index {
                                insertion - 1
                            } else {
                                insertion
                            };
                            steps.insert(target.min(steps.len()), step);
                            save = true;
                        }
                    }
                }
            }
            if let Some(index) = remove {
                self.todo_ui.notes.steps.remove(index);
                save = true;
            }
            // What the steps left add up to: the time the to-do still needs.
            let left: Vec<&TaskStep> = self
                .todo_ui
                .notes
                .steps
                .iter()
                .filter(|step| !step.done)
                .collect();
            if !left.is_empty() {
                let timed = left.iter().filter(|step| step.minutes.is_some()).count();
                let sum: u32 = left.iter().filter_map(|step| step.minutes).sum();
                ui.small(if timed == left.len() {
                    format!(
                        "남은 단계 {}개 · {} = 이 할 일의 남은 예상",
                        left.len(),
                        minutes_text(i64::from(sum))
                    )
                } else if timed == 0 {
                    "단계마다 예상 시간(분)을 적으면, 남은 단계의 합이 이 할 일의 남은 예상이 \
                         됩니다."
                        .to_string()
                } else {
                    format!(
                        "남은 단계 {}개 중 {}개에 예상 시간이 없습니다. 모두 적으면 그 합이 이 할 \
                             일의 남은 예상이 됩니다.",
                        left.len(),
                        left.len() - timed
                    )
                });
            }
            ui.horizontal(|ui| {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.todo_ui.new_step)
                        .hint_text("단계 추가")
                        .desired_width(280.0),
                );
                let entered =
                    response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if (ui.small_button("추가").clicked() || entered)
                    && !self.todo_ui.new_step.trim().is_empty()
                {
                    self.todo_ui.notes.steps.push(TaskStep {
                        text: self.todo_ui.new_step.trim().to_string(),
                        done: false,
                        minutes: None,
                    });
                    self.todo_ui.new_step.clear();
                    save = true;
                }
            });
            let response = ui.add(
                egui::TextEdit::multiline(&mut self.todo_ui.notes.text)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("메모: 어디까지 했는지, 무엇이 남았는지"),
            );
            save |= response.lost_focus();
        });
        if let (true, Some(todo)) = (open_split, &splittable) {
            let steps = self.todo_ui.notes.steps.clone();
            self.open_split(todo, steps);
        }
        if save {
            self.todo_ui.notes_base = self.todo_ui.notes.clone();
            self.todo_ui.notes_sent = Some((self.todo_ui.notes.clone(), std::time::Instant::now()));
            // Off the UI thread and outside the one-request-at-a-time rule: notes are small
            // and harmless. The agent's answer is shown at once, not at the next status poll.
            let (session, todo_id, notes, shared, context) = (
                self.session,
                todo_id.to_string(),
                self.todo_ui.notes.clone(),
                Arc::clone(&self.shared),
                self.context.clone(),
            );
            thread::spawn(move || {
                if let Ok(status) = call(
                    session,
                    "task_notes_put",
                    json!({ "todo_id": todo_id, "notes": notes }),
                ) {
                    shared.lock().status = Some(Ok(status));
                    context.request_repaint();
                }
            });
        }
    }

    /// Why the current to-do went over its estimate (the owner: "왜 내가 예상된 시간을
    /// 넘어갔을까? 그 이유는 1) 내가 시간을 예상할 수 있을 정도로 단계를 세분화해놓지 않았거나 2) 내가
    /// 시간을 예상할 수 있을 정도로 이 일에 대해 잘 모른다"), and what to do about it.
    fn miss_cause_ui(&mut self, ui: &mut egui::Ui, time: &TodoTime, title: &str) {
        ui.add_space(4.0);
        ui.colored_label(
            YELLOW,
            format!(
                "이 할 일은 예상({})보다 {} 더 걸렸습니다. 왜 넘겼나요?",
                minutes_text(i64::from(time.estimate.unwrap_or(0))),
                minutes_text(time.over_by.unwrap_or(0))
            ),
        );
        let cause = &mut self.todo_ui.miss_cause;
        for (choice, label) in [
            (MissCause::NotSplit, "단계를 충분히 나누지 않았다"),
            (MissCause::NotKnown, "이 일에 대해 잘 몰랐다"),
            (MissCause::Other, "그 밖의 이유(방해받음, 일이 커짐)"),
        ] {
            if ui.radio(*cause == Some(choice), label).clicked() {
                *cause = Some(choice);
                if choice == MissCause::NotKnown {
                    self.todo_ui.look_into = true;
                    if self.todo_ui.look_into_minutes == 0 {
                        self.todo_ui.look_into_minutes = 30;
                    }
                }
            }
        }
        match self.todo_ui.miss_cause {
            Some(MissCause::NotSplit) => {
                ui.small(
                    "보낸 뒤 \"메모와 단계\"에서 단계를 더 잘게 나누고 단계마다 시간(분)을 적으세요. \
                     남은 단계의 합이 이 할 일의 남은 예상이 되고, AI가 다음 할당 시간을 단계에 맞춥니다.",
                );
            }
            Some(MissCause::NotKnown) => {
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(
                        &mut self.todo_ui.look_into,
                        format!("앞에 \"{}\" 할 일 넣기", look_into_title(title)),
                    );
                    if self.todo_ui.look_into {
                        ui.add(
                            egui::DragValue::new(&mut self.todo_ui.look_into_minutes)
                                .range(5..=240)
                                .suffix("분"),
                        );
                    }
                });
                ui.small(if self.todo_ui.look_into {
                    "알아보기 할 일은 할 일 추가와 같게 다룹니다(할 일 추가를 AI가 심사하게 해 두었으면 \
                     AI가 심사합니다). 추가되면 이 할 일은 알아보기를 먼저 끝내야 받을 수 있습니다. \
                     알아보면서 이 할 일의 단계를 적으세요."
                } else {
                    "다음에 이 할 일을 받으면, 먼저 무엇이 필요한지 알아보고 단계를 적으세요. 단계를 \
                     적으면 남은 시간을 더 잘 예상할 수 있습니다."
                });
            }
            Some(MissCause::Other) => {
                ui.horizontal(|ui| {
                    ui.label("앞으로 얼마나 더 걸릴까요?");
                    ui.add(
                        egui::DragValue::new(&mut self.todo_ui.more_minutes)
                            .range(0..=6000)
                            .suffix("분"),
                    );
                });
                ui.small(format!(
                    "적으면 예상이 \"들인 시간 {} + 적은 시간\"으로 바뀝니다(0이면 그대로).",
                    minutes_text(time.spent)
                ));
            }
            None => {
                ui.small(
                    "이유를 고르면 보낼 수 있습니다. 고른 이유는 기록되고, AI가 다음에 참고합니다.",
                );
            }
        }
    }

    /// Record why `todo` went over its estimate and, with "그 밖의 이유" and a time, the new
    /// estimate. Off the window's thread, beside the report itself.
    fn send_estimate_miss(&mut self, todo: &TodoItem, time: &TodoTime, cause: MissCause) {
        let session = self.session;
        let todo_id = todo.id.clone();
        let more = std::mem::take(&mut self.todo_ui.more_minutes);
        let new_estimate = (cause == MissCause::Other && more > 0)
            .then(|| u32::try_from(time.spent).unwrap_or(0).saturating_add(more));
        // "잘 몰랐다": an "알아보기" to-do in front of it, if the AI takes it.
        let look_into = (cause == MissCause::NotKnown
            && std::mem::take(&mut self.todo_ui.look_into))
        .then(|| {
            json!({
                "kind": "add",
                "todo": {
                    "title": look_into_title(&todo.title),
                    "notes": format!(
                        "\"{}\"에 무엇이 필요한지 알아보고, 그 할 일의 단계와 단계마다 걸릴 \
                         시간을 적습니다.",
                        todo.title
                    ),
                    "deadline": todo.deadline,
                    "deadline_time": todo.deadline_time,
                    "priority": todo.priority,
                    "estimate_minutes": self.todo_ui.look_into_minutes.max(5),
                    "parent": todo.parent,
                },
            })
        });
        let look_into_reason = format!(
            "\"{}\"이(가) 예상보다 오래 걸렸습니다. 이 일에 대해 잘 몰랐기 때문입니다. 먼저 무엇이 \
             필요한지 알아보고 단계를 적은 뒤에 이어 하려고 합니다.",
            todo.title
        );
        let waits_for = todo.after.clone();
        let shared = Arc::clone(&self.shared);
        let context = self.context.clone();
        thread::spawn(move || {
            let _ = call(
                session,
                "estimate_miss",
                json!({ "todo_id": todo_id, "cause": cause }),
            );
            if let Some(change) = look_into {
                // The report goes at the same time and keeps the planner busy: try again
                // until it is through.
                let answer = until_not_busy(|| {
                    call(
                        session,
                        "todo_change",
                        json!({ "change": change, "reason": look_into_reason, "via": "work tab" }),
                    )
                });
                let added = match answer {
                    Ok(status) => {
                        let record = status.last_todo_change.clone();
                        shared.lock().todo_change = record.clone();
                        record
                            .filter(|record| record.approved)
                            .and_then(|record| record.after)
                    }
                    Err(error) => {
                        shared.lock().message = error;
                        None
                    }
                };
                if let Some(added) = added {
                    let mut after = waits_for;
                    after.push(added.id);
                    let _ = until_not_busy(|| {
                        call(
                            session,
                            "todo_change",
                            json!({
                                "change": { "kind": "set_after", "todo_id": todo_id, "after": after },
                                "reason": "",
                                "via": "work tab",
                            }),
                        )
                    });
                }
                context.request_repaint();
            }
            if let Some(estimate) = new_estimate {
                // The report goes at the same time and keeps the planner busy for a moment:
                // try again until it is through.
                for _ in 0..20 {
                    let answer = call(
                        session,
                        "todo_change",
                        json!({
                            "change": {
                                "kind": "edit",
                                "todo_id": todo_id,
                                "todo": { "estimate_minutes": estimate },
                            },
                            "reason": "",
                            "via": "focus app",
                        }),
                    );
                    if answer.is_ok() {
                        break;
                    }
                    thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        });
    }

    /// Open the to-do form to edit `todo` (in the To-do tab's list).
    fn open_edit_form(&mut self, todo: &TodoItem) {
        self.todo_ui.form = TodoForm {
            title: todo.title.clone(),
            notes: todo.notes.clone(),
            constraints: todo.constraints.clone(),
            deadline: deadline_text(todo).unwrap_or_default(),
            priority: todo.priority,
            estimate_minutes: todo.estimate_minutes.unwrap_or(0),
            repeat: todo.repeat,
            reason: String::new(),
            group: todo.group,
            parent: todo.parent.clone(),
            after: todo.after.clone(),
            original_parent: todo.parent.clone(),
            original_after: todo.after.clone(),
        };
        self.todo_ui.editing = Some(todo.id.clone());
        self.todo_ui.form_open = true;
        self.todo_ui.page = TodoPage::List;
    }

    /// Open the form to add a to-do (or, `group`, a group) into the group `parent`.
    fn open_add_form_in(&mut self, parent: Option<String>, group: bool) {
        self.todo_ui.form = TodoForm {
            group,
            parent,
            ..Default::default()
        };
        self.todo_ui.editing = None;
        self.todo_ui.form_open = true;
    }

    /// Asking the AI to change what the planner assigned. `current_todo`: the to-do from the
    /// list the task is, if it is one.
    fn change_ui(
        &mut self,
        ui: &mut egui::Ui,
        current_todo: Option<&TodoItem>,
        over_estimate: Option<TodoTime>,
    ) {
        let idle = !self.pending.load(Ordering::SeqCst);
        // The answer to the request sent last has come (or the request failed): an answer
        // clears the reason. After an error it stays.
        if let Some(sent_at) = self.change_sent_at.filter(|_| idle) {
            self.change_sent_at = None;
            let answer = self
                .shared
                .lock()
                .decision
                .as_ref()
                .filter(|decision| decision.at >= sent_at)
                .map(|decision| decision.approved);
            if answer.is_some() {
                self.reason.clear();
            }
        }
        // The same before and after the time is up (the owner: "시간 끝나고 보고하는 것과 시간
        // 끝나기 전에 보고하는 방식에 차이가 있을 필요가 없다").
        egui::CollapsingHeader::new("변경 요청")
            .id_salt("ask_to_change")
            .default_open(true)
            .show(ui, |ui| {
                let choice_before = self.choice;
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(&mut self.choice, ChangeChoice::Done, "끝냈다");
                    ui.radio_value(&mut self.choice, ChangeChoice::AlreadyDone, "이미 처리했어요");
                    ui.radio_value(&mut self.choice, ChangeChoice::Changed, "일이 변경되었어요");
                    ui.radio_value(&mut self.choice, ChangeChoice::Extend, "연장하기");
                    ui.radio_value(&mut self.choice, ChangeChoice::NotFinished, "다 못 했다");
                    ui.radio_value(&mut self.choice, ChangeChoice::Repick, "다른 일 받기");
                    ui.radio_value(&mut self.choice, ChangeChoice::End, "AI 검사 멈추기");
                });
                // Outside strict mode a changed to-do is simply edited in the form.
                if self.choice == ChangeChoice::Changed && self.todo_ui.without_review {
                    match current_todo {
                        Some(todo) => {
                            ui.small(
                                "엄격 모드가 아니라서, 바뀐 내용은 할 일 고치기 양식에서 직접 고칩니다. \
                                 고친 뒤 필요하면 \"다른 일 받기\"로 다음 일을 받으세요.",
                            );
                            if ui.button("이 할 일 고치기 양식 열기").clicked() {
                                let todo = todo.clone();
                                self.open_edit_form(&todo);
                                self.tab = Tab::Todo;
                            }
                        }
                        None => {
                            ui.small("지금 할 일은 목록의 할 일이 아니라서(약속이나 목록 밖의 일) 고칠 수 없습니다.");
                        }
                    }
                    return;
                }
                // A new choice starts the reason with what it asks for, unless the user
                // already wrote their own.
                if self.choice != choice_before
                    && (self.reason.trim().is_empty()
                        || self.reason.trim() == reason_start(choice_before).trim())
                {
                    self.reason = reason_start(self.choice).to_string();
                }
                // Outside strict mode "끝냈다" and "이미 처리했어요" are taken at once, with no
                // reason needed.
                let done_at_once = self.todo_ui.without_review
                    && matches!(self.choice, ChangeChoice::Done | ChangeChoice::AlreadyDone);
                match self.choice {
                    ChangeChoice::NotFinished => {
                        ui.small(
                            "할 일은 목록에 남습니다. 어디까지 했는지 적으세요. 보고한 뒤에는 \"할 일 \
                             받기\"로 다음 할 일을 받습니다.",
                        );
                        if let Some(time) = over_estimate {
                            let title = current_todo
                                .map(|todo| todo.title.clone())
                                .unwrap_or_default();
                            self.miss_cause_ui(ui, &time, &title);
                        }
                    }
                    ChangeChoice::Extend => {
                        ui.horizontal(|ui| {
                            ui.label("더 필요한 시간(분)");
                            ui.add(egui::DragValue::new(&mut self.extend_minutes).range(5..=240));
                        });
                        ui.small(
                            "이 할 일의 시간을 늘립니다. 늘릴지와 얼마나 늘릴지는 AI가 설정의 \"할 일 연장 \
                             요청 심사\" 지시문에 따라 정합니다.",
                        );
                    }
                    ChangeChoice::Repick => {
                        ui.small(
                            "지금 할 일을 그만두고 다른 일을 받습니다. 이유만 적으세요. AI가 \
                             승인하면 지금 맞는 할 일을 보여 주고, 그중에서 고릅니다.",
                        );
                    }
                    ChangeChoice::AlreadyDone => {
                        ui.small(
                            "이 할 일이 이번 할당 전에 이미 끝나 있었다고 알립니다. 끝낸 것으로 기록하지만, \
                             이번 할당의 시간은 이 일에 들인 시간으로 세지 않습니다.",
                        );
                    }
                    ChangeChoice::Changed => {
                        ui.small(
                            "마감, 범위, 내용이 바뀌었거나 더는 필요 없으면, 무엇이 바뀌었는지 적으세요. \
                             AI가 그에 맞게 할 일을 고치거나 지우고, 바뀐 목록에서 다음 일을 고릅니다.",
                        );
                    }
                    _ => {}
                }
                // The text the request is judged by, named.
                ui.label(match (self.choice, done_at_once) {
                    (ChangeChoice::Done, true) => "끝낸 것(선택)",
                    (ChangeChoice::Done, false) => "끝낸 것(4글자 이상)",
                    (ChangeChoice::AlreadyDone, true) => "언제, 어디서 했는지(선택)",
                    (ChangeChoice::AlreadyDone, false) => "언제, 어디서 했는지(4글자 이상)",
                    (ChangeChoice::Changed, _) => "무엇이 바뀌었는지(4글자 이상)",
                    (ChangeChoice::NotFinished, _) => "한 데까지(4글자 이상)",
                    _ => "이유(4글자 이상)",
                });
                ui.add(
                    egui::TextEdit::multiline(&mut self.reason)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(if done_at_once {
                            "엄격 모드가 아니라서 AI 없이 바로 끝낸 것으로 기록됩니다"
                        } else if matches!(
                            self.choice,
                            ChangeChoice::Done | ChangeChoice::AlreadyDone
                        ) {
                            "무엇을 끝냈는지 적으세요. 증거는 필요 없고, AI는 이 말을 믿습니다"
                        } else {
                            "충분한 이유인지 AI가 정합니다"
                        }),
                );
                let request = match self.choice {
                    ChangeChoice::Done => Some(ChangeKind::Done),
                    ChangeChoice::AlreadyDone => Some(ChangeKind::AlreadyDone),
                    ChangeChoice::Changed => Some(ChangeKind::Changed),
                    ChangeChoice::End => Some(ChangeKind::End),
                    ChangeChoice::Repick => Some(ChangeKind::Repick),
                    ChangeChoice::NotFinished => Some(ChangeKind::NotFinished),
                    ChangeChoice::Extend => Some(ChangeKind::Extend {
                        minutes: self.extend_minutes,
                    }),
                };
                // What the user wrote, without the opening words a choice puts in the box
                // ("끝낸 것: "): those alone are no reason. The same whichever way the form was
                // reached (before, switching choices brought them in and enabled the button).
                let written = self.reason.trim();
                let written = written
                    .strip_prefix(reason_start(self.choice).trim())
                    .unwrap_or(written)
                    .trim();
                let enough = written.chars().count() >= 4;
                // Over the estimate, "다 못 했다" also says why.
                let cause_missing = self.choice == ChangeChoice::NotFinished
                    && over_estimate.is_some()
                    && self.todo_ui.miss_cause.is_none();
                let ready =
                    idle && request.is_some() && (done_at_once || enough) && !cause_missing;
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(match (done_at_once, self.choice) {
                                (true, ChangeChoice::AlreadyDone) => "이미 처리했다고 기록하기",
                                (true, _) => "끝냈다고 기록하기",
                                (false, _) => "요청 보내기",
                            }),
                        )
                        .clicked()
                    {
                        if let Some(request) = request {
                            let params = json!({ "request": request, "reason": self.reason });
                            if matches!(request, ChangeKind::NotFinished) {
                                if let (Some(todo), Some(time), Some(cause)) =
                                    (current_todo, over_estimate, self.todo_ui.miss_cause.take())
                                {
                                    self.send_estimate_miss(todo, &time, cause);
                                }
                            }
                            // The texts stay until the AI answers (see below), so an error
                            // does not lose them.
                            self.change_sent_at = Some(Utc::now());
                            self.send("request_change", params);
                        }
                    }
                    if !idle {
                        ui.spinner();
                        ui.label("AI가 정하는 중…");
                    }
                });
                if idle && !done_at_once && !enough {
                    ui.small(if self.choice == ChangeChoice::Done {
                        "끝낸 것을 4글자 이상 적어야 보낼 수 있습니다."
                    } else {
                        "4글자 이상 적어야 보낼 수 있습니다."
                    });
                }
                let decision = self.shared.lock().decision.clone();
                if let Some(decision) = &decision {
                    let (color, label) = if decision.approved {
                        (GREEN, "승인")
                    } else {
                        (RED, "거절")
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
                            format!("{label}: {:?} (하던 일: {})", decision.request, decision.from_task),
                            format!("이유: {} / AI 답: {}", decision.reason, decision.reply),
                        );
                    });
                    self.flag_form_ui(ui, &decision_key);
                    // What the AI changed in the list with it.
                    for line in &decision.list_summary {
                        ui.small(format!("할 일 목록: {line}"));
                    }
                }
            });
    }

    /// The to-do list: an outline of groups and to-dos (or a graph of them), each with details
    /// and change buttons, and the form to add one.
    fn list_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let (label, hint) = if self.todo_ui.graph_view {
            ("목록으로 보기", "묶음과 할 일을 줄로 보고, 끌어서 옮깁니다")
        } else {
            (
                "그래프로 보기",
                "묶음은 틀, 순서는 선으로 보고, 상자를 원하는 곳에 놓고 점을 이어 순서를 정합니다",
            )
        };
        if ui.button(label).on_hover_text(hint).clicked() {
            self.todo_ui.graph_view = !self.todo_ui.graph_view;
        }
        if self.todo_ui.graph_view {
            self.graph_ui(ui, planner);
        } else {
            self.outline_ui(ui, planner);
        }
        if planner.open_todos.is_empty() {
            ui.label("목록이 비어 있습니다.");
        }
        if self.todo_ui.form_open {
            // Editing and adding open a window of their own over the list (the owner: "고치기
            // 버튼 누르면 목록 맨 밑에 고치기 뜨게 하지 말고 새 창을 띄워서"; "할 일이 100개 이상
            // 쌓이면 밑으로 내려가 버려서 불편. 차라리 새 창이 떠서 거기서 작성하게 해줘").
            let mut open = true;
            let title = match (&self.todo_ui.editing, self.todo_ui.form.group) {
                (Some(_), _) => "할 일 고치기",
                (None, true) => "묶음 추가",
                (None, false) => "할 일 추가",
            };
            egui::Window::new(title)
                .id(egui::Id::new("todo_edit_window"))
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(520.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ui.ctx(), |ui| self.form_ui(ui, planner));
            if !open {
                self.todo_ui.form_open = false;
                self.todo_ui.editing = None;
            }
        } else {
            // The form was closed: an answer still coming for it is dropped.
            self.todo_ui.fill = None;
            self.todo_ui.fill_message = None;
        }
        self.add_buttons_ui(ui);
    }

    fn todo_details_ui(&mut self, ui: &mut egui::Ui, todo: &TodoItem, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        ui.indent(("details", &todo.id), |ui| {
            if !todo.notes.is_empty() {
                ui.label(format!("메모: {}", todo.notes));
            }
            ui.label(if todo.constraints.is_empty() {
                "조건: 없음 (AI는 할 일을 고를 때 제목, 마감, 중요도, 예상 시간만 봅니다)"
                    .to_string()
            } else {
                format!("조건: {}", todo.constraints)
            });
            ui.small(format!(
                "마감 {} · 중요도 {} · 예상 {} · 들인 시간 {}",
                deadline_text(todo).unwrap_or_else(|| "없음".into()),
                todo.priority,
                todo.estimate_minutes
                    .map_or("없음".into(), |minutes| minutes_text(minutes as i64)),
                minutes_text(planner.minutes_total.get(&todo.id).copied().unwrap_or(0)),
            ));
            // The user's own steps and notes, as in the Work tab: saved at once, no AI.
            self.notes_ui(ui, &todo.id, planner);
            ui.horizontal_wrapped(|ui| {
                if ui.button("고치기").clicked() {
                    self.open_edit_form(todo);
                }
                if ui.button("지우기").clicked() {
                    self.todo_ui.removing = Some(todo.id.clone());
                    self.todo_ui.remove_reason.clear();
                }
            });
            if self.todo_ui.removing.as_deref() == Some(todo.id.as_str()) {
                let without_review = !self.todo_ui.ai_reviews.remove;
                ui.add(
                    egui::TextEdit::singleline(&mut self.todo_ui.remove_reason)
                        .desired_width(f32::INFINITY)
                        .hint_text(if without_review && self.todo_ui.without_review {
                            "이유(선택) — 설정 단계라서 AI 없이 바로 지워집니다"
                        } else if without_review {
                            "이유(선택) — 할 일 지우기는 AI 심사를 꺼 두어서 바로 지워집니다"
                        } else {
                            "왜 지우나요? AI가 정합니다"
                        }),
                );
                ui.horizontal(|ui| {
                    let ready = idle
                        && (without_review
                            || self.todo_ui.remove_reason.trim().chars().count() >= 4);
                    let label = if without_review {
                        "지우기"
                    } else {
                        "지우기 요청"
                    };
                    if ui.add_enabled(ready, egui::Button::new(label)).clicked() {
                        self.send(
                            "todo_change",
                            json!({
                                "change": { "kind": "remove", "todo_id": todo.id },
                                "reason": self.todo_ui.remove_reason.trim(),
                            }),
                        );
                        self.todo_ui.removing = None;
                    }
                    if ui.button("취소").clicked() {
                        self.todo_ui.removing = None;
                    }
                });
            }
        });
    }

    /// Open the form a rejected change came from, filled with what was sent.
    fn reopen_form(&mut self, record: &TodoChangeRecord) {
        self.todo_ui.page = if record.change.is_about_an_appointment() {
            TodoPage::Appointments
        } else {
            TodoPage::List
        };
        let from_draft = |draft: &task_planner::ProposalInput| TodoForm {
            title: draft.title.clone(),
            notes: draft.notes.clone(),
            constraints: draft.constraints.clone(),
            deadline: draft
                .deadline
                .map(|deadline| match draft.deadline_time {
                    Some(time) => format!("{deadline} {}", time.format("%H:%M")),
                    None => deadline.to_string(),
                })
                .unwrap_or_default(),
            priority: draft.priority.unwrap_or(0),
            estimate_minutes: draft.estimate_minutes.unwrap_or(0),
            repeat: draft.repeat.unwrap_or(false),
            reason: record.reason.clone(),
            group: draft.group,
            parent: draft.parent.clone().filter(|parent| !parent.is_empty()),
            after: draft.after.clone().unwrap_or_default(),
            original_parent: None,
            original_after: Vec::new(),
        };
        match &record.change {
            TodoChange::Add { todo } => {
                self.todo_ui.form = from_draft(todo);
                self.todo_ui.editing = None;
                self.todo_ui.form_open = true;
            }
            TodoChange::Edit { todo_id, todo } => {
                // The fields left empty stay as they are; show the to-do as it is for them.
                let mut form = from_draft(todo);
                if let Some(before) = &record.before {
                    form.group = before.group;
                    form.original_parent = before.parent.clone();
                    form.original_after = before.after.clone();
                    if todo.parent.is_none() {
                        form.parent = before.parent.clone();
                    }
                    if todo.after.is_none() {
                        form.after = before.after.clone();
                    }
                    if form.title.is_empty() {
                        form.title = before.title.clone();
                    }
                    if form.notes.is_empty() {
                        form.notes = before.notes.clone();
                    }
                    if form.constraints.is_empty() {
                        form.constraints = before.constraints.clone();
                    }
                }
                self.todo_ui.form = form;
                self.todo_ui.editing = Some(todo_id.clone());
                self.todo_ui.form_open = true;
            }
            TodoChange::AddAppointment { appointment } => {
                self.todo_ui.appointment_form =
                    AppointmentForm::filled(appointment, &record.reason);
                self.todo_ui.appointment_editing = None;
                self.todo_ui.appointment_form_open = true;
            }
            TodoChange::EditAppointment {
                appointment_id,
                appointment,
            } => {
                self.todo_ui.appointment_form =
                    AppointmentForm::filled(appointment, &record.reason);
                self.todo_ui.appointment_editing = Some(appointment_id.clone());
                self.todo_ui.appointment_form_open = true;
            }
            TodoChange::Remove { .. }
            | TodoChange::Move { .. }
            | TodoChange::SetAfter { .. }
            | TodoChange::Split { .. }
            | TodoChange::RemoveAppointment { .. } => {}
        }
    }

    /// Open the form to add a to-do, with `title` filled in (from the block prompt).
    pub(crate) fn open_add_form(&mut self, title: &str) {
        self.todo_ui.page = TodoPage::List;
        self.todo_ui.form = TodoForm {
            title: title.to_string(),
            ..Default::default()
        };
        self.todo_ui.editing = None;
        self.todo_ui.form_open = true;
    }

    /// "+ 할 일 추가" and "+ 묶음 추가", at the top level.
    fn add_buttons_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("+ 할 일 추가").clicked() {
                self.open_add_form_in(None, false);
            }
            if ui
                .button("+ 묶음 추가")
                .on_hover_text(
                    "묶음은 가치, 프로젝트, 목표, 영역처럼 할 일을 담는 그릇입니다. AI는 묶음을 \
                     할 일로 고르지 않고, 묶음 안의 할 일을 고릅니다.",
                )
                .clicked()
            {
                self.open_add_form_in(None, true);
            }
        });
    }

    /// Adding a to-do (empty fields are filled in by the AI) or editing one (empty fields
    /// stay as they are). The AI reviews both.
    /// Ask the AI for the empty fields of the form ("빈칸 자동 채우기") on a thread of its own.
    fn start_fill(&mut self, editing: Option<String>) {
        let slot = std::sync::Arc::new(parking_lot::Mutex::new(None));
        let answer = slot.clone();
        let session = self.session;
        let params =
            json!({ "todo": self.todo_ui.form.draft(editing.is_some()), "todo_id": &editing });
        let context = self.context.clone();
        std::thread::spawn(move || {
            *answer.lock() = Some(agent_api::user_api::call_value(
                session,
                "todo_fill",
                params,
            ));
            context.request_repaint();
        });
        self.todo_ui.fill = Some(slot);
        self.todo_ui.fill_message = None;
        self.todo_ui.fill_for = editing;
    }

    /// The AI's answer to "빈칸 자동 채우기": into the fields that are still empty.
    fn take_fill(&mut self) {
        let Some(answer) = self
            .todo_ui
            .fill
            .as_ref()
            .and_then(|slot| slot.lock().take())
        else {
            return;
        };
        self.todo_ui.fill = None;
        let filled = answer.and_then(|value| {
            serde_json::from_value::<task_planner::ReviewedTodo>(value)
                .map_err(|error| error.to_string())
        });
        let filled = match filled {
            Ok(filled) => filled,
            Err(error) => {
                self.todo_ui.fill_message = Some((false, error));
                return;
            }
        };
        let form = &mut self.todo_ui.form;
        let mut names = Vec::new();
        if form.notes.trim().is_empty() && !filled.notes.is_empty() {
            form.notes = filled.notes;
            names.push("메모");
        }
        if form.constraints.trim().is_empty() && !filled.constraints.is_empty() {
            form.constraints = filled.constraints;
            names.push("조건");
        }
        if form.deadline.trim().is_empty() && !filled.deadline.is_empty() {
            form.deadline = filled.deadline;
            names.push("마감");
        }
        if form.priority == 0 && filled.priority > 0 {
            form.priority = filled.priority;
            names.push("중요도");
        }
        if form.estimate_minutes == 0 && filled.estimate_minutes > 0 {
            form.estimate_minutes = filled.estimate_minutes;
            names.push("예상 시간");
        }
        self.todo_ui.fill_message = Some(if names.is_empty() {
            (true, "AI가 더 채울 칸이 없다고 답했습니다.".to_string())
        } else {
            (
                true,
                format!(
                    "AI가 채운 칸: {}. 확인하고 고친 뒤 보내세요.",
                    names.join(", ")
                ),
            )
        });
    }

    fn form_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        // The form shows another to-do now: the answer still coming is dropped.
        if self.todo_ui.fill_for != self.todo_ui.editing {
            self.todo_ui.fill = None;
            self.todo_ui.fill_message = None;
            self.todo_ui.fill_for = self.todo_ui.editing.clone();
        }
        self.take_fill();
        let editing = self.todo_ui.editing.clone();
        let group = self.todo_ui.form.group;
        // Whether this form's change goes to the AI: the setup stage reviews nothing, strict
        // mode what the owner turned on.
        let form_without_review = match &editing {
            Some(_) => !self.todo_ui.ai_reviews.edit,
            None => !self.todo_ui.ai_reviews.add,
        };
        let setup_stage = self.todo_ui.without_review;
        // What 0 means in the number fields: an edit leaves the field as it is; an addition
        // takes the default. The AI fills nothing unless asked ("빈칸 자동 채우기").
        let (priority_zero, estimate_zero) = match &editing {
            Some(_) => ("1 낮음 … 5 급함, 0 = 그대로", "0 = 그대로"),
            None => ("1 낮음 … 5 급함, 0 = 기본값(3)", "0 = 정하지 않음"),
        };
        // An edit of only where it sits and what it waits for needs no AI, in strict mode too.
        let place_only = editing.as_ref().is_some_and(|todo_id| {
            let form = &self.todo_ui.form;
            let place_changed =
                form.parent != form.original_parent || form.after != form.original_after;
            place_changed
                && serde_json::from_value::<TodoChange>(
                    json!({ "kind": "edit", "todo_id": todo_id, "todo": form.draft(true) }),
                )
                .is_ok_and(|change| task_planner::needs_no_review(&change, &planner.open_todos))
        });
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            // Adding is named by the window's own title.
            if let Some(todo_id) = &editing {
                    let title = planner
                        .open_todos
                        .iter()
                        .find(|todo| &todo.id == todo_id)
                        .map_or(todo_id.as_str(), |todo| todo.title.as_str());
                    // Only the heading (the owner: "이 문구를 없애줘 … 굳이 이런 말을 붙여서
                    // 오해하지 않게"): whether the AI reviews it is the user's own setting.
                    ui.strong(format!("\"{title}\" 고치기"));
                }
            let outline = Outline::new(&planner.open_todos);
            let without_review = form_without_review;
            let form = &mut self.todo_ui.form;
            egui::Grid::new("todo_form").num_columns(2).show(ui, |ui| {
                ui.label("제목");
                ui.add(egui::TextEdit::singleline(&mut form.title).desired_width(320.0));
                ui.end_row();
                ui.label(if group { "설명" } else { "메모" });
                ui.add(
                    egui::TextEdit::multiline(&mut form.notes)
                        .desired_rows(2)
                        .desired_width(320.0)
                        .hint_text(if group {
                            "이 묶음이 무엇인지(가치, 프로젝트, 목표, 영역)"
                        } else {
                            "무엇을 하면 끝인지, 무엇이 필요한지"
                        }),
                );
                ui.end_row();
                place_rows_ui(ui, form, &outline, editing.as_deref());
                if group {
                    ui.label("마감");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut form.deadline)
                                .desired_width(160.0)
                                .hint_text("비우면 없음"),
                        );
                        if let Some(deadline) = form.deadline_preview() {
                            ui.label(format!("→ {deadline}"));
                        }
                        ui.small("안의 할 일의 마감이 됩니다");
                    });
                    ui.end_row();
                } else {
                    todo_only_rows_ui(ui, form, priority_zero, estimate_zero);
                }
                ui.label("이유");
                ui.add(
                    egui::TextEdit::singleline(&mut form.reason)
                        .desired_width(320.0)
                        .hint_text(match (&editing, without_review) {
                            (Some(_), false) if place_only => {
                                "선택 — 위치와 먼저 끝낼 일은 AI 없이 바로 바뀝니다"
                            }
                            (Some(_), false) => "왜 고치나요? AI가 정합니다",
                            (Some(_), true) if setup_stage => {
                                "선택 — 설정 단계라서 AI 없이 바로 고쳐집니다"
                            }
                            (Some(_), true) => "선택 — AI 심사를 꺼 두어서 바로 고쳐집니다",
                            (None, _) => "선택",
                        }),
                );
                ui.end_row();
            });
            let form = &mut self.todo_ui.form;
            let bad_deadline = !form.deadline.trim().is_empty() && form.deadline_date().is_none();
            if bad_deadline {
                ui.colored_label(
                    RED,
                    "마감을 읽지 못했습니다. 오늘, 내일, 이틀 뒤, 금요일, 다음 주 수요일, 월말, 11/5, \
                     2026-11-05처럼 적으세요.",
                );
            }
            let ready = idle
                && !bad_deadline
                && match &editing {
                    None => form.title.trim().chars().count() >= if group { 1 } else { 2 },
                    Some(_) => {
                        form_without_review
                            || place_only
                            || form.reason.trim().chars().count() >= 4
                    }
                };
            let change = match &editing {
                None => json!({ "kind": "add", "todo": form.draft(false) }),
                Some(todo_id) => {
                    json!({ "kind": "edit", "todo_id": todo_id, "todo": form.draft(true) })
                }
            };
            let reason = form.reason.trim().to_string();
            let mut close = false;
            let send_label = match (&editing, form_without_review) {
                (Some(_), true) => "바로 고치기",
                (Some(_), false) if place_only => "바로 고치기",
                (None, true) => "바로 추가하기",
                (None, false) if group => "묶음 추가하기",
                _ => "AI에게 보내기",
            };
            let filling = self.todo_ui.fill.is_some();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(ready && !filling, egui::Button::new(send_label))
                    .clicked()
                {
                    self.send("todo_change", json!({ "change": change, "reason": reason }));
                    close = true;
                }
                // The AI's suggestions for the empty fields, put in the form to check before
                // sending (the owner: "빈칸 자동 채우기 버튼을 추가하기 에서 분리해줘").
                if !group
                    && ui
                        .add_enabled(!filling, egui::Button::new("빈칸 자동 채우기"))
                        .on_hover_text(
                            "비워 둔 메모, 조건, 마감, 중요도, 예상 시간을 AI가 채워 넣습니다. 저장되는 것은 \
                             없고, 채운 내용을 보고 고친 뒤 보내면 됩니다. 적어 둔 칸은 바꾸지 않습니다.",
                        )
                        .clicked()
                {
                    self.start_fill(editing.clone());
                }
                if ui.button("취소").clicked() {
                    close = true;
                }
                if !idle || filling {
                    ui.spinner();
                }
                if filling {
                    ui.label("AI가 빈칸을 채우는 중…");
                }
            });
            if let Some((ok, message)) = &self.todo_ui.fill_message {
                ui.colored_label(if *ok { GREEN } else { RED }, message);
            }
            if close {
                self.todo_ui.form_open = false;
                self.todo_ui.fill_message = None;
            }
        });
    }

    /// A new answer of the AI in a small window at the bottom right, wherever the tab is
    /// scrolled to: above the list it was out of sight from the appointments and pushed the
    /// list down (the owner: "약속 할일 승낙, 거절 창이 위에 떠서 불편한데"). A "yes" goes away by
    /// itself; anything else stays until it is closed ([`Self::closed_answer_ui`]).
    fn answer_window_ui(&mut self, context: &egui::Context) {
        const APPROVAL_SHOWN: std::time::Duration = std::time::Duration::from_secs(8);
        let Some(record) = self.shared.lock().todo_change.clone() else {
            return;
        };
        let state = &mut self.todo_ui;
        // Moving and ordering are applied without the AI, and the list shows them.
        let applied_in_sight = record.approved
            && matches!(
                record.change,
                TodoChange::Move { .. } | TodoChange::SetAfter { .. }
            );
        if applied_in_sight || state.answer_closed.as_ref() == Some(&record.id) {
            return;
        }
        let since = match &state.answer_shown {
            Some((shown, since)) if *shown == record.id => *since,
            _ => {
                let now = std::time::Instant::now();
                state.answer_shown = Some((record.id.clone(), now));
                now
            }
        };
        let mut open = true;
        let shown = egui::Window::new("할 일·약속 변경에 대한 답")
            .id(egui::Id::new("change_answer_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -12.0))
            .show(context, |ui| self.last_change_ui(ui));
        // Not while it is being read or a correction is being written in it.
        let in_use = self.reflection.is_flagging(&format!("c{}", record.id))
            || shown.is_some_and(|window| window.response.contains_pointer());
        if record.approved && !in_use {
            match APPROVAL_SHOWN.checked_sub(since.elapsed()) {
                Some(left) => context.request_repaint_after(left),
                None => open = false,
            }
        }
        if !open {
            self.todo_ui.answer_shown = None;
            self.todo_ui.answer_closed = Some(record.id);
        }
    }

    /// A "no" whose window was closed, with its buttons, at the end of the page it is about.
    fn closed_answer_ui(&mut self, ui: &mut egui::Ui) {
        let closed = self.todo_ui.answer_closed.clone();
        let page = self.todo_ui.page;
        let refused = self
            .shared
            .lock()
            .todo_change
            .as_ref()
            .is_some_and(|record| {
                let its_page = if record.change.is_about_an_appointment() {
                    TodoPage::Appointments
                } else {
                    TodoPage::List
                };
                !record.approved && Some(&record.id) == closed.as_ref() && page == its_page
            });
        if refused {
            self.last_change_ui(ui);
        }
    }

    /// The AI's answer to the last to-do change, and the way around a "no".
    fn last_change_ui(&mut self, ui: &mut egui::Ui) {
        let Some(record) = self.shared.lock().todo_change.clone() else {
            return;
        };
        let idle = !self.pending.load(Ordering::SeqCst);
        let summary = change_summary_korean(&record);
        ui.horizontal_wrapped(|ui| {
            let (color, label) = if record.approved {
                (GREEN, "승인")
            } else if record.ai_failed {
                (YELLOW, "심사 못 함")
            } else {
                (RED, "거절")
            };
            ui.colored_label(color, label);
            ui.label(format!("{summary}: {}", record.reply));
            if !record.ai_failed && record.via != "reflection" {
                let kind = if matches!(
                    record.change,
                    TodoChange::AddAppointment { .. }
                        | TodoChange::EditAppointment { .. }
                        | TodoChange::RemoveAppointment { .. }
                ) {
                    task_planner::reflection::ReflectionKind::Appointment
                } else {
                    task_planner::reflection::ReflectionKind::TodoChange
                };
                self.flag_button_ui(
                    ui,
                    format!("c{}", record.id),
                    kind,
                    record.at,
                    format!("{label}: {summary}"),
                    format!("이유: {} / AI 답: {}", record.reason, record.reply),
                );
            }
        });
        self.flag_form_ui(ui, &format!("c{}", record.id));
        if record.approved {
            return;
        }
        // A small mistake: open the form again with what was sent, to fix and resend.
        let can_edit = matches!(
            record.change,
            TodoChange::Add { .. }
                | TodoChange::Edit { .. }
                | TodoChange::AddAppointment { .. }
                | TodoChange::EditAppointment { .. }
        );
        if can_edit
            && ui
                .add_enabled(idle, egui::Button::new("수정하기(고쳐서 다시 보내기)"))
                .on_hover_text(
                    "보낸 내용으로 양식을 다시 엽니다. AI의 답을 보고 빠진 내용을 보태세요.",
                )
                .clicked()
        {
            self.reopen_form(&record);
            // The form takes the place of the answer's window.
            self.todo_ui.answer_shown = None;
            self.todo_ui.answer_closed = Some(record.id.clone());
        }
        match &record.scheduled_update {
            Some(_) => {
                ui.small("예약됨: 설정 탭이 정해진 간격으로 정해진 횟수만큼 묻습니다.");
            }
            None => {
                let numbers = self.settings.numbers_in_force();
                let questions = if record.change.is_about_an_appointment() {
                    (
                        numbers.appointment_change_interval_seconds(),
                        numbers.appointment_change_times(),
                    )
                } else {
                    (
                        numbers.todo_change_interval_seconds(),
                        numbers.todo_change_times(),
                    )
                };
                // An appointment that is over before the last question cannot be kept.
                let too_late = match &record.change {
                    TodoChange::AddAppointment { appointment }
                    | TodoChange::EditAppointment { appointment, .. } => {
                        appointment.over_before_confirmed(Utc::now(), questions)
                    }
                    _ => false,
                };
                let label = format!(
                    "AI 없이 하기({} 확인)",
                    crate::settings::questions_text(questions.0, questions.1)
                );
                if ui
                    .add_enabled(idle && !too_late, egui::Button::new(label))
                    .clicked()
                {
                    self.send("todo_change_schedule", json!({ "id": record.id }));
                }
                if too_late {
                    ui.small("확인 질문이 끝나기 전에 약속이 끝나서 AI 없이 할 수 없습니다.");
                }
            }
        }
    }

    /// The appointments: fixed at their time, they replace whatever runs. Adding one goes to
    /// the AI (the owner's appointment rules); editing one does in strict mode; removing one
    /// needs no AI.
    fn appointments_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        // Every appointment on the list once; a repeating one at its next day that was not
        // skipped, even when that is more than a week off.
        let listed = &planner.appointment_list;
        let appointments: Vec<&task_planner::Appointment> =
            listed.iter().map(|listed| &listed.next).collect();
        ui.small(if self.todo_ui.appointment_reviewed {
            "약속은 시간이 정해진 일(만남, 수업, 병원)입니다. 약속 시간이 되면 하던 일 대신 약속이 \
             저절로 시작되고, 끝나는 시각에 저절로 끝납니다. 약속을 받을지는 AI가 설정의 약속 규칙에 \
             따라 정합니다. 반복하는 약속은 다음 번 날짜로 한 줄만 보입니다."
        } else {
            "약속은 시간이 정해진 일(만남, 수업, 병원)입니다. 약속 시간이 되면 하던 일 대신 약속이 \
             저절로 시작되고, 끝나는 시각에 저절로 끝납니다. 설정의 심사 범위에서 약속 심사를 꺼 \
             두어서, 약속은 AI 심사 없이 바로 추가됩니다. 반복하는 약속은 다음 번 날짜로 한 줄만 \
             보입니다."
        });
        // A calendar of seven days (the owner: "이왕이면 나 약속 정하는 것도 그렇게
        // 바꾸었으면 좋겠어"), or the list of every appointment once.
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.todo_ui.appointment_list_view,
                false,
                "달력으로 보기",
            );
            ui.selectable_value(
                &mut self.todo_ui.appointment_list_view,
                true,
                "목록으로 보기",
            );
        });
        if !self.todo_ui.appointment_list_view {
            ui.small(
                "빈 곳을 끌거나 누르면 그 시간으로 약속 양식이 열립니다. 약속의 위나 아래 가장자리를 \
                 끌면 시작이나 끝이, 가운데를 끌면 날짜와 시각이 바뀝니다(고치기와 같이 심사됩니다). \
                 약속을 누르면 고치기, 이번만 빼기, 지우기를 할 수 있습니다.",
            );
            self.appointment_calendar_ui(ui, planner);
        }
        let appointments = if self.todo_ui.appointment_list_view {
            appointments
        } else {
            Vec::new()
        };
        for appointment in appointments {
            let series = task_planner::series_id(&appointment.id).to_string();
            ui.horizontal_wrapped(|ui| {
                if planner
                    .assignment
                    .as_ref()
                    .and_then(|assignment| assignment.appointment_id.as_deref())
                    == Some(appointment.id.as_str())
                {
                    ui.colored_label(GREEN, "지금");
                }
                ui.label(appointment_time_text(appointment.start, appointment.end));
                ui.strong(&appointment.title);
                if appointment.repeats() {
                    ui.label(format!(
                        "({} 반복)",
                        task_planner::weekdays_korean(&appointment.repeat_weekdays)
                    ));
                }
                if !appointment.notes.is_empty() {
                    ui.small(&appointment.notes);
                }
                let skipped: Vec<String> = listed
                    .iter()
                    .find(|listed| listed.next.id == appointment.id)
                    .map(|listed| {
                        listed
                            .skipped_days
                            .iter()
                            .map(|day| {
                                let weekday = ["월", "화", "수", "목", "금", "토", "일"]
                                    [chrono::Datelike::weekday(day).num_days_from_monday()
                                        as usize];
                                format!("{} ({weekday})", day.format("%m-%d"))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !skipped.is_empty() {
                    ui.colored_label(YELLOW, format!("{}은 이번만 뺐습니다", skipped.join(", ")));
                }
                if ui
                    .add_enabled(idle, egui::Button::new("고치기").small())
                    .on_hover_text(if self.todo_ui.without_review || !self.todo_ui.appointment_reviewed {
                        "약속 양식을 엽니다. 고친 내용이 바로 적용됩니다."
                    } else {
                        "약속 양식을 엽니다. 고친 약속을 받을지는 AI가 약속 규칙에 따라 정합니다."
                    })
                    .clicked()
                {
                    self.todo_ui.appointment_form = AppointmentForm::filled(
                        &AppointmentInput {
                            title: appointment.title.clone(),
                            notes: appointment.notes.clone(),
                            start: appointment.start,
                            end: appointment.end,
                            away_from_computer: None,
                            repeat_weekdays: appointment.repeat_weekdays.clone(),
                        },
                        "",
                    );
                    // Editing a repeating appointment edits every day of it.
                    self.todo_ui.appointment_editing = Some(series.clone());
                    self.todo_ui.appointment_form_open = true;
                }
                if appointment.repeats()
                    && ui
                        .add_enabled(idle, egui::Button::new("이번만 빼기").small())
                        .on_hover_text("이 날짜의 약속만 뺍니다. 다음 반복부터는 그대로 합니다.")
                        .clicked()
                {
                    self.send(
                        "todo_change",
                        json!({
                            "change": { "kind": "remove_appointment", "appointment_id": appointment.id },
                            "reason": "",
                        }),
                    );
                }
                let remove_label = if appointment.repeats() {
                    "반복 전체 지우기"
                } else {
                    "지우기"
                };
                if ui
                    .add_enabled(idle, egui::Button::new(remove_label).small())
                    .clicked()
                {
                    self.send(
                        "todo_change",
                        json!({
                            "change": { "kind": "remove_appointment", "appointment_id": series },
                            "reason": "",
                        }),
                    );
                }
            });
        }
        if !self.todo_ui.appointment_form_open {
            if ui.button("+ 약속 추가").clicked() {
                self.todo_ui.appointment_form = AppointmentForm {
                    date: "오늘".into(),
                    ..Default::default()
                };
                self.todo_ui.appointment_editing = None;
                self.todo_ui.appointment_form_open = true;
            }
            return;
        }
        let mut close = false;
        // Editing outside strict mode needs no AI (the owner's request); adding does, unless
        // the owner turned the appointment review off.
        let editing = self.todo_ui.appointment_editing.clone();
        let at_once = !self.todo_ui.appointment_reviewed
            || (editing.is_some() && self.todo_ui.without_review);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            if std::mem::take(&mut self.todo_ui.appointment_scroll_to_form) {
                ui.scroll_to_cursor(Some(egui::Align::Center));
            }
            // Only the heading, as the to-do form (the owner: "굳이 이런 말을 붙여서 오해하지
            // 않게").
            ui.strong(if editing.is_some() {
                "약속 고치기"
            } else {
                "약속 추가"
            });
            let form = &mut self.todo_ui.appointment_form;
            egui::Grid::new("appointment_form")
                .num_columns(2)
                .show(ui, |ui| {
                    ui.label("제목");
                    ui.add(egui::TextEdit::singleline(&mut form.title).desired_width(320.0));
                    ui.end_row();
                    ui.label("날짜");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.date)
                            .desired_width(160.0)
                            .hint_text("오늘, 내일, 금요일, 11/5 …"),
                    );
                    ui.end_row();
                    ui.label("시작");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.start)
                            .desired_width(160.0)
                            .hint_text("14:00, 오후 2시 …"),
                    );
                    ui.end_row();
                    ui.label("끝");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.end)
                            .desired_width(160.0)
                            .hint_text("15:30, 오후 3시 반 …"),
                    );
                    ui.end_row();
                    ui.label("반복");
                    ui.horizontal(|ui| {
                        for (weekday, name) in ["월", "화", "수", "목", "금", "토", "일"].iter().enumerate() {
                            ui.checkbox(&mut form.repeat[weekday], *name);
                        }
                    });
                    ui.end_row();
                    ui.label("메모");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.notes)
                            .desired_width(320.0)
                            .hint_text("누구와, 어디서"),
                    );
                    ui.end_row();
                    ui.label("이유");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.reason)
                            .desired_width(320.0)
                            .hint_text("선택"),
                    );
                    ui.end_row();
                });
            let times = form.times();
            let repeat_weekdays = form.repeat_weekdays();
            match times {
                Some((start, end)) if !repeat_weekdays.is_empty() => {
                    ui.label(format!(
                        "→ {}부터 {} {}–{}",
                        start.with_timezone(&Local).format("%Y-%m-%d"),
                        task_planner::weekdays_korean(&repeat_weekdays),
                        start.with_timezone(&Local).format("%H:%M"),
                        end.with_timezone(&Local).format("%H:%M"),
                    ));
                }
                Some((start, end)) => {
                    ui.label(format!("→ {}", appointment_time_text(start, end)));
                }
                None if !form.start.trim().is_empty() && !form.end.trim().is_empty() => {
                    ui.colored_label(
                        RED,
                        "날짜나 시각을 읽지 못했습니다. 날짜는 오늘, 금요일, 11/5처럼, 시각은 14:00, 오후 2시, \
                         2시 반처럼 적으세요.",
                    );
                }
                None => {}
            }
            let ready = idle && times.is_some() && form.title.trim().chars().count() >= 2;
            ui.horizontal(|ui| {
                let send_label = match (at_once, &editing) {
                    (true, Some(_)) => "바로 고치기",
                    (true, None) => "바로 추가하기",
                    (false, _) => "AI에게 보내기",
                };
                if ui
                    .add_enabled(ready, egui::Button::new(send_label))
                    .clicked()
                {
                    if let Some((start, end)) = times {
                        let form = self.todo_ui.appointment_form.clone();
                        let appointment = json!({
                            "title": form.title.trim(),
                            "notes": form.notes.trim(),
                            "start": start,
                            "end": end,
                            "repeat_weekdays": form.repeat_weekdays(),
                        });
                        let change = match &editing {
                            Some(appointment_id) => json!({
                                "kind": "edit_appointment",
                                "appointment_id": appointment_id,
                                "appointment": appointment,
                            }),
                            None => json!({
                                "kind": "add_appointment",
                                "appointment": appointment,
                            }),
                        };
                        self.send(
                            "todo_change",
                            json!({
                                "change": change,
                                "reason": form.reason.trim(),
                                "via": "to-do tab",
                            }),
                        );
                        close = true;
                    }
                }
                if ui.button("취소").clicked() {
                    close = true;
                }
                if !idle {
                    ui.spinner();
                }
            });
        });
        if close {
            self.todo_ui.appointment_form_open = false;
            self.todo_ui.appointment_editing = None;
        }
    }

    /// Today: what happened so far.
    pub(crate) fn today_ui(&mut self, ui: &mut egui::Ui, status: &Status, planner: &PlannerStatus) {
        egui::CollapsingHeader::new("오늘")
            .id_salt("today")
            .default_open(true)
            .show(ui, |ui| {
                let title_of = |todo_id: &str| {
                    planner
                        .open_todos
                        .iter()
                        .find(|todo| todo.id == todo_id)
                        .map(|todo| todo.title.clone())
                        .or_else(|| {
                            planner
                                .recent_done
                                .iter()
                                .find(|done| done.todo_id == todo_id)
                                .map(|done| done.title.clone())
                        })
                        .unwrap_or_else(|| todo_id.to_string())
                };
                let today = Local::now().date_naive();
                let is_today = |at: DateTime<Utc>| at.with_timezone(&Local).date_naive() == today;
                let done_today: Vec<_> = planner
                    .recent_done
                    .iter()
                    .filter(|done| is_today(done.at))
                    .collect();
                ui.label(format!("오늘 끝낸 일: {}개", done_today.len()));
                for done in &done_today {
                    ui.small(format!("✔ {} ({})", done.title, local_time(done.at)));
                }
                let total_today: i64 = planner.minutes_today.values().sum();
                ui.label(format!(
                    "오늘 할 일에 들인 시간: {}",
                    minutes_text(total_today)
                ));
                for (todo_id, minutes) in &planner.minutes_today {
                    ui.small(format!(
                        "• {} — {}",
                        title_of(todo_id),
                        minutes_text(*minutes)
                    ));
                }
                let requests_today = planner
                    .recent_requests
                    .iter()
                    .filter(|request| is_today(request.at));
                let (approved, rejected) = requests_today.fold((0, 0), |(yes, no), request| {
                    if request.approved {
                        (yes + 1, no)
                    } else {
                        (yes, no + 1)
                    }
                });
                ui.label(format!(
                    "오늘의 변경 요청: 승인 {approved}개, 거절 {rejected}개"
                ));
                ui.label(format!("지금 걸린 차단: {}개", status.blocked.len()));
            });
    }
}

/// Finished to-dos of the last seven days, with the time they took.
pub(crate) fn done_ui(ui: &mut egui::Ui, planner: &PlannerStatus) {
    egui::CollapsingHeader::new(format!("끝낸 일 ({})", planner.recent_done.len()))
        .id_salt("finished")
        .default_open(true)
        .show(ui, |ui| {
            if planner.recent_done.is_empty() {
                ui.label("지난 7일 동안 끝낸 일이 없습니다.");
            }
            for done in &planner.recent_done {
                let spent = planner
                    .minutes_total
                    .get(&done.todo_id)
                    .map(|minutes| format!(" · {} 걸림", minutes_text(*minutes)))
                    .unwrap_or_default();
                ui.label(format!(
                    "✔ {} — {}{spent}",
                    done.title,
                    done.at.with_timezone(&Local).format("%m-%d %H:%M")
                ));
            }
        });
}

/// Every change request and to-do change, newest first, with the AI's answers.
pub(crate) fn log_ui(ui: &mut egui::Ui, planner: &PlannerStatus) {
    egui::CollapsingHeader::new("요청과 AI의 답")
        .id_salt("request_log")
        .default_open(true)
        .show(ui, |ui| {
            let mut lines: Vec<(DateTime<Utc>, bool, String)> = planner
                .recent_requests
                .iter()
                .map(|request| {
                    (
                        request.at,
                        request.approved,
                        format!(
                            "{} — \"{}\" → {}",
                            task_planner_label(&request.request),
                            request.reason,
                            request.reply
                        ),
                    )
                })
                .chain(
                    planner
                        .recent_todo_changes
                        .iter()
                        .map(|record| (record.at, record.approved, todo_change_line(record))),
                )
                .collect();
            lines.sort_by(|left, right| right.0.cmp(&left.0));
            if lines.is_empty() {
                ui.label("아직 요청이 없습니다.");
            }
            for (at, approved, text) in lines {
                ui.horizontal_wrapped(|ui| {
                    ui.small(at.with_timezone(&Local).format("%m-%d %H:%M").to_string());
                    ui.colored_label(
                        if approved { GREEN } else { RED },
                        if approved { "✔" } else { "x" },
                    );
                    ui.label(text);
                });
            }
        });
}

fn todo_change_line(record: &TodoChangeRecord) -> String {
    let scheduled = if record.scheduled_update.is_some() {
        " (AI 없이 예약됨)"
    } else {
        ""
    };
    let from_phone = if record.via == "phone" {
        " (휴대폰)"
    } else {
        ""
    };
    format!(
        "{}{}{} — \"{}\" → {}",
        change_summary_korean(record),
        from_phone,
        scheduled,
        record.reason,
        record.reply
    )
}

fn task_planner_label(request: &ChangeKind) -> String {
    match request {
        ChangeKind::Done => "끝냈다".into(),
        ChangeKind::AlreadyDone => "이미 처리했어요".into(),
        ChangeKind::Changed => "일이 변경되었어요".into(),
        ChangeKind::SwitchTodo { todo_id } => format!("{todo_id}(으)로 바꾸기"),
        ChangeKind::SwitchFree { task } => format!("\"{task}\"(으)로 바꾸기"),
        ChangeKind::Repick => "다른 일 받기(AI가 고름)".into(),
        ChangeKind::End => "AI 검사 멈추기".into(),
        ChangeKind::NotFinished => "다 못 했다(보고)".into(),
        ChangeKind::ExtendAppointment { minutes, .. } => format!("약속 {minutes}분 연장"),
        ChangeKind::Extend { minutes } => format!("{minutes}분 연장하기"),
        ChangeKind::SetWhenTimeIsUp {
            action: WhenTimeIsUp::NotifyOnly,
        } => "시간이 다 되어도 알림만".into(),
        ChangeKind::SetWhenTimeIsUp {
            action: WhenTimeIsUp::Reassign,
        } => "시간이 다 되면 새 할 일".into(),
    }
}

/// "\"제목\" 추가" and so on, for the To-do tab.
fn change_summary_korean(record: &TodoChangeRecord) -> String {
    let title = |todo_id: &str| {
        record
            .before
            .as_ref()
            .map(|todo| todo.title.clone())
            .unwrap_or_else(|| todo_id.to_string())
    };
    let appointment_title = |fallback: &str| {
        record
            .appointment
            .as_ref()
            .map(|appointment| appointment.title.clone())
            .unwrap_or_else(|| fallback.to_string())
    };
    match &record.change {
        TodoChange::Add { todo } => format!("\"{}\" 추가", todo.title),
        TodoChange::Edit { todo_id, .. } => format!("\"{}\" 고치기", title(todo_id)),
        TodoChange::Remove { todo_id } => format!("\"{}\" 지우기", title(todo_id)),
        TodoChange::Move { todo_id, .. } => {
            let place = record
                .after
                .as_ref()
                .and_then(|after| after.parent.clone())
                .map_or("맨 위".to_string(), |_| "다른 묶음".to_string());
            let same_group = record.before.as_ref().map(|before| &before.parent)
                == record.after.as_ref().map(|after| &after.parent);
            if same_group {
                format!("\"{}\" 순서 바꾸기", title(todo_id))
            } else {
                format!("\"{}\"을(를) {place}(으)로 옮기기", title(todo_id))
            }
        }
        TodoChange::SetAfter { todo_id, .. } => {
            format!("\"{}\" 먼저 끝낼 일 바꾸기", title(todo_id))
        }
        TodoChange::Split {
            todo_id,
            keep_first,
            ..
        } => {
            let made: Vec<String> = record
                .created
                .iter()
                .map(|todo| format!("\"{}\"", todo.title))
                .collect();
            if *keep_first {
                format!("\"{}\"에서 {} 나누기", title(todo_id), made.join(", "))
            } else {
                format!(
                    "\"{}\"을(를) 묶음으로 바꾸고 {}(으)로 나누기",
                    title(todo_id),
                    made.join(", ")
                )
            }
        }
        TodoChange::AddAppointment { appointment } => format!(
            "약속 \"{}\"({}) 추가",
            appointment.title,
            appointment
                .start
                .with_timezone(&Local)
                .format("%m-%d %H:%M")
        ),
        TodoChange::EditAppointment {
            appointment_id,
            appointment,
        } => {
            let before = record
                .appointment_before
                .as_ref()
                .map(|before| before.title.clone())
                .unwrap_or_else(|| appointment_id.clone());
            let renamed = if appointment.title == before {
                String::new()
            } else {
                format!("\"{}\" ", appointment.title)
            };
            format!(
                "약속 \"{before}\" 고치기 → {renamed}{}",
                appointment_time_text(appointment.start, appointment.end)
            )
        }
        TodoChange::RemoveAppointment { appointment_id } => {
            match task_planner::occurrence_day(appointment_id) {
                Some(day) => format!(
                    "약속 \"{}\" {} 한 번만 빼기",
                    appointment_title(appointment_id),
                    day.format("%m-%d")
                ),
                None => format!("약속 \"{}\" 지우기", appointment_title(appointment_id)),
            }
        }
    }
}

/// The form's rows for what only a to-do (not a group) has: when, where and with what it can
/// be done, the deadline, priority, estimate and whether it repeats.
fn todo_only_rows_ui(
    ui: &mut egui::Ui,
    form: &mut TodoForm,
    priority_zero: &str,
    estimate_zero: &str,
) {
    ui.label("조건");
    ui.add(
        egui::TextEdit::singleline(&mut form.constraints)
            .desired_width(320.0)
            .hint_text("언제, 어디서, 무엇이 있어야 할 수 있는지"),
    )
    .on_hover_text(
        "AI가 할 일을 고를 때는 메모 대신 이 칸을 봅니다. 12월 1일 이후, 집에서만, \
         컴퓨터 필요, 취미처럼 언제 할지 정하는 데 필요한 것만 적습니다. 생활 규칙에 \
         있는 시간과 요일은 적지 않습니다.",
    );
    ui.end_row();
    ui.label("마감");
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut form.deadline)
                .desired_width(160.0)
                .hint_text("이틀 뒤, 금요일 18시, 11/5 14:00 …"),
        );
        // The date the words were read as, so a misreading shows at once.
        if let Some(deadline) = form.deadline_preview() {
            ui.label(format!("→ {deadline}"));
        }
    });
    ui.end_row();
    ui.label("중요도");
    ui.horizontal(|ui| {
        ui.add(egui::DragValue::new(&mut form.priority).range(0..=5));
        ui.small(priority_zero);
    });
    ui.end_row();
    ui.label("예상 시간(분)");
    ui.horizontal(|ui| {
        ui.add(egui::DragValue::new(&mut form.estimate_minutes).range(0..=6000));
        ui.small(estimate_zero);
    });
    ui.end_row();
    // A long to-do is better split (the owner's plan: suggest it when adding one over two
    // hours).
    if form.estimate_minutes > task_planner::time::LONG_ESTIMATE_MINUTES {
        ui.label("");
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "{}이 넘는 일은 예상이 빗나가기 쉽습니다. 저장한 뒤 \"메모와 단계\"에서 단계로 \
                     나누고 단계마다 시간을 적으세요. 성격이 다른 단계들은 \"할 일로 나누기\"로 \
                     따로 할 일로 만들 수 있습니다.",
                    minutes_text(i64::from(task_planner::time::LONG_ESTIMATE_MINUTES))
                ))
                .small()
                .color(YELLOW),
            )
            .wrap(),
        );
        ui.end_row();
    }
    ui.label("반복");
    ui.checkbox(
        &mut form.repeat,
        "반복하는 할 일(잠자기, 출근 준비, 운동처럼 끝내도 목록에 남음)",
    );
    ui.end_row();
}

/// The form's rows for where it sits: the group it goes in ("위치") and the to-dos and groups
/// it waits for ("먼저 끝낼 일"). Only places that cannot make a loop are offered: never itself,
/// what it is inside of, or (for a group) what is inside it.
fn place_rows_ui(ui: &mut egui::Ui, form: &mut TodoForm, outline: &Outline, editing: Option<&str>) {
    let name = |todo: &TodoItem| outline_list::place_name(outline, todo);
    let own_id = editing.unwrap_or_default();
    let is_self_or_inside = |todo: &TodoItem| {
        !own_id.is_empty() && (todo.id == own_id || outline.is_inside(&todo.id, own_id))
    };
    ui.label("위치");
    let current = form
        .parent
        .as_deref()
        .and_then(|parent| outline.get(parent))
        .map_or("맨 위 (묶음 없음)".to_string(), name);
    egui::ComboBox::from_id_salt("todo_form_parent")
        .selected_text(current)
        .width(320.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut form.parent, None, "맨 위 (묶음 없음)");
            for row in outline.rows() {
                if row.todo.group && !is_self_or_inside(row.todo) {
                    ui.selectable_value(
                        &mut form.parent,
                        Some(row.todo.id.clone()),
                        name(row.todo),
                    );
                }
            }
        });
    ui.end_row();
    ui.label("먼저 끝낼 일");
    ui.vertical(|ui| {
        ui.horizontal_wrapped(|ui| {
            let mut removed = None;
            for (index, waited_id) in form.after.iter().enumerate() {
                let label = outline.get(waited_id).map_or(waited_id.clone(), name);
                if ui
                    .button(format!("{label} ×"))
                    .on_hover_text("누르면 뺍니다")
                    .clicked()
                {
                    removed = Some(index);
                }
            }
            if let Some(index) = removed {
                form.after.remove(index);
            }
            // What it is inside of cannot come first: it would wait for itself.
            let inside_of: Vec<String> = form
                .parent
                .as_deref()
                .map(|parent| {
                    let mut ids: Vec<String> = outline
                        .path(parent)
                        .iter()
                        .map(|group| group.id.clone())
                        .collect();
                    ids.push(parent.to_string());
                    ids
                })
                .unwrap_or_default();
            let mut picked: Option<String> = None;
            egui::ComboBox::from_id_salt("todo_form_after")
                .selected_text("+ 고르기")
                .width(160.0)
                .show_ui(ui, |ui| {
                    for row in outline.rows() {
                        let todo = row.todo;
                        if is_self_or_inside(todo)
                            || form.after.contains(&todo.id)
                            || inside_of.contains(&todo.id)
                            || (!own_id.is_empty() && outline.is_inside(own_id, &todo.id))
                        {
                            continue;
                        }
                        let label = if todo.group {
                            format!("{} (묶음 전체)", name(todo))
                        } else {
                            name(todo)
                        };
                        if ui.selectable_label(false, label).clicked() {
                            picked = Some(todo.id.clone());
                        }
                    }
                });
            if let Some(todo_id) = picked {
                form.after.push(todo_id);
            }
        });
        ui.small(if form.group {
            "고른 일이 모두 끝나야 이 묶음 안의 할 일을 받을 수 있습니다. 다른 묶음의 일도 고를 수 \
             있고, 묶음을 고르면 그 안의 할 일이 모두 끝나야 합니다."
        } else {
            "고른 일이 모두 끝나야 이 일을 받을 수 있습니다. 다른 묶음의 일도 고를 수 있고, \
             묶음을 고르면 그 안의 할 일이 모두 끝나야 합니다."
        });
    });
    ui.end_row();
}

/// The to-dos that finishing `todo_id` lets start: those that wait now and would not once it
/// is off the list, by their place in the outline.
fn unlocked_by(open: &[TodoItem], todo_id: &str) -> Vec<String> {
    let outline = Outline::new(open);
    let without: Vec<TodoItem> = open
        .iter()
        .filter(|todo| todo.id != todo_id)
        .cloned()
        .collect();
    let after = Outline::new(&without);
    outline
        .rows()
        .into_iter()
        .map(|row| row.todo)
        .filter(|todo| !todo.group && todo.id != todo_id)
        .filter(|todo| !outline.is_ready(&todo.id) && after.is_ready(&todo.id))
        .map(|todo| outline_list::place_name(&outline, todo))
        .collect()
}

/// "11-05 (수) 14:00–15:00".
pub(crate) fn appointment_time_text(start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    let start = start.with_timezone(&Local);
    let end = end.with_timezone(&Local);
    let weekday = ["월", "화", "수", "목", "금", "토", "일"]
        [start.format("%u").to_string().parse::<usize>().unwrap_or(1) - 1];
    if start.date_naive() == end.date_naive() {
        format!(
            "{} ({weekday}) {}–{}",
            start.format("%m-%d"),
            start.format("%H:%M"),
            end.format("%H:%M")
        )
    } else {
        format!(
            "{} ({weekday}) {} – {}",
            start.format("%m-%d"),
            start.format("%H:%M"),
            end.format("%m-%d %H:%M")
        )
    }
}

/// A to-do's own deadline: "2026-11-05" or "2026-11-05 18:00".
pub(crate) fn deadline_text(todo: &TodoItem) -> Option<String> {
    todo.deadline.map(|date| match todo.deadline_time {
        Some(time) => format!("{date} {}", time.format("%H:%M")),
        None => date.to_string(),
    })
}

pub(crate) fn local_time(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local).format("%H:%M").to_string()
}

/// `95` → `1 h 35 min`.
/// How `todo` stands against its estimate, from the status.
fn current_time(planner: &PlannerStatus, todo: &TodoItem) -> TodoTime {
    todo_time(
        todo,
        planner
            .minutes_this_round
            .get(&todo.id)
            .copied()
            .unwrap_or(0),
        planner.task_notes.get(&todo.id),
    )
}

/// How long the notes sent to the agent are kept on screen over its older copy: long enough for
/// any save to arrive, short enough that a save that failed shows the agent's copy again.
const NOTES_SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether the agent's copy of the notes may be shown again after `sent` was saved at `at`:
/// the agent has them now, or the save is taken for lost.
fn save_arrived(sent: &TaskNotes, at: std::time::Instant, at_the_agent: &TaskNotes) -> bool {
    sent == at_the_agent || at.elapsed() > NOTES_SAVE_WAIT
}

pub(crate) fn minutes_text(minutes: i64) -> String {
    let minutes = minutes.max(0);
    match (minutes / 60, minutes % 60) {
        (0, rest) => format!("{rest}분"),
        (hours, 0) => format!("{hours}시간"),
        (hours, rest) => format!("{hours}시간 {rest}분"),
    }
}

/// How the reason starts for each kind of request (the old quick buttons' text).
fn reason_start(choice: ChangeChoice) -> &'static str {
    match choice {
        ChangeChoice::Done => "끝낸 것: ",
        ChangeChoice::AlreadyDone => "이미 한 때와 곳: ",
        ChangeChoice::Changed => "바뀐 것: ",
        ChangeChoice::Extend => "더 필요한 까닭: ",
        ChangeChoice::NotFinished => "한 데까지: ",
        ChangeChoice::Repick => "다른 일을 받으려는 까닭: ",
        ChangeChoice::End => "AI 검사를 멈추려는 까닭: ",
    }
}

/// "알아보기: <title>", as long as a title may be.
fn look_into_title(title: &str) -> String {
    format!("알아보기: {title}").chars().take(120).collect()
}

/// `request` again (every half second, for half a minute at most) while the planner is busy
/// with another request.
fn until_not_busy(
    request: impl Fn() -> Result<agent_api::user_api::Status, String>,
) -> Result<agent_api::user_api::Status, String> {
    let mut answer = request();
    for _ in 0..60 {
        match &answer {
            Err(error) if error.contains("다른 요청을 아직 처리하고 있습니다") => {
                thread::sleep(std::time::Duration::from_millis(500));
                answer = request();
            }
            _ => break,
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes_with(steps: &[(&str, bool)]) -> TaskNotes {
        TaskNotes {
            text: String::new(),
            steps: steps
                .iter()
                .map(|(text, done)| TaskStep {
                    text: text.to_string(),
                    done: *done,
                    minutes: None,
                })
                .collect(),
        }
    }

    #[test]
    fn a_save_on_its_way_keeps_the_edit_over_the_agents_older_copy() {
        let ticked = notes_with(&[("Write", true)]);
        let older = notes_with(&[("Write", false)]);
        assert!(!save_arrived(&ticked, std::time::Instant::now(), &older));
    }

    #[test]
    fn the_agents_copy_shows_again_once_it_has_the_save() {
        let ticked = notes_with(&[("Write", true)]);
        assert!(save_arrived(
            &ticked,
            std::time::Instant::now(),
            &ticked.clone()
        ));
    }

    #[test]
    fn a_lost_save_gives_way_to_the_agents_copy_after_the_wait() {
        let ticked = notes_with(&[("Write", true)]);
        let older = notes_with(&[("Write", false)]);
        let long_ago =
            std::time::Instant::now() - NOTES_SAVE_WAIT - std::time::Duration::from_secs(1);
        assert!(save_arrived(&ticked, long_ago, &older));
    }
}

/// The rules `ids` names, as "적용할 내용(적용할 때)", or "없음".
fn usage_rules_text(ids: &[String], rules: &[task_planner::UsageRule]) -> String {
    let named: Vec<String> = rules
        .iter()
        .filter(|rule| ids.contains(&rule.id))
        .map(|rule| format!("{}({})", rule.rule.trim(), rule.when.trim()))
        .collect();
    if named.is_empty() {
        "없음".to_string()
    } else {
        named.join(", ")
    }
}

/// Outside the strict hours: the window check and the AI's blocks rest until they start again
/// (set in the Settings tab's strict mode section).
fn off_strict_hours_ui(ui: &mut egui::Ui, planner: &PlannerStatus) {
    let view = &planner.strict_hours;
    if !view.limited || view.strict_now {
        return;
    }
    crate::style::notice(
        ui,
        crate::style::Tone::Information,
        match view.next_change {
            Some(next) => format!(
                "지금은 엄격 시간대 밖입니다. AI의 창 검사와 AI가 건 차단이 쉬고, 하던 일이 있으면 \
                 일시 정지해 두었다가 엄격 시간대가 다시 시작할 때 이어서 합니다. 엄격 시간대는 \
                 {}에 다시 시작합니다.",
                crate::timetable::moment_text(next)
            ),
            None => "지금은 엄격 시간대 밖입니다. AI의 창 검사와 AI가 건 차단이 쉽니다. 앞으로 \
                     일주일 안에 엄격 시간대가 없습니다."
                .to_string(),
        },
    );
}
