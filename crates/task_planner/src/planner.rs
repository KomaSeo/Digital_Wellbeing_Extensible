//! Responsibility: Assign the user's task from the list and arbitrate change requests, driving
//! the focus session.
//!
//! It drives the AI focus session: an assignment becomes the focus monitor's
//! task (and starts the session); an approved "end" stops it.
//!
//! Every assignment runs for the time the AI gave it (`until`). When that is up, the task
//! stays until the user reports whether it is finished ("done", reviewed by the AI, or "not
//! finished", which keeps the to-do). After a report, or when nothing is assigned, the next
//! task comes only when the user asks for it ([`TaskPlanner::assign`]); meanwhile the agent
//! locks every app (`machine::lockdown`). Routines (`repeat`) stay on the list when finished.
//!
//! Appointments (accepted by the AI under the owner's appointment rules) are fixed: from
//! their start to their end they are the task, whatever ran before, and they end by
//! themselves. A task done away from the computer (sleep, exercise; or such an appointment)
//! locks every app too, and getting off it early needs an urgent reason.

use crate::advisor::{
    AdvisorProvider, AppointmentRequest, PickRequest, Review, ReviewRequest, ReviewedTodo,
    TodoChangeRequest, UsageRulesRequest,
};
use crate::focus_link::{FocusLink, WatchedTask};
use crate::model::{
    occurrence_day, series_id, Appointment, AppointmentHindrance, AppointmentInput, Assignment,
    AssignmentSource, AssignmentSpan, ChangeKind, ChangeRecord, DoneRecord, EstimateMiss,
    ExtensionOffer, GraphPlace, IdleSpan, ListedAppointment, MissCause, PlannerConfig,
    PlannerState, PlannerStatus, ProposalInput, SplitPart, TaskNotes, TaskStep, TimetableEntry,
    TimetableKind, TodoChange, TodoChangeRecord, TodoItem, TodoListWrite, TodoReviewKind,
    UsageRule, WaitingItem, WhenTimeIsUp, APPOINTMENT_GRACE_MINUTES,
};
use crate::outline::Outline;
use ai_client::JudgeError;
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use json_store::JsonStore;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use thiserror::Error;
use tracing::{info, warn};

pub(crate) mod cheat;
pub(crate) mod cheat_wallet;
mod choice;
pub(crate) mod reflection;
pub(crate) mod simulation;
pub(crate) mod strict_hours;
pub use cheat::parse_time_of_day;

const REQUEST_LOG_CAPACITY: usize = 50;
const MAX_TITLE_CHARS: usize = 120;
const MAX_NOTES_CHARS: usize = 1000;
/// [`TodoItem::constraints`] are a line or two, not a second set of notes.
const MAX_CONSTRAINTS_CHARS: usize = 200;
const MIN_REASON_CHARS: usize = 4;
/// Bounds on the time the AI gives one assignment, and the time an approved switch gets
/// when the AI names none.
const MIN_ASSIGNMENT_MINUTES: u32 = 10;
const MAX_ASSIGNMENT_MINUTES: u32 = 720;
const DEFAULT_ASSIGNMENT_MINUTES: u32 = 60;
/// Finished assignments kept for the time spent per to-do (a few weeks).
const ASSIGNMENT_LOG_CAPACITY: usize = 1000;
/// Reasons for going over an estimate kept (oldest dropped first).
const ESTIMATE_MISSES_KEPT: usize = 200;
const MAX_TASK_NOTES_CHARS: usize = 4000;
const MAX_TASK_STEPS: usize = 50;
/// The longest appointment.
const MAX_APPOINTMENT_MINUTES: i64 = 24 * 60;
/// The longest extension of an appointment at a time.
const MAX_EXTENSION_MINUTES: u32 = 240;
/// Ended appointments stay in `planner.json` this long, then the next change drops them.
const APPOINTMENTS_KEPT_FOR: Duration = Duration::days(7);
/// How many days ahead the occurrences of a repeating appointment are listed (to the user,
/// to the AI, for the next appointment's start).
const OCCURRENCE_DAYS_AHEAD: i64 = 7;
/// How far the to-do tab's list looks for a repeating appointment's next day.
const LISTED_DAYS_AHEAD: i64 = 366;

/// Responsibility: Report why an assignment or a change request was refused.
/// How [`PlannerError::NothingFits`] starts: an answer of the AI, not a failure, so the apps
/// show it as one.
pub const NOTHING_FITS: &str = "지금 할 수 있는 할 일이 없습니다.";

#[derive(Debug, Error)]
pub enum PlannerError {
    #[error("할 일 목록이 비어 있습니다. 먼저 할 일을 추가하세요")]
    NotActive,
    #[error("다른 요청을 아직 처리하고 있습니다")]
    Busy,
    #[error("없거나 이미 끝낸 할 일입니다('{0}')")]
    UnknownTodo(String),
    #[error("이유를 적어 주세요({MIN_REASON_CHARS}글자 이상)")]
    ReasonTooShort,
    #[error("새로 할 일이 비어 있습니다")]
    EmptyTask,
    #[error("AI가 목록에 없는 할 일을 골랐습니다('{0}')")]
    BadPick(String),
    /// The AI offers nothing because no to-do can be done now; holds its reason.
    #[error("{NOTHING_FITS} AI의 말: {0}\n있는 곳이나 형편이 달라졌으면 \"지금 상황\"을 고치고, 다른 할 일이 있으면 할 일 탭에서 추가한 뒤 다시 받으세요.")]
    NothingFits(String),
    #[error("할 일에 제목을 적어 주세요(제목은 {MAX_TITLE_CHARS}글자, 메모는 {MAX_NOTES_CHARS}글자, 제약은 {MAX_CONSTRAINTS_CHARS}글자까지)")]
    BadProposal,
    #[error("\"{0}\"은(는) 이미 목록에 있습니다")]
    Duplicate(String),
    #[error(
        "할 일 시간이 다 됐습니다. 먼저 변경 요청으로 보고하세요(끝냈다, 다 못 했다, 연장하기 등)"
    )]
    ReportFirst,
    #[error("더 이상 쓰지 않는 요청입니다. 하던 일을 그만두려면 \"다 못 했다\"를 보내세요.")]
    NoLongerUsed,
    #[error("\"이미 처리했어요\", \"일이 변경되었어요\", \"다른 일 받기\"는 할 일을 시작하기 전에 추천 화면에서 보냅니다. 시작한 지 5분이 안 됐으면 \"다시 고르기\"로 추천 화면에 돌아갈 수 있고, 그 뒤에는 할 일 탭에서 그 할 일을 고치거나 \"다 못 했다\"를 보내세요.")]
    OnlyOnTheOffer,
    #[error("이미 시작한 일이 있습니다: {0}")]
    AlreadyRunning(String),
    #[error("지금 할 일이 없습니다")]
    NothingAssigned,
    #[error("비상 사용이 꺼져 있습니다(설정 → 엄격 모드 → 비상 사용)")]
    CheatOff,
    #[error("비상 사용은 정해진 시간대에 저절로 시작합니다")]
    CheatByTimes,
    #[error("남은 비상 사용 시간이 없습니다")]
    NoCheatLeft,
    /// Holds ". <when>부터 쓸 수 있습니다", or nothing when no hours come within a week.
    #[error("지금은 비상 사용을 쓸 수 있는 시간이 아닙니다{0}")]
    CheatOffHours(String),
    #[error("비상 사용이 끝난 뒤 쉬는 중입니다. {0}부터 다시 시작할 수 있습니다")]
    CheatResting(String),
    #[error("{0}")]
    Reflection(String),
    #[error("고를 할 일이 없습니다. \"할 일 받기\"를 다시 누르세요.")]
    NothingOffered,
    #[error("다시 고를 수 있는 시간이 지났습니다. 이 일을 그만두려면 \"다 못 했다\"를 보내세요.")]
    TooLateToChooseAgain,
    #[error("지금은 엄격 시간대 밖이라서 창 검사와 차단이 이미 쉬고 있습니다")]
    CheatOffStrictHours,
    #[error("약속은 시각이 정해져 있어서 일시 정지할 수 없습니다")]
    AppointmentCannotPause,
    #[error("약속에 제목(2~{MAX_TITLE_CHARS}글자)과 시간을 적어 주세요. 끝은 시작보다 늦고 지금보다 뒤여야 하며, 약속은 24시간을 넘지 못합니다")]
    BadAppointment,
    #[error("\"{0}\" 약속과 시간이 겹칩니다")]
    AppointmentOverlaps(String),
    #[error("없는 약속입니다('{0}')")]
    UnknownAppointment(String),
    #[error("연장은 약속이 끝난 뒤 30분 안에, 10분에서 {MAX_EXTENSION_MINUTES}분까지 요청합니다")]
    BadExtension,
    #[error("연장은 5분에서 {MAX_EXTENSION_MINUTES}분까지 요청합니다. 약속은 끝난 뒤에 연장을 요청하세요")]
    BadTaskExtension,
    #[error("AI: {0}")]
    Ai(#[from] JudgeError),
    #[error("저장하지 못했습니다: {0}")]
    Io(#[from] std::io::Error),
    #[error("없는 기다리는 일입니다('{0}')")]
    UnknownWaiting(String),
    #[error("제목은 2~{MAX_TITLE_CHARS}글자입니다")]
    BadTitle,
    #[error("\"{0}\"은(는) 아직 시작할 수 없습니다. 먼저 끝낼 일: {1}")]
    Waiting(String, String),
    #[error("\"{0}\"은(는) 묶음입니다. 묶음 안의 할 일을 고르세요")]
    GroupNotAssignable(String),
    #[error("없는 묶음입니다('{0}')")]
    UnknownGroup(String),
    #[error("묶음 \"{0}\" 안에 할 일이 남아 있습니다. 먼저 안의 할 일을 옮기거나 지우세요")]
    GroupNotEmpty(String),
    #[error("\"{0}\"을(를) 자기 안으로 옮길 수 없습니다")]
    IntoItself(String),
    #[error("이렇게 하면 서로를 기다려서 아무것도 시작할 수 없게 됩니다: {0}")]
    WaitingLoop(String),
    #[error("나눌 수 없습니다: {0}")]
    BadSplit(String),
}

/// Responsibility: Own the planner's config and state stores, and run assign / request_change
/// against the AI advisor.
pub struct TaskPlanner {
    config: JsonStore<PlannerConfig>,
    state: JsonStore<PlannerState>,
    focus: Arc<dyn FocusLink>,
    advisor: AdvisorProvider,
    /// Held for a whole assign/review, so two clicks cannot race. The AI call
    /// happens under it, but no data lock is held during the call.
    busy: Mutex<()>,
    /// When the program usage rules of the current task were last asked for and not
    /// answered, so a failing AI is asked again only now and then.
    rules_asked_at: Mutex<Option<DateTime<Utc>>>,
}

impl TaskPlanner {
    pub fn new(
        config: JsonStore<PlannerConfig>,
        state: JsonStore<PlannerState>,
        focus: Arc<dyn FocusLink>,
        advisor: AdvisorProvider,
    ) -> Self {
        Self {
            config,
            state,
            focus,
            advisor,
            busy: Mutex::new(()),
            rules_asked_at: Mutex::new(None),
        }
    }

    pub fn config_store(&self) -> &JsonStore<PlannerConfig> {
        &self.config
    }

    #[cfg(test)]
    pub(crate) fn state_store_for_tests(&self) -> &JsonStore<PlannerState> {
        &self.state
    }

    #[cfg(test)]
    pub(crate) fn standing_choice_for_tests(
        &self,
        now: DateTime<Utc>,
    ) -> Option<crate::choice::Choice> {
        self.standing_choice(&self.state.get(), now)
    }

    /// The admin's to-dos plus approved proposals the admin has not removed,
    /// minus finished ones.
    pub(crate) fn open_todos(&self) -> Vec<TodoItem> {
        let state = self.state.get();
        let config = self.config.get();
        config
            .todos
            .into_iter()
            .chain(
                state
                    .proposed
                    .iter()
                    .filter(|todo| !config.dismissed.contains(&todo.id))
                    .cloned(),
            )
            .filter(|todo| todo.repeat || !state.is_done(&todo.id))
            .collect()
    }

    /// Minutes spent on the to-do `todo_id` so far, the running assignment included.
    fn minutes_spent_on(&self, todo_id: &str, now: DateTime<Utc>) -> i64 {
        let state = self.state.get();
        let finished: i64 = state
            .assignment_log
            .iter()
            .filter(|span| span.todo_id.as_deref() == Some(todo_id))
            .map(AssignmentSpan::minutes)
            .sum();
        let running = state
            .assignment
            .as_ref()
            .filter(|assignment| assignment.todo_id.as_deref() == Some(todo_id))
            .map_or(0, |assignment| assignment.span_until(now).minutes());
        finished + running
    }

    /// Appointments that have not ended (and were not ended early), soonest first. An
    /// appointment runs until [`Self::runs_until`].
    pub fn appointments(&self, now: DateTime<Utc>) -> Vec<Appointment> {
        let state = self.state.get();
        let mut appointments: Vec<Appointment> = self
            .occurrences(now)
            .into_iter()
            .filter(|appointment| {
                runs_until(&state, appointment) > now
                    && !state.ended_appointments.contains(&appointment.id)
            })
            .collect();
        appointments.sort_by_key(|appointment| appointment.start);
        appointments
    }

    /// Every appointment on the list once ([`ListedAppointment`]), soonest first: a one-time
    /// appointment until it has ended; a repeating one at its next day that has not ended or
    /// been skipped, looking up to [`LISTED_DAYS_AHEAD`] days ahead.
    pub fn appointment_list(&self, now: DateTime<Utc>) -> Vec<ListedAppointment> {
        let state = self.state.get();
        let today = now.with_timezone(&Local).date_naive();
        let mut listed: Vec<ListedAppointment> = self
            .config
            .get()
            .appointments
            .iter()
            .filter_map(|appointment| {
                let occurrences = appointment.occurrences(
                    today - Duration::days(1),
                    today + Duration::days(LISTED_DAYS_AHEAD),
                );
                let next = occurrences.iter().find(|occurrence| {
                    runs_until(&state, occurrence) > now
                        && !state.ended_appointments.contains(&occurrence.id)
                })?;
                // Skipped: taken off before it began (one that ended early had begun).
                let skipped_days = occurrences
                    .iter()
                    .filter(|occurrence| {
                        occurrence.start > now
                            && occurrence.start < next.start
                            && state.ended_appointments.contains(&occurrence.id)
                    })
                    .filter_map(|occurrence| occurrence_day(&occurrence.id))
                    .collect();
                Some(ListedAppointment {
                    next: next.clone(),
                    skipped_days,
                })
            })
            .collect();
        listed.sort_by_key(|listed| listed.next.start);
        listed
    }

    /// The appointments on the list as they take place from yesterday to
    /// [`OCCURRENCE_DAYS_AHEAD`] days from now: a repeating one once per day it repeats on,
    /// ended or not.
    fn occurrences(&self, now: DateTime<Utc>) -> Vec<Appointment> {
        let today = now.with_timezone(&Local).date_naive();
        let first = today - Duration::days(1);
        let last = today + Duration::days(OCCURRENCE_DAYS_AHEAD);
        self.config
            .get()
            .appointments
            .iter()
            .flat_map(|appointment| appointment.occurrences(first, last))
            .collect()
    }

    /// A listed appointment (an occurrence) that `appointment` overlaps on one of its days
    /// in the coming week; the occurrences of `replaced_series` do not count.
    fn overlapping(
        &self,
        now: DateTime<Utc>,
        appointment: &AppointmentInput,
        replaced_series: Option<&str>,
    ) -> Option<Appointment> {
        let today = now.with_timezone(&Local).date_naive();
        let asked = Appointment {
            id: String::new(),
            title: appointment.title.clone(),
            notes: String::new(),
            start: appointment.start,
            end: appointment.end,
            away_from_computer: false,
            repeat_weekdays: appointment.repeat_weekdays.clone(),
        }
        .occurrences(
            today - Duration::days(1),
            today + Duration::days(OCCURRENCE_DAYS_AHEAD),
        );
        self.appointments(now).into_iter().find(|existing| {
            replaced_series != Some(series_id(&existing.id))
                && asked.iter().any(|occurrence| {
                    existing.start < occurrence.end && occurrence.start < existing.end
                })
        })
    }

    /// The appointment that ended last, within the last half hour, if it may be extended.
    pub fn extension_offer(&self, now: DateTime<Utc>) -> Option<ExtensionOffer> {
        let state = self.state.get();
        self.occurrences(now)
            .into_iter()
            .filter(|appointment| !state.ended_appointments.contains(&appointment.id))
            .map(|appointment| {
                let ended_at = runs_until(&state, &appointment);
                ExtensionOffer {
                    appointment,
                    ended_at,
                }
            })
            .filter(|offer| {
                offer.ended_at <= now
                    && now - offer.ended_at < Duration::minutes(APPOINTMENT_GRACE_MINUTES)
            })
            .max_by_key(|offer| offer.ended_at)
    }

    /// Keep what the user wrote about their situation for the picks from now on (the owner's
    /// request: "할일 받을 때 현재 상황을 설명할 수 있도록 칸을 만들어줘", "주관식으로").
    pub fn set_situation(&self, situation: &str) -> Result<(), PlannerError> {
        let situation: String = situation.trim().chars().take(MAX_NOTES_CHARS).collect();
        self.state
            .update(|planner_state| planner_state.situation = situation)?;
        Ok(())
    }

    /// An assignment that ends at `until`, cut off at the start of the next appointment.
    fn cut_at_next_appointment(&self, now: DateTime<Utc>, until: DateTime<Utc>) -> DateTime<Utc> {
        self.appointments(now)
            .iter()
            .map(|appointment| appointment.start)
            .filter(|start| *start > now)
            .min()
            .map_or(until, |start| until.min(start))
    }

    /// Start the appointment that runs now, if it is not the task yet: it replaces whatever
    /// runs (the replaced to-do stays on the list). Ends an appointment that is over or was
    /// removed. Returns the appointment's assignment when one runs.
    fn keep_appointments(&self, now: DateTime<Utc>) -> Result<Option<Assignment>, PlannerError> {
        let appointments = self.appointments(now);
        let current = self.state.get().assignment;
        if let Some(appointment_id) = current
            .as_ref()
            .and_then(|assignment| assignment.appointment_id.as_ref())
        {
            if !appointments
                .iter()
                .any(|appointment| &appointment.id == appointment_id && appointment.start <= now)
            {
                info!("appointment {appointment_id} is over");
                self.end(now)?;
            }
        }
        let state = self.state.get();
        let Some(running) = appointments
            .into_iter()
            .find(|appointment| appointment.start <= now && now < runs_until(&state, appointment))
        else {
            return Ok(None);
        };
        let current = self.state.get().assignment;
        if let Some(mut current) = current
            .filter(|assignment| assignment.appointment_id.as_deref() == Some(running.id.as_str()))
        {
            // Started by an older version as away from the computer: no longer locks.
            if current.away_from_computer {
                current.away_from_computer = false;
                self.state.update(|planner_state| {
                    if let Some(assignment) = planner_state.assignment.as_mut() {
                        assignment.away_from_computer = false;
                    }
                })?;
            }
            return Ok(Some(current));
        }
        let task = if running.notes.trim().is_empty() {
            running.title.clone()
        } else {
            format!("{} — {}", running.title, running.notes.trim())
        };
        let assignment = Assignment {
            todo_id: None,
            task,
            why: "약속 시간입니다".into(),
            source: AssignmentSource::Planner,
            at: now,
            until: Some(runs_until(&state, &running)),
            when_time_is_up: WhenTimeIsUp::Reassign,
            // Never locks: the window checks judge what has to do with the appointment.
            away_from_computer: false,
            appointment_id: Some(running.id.clone()),
            open: Vec::new(),
            paused_since: None,
            idle: Vec::new(),
            usage_rules: None,
            choice: None,
        };
        info!("appointment started: {}", running.title);
        self.apply(assignment.clone())?;
        // Cheat time goes on during an appointment; the task it paused was just replaced, so
        // nothing starts again when it ends.
        self.state.update(|planner_state| {
            if let Some(session) = planner_state.cheat.as_mut() {
                session.paused_task = false;
            }
        })?;
        Ok(Some(assignment))
    }

    /// There are to-dos but none is assigned: the agent locks every app until the user asks
    /// for their task.
    /// The current task's time is up and the user has not reported on it (not an appointment,
    /// which ends on its own).
    pub fn report_due(&self, now: DateTime<Utc>) -> bool {
        self.state.get().assignment.is_some_and(|assignment| {
            assignment.appointment_id.is_none() && assignment.time_is_up(now)
        })
    }

    /// The current task is paused ("일시 정지").
    pub fn paused(&self) -> bool {
        self.state
            .get()
            .assignment
            .is_some_and(|assignment| assignment.paused_since.is_some())
    }

    pub fn waiting_for_task(&self) -> bool {
        self.state.get().assignment.is_none() && self.is_active()
    }

    /// Something left to do: the user cannot type a task freely.
    pub fn is_active(&self) -> bool {
        self.is_active_with(&self.open_todos())
    }

    /// The planner is always on; it has nothing to do only when no to-do is open.
    fn is_active_with(&self, open: &[TodoItem]) -> bool {
        open.iter().any(|todo| !todo.group)
    }

    pub fn status(&self) -> PlannerStatus {
        let state = self.state.get();
        let now = Utc::now();
        let open_todos = self.open_todos();
        // Finished spans plus the one running now.
        let mut spans: Vec<AssignmentSpan> = state.assignment_log.iter().cloned().collect();
        if let Some(current) = &state.assignment {
            spans.push(current.span_until(now));
        }
        let start_of_today = Local::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|midnight| midnight.and_local_timezone(Local).earliest())
            .map(|midnight| midnight.with_timezone(&Utc))
            .unwrap_or(now - Duration::days(1));
        let mut minutes_today = BTreeMap::new();
        let mut minutes_total = BTreeMap::new();
        // A routine counts again from its last finish.
        let mut minutes_this_round: BTreeMap<String, i64> = BTreeMap::new();
        for todo in &open_todos {
            let last_done = todo.repeat.then(|| {
                state
                    .done
                    .iter()
                    .filter(|done| done.todo_id == todo.id)
                    .map(|done| done.at)
                    .max()
            });
            let spent: i64 = spans
                .iter()
                .filter(|span| span.todo_id.as_deref() == Some(todo.id.as_str()))
                .map(|span| {
                    let started = match last_done.flatten() {
                        Some(done_at) => span.started.max(done_at),
                        None => span.started,
                    };
                    span.minutes_within(started, span.ended)
                })
                .sum();
            minutes_this_round.insert(todo.id.clone(), spent);
        }
        let mut minutes_last_week: BTreeMap<String, i64> = BTreeMap::new();
        for span in &spans {
            let Some(todo_id) = &span.todo_id else {
                continue;
            };
            let last_week = span.minutes_within(now - Duration::days(7), span.ended);
            if last_week > 0 {
                *minutes_last_week.entry(todo_id.clone()).or_insert(0) += last_week;
            }
            let total = span.minutes();
            *minutes_total.entry(todo_id.clone()).or_insert(0) += total;
            let today = span.minutes_within(start_of_today, span.ended);
            if today > 0 {
                *minutes_today.entry(todo_id.clone()).or_insert(0) += today;
            }
        }
        PlannerStatus {
            always_allowed: self
                .config
                .get()
                .always_allowed
                .into_iter()
                .filter(|todo_id| open_todos.iter().any(|todo| &todo.id == todo_id))
                .collect(),
            always_allowed_scheduled: BTreeSet::new(),
            extension_offer: self.extension_offer(now),
            situation: state.situation.clone(),
            active: self.is_active_with(&open_todos),
            assignment: state.assignment.clone(),
            choice: self.standing_choice(&state, Utc::now()),
            choose_again_until: state
                .assignment
                .as_ref()
                .and_then(|assignment| assignment.choice.as_ref()?.again_until()),
            recent_requests: state.requests.iter().rev().take(10).cloned().collect(),
            recent_proposals: state.proposals.iter().rev().take(10).cloned().collect(),
            recent_todo_changes: state.todo_changes.iter().rev().take(20).cloned().collect(),
            recent_done: state
                .done
                .iter()
                .rev()
                .filter(|done| now - done.at < Duration::days(7))
                .cloned()
                .collect(),
            minutes_today,
            minutes_total,
            task_notes: state
                .task_notes
                .iter()
                .filter(|(todo_id, _)| open_todos.iter().any(|todo| &todo.id == *todo_id))
                .map(|(todo_id, notes)| (todo_id.clone(), notes.clone()))
                .collect(),
            graph_positions: state
                .graph_positions
                .iter()
                .filter(|(todo_id, _)| open_todos.iter().any(|todo| &todo.id == *todo_id))
                .map(|(todo_id, position)| (todo_id.clone(), *position))
                .collect(),
            report_due: state
                .assignment
                .as_ref()
                .is_some_and(|assignment| assignment.time_is_up(now)),
            minutes_this_round,
            minutes_last_week,
            estimate_accuracy: crate::time::estimate_accuracy(&state.done).0,
            group_accuracy: crate::time::estimate_accuracy(&state.done).1,
            appointments: self.appointments(now),
            appointment_list: self.appointment_list(now),
            usage_rules: self.config.get().usage_rules,
            todo_reviews: self.config.get().todo_reviews,
            waiting: state.waiting.clone(),
            cheat: self.cheat_view(&state, now),
            strict_hours: self.strict_hours_view(now),
            reflections: state.reflections.clone(),
            reflection_proposals: state.reflection_proposals.clone(),
            reflection_result: state.reflection_result.clone(),
            reflection_refusals: state.reflection_refusals.clone(),
            reflection_reminder: self.config.get().reflection_reminder,
            reflection_due: self.reflection_due(now),
            reflection_next: self.config.get().reflection_reminder.next_due(now),
            open_todos,
        }
    }

    // --- waiting ---------------------------------------------------------

    /// The user adds something to wait for by hand.
    pub fn add_waiting(
        &self,
        now: DateTime<Utc>,
        title: &str,
        notes: &str,
        check_on: NaiveDate,
    ) -> Result<(), PlannerError> {
        let title = clip(title, MAX_TITLE_CHARS);
        if title.chars().count() < 2 {
            return Err(PlannerError::BadTitle);
        }
        let item = WaitingItem {
            id: format!("w{}", now.timestamp_millis()),
            title,
            notes: clip(notes, MAX_NOTES_CHARS),
            check_on,
            since: now,
        };
        self.state
            .update(|planner_state| planner_state.waiting.push(item))?;
        Ok(())
    }

    /// Take something off the waiting list (`arrived`: it came, so dealing with it becomes a
    /// to-do; otherwise it is no longer awaited).
    pub fn end_waiting(
        &self,
        now: DateTime<Utc>,
        id: &str,
        arrived: bool,
    ) -> Result<Vec<TodoListWrite>, PlannerError> {
        let item = self
            .state
            .get()
            .waiting
            .into_iter()
            .find(|item| item.id == id)
            .ok_or_else(|| PlannerError::UnknownWaiting(id.to_string()))?;
        self.state
            .update(|planner_state| planner_state.waiting.retain(|item| item.id != id))?;
        if !arrived {
            return Ok(Vec::new());
        }
        Ok(vec![TodoListWrite::Put(TodoItem {
            id: format!("p{}", now.timestamp_millis()),
            notes: item.notes,
            proposed: true,
            ..TodoItem::new(clip(&format!("처리하기: {}", item.title), MAX_TITLE_CHARS))
        })])
    }

    /// What has been awaited until its day to check on it becomes a to-do to check on it
    /// (the owner: "확인하는 할 일을 추가하는 방향으로"), returned as the writes that put them on
    /// the list.
    pub fn waiting_due(&self, now: DateTime<Utc>) -> Result<Vec<TodoListWrite>, PlannerError> {
        let today = now.with_timezone(&Local).date_naive();
        let due: Vec<WaitingItem> = self
            .state
            .get()
            .waiting
            .into_iter()
            .filter(|item| item.check_on <= today)
            .collect();
        if due.is_empty() {
            return Ok(Vec::new());
        }
        self.state
            .update(|planner_state| planner_state.waiting.retain(|item| item.check_on > today))?;
        Ok(due
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                let notes = format!(
                    "{}부터 기다렸습니다. 왔는지 확인하고, 오지 않았으면 다시 연락하세요. {}",
                    item.since.with_timezone(&Local).format("%Y-%m-%d"),
                    item.notes
                );
                TodoListWrite::Put(TodoItem {
                    id: format!("p{}{index}", now.timestamp_millis()),
                    notes: clip(notes.trim(), MAX_NOTES_CHARS),
                    deadline: Some(item.check_on),
                    proposed: true,
                    ..TodoItem::new(clip(&format!("확인하기: {}", item.title), MAX_TITLE_CHARS))
                })
            })
            .collect())
    }

    /// Save the user's notes and steps for an open to-do. They change nothing the rules
    /// depend on, so no AI is asked.
    /// The user said why `todo_id` went over its estimate ("다 못 했다" on a to-do past its
    /// estimate). Kept for the AI's questions and the statistics; it changes nothing else.
    pub fn record_estimate_miss(
        &self,
        now: DateTime<Utc>,
        todo_id: &str,
        cause: MissCause,
    ) -> Result<EstimateMiss, PlannerError> {
        let open = self.open_todos();
        let todo = open
            .iter()
            .find(|todo| todo.id == todo_id && !todo.group)
            .ok_or_else(|| PlannerError::UnknownTodo(todo_id.to_string()))?;
        let state = self.state.get();
        let miss = EstimateMiss {
            at: now,
            todo_id: todo.id.clone(),
            title: todo.title.clone(),
            estimate_minutes: todo.estimate_minutes.unwrap_or(0),
            spent_minutes: spent_this_round(&state, todo, now),
            cause,
        };
        self.state.update(|planner_state| {
            planner_state.estimate_misses.push_back(miss.clone());
            while planner_state.estimate_misses.len() > ESTIMATE_MISSES_KEPT {
                planner_state.estimate_misses.pop_front();
            }
        })?;
        info!(
            "\"{}\" went over its estimate: {}",
            miss.title,
            cause.korean()
        );
        Ok(miss)
    }

    pub fn put_task_notes(&self, todo_id: &str, mut notes: TaskNotes) -> Result<(), PlannerError> {
        if !self.open_todos().iter().any(|todo| todo.id == todo_id) {
            return Err(PlannerError::UnknownTodo(todo_id.to_string()));
        }
        notes.text = notes.text.chars().take(MAX_TASK_NOTES_CHARS).collect();
        notes.steps.truncate(MAX_TASK_STEPS);
        for step in &mut notes.steps {
            step.text = step.text.trim().chars().take(MAX_TITLE_CHARS).collect();
            step.minutes = step
                .minutes
                .filter(|minutes| *minutes > 0)
                .map(|minutes| minutes.min(6000));
        }
        notes.steps.retain(|step| !step.text.is_empty());
        self.state.update(|planner_state| {
            planner_state.task_notes.insert(todo_id.to_string(), notes);
        })?;
        // The window check reads the steps left of the current to-do: new ones count at once.
        self.follow_assignment()?;
        Ok(())
    }

    /// Keep where the user put these to-dos' (and groups') boxes in the graph view. Only a
    /// layout: no review, no record. Boxes of to-dos no longer on the list are forgotten.
    pub fn put_graph_positions(
        &self,
        positions: &BTreeMap<String, GraphPlace>,
    ) -> Result<(), PlannerError> {
        let open: BTreeSet<String> = self.open_todos().into_iter().map(|todo| todo.id).collect();
        if let Some(unknown) = positions.keys().find(|todo_id| !open.contains(*todo_id)) {
            return Err(PlannerError::UnknownTodo(unknown.clone()));
        }
        self.state.update(|planner_state| {
            for (todo_id, place) in positions {
                if place.left.is_finite() && place.top.is_finite() {
                    // Far enough for any list, near enough that a box cannot get lost.
                    let limit = 100_000.0;
                    planner_state.graph_positions.insert(
                        todo_id.clone(),
                        GraphPlace {
                            left: place.left.clamp(-limit, limit),
                            top: place.top.clamp(-limit, limit),
                        },
                    );
                }
            }
            planner_state
                .graph_positions
                .retain(|todo_id, _| open.contains(todo_id));
        })?;
        Ok(())
    }

    /// The user asks to add, edit or remove a to-do (from the Focus app or their AI
    /// assistant, named by `via`). The AI reviews it against the life rules and fills in the
    /// fields of a new to-do the user left empty. The decision is logged and returned; the
    /// caller applies an approved one ([`Self::writes_for`]) to `planner.json`. When the AI
    /// cannot answer, the record says so (`ai_failed`) and nothing is approved. Works
    /// whether or not the planner is on.
    pub fn review_todo_change(
        &self,
        now: DateTime<Utc>,
        change: TodoChange,
        reason: &str,
        via: &str,
    ) -> Result<TodoChangeRecord, PlannerError> {
        self.todo_change_with(now, change, reason, via, TodoChangeReview::ByTheAi)
    }

    /// The AI's suggestions for the empty fields of a to-do the user is writing ("빈칸 자동
    /// 채우기"; the owner: "빈칸 자동 채우기 버튼을 추가하기 에서 분리해줘"): nothing is saved,
    /// the form shows them for the user to keep or change. `todo_id` names the to-do being
    /// edited. Fields the user filled come back empty (or 0).
    pub fn fill_todo(
        &self,
        now: DateTime<Utc>,
        draft: &ProposalInput,
        todo_id: Option<&str>,
    ) -> Result<ReviewedTodo, PlannerError> {
        let current = todo_id.and_then(|todo_id| {
            self.open_todos()
                .into_iter()
                .find(|todo| todo.id == todo_id)
        });
        if draft.title.trim().is_empty() && current.is_none() {
            return Err(PlannerError::Reflection(
                "제목을 먼저 적어야 빈칸을 채울 수 있습니다.".into(),
            ));
        }
        let now_local = local_now_text(now);
        let filled = (self.advisor)(&self.focus.ai_settings())
            .and_then(|advisor| {
                advisor.fill_todo(&crate::advisor::FillRequest {
                    now_local: &now_local,
                    draft,
                    current: current.as_ref(),
                })
            })
            .map_err(|error| {
                PlannerError::Reflection(format!("AI가 빈칸을 채우지 못했습니다: {error}"))
            })?;
        // Only what the user left empty, within the limits a saved to-do has.
        Ok(ReviewedTodo {
            title: String::new(),
            notes: if draft.notes.is_empty() {
                filled.notes.trim().chars().take(MAX_NOTES_CHARS).collect()
            } else {
                String::new()
            },
            constraints: if draft.constraints.is_empty() {
                clip(&filled.constraints, MAX_CONSTRAINTS_CHARS)
            } else {
                String::new()
            },
            deadline: if draft.deadline.is_none() {
                crate::parse_deadline_value(&filled.deadline)
                    .map(|(date, time)| match time {
                        Some(time) => format!("{date} {}", time.format("%H:%M")),
                        None => date.to_string(),
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            },
            priority: if draft.priority.is_none() {
                filled.priority.min(5)
            } else {
                0
            },
            estimate_minutes: if draft.estimate_minutes.is_none() {
                filled.estimate_minutes.min(6000)
            } else {
                0
            },
            away_from_computer: false,
        })
    }

    /// Add, edit or remove a to-do without the AI's review, approved at once and logged like a
    /// reviewed change; the caller puts it in force. Outside strict mode (the settings are not
    /// protected yet), when anyone may change anything anyway. An addition keeps the user's
    /// fields and the defaults (no AI fills it in, here or in a review). An appointment still goes to the AI
    /// ([`Self::review_todo_change`]).
    pub fn todo_change_without_review(
        &self,
        now: DateTime<Utc>,
        change: TodoChange,
        reason: &str,
        via: &str,
    ) -> Result<TodoChangeRecord, PlannerError> {
        self.todo_change_with(now, change, reason, via, TodoChangeReview::None)
    }

    fn todo_change_with(
        &self,
        now: DateTime<Utc>,
        change: TodoChange,
        reason: &str,
        via: &str,
        review_by: TodoChangeReview,
    ) -> Result<TodoChangeRecord, PlannerError> {
        if review_by == TodoChangeReview::None
            && !matches!(
                change,
                TodoChange::Add { .. }
                    | TodoChange::Edit { .. }
                    | TodoChange::Remove { .. }
                    | TodoChange::Move { .. }
                    | TodoChange::SetAfter { .. }
                    | TodoChange::Split { .. }
                    | TodoChange::EditAppointment { .. }
                    | TodoChange::RemoveAppointment { .. }
            )
        {
            return self.todo_change_with(now, change, reason, via, TodoChangeReview::ByTheAi);
        }
        let _busy = self.busy.try_lock().ok_or(PlannerError::Busy)?;
        let reason = reason
            .trim()
            .chars()
            .take(MAX_NOTES_CHARS)
            .collect::<String>();
        let open = self.open_todos();
        // No count limit: what may be added or changed is the AI's call, by the owner's life
        // rules and instructions (the AI also sees the recent to-do changes).
        let state = self.state.get();
        let change = clean_change(change, now)?;
        let outline = Outline::new(&open);
        // Groups, moves and the order are put in force without asking the AI.
        let review_by = if review_by == TodoChangeReview::ByTheAi && needs_no_review(&change, &open)
        {
            TodoChangeReview::NotNeeded
        } else if review_by == TodoChangeReview::ByTheAi
            && review_kind(&change).is_some_and(|kind| !self.config.get().todo_reviews.is_on(kind))
        {
            // The owner turned this kind's review off (the default): in force at once.
            TodoChangeReview::TurnedOff
        } else {
            review_by
        };
        let target = match &change {
            // The same title may be in two groups ("자료 조사" for two projects), not twice in one.
            TodoChange::Add { todo } => {
                if let Some(duplicate) = open.iter().find(|existing| {
                    existing.group == todo.group
                        && outline.parent(&existing.id).map(|group| group.id.as_str())
                            == todo.parent.as_deref()
                        && existing.title.trim().eq_ignore_ascii_case(&todo.title)
                }) {
                    return Err(PlannerError::Duplicate(duplicate.title.clone()));
                }
                None
            }
            TodoChange::AddAppointment { appointment } => {
                if let Some(overlapping) = self.overlapping(now, appointment, None) {
                    return Err(PlannerError::AppointmentOverlaps(overlapping.title));
                }
                None
            }
            TodoChange::EditAppointment {
                appointment_id,
                appointment,
            } => {
                if !self
                    .config
                    .get()
                    .appointments
                    .iter()
                    .any(|existing| &existing.id == appointment_id)
                {
                    return Err(PlannerError::UnknownAppointment(appointment_id.clone()));
                }
                if let Some(overlapping) =
                    self.overlapping(now, appointment, Some(appointment_id.as_str()))
                {
                    return Err(PlannerError::AppointmentOverlaps(overlapping.title));
                }
                None
            }
            TodoChange::RemoveAppointment { appointment_id } => {
                // An occurrence's id: only that day's occurrence comes off.
                let known = if occurrence_day(appointment_id).is_some() {
                    self.appointments(now)
                        .iter()
                        .any(|existing| &existing.id == appointment_id)
                } else {
                    self.config
                        .get()
                        .appointments
                        .iter()
                        .any(|existing| &existing.id == appointment_id)
                };
                if !known {
                    return Err(PlannerError::UnknownAppointment(appointment_id.clone()));
                }
                None
            }
            TodoChange::Edit { todo_id, .. } | TodoChange::Remove { todo_id } => {
                if review_by == TodoChangeReview::ByTheAi
                    && reason.chars().count() < MIN_REASON_CHARS
                {
                    return Err(PlannerError::ReasonTooShort);
                }
                Some(
                    open.iter()
                        .find(|existing| &existing.id == todo_id)
                        .cloned()
                        .ok_or_else(|| PlannerError::UnknownTodo(todo_id.clone()))?,
                )
            }
            // Moving, drawing the order and splitting need no reason: no AI reviews them.
            TodoChange::Move { todo_id, .. }
            | TodoChange::SetAfter { todo_id, .. }
            | TodoChange::Split { todo_id, .. } => Some(
                open.iter()
                    .find(|existing| &existing.id == todo_id)
                    .cloned()
                    .ok_or_else(|| PlannerError::UnknownTodo(todo_id.clone()))?,
            ),
        };
        if let (Some(before), TodoChange::Split { .. }) = (&target, &change) {
            check_split(&change, before)?;
        }
        // Where to-dos sit and what they wait for is checked whoever reviews the change.
        check_placement(&change, target.as_ref(), &open)?;

        let recent: Vec<TodoChangeRecord> = state
            .todo_changes
            .iter()
            .rev()
            .filter(|record| record.went_to_the_ai())
            .cloned()
            .collect();
        let history = self.focus.recent_activity();
        let now_local = local_now_text(now);
        let config = self.config.get();
        if matches!(
            change,
            TodoChange::AddAppointment { .. }
                | TodoChange::EditAppointment { .. }
                | TodoChange::RemoveAppointment { .. }
        ) {
            return self
                .review_appointment_change(now, change, reason, via, &open, &recent, review_by);
        }
        if review_by != TodoChangeReview::ByTheAi {
            // What a split makes: the to-do afterwards and the new to-dos.
            let split = match (&change, &target) {
                (
                    TodoChange::Split {
                        parts,
                        keep_first,
                        in_order,
                        ..
                    },
                    Some(before),
                ) => Some(split_todos(
                    now,
                    before,
                    parts,
                    *keep_first,
                    *in_order,
                    &outline,
                    self.minutes_spent_on(&before.id, now),
                )),
                _ => None,
            };
            let after = match &change {
                // The user's own fields, and the defaults for the empty ones (no AI fills them).
                TodoChange::Add { todo } => Some(completed_todo(now, todo, &outline)),
                TodoChange::Edit { todo, .. } => {
                    target.as_ref().map(|before| edited(before, todo, &outline))
                }
                TodoChange::Move { parent, .. } => target
                    .as_ref()
                    .map(|before| moved(before, parent.as_deref())),
                TodoChange::SetAfter { after, .. } => {
                    target.as_ref().map(|before| waiting_for(before, after))
                }
                TodoChange::Split { .. } => split.as_ref().map(|(kept, _)| kept.clone()),
                _ => None,
            };
            let record = TodoChangeRecord {
                id: format!("c{}", now.timestamp_millis()),
                at: now,
                reply: if review_by == TodoChangeReview::None {
                        "아직 엄격 모드가 아니어서 AI 심사 없이 바로 적용했습니다."
                    } else if review_by == TodoChangeReview::TurnedOff {
                        "설정에서 이 종류의 할 일 변경은 AI가 심사하지 않게 해 두어서 바로 적용했습니다."
                    } else if matches!(change, TodoChange::Split { .. }) {
                        "같은 일을 단계의 경계로 나눈 것이라서 AI 심사 없이 바로 적용했습니다."
                    } else {
                        "묶음, 위치, 먼저 끝낼 일, 예상 시간의 변경이라서 AI 심사 없이 바로 적용했습니다."
                    }
                    .to_string(),
                change,
                reason,
                via: via.trim().chars().take(40).collect(),
                approved: true,
                ai_failed: false,
                without_review: true,
                before: target,
                after,
                scheduled_update: None,
                appointment: None,
                appointment_before: None,
                created: split.map(|(_, created)| created).unwrap_or_default(),
                overlaps_scheduled: Vec::new(),
            };
            self.log_todo_change(&record)?;
            return Ok(record);
        }
        // Adding, editing and removing each have their own instruction.
        let review_kind = review_kind(&change).unwrap_or(TodoReviewKind::Edit);
        let review = (self.advisor)(&self.focus.ai_settings()).and_then(|advisor| {
            advisor.review_todo_change(&TodoChangeRequest {
                instructions: config.instructions.todo_review_or_default(review_kind),
                now_local: &now_local,
                life_rules: &config.life_rules,
                todo_rules: config.todo_rules(review_kind),
                change: &change,
                target: target.as_ref(),
                reason: &reason,
                open: &open,
                recent_changes: &recent,
                history: &history,
            })
        });
        // The review only decides: the to-do is saved as the user wrote it (the AI fills
        // empty fields only when asked, [`Self::fill_todo`]).
        let (approved, reply, ai_failed) = match review {
            Ok(review) => (review.approved, review.reply, false),
            Err(error) => (
                false,
                format!("The AI could not review this: {error}"),
                true,
            ),
        };
        let after = match &change {
            TodoChange::Add { todo } => Some(completed_todo(now, todo, &outline)),
            TodoChange::Move { parent, .. } => target
                .as_ref()
                .map(|before| moved(before, parent.as_deref())),
            TodoChange::SetAfter { after, .. } => {
                target.as_ref().map(|before| waiting_for(before, after))
            }
            TodoChange::Edit { todo, .. } => {
                target.as_ref().map(|before| edited(before, todo, &outline))
            }
            _ => None,
        };
        let record = TodoChangeRecord {
            id: format!("c{}", now.timestamp_millis()),
            at: now,
            change,
            reason,
            via: via.trim().chars().take(40).collect(),
            approved,
            reply,
            ai_failed,
            without_review: false,
            before: target,
            after,
            scheduled_update: None,
            appointment: None,
            appointment_before: None,
            created: Vec::new(),
            overlaps_scheduled: Vec::new(),
        };
        self.log_todo_change(&record)?;
        Ok(record)
    }

    /// The appointment half of [`Self::review_todo_change`]: the AI decides on an addition
    /// or an edit by the owner's appointment rules (outside strict mode an edit needs no AI);
    /// a removal only frees time and needs no AI.
    #[allow(clippy::too_many_arguments)]
    fn review_appointment_change(
        &self,
        now: DateTime<Utc>,
        change: TodoChange,
        reason: String,
        via: &str,
        open: &[TodoItem],
        recent: &[TodoChangeRecord],
        review_by: TodoChangeReview,
    ) -> Result<TodoChangeRecord, PlannerError> {
        let config = self.config.get();
        let listed = |appointment_id: &str| {
            config
                .appointments
                .iter()
                .find(|existing| existing.id == appointment_id)
                .cloned()
        };
        let mut appointment_before = None;
        let mut asked_the_ai = false;
        let (approved, reply, ai_failed, appointment) = match &change {
            TodoChange::AddAppointment { appointment }
            | TodoChange::EditAppointment { appointment, .. } => {
                let replaces = match &change {
                    TodoChange::EditAppointment { appointment_id, .. } => listed(appointment_id),
                    _ => None,
                };
                let (approved, reply, ai_failed) = if review_by == TodoChangeReview::None {
                    (
                        true,
                        "아직 엄격 모드가 아니어서 AI 심사 없이 약속을 바로 고쳤습니다."
                            .to_string(),
                        false,
                    )
                } else if !config.todo_reviews.appointment_add {
                    // The owner turned this review off (the owner: "약속 추가, 제거 시에 AI가
                    // 판정할지도 … 설정할 수 있도록").
                    (
                        true,
                        "약속 추가·고치기는 AI 심사를 꺼 두어서 바로 적용했습니다.".to_string(),
                        false,
                    )
                } else {
                    asked_the_ai = true;
                    self.ask_appointment_review(
                        now,
                        appointment,
                        replaces.as_ref(),
                        None,
                        &reason,
                        open,
                        recent,
                    )
                };
                let accepted = Appointment {
                    // An edit keeps the id, so the write replaces the appointment.
                    id: replaces
                        .as_ref()
                        .map(|replaced| replaced.id.clone())
                        .unwrap_or_else(|| format!("a{}", now.timestamp_millis())),
                    title: appointment.title.clone(),
                    notes: appointment.notes.clone(),
                    start: appointment.start,
                    end: appointment.end,
                    // Appointments are not split into at and away from the computer (the
                    // owner: even one away from it needs the computer, for messages or a
                    // map); while it runs, the window checks ask whether the window has to
                    // do with it.
                    away_from_computer: false,
                    repeat_weekdays: appointment.repeat_weekdays.clone(),
                };
                appointment_before = replaces;
                (approved, reply, ai_failed, Some(accepted))
            }
            TodoChange::RemoveAppointment { appointment_id } => {
                // An occurrence's id: skipping one day of a repeating appointment.
                let only_this_day = occurrence_day(appointment_id).is_some();
                let removed = if only_this_day {
                    self.occurrences(now)
                        .into_iter()
                        .find(|existing| &existing.id == appointment_id)
                } else {
                    listed(appointment_id)
                };
                let (approved, reply, ai_failed) = match &removed {
                    // In strict mode, when the owner asked for it (off by default).
                    Some(removed)
                        if review_by == TodoChangeReview::ByTheAi
                            && config.todo_reviews.appointment_remove =>
                    {
                        let input = AppointmentInput {
                            title: removed.title.clone(),
                            notes: removed.notes.clone(),
                            start: removed.start,
                            end: removed.end,
                            away_from_computer: None,
                            repeat_weekdays: removed.repeat_weekdays.clone(),
                        };
                        asked_the_ai = true;
                        self.ask_appointment_review(
                            now,
                            &input,
                            None,
                            Some(only_this_day),
                            &reason,
                            open,
                            recent,
                        )
                    }
                    _ if only_this_day => (
                        true,
                        "이번 한 번만 약속을 뺐습니다. 다음 반복부터는 그대로 합니다.".to_string(),
                        false,
                    ),
                    _ => (true, "약속을 지웠습니다.".to_string(), false),
                };
                if approved && only_this_day {
                    // Ended in the planner's state; the list stays.
                    self.state.update(|planner_state| {
                        planner_state
                            .ended_appointments
                            .insert(appointment_id.clone());
                    })?;
                }
                (approved, reply, ai_failed, removed)
            }
            _ => unreachable!("only appointment changes come here"),
        };
        let record = TodoChangeRecord {
            id: format!("c{}", now.timestamp_millis()),
            at: now,
            change,
            reason,
            via: via.trim().chars().take(40).collect(),
            approved,
            reply,
            ai_failed,
            without_review: !asked_the_ai,
            before: None,
            after: None,
            scheduled_update: None,
            appointment,
            appointment_before,
            created: Vec::new(),
            overlaps_scheduled: Vec::new(),
        };
        self.log_todo_change(&record)?;
        Ok(record)
    }

    /// Ask the AI whether to accept `appointment`: added, changed from `replaces`, or (with
    /// `removing`: only this day of it or not) removed. Approved, the reply, the AI failed.
    #[allow(clippy::too_many_arguments)]
    fn ask_appointment_review(
        &self,
        now: DateTime<Utc>,
        appointment: &AppointmentInput,
        replaces: Option<&Appointment>,
        removing: Option<bool>,
        reason: &str,
        open: &[TodoItem],
        recent: &[TodoChangeRecord],
    ) -> (bool, String, bool) {
        let config = self.config.get();
        let now_local = local_now_text(now);
        let state = self.state.get();
        // The AI weighs the edited appointment against the others, not itself.
        let others: Vec<Appointment> = self
            .appointments(now)
            .into_iter()
            .filter(|existing| {
                replaces.is_none_or(|replaced| replaced.id != series_id(&existing.id))
            })
            .collect();
        let review = (self.advisor)(&self.focus.ai_settings()).and_then(|advisor| {
            advisor.review_appointment(&AppointmentRequest {
                now,
                instructions: config.instructions.appointment_review_or_default(),
                now_local: &now_local,
                appointment_rules: &config.appointment_rules,
                appointment,
                replaces,
                removing,
                reason,
                appointments: &others,
                open,
                current: state.assignment.as_ref(),
                recent_changes: recent,
            })
        });
        match review {
            Ok(review) => (review.approved, review.reply, false),
            Err(error) => (
                false,
                format!("The AI could not review this: {error}"),
                true,
            ),
        }
    }

    fn log_todo_change(&self, record: &TodoChangeRecord) -> Result<(), PlannerError> {
        self.state.update(|planner_state| {
            if planner_state.todo_changes.len() >= REQUEST_LOG_CAPACITY {
                planner_state.todo_changes.pop_front();
            }
            planner_state.todo_changes.push_back(record.clone());
        })?;
        info!(
            "to-do change {} via {} ({}): {}",
            crate::advisor::change_summary(&record.change, record.before.as_ref()),
            record.via,
            if record.approved {
                "approved"
            } else if record.ai_failed {
                "not reviewed"
            } else {
                "rejected"
            },
            record.reply
        );
        Ok(())
    }

    /// A logged to-do change by id.
    pub fn todo_change(&self, id: &str) -> Option<TodoChangeRecord> {
        self.state
            .get()
            .todo_changes
            .into_iter()
            .find(|record| record.id == id)
    }

    /// The writes to the to-do list that apply `record`.
    pub fn writes_for(&self, record: &TodoChangeRecord) -> Vec<TodoListWrite> {
        let in_settings = |todo_id: &str| {
            self.config
                .get()
                .todos
                .iter()
                .any(|todo| todo.id == todo_id)
        };
        match &record.change {
            TodoChange::Add { .. } => record
                .after
                .clone()
                .map(TodoListWrite::Put)
                .into_iter()
                .collect(),
            // Only the fields the user changed: a change scheduled for hours later must not
            // undo edits made meanwhile.
            TodoChange::Edit { todo_id, todo } => {
                let outside_the_file = !in_settings(todo_id);
                let mut writes = Vec::new();
                if outside_the_file {
                    writes.push(TodoListWrite::Dismiss(todo_id.clone()));
                }
                let mut changed_fields = edited_fields(todo);
                if let (Some(before), Some(after)) = (&record.before, &record.after) {
                    // Into another group: at the end of it.
                    if before.rank != after.rank {
                        changed_fields.insert("rank".into(), json!(after.rank));
                    }
                    if before.estimate_minutes != after.estimate_minutes {
                        changed_fields.extend(estimate_record(
                            before,
                            after.estimate_minutes,
                            false,
                        ));
                    }
                }
                writes.push(TodoListWrite::Merge {
                    todo_id: todo_id.clone(),
                    changed_fields,
                    base: record.before.clone().filter(|_| outside_the_file),
                });
                writes
            }
            TodoChange::Remove { todo_id } if in_settings(todo_id) => {
                vec![TodoListWrite::Remove(todo_id.clone())]
            }
            TodoChange::Move { before, .. } => record
                .after
                .as_ref()
                .map(|moved| self.placement_writes(moved, before.as_deref()))
                .unwrap_or_default(),
            TodoChange::SetAfter { todo_id, after } => {
                let outside_the_file = !in_settings(todo_id);
                let mut writes = Vec::new();
                if outside_the_file {
                    writes.push(TodoListWrite::Dismiss(todo_id.clone()));
                }
                let mut changed_fields = Map::new();
                changed_fields.insert("after".into(), json!(after));
                writes.push(TodoListWrite::Merge {
                    todo_id: todo_id.clone(),
                    changed_fields,
                    base: record.before.clone().filter(|_| outside_the_file),
                });
                writes
            }
            TodoChange::Split {
                todo_id,
                keep_first,
                ..
            } => self.split_writes(record, todo_id, *keep_first),
            // Kept outside the file, unless an edit has put it there by the time this applies.
            TodoChange::Remove { todo_id } => vec![
                TodoListWrite::Dismiss(todo_id.clone()),
                TodoListWrite::Remove(todo_id.clone()),
            ],
            // Long-past appointments go with the change.
            TodoChange::AddAppointment { .. } => self
                .config
                .get()
                .appointments
                .iter()
                .filter(|existing| {
                    !existing.repeats() && record.at - existing.end > APPOINTMENTS_KEPT_FOR
                })
                .map(|existing| TodoListWrite::RemoveAppointment(existing.id.clone()))
                .chain(
                    record
                        .appointment
                        .clone()
                        .map(TodoListWrite::PutAppointment),
                )
                .collect(),
            TodoChange::EditAppointment { .. } => record
                .appointment
                .clone()
                .map(TodoListWrite::PutAppointment)
                .into_iter()
                .collect(),
            // One occurrence: ended in the planner's state, the list stays.
            TodoChange::RemoveAppointment { appointment_id }
                if occurrence_day(appointment_id).is_some() =>
            {
                Vec::new()
            }
            TodoChange::RemoveAppointment { appointment_id } => {
                vec![TodoListWrite::RemoveAppointment(appointment_id.clone())]
            }
        }
    }

    /// The writes that apply the split `record` of `todo_id`: the to-do becomes a group or
    /// keeps its first part (its estimate follows), the new to-dos are put on the list, and
    /// when the to-do stays, what waited for it waits for the new to-dos too (as a group it
    /// holds them, so what waits for it waits for them already).
    fn split_writes(
        &self,
        record: &TodoChangeRecord,
        todo_id: &str,
        keep_first: bool,
    ) -> Vec<TodoListWrite> {
        let config_ids: Vec<String> = self
            .config
            .get()
            .todos
            .into_iter()
            .map(|todo| todo.id)
            .collect();
        let mut writes = Vec::new();
        let mut merge = |todo: &TodoItem, changed_fields: Map<String, Value>| {
            let outside_the_file = !config_ids.contains(&todo.id);
            if outside_the_file {
                writes.push(TodoListWrite::Dismiss(todo.id.clone()));
            }
            writes.push(TodoListWrite::Merge {
                todo_id: todo.id.clone(),
                changed_fields,
                base: outside_the_file.then(|| todo.clone()),
            });
        };
        if let (Some(before), Some(after)) = (&record.before, &record.after) {
            let after_fields = serde_json::to_value(after).unwrap_or_default();
            let changed_fields: Map<String, Value> = [
                "group",
                "estimate_minutes",
                "estimate_by_ai",
                "first_estimate_minutes",
                "estimate_changes",
            ]
            .into_iter()
            .map(|field| (field.to_string(), after_fields[field].clone()))
            .collect();
            merge(before, changed_fields);
        }
        if keep_first {
            let created_ids: Vec<String> =
                record.created.iter().map(|todo| todo.id.clone()).collect();
            for waiting in self.open_todos() {
                if !waiting.after.iter().any(|waited_id| waited_id == todo_id)
                    || created_ids.contains(&waiting.id)
                {
                    continue;
                }
                let mut after = waiting.after.clone();
                after.extend(
                    created_ids
                        .iter()
                        .filter(|created_id| !waiting.after.contains(created_id))
                        .cloned(),
                );
                let mut changed_fields = Map::new();
                changed_fields.insert("after".into(), json!(after));
                merge(&waiting, changed_fields);
            }
        }
        writes.extend(record.created.iter().cloned().map(TodoListWrite::Put));
        writes
    }

    /// After a split is written to the list: each new to-do gets the steps of its part, the
    /// to-do keeps the steps of its first part or, made a group, hands its memo to the first
    /// new to-do. When it was the current task and became a group, the task goes on as the
    /// first new to-do; the time spent before stays with the group.
    pub fn split_applied(
        &self,
        now: DateTime<Utc>,
        record: &TodoChangeRecord,
    ) -> Result<(), PlannerError> {
        let TodoChange::Split {
            todo_id,
            parts,
            keep_first,
            ..
        } = &record.change
        else {
            return Ok(());
        };
        let made = parts_made(parts, *keep_first);
        self.state.update(|planner_state| {
            for (todo, part) in record.created.iter().zip(&made) {
                planner_state.task_notes.insert(
                    todo.id.clone(),
                    TaskNotes {
                        text: String::new(),
                        steps: part.steps.clone(),
                    },
                );
            }
            if *keep_first {
                if let Some(first) = parts.first() {
                    planner_state
                        .task_notes
                        .entry(todo_id.clone())
                        .or_default()
                        .steps = first.steps.clone();
                }
                return;
            }
            let memo = planner_state
                .task_notes
                .remove(todo_id)
                .map(|notes| notes.text)
                .unwrap_or_default();
            let Some(first) = record.created.first() else {
                return;
            };
            if let Some(notes) = planner_state.task_notes.get_mut(&first.id) {
                notes.text = memo;
            }
            let current = planner_state
                .assignment
                .as_ref()
                .is_some_and(|assignment| assignment.todo_id.as_deref() == Some(todo_id));
            if current {
                close_span(planner_state, now);
                if let Some(assignment) = &mut planner_state.assignment {
                    assignment.todo_id = Some(first.id.clone());
                    assignment.at = now;
                    assignment.idle.clear();
                    if assignment.paused_since.is_some() {
                        assignment.paused_since = Some(now);
                    }
                }
            }
        })?;
        // The window check follows: the new to-do, or the to-do's fewer steps.
        self.follow_assignment()?;
        Ok(())
    }

    /// The writes that put `moved` into its group (`moved.parent`) just before the to-do
    /// `before` (`None`: at the end): it and the others there are numbered 1, 2, 3, … in
    /// their new order, and only the ranks that change are written.
    fn placement_writes(&self, moved: &TodoItem, before: Option<&str>) -> Vec<TodoListWrite> {
        let config_ids: Vec<String> = self
            .config
            .get()
            .todos
            .into_iter()
            .map(|todo| todo.id)
            .collect();
        let open = self.open_todos();
        let outline = Outline::new(&open);
        let mut order: Vec<&TodoItem> = outline
            .children(moved.parent.as_deref())
            .into_iter()
            .filter(|todo| todo.id != moved.id)
            .collect();
        let position = before
            .and_then(|before_id| order.iter().position(|todo| todo.id == before_id))
            .unwrap_or(order.len());
        order.insert(position, moved);
        let mut writes = Vec::new();
        for (index, todo) in order.into_iter().enumerate() {
            let rank = (index + 1) as f64;
            let mut changed_fields = Map::new();
            if todo.id == moved.id {
                changed_fields.insert("parent".into(), json!(moved.parent));
                changed_fields.insert("rank".into(), json!(rank));
            } else if todo.rank != rank {
                changed_fields.insert("rank".into(), json!(rank));
            } else {
                continue;
            }
            let outside_the_file = !config_ids.contains(&todo.id);
            if outside_the_file {
                writes.push(TodoListWrite::Dismiss(todo.id.clone()));
            }
            writes.push(TodoListWrite::Merge {
                todo_id: todo.id.clone(),
                changed_fields,
                base: outside_the_file.then(|| todo.clone()),
            });
        }
        writes
    }

    /// After an edited appointment is written to the list: it runs on its new times, so an
    /// extension or an early end approved for its old times no longer counts, and when it
    /// is the current task it starts again (or ends, when its new start is later).
    pub fn appointment_edited(
        &self,
        now: DateTime<Utc>,
        appointment_id: &str,
    ) -> Result<(), PlannerError> {
        let _busy = self.busy.lock();
        self.state.update(|planner_state| {
            // Days skipped of a repeating appointment stay skipped.
            planner_state
                .appointment_extensions
                .retain(|id, _| series_id(id) != appointment_id);
            planner_state.ended_appointments.remove(appointment_id);
        })?;
        let running_it = self.state.get().assignment.is_some_and(|assignment| {
            assignment
                .appointment_id
                .as_deref()
                .is_some_and(|running| series_id(running) == appointment_id)
        });
        if running_it {
            self.end(now)?;
        }
        if let Some(appointment) = self.keep_appointments(now)? {
            self.start_focus(&appointment)?;
        }
        Ok(())
    }

    /// What keeps `appointment` (an addition or edit scheduled without the AI as `update_id`)
    /// from being put in force now. Hours have passed since it was checked last.
    pub fn appointment_hindrance(
        &self,
        now: DateTime<Utc>,
        update_id: &str,
        appointment: &Appointment,
    ) -> Option<AppointmentHindrance> {
        if appointment.end <= now && !appointment.repeats() {
            return Some(AppointmentHindrance::Over);
        }
        let is_an_edit = self.state.get().todo_changes.iter().any(|record| {
            record.scheduled_update.as_deref() == Some(update_id)
                && matches!(record.change, TodoChange::EditAppointment { .. })
        });
        let listed = self
            .config
            .get()
            .appointments
            .iter()
            .any(|existing| existing.id == appointment.id);
        if is_an_edit && !listed {
            return Some(AppointmentHindrance::Gone);
        }
        let asked = AppointmentInput {
            title: appointment.title.clone(),
            notes: appointment.notes.clone(),
            start: appointment.start,
            end: appointment.end,
            away_from_computer: None,
            repeat_weekdays: appointment.repeat_weekdays.clone(),
        };
        self.overlapping(now, &asked, Some(&appointment.id))
            .map(|overlapped| AppointmentHindrance::Overlaps(overlapped.title))
    }

    /// Note that the user scheduled a change the AI did not approve.
    pub fn mark_scheduled(&self, record_id: &str, update_id: &str) -> Result<(), PlannerError> {
        self.state.update(|planner_state| {
            if let Some(record) = planner_state
                .todo_changes
                .iter_mut()
                .find(|record| record.id == record_id)
            {
                record.scheduled_update = Some(update_id.to_string());
            }
        })?;
        Ok(())
    }

    /// The user asks for their task ("할 일 받기"): the current one when there is one, or a new
    /// one the AI picks. A task whose time is up must be reported first.
    pub fn assign(&self, now: DateTime<Utc>) -> Result<Assignment, PlannerError> {
        let _busy = self.busy.lock();
        if let Some(running) = self.running_task(now)? {
            return Ok(running);
        }
        let choice = match self.standing_choice(&self.state.get(), now) {
            Some(choice) => choice,
            None => self.pick(now, None)?,
        };
        self.start_candidate(now, choice, None)
    }

    /// What the user gets without a pick: the appointment whose time it is, or the task that
    /// runs already. An error when its time is up and it is not reported yet.
    fn running_task(&self, now: DateTime<Utc>) -> Result<Option<Assignment>, PlannerError> {
        // Asking for work ends cheat time (and the task it paused goes on).
        self.finish_cheat(now, true)?;
        if let Some(appointment) = self.keep_appointments(now)? {
            self.start_focus(&appointment)?;
            return Ok(Some(appointment));
        }
        if !self.is_active() {
            return Err(PlannerError::NotActive);
        }
        if let Some(previous) = self.state.get().assignment {
            let still_open = previous
                .todo_id
                .as_deref()
                .is_none_or(|id| self.open_todos().iter().any(|todo| todo.id == id));
            if still_open {
                if previous.time_is_up(now) {
                    return Err(PlannerError::ReportFirst);
                }
                self.start_focus(&previous)?;
                return Ok(Some(previous));
            }
            // Its to-do left the list (removed, or finished elsewhere): pick anew.
            self.end(now)?;
        }
        Ok(None)
    }

    /// Run every few seconds by the agent: start an appointment whose time has come and end
    /// one that is over, and after logon (an agent restart) go on with the assignment there
    /// is. Never picks a to-do.
    pub fn resume(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let Some(_busy) = self.busy.try_lock() else {
            return Ok(());
        };
        // Another device's changes (taken in by sync) count at once.
        if self.state.changed_on_disk() {
            self.state.reload()?;
        }
        self.retry_usage_rules(now)?;
        self.follow_assignment()?;
        self.keep_appointments(now)?;
        self.keep_strict_hours(now)?;
        self.keep_cheat(now)?;
        Ok(())
    }

    /// Make the focus check watch the current assignment: after logon, when another device
    /// (through sync) assigned, ended or paused a task, and when the current to-do's steps
    /// changed.
    /// The program usage rules of the current task that the AI did not choose when it
    /// started: asked again every two minutes; the window check gets them once chosen.
    fn retry_usage_rules(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        if let Some(current) = self.state.get().assignment {
            let due = self
                .rules_asked_at
                .lock()
                .is_none_or(|asked| now - asked >= chrono::Duration::minutes(2));
            if current.usage_rules.is_none() && due {
                if let Some(chosen) = self.choose_usage_rules(&current, now) {
                    self.state.update(|planner_state| {
                        if let Some(running) = planner_state
                            .assignment
                            .as_mut()
                            .filter(|running| running.at == current.at)
                        {
                            running.usage_rules = Some(chosen.clone());
                        }
                    })?;
                }
            }
        }
        Ok(())
    }

    fn follow_assignment(&self) -> Result<(), PlannerError> {
        let watched = self.focus.watched();
        match self.state.get().assignment {
            // Also when only the steps changed (the check reads them), and off while paused.
            Some(current) => {
                if watched != self.wanted_watch(&current) {
                    self.start_focus(&current)?;
                }
            }
            // Without the planner a session is started by hand: leave it alone.
            None if watched.is_some() && self.is_active() => {
                self.focus.watch(None).map_err(focus_error)?;
            }
            None => {}
        }
        Ok(())
    }

    /// The user pauses the current task ("일시 정지", the owner: "사용자가 직접 일시 정지는 할
    /// 수 있도록 만들어 줄래?"): its time stands still until [`Self::unpause`]. In strict mode
    /// the Focus app covers the screen meanwhile (`machine::lockdown`, `TaskLock::Paused`), so
    /// a pause frees nothing. An appointment (fixed times) cannot
    /// be paused, nor a task whose time is up (it is reported first).
    pub fn pause(&self, now: DateTime<Utc>) -> Result<Assignment, PlannerError> {
        let _busy = self.busy.lock();
        let current = self
            .state
            .get()
            .assignment
            .ok_or(PlannerError::NothingAssigned)?;
        if current.appointment_id.is_some() {
            return Err(PlannerError::AppointmentCannotPause);
        }
        if current.paused_since.is_some() {
            return Ok(current);
        }
        if current.time_is_up(now) {
            return Err(PlannerError::ReportFirst);
        }
        self.state.update(|planner_state| {
            if let Some(assignment) = planner_state.assignment.as_mut() {
                assignment.paused_since = Some(now);
            }
        })?;
        info!("the user paused \"{}\"", current.task);
        let paused = self
            .state
            .get()
            .assignment
            .ok_or(PlannerError::NothingAssigned)?;
        // No window checks while paused.
        self.start_focus(&paused)?;
        Ok(paused)
    }

    /// The paused task goes on: the pause is logged and added to the end.
    pub fn unpause(&self, now: DateTime<Utc>) -> Result<Assignment, PlannerError> {
        let _busy = self.busy.lock();
        // Going on with the task during cheat time ends the cheat time.
        self.finish_cheat(now, true)?;
        self.go_on(now)
    }

    /// [`Self::unpause`] for a caller that holds `busy`.
    fn go_on(&self, now: DateTime<Utc>) -> Result<Assignment, PlannerError> {
        let current = self
            .state
            .get()
            .assignment
            .ok_or(PlannerError::NothingAssigned)?;
        let Some(since) = current.paused_since else {
            return Ok(current);
        };
        let back = now.max(since);
        self.state.update(|planner_state| {
            if let Some(assignment) = planner_state.assignment.as_mut() {
                assignment.idle.push(IdleSpan {
                    start: since,
                    end: back,
                });
                assignment.paused_since = None;
                assignment.until = assignment.until.map(|until| until + (back - since));
            }
        })?;
        info!("the user went on with \"{}\"", current.task);
        let going_on = self
            .state
            .get()
            .assignment
            .ok_or(PlannerError::NothingAssigned)?;
        // The window checks start again.
        self.start_focus(&going_on)?;
        Ok(going_on)
    }

    /// What the user did between `from` and `to`, in order: each assignment as one stretch,
    /// and the times they did not touch the computer during a task done at it as "unknown".
    pub fn timetable(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Vec<TimetableEntry> {
        let state = self.state.get();
        let spans = state.assignment_log.iter().cloned().chain(
            state
                .assignment
                .as_ref()
                .map(|current| current.span_until(now)),
        );
        let mut entries = Vec::new();
        for span in spans {
            if span.ended <= from || span.started >= to {
                continue;
            }
            let kind = if span.appointment {
                TimetableKind::Appointment
            } else if span.away_from_computer {
                TimetableKind::AwayFromComputer
            } else {
                TimetableKind::Task
            };
            let mut idle = span.idle.clone();
            idle.sort_by_key(|stretch| stretch.start);
            let end = span.ended.min(to);
            let mut cursor = span.started.max(from);
            let mut push = |start: DateTime<Utc>, finish: DateTime<Utc>, kind: TimetableKind| {
                if finish > start {
                    entries.push(TimetableEntry {
                        start,
                        end: finish,
                        kind,
                        task: span.task.clone(),
                        todo_id: span.todo_id.clone(),
                    });
                }
            };
            for stretch in idle {
                let idle_start = stretch.start.max(cursor);
                let idle_end = stretch.end.min(end);
                if idle_end <= idle_start {
                    continue;
                }
                push(cursor, idle_start, kind);
                push(idle_start, idle_end, TimetableKind::Unknown);
                cursor = idle_end;
            }
            push(cursor, end, kind);
        }
        cheat::with_cheat_times(entries, &state, from, to, now)
    }

    /// The user asks to change the assignment. Returns the AI's decision;
    /// an approved request is applied before returning.
    pub fn request_change(
        &self,
        now: DateTime<Utc>,
        request: ChangeKind,
        reason: &str,
    ) -> Result<ChangeRecord, PlannerError> {
        let _busy = self.busy.try_lock().ok_or(PlannerError::Busy)?;
        self.check_change(now, &request, reason)?;
        let reason = reason.trim();
        if request == ChangeKind::NotFinished {
            // Keeping the to-do on the list loosens nothing: no need to ask the AI.
            return self.record_and_apply(
                now,
                request,
                reason,
                Review {
                    approved: true,
                    reply: "할 일은 목록에 남습니다. 준비되면 \"할 일 받기\"를 누르세요.".into(),
                    ..Default::default()
                },
                &self.open_todos(),
            );
        }
        let open = self.open_todos();
        let review = self.ask_for_review(now, &request, reason, &open, None, None)?;
        self.record_and_apply(now, request, reason, review, &open)
    }

    /// Ask the AI about a change request: one about the running task, or a report about a
    /// to-do that is `offered` and not started.
    pub(super) fn ask_for_review(
        &self,
        now: DateTime<Utc>,
        request: &ChangeKind,
        reason: &str,
        open: &[TodoItem],
        offered: Option<&crate::choice::Candidate>,
        instead_of: Option<&crate::choice::Choice>,
    ) -> Result<Review, PlannerError> {
        let target_title = target_title(request, open);
        let state = self.state.get();
        let recent: Vec<ChangeRecord> = state.requests.iter().rev().cloned().collect();
        let history = self.focus.recent_activity();
        let now_local = local_now_text(now);
        let advisor = (self.advisor)(&self.focus.ai_settings())?;
        let config = self.config.get();
        let todo_id = offered
            .map(|candidate| candidate.todo_id.clone())
            .or_else(|| state.assignment.as_ref()?.todo_id.clone());
        let review = advisor.review(&ReviewRequest {
            now,
            // "연장하기" and the reports about the to-do itself have their own instructions.
            instructions: match request {
                ChangeKind::Extend { .. } => config.instructions.extension_review_or_default(),
                ChangeKind::Done | ChangeKind::AlreadyDone | ChangeKind::Changed => {
                    config.instructions.completion_review_or_default()
                }
                _ => config.instructions.change_review_or_default(),
            },
            now_local: &now_local,
            life_rules: &config.life_rules,
            current: state.assignment.as_ref(),
            offered,
            instead_of,
            request,
            target_title: target_title.as_deref(),
            reason,
            open,
            recent_requests: &recent,
            history: &history,
            notes: todo_id
                .as_ref()
                .and_then(|todo_id| state.task_notes.get(todo_id)),
            planned_minutes: state.assignment.as_ref().and_then(|assignment| {
                assignment
                    .until
                    .map(|until| (until - assignment.at).num_minutes())
            }),
            elapsed_minutes: state
                .assignment
                .as_ref()
                .map_or(0, |assignment| (now - assignment.at).num_minutes().max(0)),
            spent_on_todo_minutes: todo_id
                .as_deref()
                .map_or(0, |todo_id| self.minutes_spent_on(todo_id, now)),
            estimate_minutes: todo_id
                .as_deref()
                .and_then(|todo_id| open.iter().find(|todo| todo.id == todo_id))
                .and_then(|todo| todo.estimate_minutes),
        })?;
        Ok(review)
    }

    /// "끝냈다". Where nobody reviews it ([`Self::unreviewed_completion`]) it is approved at
    /// once, needs no reason, and is logged like a reviewed report.
    pub fn report_done(
        &self,
        now: DateTime<Utc>,
        reason: &str,
        protected: bool,
    ) -> Result<ChangeRecord, PlannerError> {
        let for_appointment = self
            .state
            .get()
            .assignment
            .is_some_and(|assignment| assignment.appointment_id.is_some());
        let Some(reply) = self.unreviewed_completion(protected, for_appointment) else {
            return self.request_change(now, ChangeKind::Done, reason);
        };
        let _busy = self.busy.try_lock().ok_or(PlannerError::Busy)?;
        if self.state.get().assignment.is_none() {
            return Err(PlannerError::NothingAssigned);
        }
        self.record_and_apply(
            now,
            ChangeKind::Done,
            reason.trim(),
            Review {
                approved: true,
                reply: reply.into(),
                ..Default::default()
            },
            &self.open_todos(),
        )
    }

    /// The reply to a report that something is done which the AI does not review: outside
    /// strict mode (`protected` is false), where the owner wants no AI judging, and in strict
    /// mode when they turned this review off ([`crate::TodoReviews`]). `None`: it is reviewed.
    pub(super) fn unreviewed_completion(
        &self,
        protected: bool,
        for_appointment: bool,
    ) -> Option<&'static str> {
        let reviews = self.config.get().todo_reviews;
        let reviewed = if for_appointment {
            reviews.appointment_done
        } else {
            reviews.todo_done
        };
        if !protected {
            Some("엄격 모드가 아니어서 AI 심사 없이 끝낸 것으로 기록했습니다.")
        } else if !reviewed {
            Some("설정에서 완료 보고는 AI가 심사하지 않게 해 두어서 바로 끝낸 것으로 기록했습니다.")
        } else {
            None
        }
    }

    /// Refuse a change request that cannot be sent to the AI: the planner is off, the reason
    /// is too short, or the request names no open to-do or an empty task.
    pub fn check_change(
        &self,
        now: DateTime<Utc>,
        request: &ChangeKind,
        reason: &str,
    ) -> Result<(), PlannerError> {
        let open = self.open_todos();
        let assignment = self.state.get().assignment;
        if let ChangeKind::ExtendAppointment {
            appointment_id,
            minutes,
        } = request
        {
            if reason.trim().chars().count() < MIN_REASON_CHARS {
                return Err(PlannerError::ReasonTooShort);
            }
            let offered = self
                .extension_offer(now)
                .is_some_and(|offer| &offer.appointment.id == appointment_id);
            if !offered || !(10..=MAX_EXTENSION_MINUTES).contains(minutes) {
                return Err(PlannerError::BadExtension);
            }
            return Ok(());
        }
        // An appointment runs even with an empty list.
        if !self.is_active_with(&open) && assignment.is_none() {
            return Err(PlannerError::NotActive);
        }
        if reason.trim().chars().count() < MIN_REASON_CHARS {
            return Err(PlannerError::ReasonTooShort);
        }
        // The same requests before and after the planned end (the owner: "시간 끝나고 보고하는
        // 것과 시간 끝나기 전에 보고하는 방식에 차이가 있을 필요가 없다"); once it is up, one
        // of them comes before a new task (`assign`, `ReportFirst`).
        match request {
            ChangeKind::SetWhenTimeIsUp { .. } | ChangeKind::End => {
                return Err(PlannerError::NoLongerUsed)
            }
            // Said on the offer, before a task starts (`request_about_offer`).
            ChangeKind::AlreadyDone | ChangeKind::Changed | ChangeKind::Repick => {
                return Err(PlannerError::OnlyOnTheOffer)
            }
            ChangeKind::Done | ChangeKind::NotFinished if assignment.is_none() => {
                return Err(PlannerError::NothingAssigned)
            }
            ChangeKind::Extend { .. } if assignment.is_none() => {
                return Err(PlannerError::NothingAssigned)
            }
            // An appointment has its own extension (after its end); minutes in range.
            ChangeKind::Extend { minutes }
                if !(5..=MAX_EXTENSION_MINUTES).contains(minutes)
                    || assignment
                        .as_ref()
                        .is_some_and(|assignment| assignment.appointment_id.is_some()) =>
            {
                return Err(PlannerError::BadTaskExtension)
            }
            _ => {}
        }
        match request {
            ChangeKind::SwitchTodo { todo_id } => check_ready(&open, todo_id),
            ChangeKind::SwitchFree { task } if task.trim().is_empty() => {
                Err(PlannerError::EmptyTask)
            }
            _ => Ok(()),
        }
    }

    /// Log the decision on a change request and apply it when approved.
    fn record_and_apply(
        &self,
        now: DateTime<Utc>,
        request: ChangeKind,
        reason: &str,
        review: Review,
        open: &[TodoItem],
    ) -> Result<ChangeRecord, PlannerError> {
        let current = self.state.get().assignment;
        let about = current
            .as_ref()
            .and_then(|assignment| assignment.todo_id.as_deref())
            .and_then(|todo_id| open.iter().find(|todo| todo.id == todo_id));
        let from_task = current.as_ref().map(|assignment| assignment.task.as_str());
        let record = self.record_decision(
            now,
            request.clone(),
            from_task,
            reason,
            &review,
            open,
            about,
        )?;
        if review.approved {
            self.apply_change(now, &request, &review, open)?;
        }
        Ok(record)
    }

    /// Log the decision on a request made during `from_task` (or about it, when it was only
    /// offered), with the writes its list changes come to. `about`: the to-do it is about; new
    /// to-dos go right after it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_decision(
        &self,
        now: DateTime<Utc>,
        request: ChangeKind,
        from_task: Option<&str>,
        reason: &str,
        review: &Review,
        open: &[TodoItem],
        about: Option<&TodoItem>,
    ) -> Result<ChangeRecord, PlannerError> {
        let state = self.state.get();
        // The list changes the AI made with an approved request (applied by the agent).
        let (list_writes, list_summary, notes_updates) = if review.approved {
            self.list_change_writes(now, &review.list_changes, open, &state, about)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        if !notes_updates.is_empty() {
            self.state.update(|planner_state| {
                for (todo_id, notes) in &notes_updates {
                    planner_state
                        .task_notes
                        .insert(todo_id.clone(), notes.clone());
                }
            })?;
        }
        let record = ChangeRecord {
            list_writes,
            list_summary,
            at: now,
            target_title: target_title(&request, open),
            request: request.clone(),
            from_task: from_task.unwrap_or_default().to_string(),
            reason: reason.to_string(),
            approved: review.approved,
            reply: review.reply.clone(),
        };
        self.state.update(|planner_state| {
            if planner_state.requests.len() >= REQUEST_LOG_CAPACITY {
                planner_state.requests.pop_front();
            }
            planner_state.requests.push_back(record.clone());
        })?;
        info!(
            "change request {:?} ({}): {}",
            request,
            if review.approved {
                "approved"
            } else {
                "rejected"
            },
            review.reply
        );
        Ok(record)
    }

    /// Put `todo` on the record of finished to-dos.
    pub(super) fn record_done(
        &self,
        now: DateTime<Utc>,
        todo: &TodoItem,
    ) -> Result<(), PlannerError> {
        let record = DoneRecord {
            todo_id: todo.id.clone(),
            title: todo.title.clone(),
            at: now,
            estimate_minutes: todo.estimate_minutes,
            first_estimate_minutes: todo.first_estimate_minutes,
            spent_minutes: Some(spent_this_round(&self.state.get(), todo, now)),
            parent: todo.parent.clone(),
            routine: todo.repeat,
        };
        self.state
            .update(|planner_state| planner_state.done.push(record))?;
        Ok(())
    }

    /// Turn the AI's list changes into checked writes to `planner.json` (plus notes and steps
    /// for `planner_state.json`) and one line each for the user. Changes that name no open
    /// to-do, or a title that is empty or already listed are dropped; at most a few are
    /// kept.
    fn list_change_writes(
        &self,
        now: DateTime<Utc>,
        changes: &[crate::advisor::ListChange],
        open: &[TodoItem],
        state: &PlannerState,
        about: Option<&TodoItem>,
    ) -> (Vec<TodoListWrite>, Vec<String>, Vec<(String, TaskNotes)>) {
        const MAX_LIST_CHANGES: usize = 5;
        let in_settings: Vec<String> = self
            .config
            .get()
            .todos
            .iter()
            .map(|todo| todo.id.clone())
            .collect();
        let (mut writes, mut summary, mut notes_updates) = (Vec::new(), Vec::new(), Vec::new());
        for (index, change) in changes.iter().take(MAX_LIST_CHANGES).enumerate() {
            // Groups are not on the AI's list: it cannot change them.
            let target = open
                .iter()
                .find(|todo| todo.id == change.todo_id && !todo.group);
            let (deadline, deadline_time) = crate::parse_deadline_value(&change.deadline)
                .map_or((None, None), |(date, time)| (Some(date), time));
            match (change.action.as_str(), target) {
                ("add", _) => {
                    let title = clip(&change.title, MAX_TITLE_CHARS);
                    let duplicate = open
                        .iter()
                        .any(|todo| todo.title.trim().eq_ignore_ascii_case(&title));
                    if title.chars().count() < 2 || duplicate {
                        continue;
                    }
                    let todo = TodoItem {
                        id: format!("p{}{index}", now.timestamp_millis()),
                        notes: clip(&change.notes, MAX_NOTES_CHARS),
                        constraints: clip(&change.constraints, MAX_CONSTRAINTS_CHARS),
                        deadline,
                        deadline_time,
                        priority: if change.priority == 0 {
                            3
                        } else {
                            change.priority.clamp(1, 5)
                        },
                        estimate_minutes: (change.estimate_minutes > 0)
                            .then(|| change.estimate_minutes.min(6000)),
                        proposed: true,
                        // Right after the to-do the report is about, in the order given.
                        parent: about.and_then(|todo| todo.parent.clone()),
                        rank: about.map_or(0.0, |todo| todo.rank) + 0.5 + index as f64 / 100.0,
                        ..TodoItem::new(title.clone())
                    };
                    summary.push(format!("추가: {title}"));
                    writes.push(TodoListWrite::Put(todo));
                }
                ("edit", Some(todo)) => {
                    let draft = ProposalInput {
                        title: clip(&change.title, MAX_TITLE_CHARS),
                        notes: clip(&change.notes, MAX_NOTES_CHARS),
                        constraints: clip(&change.constraints, MAX_CONSTRAINTS_CHARS),
                        deadline,
                        deadline_time,
                        priority: (change.priority > 0).then_some(change.priority),
                        estimate_minutes: (change.estimate_minutes > 0)
                            .then_some(change.estimate_minutes),
                        ..Default::default()
                    };
                    let mut changed_fields = edited_fields(&draft);
                    if changed_fields.is_empty() {
                        continue;
                    }
                    if let Some(estimate) = draft.estimate_minutes {
                        changed_fields.extend(estimate_record(
                            todo,
                            Some(estimate.min(6000)),
                            true,
                        ));
                    }
                    let outside_the_file = !in_settings.contains(&todo.id);
                    if outside_the_file {
                        writes.push(TodoListWrite::Dismiss(todo.id.clone()));
                    }
                    writes.push(TodoListWrite::Merge {
                        todo_id: todo.id.clone(),
                        changed_fields,
                        base: outside_the_file.then(|| todo.clone()),
                    });
                    summary.push(format!("고침: {}", todo.title));
                }
                ("remove", Some(todo)) => {
                    if !in_settings.contains(&todo.id) {
                        writes.push(TodoListWrite::Dismiss(todo.id.clone()));
                    }
                    writes.push(TodoListWrite::Remove(todo.id.clone()));
                    summary.push(format!("지움: {}", todo.title));
                }
                ("set_notes", Some(todo)) => {
                    let before = state.task_notes.get(&todo.id).cloned().unwrap_or_default();
                    let steps = change
                        .steps
                        .iter()
                        .map(|step| clip(step, MAX_TITLE_CHARS))
                        .filter(|step| !step.is_empty())
                        .take(MAX_TASK_STEPS)
                        .map(|text| TaskStep {
                            // A step that was checked stays checked, and keeps its minutes.
                            done: before.steps.iter().any(|old| old.done && old.text == text),
                            minutes: before
                                .steps
                                .iter()
                                .find(|old| old.text == text)
                                .and_then(|old| old.minutes),
                            text,
                        })
                        .collect();
                    notes_updates.push((
                        todo.id.clone(),
                        TaskNotes {
                            text: clip(&change.working_notes, MAX_TASK_NOTES_CHARS),
                            steps,
                        },
                    ));
                    summary.push(format!("메모와 단계: {}", todo.title));
                }
                _ => {}
            }
        }
        (writes, summary, notes_updates)
    }

    fn apply_change(
        &self,
        now: DateTime<Utc>,
        request: &ChangeKind,
        review: &Review,
        open: &[TodoItem],
    ) -> Result<(), PlannerError> {
        let reply = review.reply.as_str();
        if let ChangeKind::ExtendAppointment {
            appointment_id,
            minutes,
        } = request
        {
            // The AI may give less time than asked, never more.
            let minutes = if review.minutes > 0 {
                review.minutes.min(*minutes)
            } else {
                *minutes
            };
            self.state.update(|planner_state| {
                planner_state.appointment_extensions.insert(
                    appointment_id.clone(),
                    now + Duration::minutes(i64::from(minutes)),
                );
            })?;
            // It runs again at once (the agent would within seconds).
            self.keep_appointments(now)?;
            return Ok(());
        }
        // An appointment left early (approved) does not start again.
        if let Some(appointment_id) = self
            .state
            .get()
            .assignment
            .and_then(|assignment| assignment.appointment_id)
        {
            self.state.update(|planner_state| {
                planner_state.ended_appointments.insert(appointment_id);
                let still_listed: Vec<String> = self
                    .config
                    .get()
                    .appointments
                    .iter()
                    .map(|appointment| appointment.id.clone())
                    .collect();
                // An occurrence's id goes a week after its day.
                let week_ago = now.with_timezone(&Local).date_naive() - Duration::days(7);
                planner_state.ended_appointments.retain(|id| {
                    still_listed.iter().any(|listed| listed == series_id(id))
                        && occurrence_day(id).is_none_or(|day| day >= week_ago)
                });
            })?;
        }
        match request {
            ChangeKind::Done => {
                let current = self.state.get().assignment;
                if let Some(todo) = current
                    .as_ref()
                    .and_then(|assignment| assignment.todo_id.as_deref())
                    .and_then(|id| open.iter().find(|todo| todo.id == id))
                {
                    self.record_done(now, todo)?;
                }
                // The next task comes when the user asks for it ("할 일 받기").
                self.end(now)?;
            }
            ChangeKind::NotFinished => self.end(now)?,
            // About an offer (`request_about_offer`), or no longer used: `check_change`
            // refuses them for a running task.
            ChangeKind::AlreadyDone
            | ChangeKind::Changed
            | ChangeKind::Repick
            | ChangeKind::End
            | ChangeKind::SetWhenTimeIsUp { .. } => {}
            // Applied above.
            ChangeKind::ExtendAppointment { .. } => {}
            ChangeKind::Extend { minutes } => {
                // The AI may give less than asked, never more; from now once the time is up.
                let minutes = if review.minutes > 0 {
                    review.minutes.min(*minutes)
                } else {
                    *minutes
                };
                self.state.update(|planner_state| {
                    if let Some(assignment) = planner_state.assignment.as_mut() {
                        let from = assignment.until.map_or(now, |until| until.max(now));
                        assignment.until = Some(from + Duration::minutes(i64::from(minutes)));
                    }
                })?;
            }
            ChangeKind::SwitchTodo { todo_id } => {
                let todo = open
                    .iter()
                    .find(|todo| &todo.id == todo_id)
                    .ok_or_else(|| PlannerError::UnknownTodo(todo_id.clone()))?;
                let (task, minutes) = approved_session(todo, review);
                self.apply(Assignment {
                    todo_id: Some(todo.id.clone()),
                    task,
                    why: reply.to_string(),
                    source: AssignmentSource::ApprovedChange,
                    at: now,
                    until: Some(self.cut_at_next_appointment(now, end_after(now, minutes))),
                    when_time_is_up: WhenTimeIsUp::Reassign,
                    away_from_computer: false,
                    appointment_id: None,
                    open: Vec::new(),
                    paused_since: None,
                    idle: Vec::new(),
                    usage_rules: None,
                    choice: None,
                })?;
            }
            ChangeKind::SwitchFree { task } => {
                let minutes = if review.minutes > 0 {
                    review.minutes
                } else {
                    DEFAULT_ASSIGNMENT_MINUTES
                };
                self.apply(Assignment {
                    todo_id: None,
                    task: task.trim().to_string(),
                    why: reply.to_string(),
                    source: AssignmentSource::ApprovedChange,
                    at: now,
                    until: Some(self.cut_at_next_appointment(now, end_after(now, minutes))),
                    when_time_is_up: WhenTimeIsUp::Reassign,
                    away_from_computer: false,
                    appointment_id: None,
                    open: Vec::new(),
                    paused_since: None,
                    idle: Vec::new(),
                    usage_rules: None,
                    choice: None,
                })?;
            }
        }
        Ok(())
    }

    fn apply(&self, mut assignment: Assignment) -> Result<(), PlannerError> {
        // The rules are chosen before the window check gets the task, so a rule that forbids
        // something is in force from the start.
        assignment.usage_rules = self.choose_usage_rules(&assignment, assignment.at);
        self.state.update(|planner_state| {
            close_span(planner_state, assignment.at);
            planner_state.assignment = Some(assignment.clone());
            planner_state.choice = None;
        })?;
        self.start_focus(&assignment)
    }

    /// The program usage rules whose condition fits `assignment`, asked of the AI when the
    /// task starts (the owner: "할 일을 시작할 때 이 프로그램 사용 규칙이 해당되는지 판단할 수
    /// 있나?"; until rc.144 a to-do named its rules when it was added or edited, which an edit
    /// without review could bend). `None` when the AI did not answer (asked again later by
    /// [`Self::follow_assignment`]); no rules on the list: none, without asking.
    fn choose_usage_rules(
        &self,
        assignment: &Assignment,
        now: DateTime<Utc>,
    ) -> Option<Vec<String>> {
        let config = self.config.get();
        if crate::advisor::usable(&config.usage_rules).next().is_none() {
            *self.rules_asked_at.lock() = None;
            return Some(Vec::new());
        }
        let todo = assignment.todo_id.as_deref().and_then(|todo_id| {
            self.open_todos()
                .into_iter()
                .find(|todo| todo.id == todo_id)
        });
        let now_local = local_now_text(now);
        let chosen = (self.advisor)(&self.focus.ai_settings()).and_then(|advisor| {
            advisor.choose_usage_rules(&UsageRulesRequest {
                now_local: &now_local,
                task: &assignment.task,
                todo: todo.as_ref(),
                appointment: assignment
                    .appointment_id
                    .is_some()
                    .then_some(assignment.task.as_str()),
                usage_rules: &config.usage_rules,
            })
        });
        match chosen {
            Ok(chosen) => {
                *self.rules_asked_at.lock() = None;
                Some(known_usage_rules(&chosen, &config.usage_rules))
            }
            Err(error) => {
                tracing::warn!("could not choose the program usage rules of the task: {error}");
                *self.rules_asked_at.lock() = Some(now);
                None
            }
        }
    }

    fn start_focus(&self, assignment: &Assignment) -> Result<(), PlannerError> {
        self.focus
            .watch(self.wanted_watch(assignment))
            .map_err(focus_error)?;
        Ok(())
    }

    /// What the focus check should watch during `assignment`: nothing while it is paused (the
    /// owner: "두 모드 모두 일시 정지 동안 창 검사 멈추자"; in strict mode the Focus app covers
    /// the screen meanwhile, and outside it the user may do something else), otherwise
    /// [`Self::watched_task`]. The blocks made for it stay.
    fn wanted_watch(&self, assignment: &Assignment) -> Option<WatchedTask> {
        assignment
            .paused_since
            .is_none()
            .then(|| self.watched_task(assignment))
    }

    /// What the focus check judges windows against during `assignment`: the task, and for a
    /// to-do its notes and the steps not done yet (the owner: "단계를 넣고 Haiku로만 돌려보자"),
    /// so that a step that needs an app or site lets it be used. Steps change while the task
    /// runs; [`Self::follow_assignment`] passes the new text on, and a new text lifts the
    /// blocks made for the old one (`ai_window_check::SavedBlocks`).
    fn watched_task(&self, assignment: &Assignment) -> WatchedTask {
        // During an appointment the window checks ask whether a window has to do with it
        // (messages, a map, a booking), not whether it is "the task".
        let mut task = if assignment.appointment_id.is_some() {
            format!(
                "{} (약속 시간입니다. 약속과 관계된 일은 할 일로 봅니다: 약속 상대와의 연락과 메시지, \
                 지도와 길 찾기, 교통편, 예약과 일정 확인, 약속에 필요한 자료. 약속과 관계없는 일은 \
                 딴짓입니다.)",
                assignment.task
            )
        } else {
            let mut task = assignment.task.clone();
            // The pick saw no notes (only constraints): the window checks get the to-do's
            // notes, which often name the apps and sites the work needs.
            let notes = assignment
                .todo_id
                .as_deref()
                .and_then(|todo_id| {
                    self.open_todos()
                        .into_iter()
                        .find(|todo| todo.id == todo_id)
                })
                .map(|todo| todo.notes.trim().to_string())
                .filter(|notes| !notes.is_empty() && !assignment.task.contains(notes.as_str()));
            if let Some(notes) = notes {
                task.push_str(&format!("\n(이 할 일의 메모: {notes})"));
            }
            let steps_left: Vec<String> = assignment
                .todo_id
                .as_deref()
                .and_then(|todo_id| self.state.get().task_notes.get(todo_id).cloned())
                .map(|notes| {
                    notes
                        .steps
                        .into_iter()
                        .filter(|step| !step.done)
                        .map(|step| step.text)
                        .collect()
                })
                .unwrap_or_default();
            if !steps_left.is_empty() {
                task.push_str(&format!("\n(남은 단계: {})", steps_left.join(", ")));
            }
            task
        };
        // The program usage rules chosen for it: the window check follows them (the owner:
        // "금지 여부를 판단하는 프롬프트에 … 프로그램 사용 규칙을 넣는 방식으로"), during an
        // appointment too ("프로그램 사용 규칙 적용을 약속에도 적용해줄래?").
        let rules = self.usage_rules_of(assignment);
        if !rules.is_empty() {
            let when = if assignment.appointment_id.is_some() {
                "이 약속 동안 꼭 따르고, 약속과 관계가 있는지보다 먼저 봅니다"
            } else {
                "이 할 일을 하는 동안 꼭 따릅니다"
            };
            task.push_str(&format!(
                "\n(프로그램 사용 규칙, {when}: {})",
                rules.join("; ")
            ));
        }
        WatchedTask {
            task,
            scope: assignment.scope(),
        }
    }

    /// The texts of the rules chosen for `assignment` that are still on the owner's list, in
    /// its order.
    fn usage_rules_of(&self, assignment: &Assignment) -> Vec<String> {
        let Some(chosen) = &assignment.usage_rules else {
            return Vec::new();
        };
        self.config
            .get()
            .usage_rules
            .iter()
            .filter(|rule| chosen.contains(&rule.id) && !rule.rule.trim().is_empty())
            .map(|rule| rule.rule.trim().to_string())
            .collect()
    }

    fn end(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        self.state.update(|planner_state| {
            close_span(planner_state, now);
            planner_state.assignment = None;
        })?;
        self.focus.watch(None).map_err(focus_error)?;
        Ok(())
    }
}

/// A failure to start or stop the focus check, as a planner error.
fn focus_error(error: String) -> PlannerError {
    PlannerError::Io(std::io::Error::other(error))
}

/// When `appointment` stops: its planned end plus the grace time, or the end of an approved
/// extension.
fn runs_until(state: &PlannerState, appointment: &Appointment) -> DateTime<Utc> {
    state
        .appointment_extensions
        .get(&appointment.id)
        .copied()
        .unwrap_or(appointment.end + Duration::minutes(crate::model::APPOINTMENT_GRACE_MINUTES))
}

/// Log how long the current assignment ran, as it ends at `ended`.
fn close_span(planner_state: &mut PlannerState, ended: DateTime<Utc>) {
    if let Some(current) = &planner_state.assignment {
        if planner_state.assignment_log.len() >= ASSIGNMENT_LOG_CAPACITY {
            planner_state.assignment_log.pop_front();
        }
        planner_state
            .assignment_log
            .push_back(current.span_until(ended));
    }
}

/// `text` trimmed and cut to `max` characters.
fn clip(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// `now` plus `minutes`, kept within the bounds an assignment may run.
fn end_after(now: DateTime<Utc>, minutes: u32) -> DateTime<Utc> {
    now + Duration::minutes(minutes.clamp(MIN_ASSIGNMENT_MINUTES, MAX_ASSIGNMENT_MINUTES) as i64)
}

/// Which kind of reviewed change `change` is: adding, editing or removing a to-do; `None` for
/// the others (moves, the order, splits and appointments).
fn review_kind(change: &TodoChange) -> Option<TodoReviewKind> {
    match change {
        TodoChange::Add { .. } => Some(TodoReviewKind::Add),
        TodoChange::Edit { .. } => Some(TodoReviewKind::Edit),
        TodoChange::Remove { .. } => Some(TodoReviewKind::Remove),
        _ => None,
    }
}

/// Trim the texts of a change and refuse an addition without a usable title.
/// Responsibility: Say whether a to-do change goes to the AI.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TodoChangeReview {
    ByTheAi,
    /// The settings are not protected yet: edits and removals take effect without review.
    None,
    /// The change needs no review ([`needs_no_review`]): in force at once, in strict mode too.
    NotNeeded,
    /// The owner turned off the review of this kind of change ([`crate::TodoReviews`]): in
    /// force at once, in strict mode too.
    TurnedOff,
}

/// `change` is put in force without the AI's review, in strict mode too: adding a group (it
/// is empty), removing a group (only an empty one may go), moving a to-do or a group
/// anywhere, making it wait for other to-dos or no longer wait (the owner: "그룹 옮기는 거랑
/// 선행/후행 연결/연결 해제하는 건 AI 심사 하고 있으면 하지 않는 걸로 바꾸자"), and an edit
/// that changes only those two (the form's 위치 and 먼저 끝낼 일) or the estimate (예상 다시
/// 적기; the owner: "심사 없이 바로 적용해"), and splitting a to-do at its step boundaries (the
/// same work, cut into pieces). `open` is the open list.
pub fn needs_no_review(change: &TodoChange, open: &[TodoItem]) -> bool {
    let outline = Outline::new(open);
    match change {
        TodoChange::Add { todo } => todo.group,
        TodoChange::Remove { todo_id } => outline.get(todo_id).is_some_and(|todo| todo.group),
        TodoChange::Move { .. } | TodoChange::SetAfter { .. } | TodoChange::Split { .. } => true,
        TodoChange::Edit { todo_id, todo } => outline.get(todo_id).is_some_and(|before| {
            let mut after = edited(before, todo, &outline);
            after.parent = before.parent.clone();
            after.after = before.after.clone();
            after.rank = before.rank;
            after.estimate_minutes = before.estimate_minutes;
            after.first_estimate_minutes = before.first_estimate_minutes;
            after.estimate_changes = before.estimate_changes;
            after.estimate_by_ai = before.estimate_by_ai;
            &after == before
        }),
        _ => false,
    }
}

/// `todo_id` can be assigned now: a to-do on the list (not a group) that waits for nothing
/// unfinished.
fn check_ready(open: &[TodoItem], todo_id: &str) -> Result<(), PlannerError> {
    let outline = Outline::new(open);
    let todo = outline
        .get(todo_id)
        .ok_or_else(|| PlannerError::UnknownTodo(todo_id.to_string()))?;
    if todo.group {
        return Err(PlannerError::GroupNotAssignable(todo.title.clone()));
    }
    let blockers = outline.blockers(todo_id);
    if !blockers.is_empty() {
        return Err(PlannerError::Waiting(
            todo.title.clone(),
            blockers
                .iter()
                .map(|blocker| blocker.title.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    Ok(())
}

/// Refuse a split of `before` that cannot be made: a group or a routine, fewer than two parts,
/// a part without steps, a new to-do without a title, or no new to-do at all.
fn check_split(change: &TodoChange, before: &TodoItem) -> Result<(), PlannerError> {
    let TodoChange::Split {
        parts, keep_first, ..
    } = change
    else {
        return Ok(());
    };
    let refuse = |why: String| Err(PlannerError::BadSplit(why));
    if before.group {
        return refuse(format!("\"{}\"은(는) 묶음입니다", before.title));
    }
    if before.repeat {
        return refuse(format!("\"{}\"은(는) 반복하는 할 일입니다", before.title));
    }
    if parts.len() < 2 {
        return refuse("단계 사이에 경계를 하나 이상 넣으세요".into());
    }
    if parts.iter().any(|part| part.steps.is_empty()) {
        return refuse("단계가 없는 부분이 있습니다".into());
    }
    let made = parts_made(parts, *keep_first);
    if made.is_empty() {
        return refuse("새로 만들 할 일이 없습니다(나눈 부분의 단계를 모두 끝냈습니다)".into());
    }
    for (number, part) in parts.iter().enumerate() {
        if !made.iter().any(|made_part| std::ptr::eq(*made_part, part)) {
            continue;
        }
        let length = part.todo_title().chars().count();
        if !(2..=MAX_TITLE_CHARS).contains(&length) {
            return refuse(format!(
                "{}번 할 일의 이름을 적으세요(2~{MAX_TITLE_CHARS}글자)",
                number + 1
            ));
        }
    }
    Ok(())
}

/// The parts of a split that become new to-dos: those not finished, after the first when the
/// first stays the to-do itself.
fn parts_made(parts: &[SplitPart], keep_first: bool) -> Vec<&SplitPart> {
    parts
        .iter()
        .skip(usize::from(keep_first))
        .filter(|part| !part.finished())
        .collect()
}

/// What splitting `before` (with `spent` minutes spent on it) into `parts` makes: the to-do
/// afterwards and the new to-dos, in order. As a group it is measured by the sums of the new
/// to-dos (its own estimate goes); kept with its first part, its estimate becomes the time
/// spent and the minutes of the steps left, counted afresh, since it now covers less work.
/// A new to-do takes the minutes of its steps left as its estimate (none when a step has
/// none), the importance, deadline and constraints of `before`, and sits in `before` (a
/// group) or just after it, waiting for the one before it when `in_order`.
fn split_todos(
    now: DateTime<Utc>,
    before: &TodoItem,
    parts: &[SplitPart],
    keep_first: bool,
    in_order: bool,
    outline: &Outline,
    spent: i64,
) -> (TodoItem, Vec<TodoItem>) {
    let made = parts_made(parts, keep_first);
    let mut kept = before.clone();
    if keep_first {
        let estimate = parts.first().and_then(SplitPart::minutes_left).map(|left| {
            u32::try_from(spent.max(0))
                .unwrap_or(u32::MAX)
                .saturating_add(left)
                .min(6000)
        });
        kept.estimate_minutes = estimate;
        kept.first_estimate_minutes = estimate;
    } else {
        kept.group = true;
        kept.estimate_minutes = None;
        kept.first_estimate_minutes = None;
    }
    kept.estimate_by_ai = false;
    kept.estimate_changes = 0;
    // Just after `before` among its siblings, before the next one.
    let next_rank = outline
        .children(before.parent.as_deref())
        .iter()
        .map(|sibling| sibling.rank)
        .filter(|rank| *rank > before.rank)
        .fold(f64::INFINITY, f64::min);
    let rank_step = if next_rank.is_finite() {
        (next_rank - before.rank) / (made.len() + 1) as f64
    } else {
        1.0
    };
    let mut next_id = now.timestamp_millis() + 1;
    let mut created: Vec<TodoItem> = Vec::new();
    for (index, part) in made.iter().enumerate() {
        while outline.get(&format!("p{next_id}")).is_some() {
            next_id += 1;
        }
        let estimate = part.minutes_left().filter(|minutes| *minutes > 0);
        let waits_for = match created.last() {
            Some(previous) if in_order => vec![previous.id.clone()],
            None if in_order && keep_first => vec![before.id.clone()],
            _ if keep_first => before.after.clone(),
            _ => Vec::new(),
        };
        created.push(TodoItem {
            id: format!("p{next_id}"),
            title: part.todo_title(),
            notes: String::new(),
            constraints: before.constraints.clone(),
            deadline: before.deadline,
            deadline_time: before.deadline_time,
            priority: before.priority,
            estimate_minutes: estimate,
            estimate_by_ai: false,
            first_estimate_minutes: estimate,
            estimate_changes: 0,
            proposed: true,
            repeat: false,
            away_from_computer: before.away_from_computer,
            group: false,
            parent: if keep_first {
                before.parent.clone()
            } else {
                Some(before.id.clone())
            },
            rank: if keep_first {
                before.rank + rank_step * (index + 1) as f64
            } else {
                (index + 1) as f64
            },
            after: waits_for,
        });
        next_id += 1;
    }
    (kept, created)
}

/// Refuse a change that puts a to-do into something that is not a group or into itself,
/// names to-dos that are not open, removes a group that still holds to-dos, or makes to-dos
/// wait for each other so that none of them could ever start.
fn check_placement(
    change: &TodoChange,
    target: Option<&TodoItem>,
    open: &[TodoItem],
) -> Result<(), PlannerError> {
    let outline = Outline::new(open);
    let check_group = |parent: Option<&str>, moving: Option<&TodoItem>| {
        let Some(parent_id) = parent else {
            return Ok(());
        };
        if !outline.get(parent_id).is_some_and(|todo| todo.group) {
            return Err(PlannerError::UnknownGroup(parent_id.to_string()));
        }
        match moving {
            Some(moving) if outline.is_inside(parent_id, &moving.id) => {
                Err(PlannerError::IntoItself(moving.title.clone()))
            }
            _ => Ok(()),
        }
    };
    let check_after = |after: &[String], own_id: Option<&str>| match after
        .iter()
        .find(|waited_id| Some(waited_id.as_str()) == own_id || outline.get(waited_id).is_none())
    {
        Some(unknown) => Err(PlannerError::UnknownTodo(unknown.clone())),
        None => Ok(()),
    };
    let mut changed: Vec<TodoItem> = open.to_vec();
    match (change, target) {
        (TodoChange::Add { todo }, _) => {
            check_group(todo.parent.as_deref(), None)?;
            check_after(todo.after.as_deref().unwrap_or_default(), None)?;
            changed.push(TodoItem {
                id: "\u{0}new".into(),
                group: todo.group,
                parent: todo.parent.clone(),
                after: todo.after.clone().unwrap_or_default(),
                ..TodoItem::new(todo.title.clone())
            });
        }
        (TodoChange::Edit { todo_id, todo }, Some(before)) => {
            if let Some(parent) = &todo.parent {
                check_group(
                    Some(parent)
                        .filter(|parent| !parent.is_empty())
                        .map(String::as_str),
                    Some(before),
                )?;
            }
            if let Some(after) = &todo.after {
                check_after(after, Some(todo_id))?;
            }
            if let Some(entry) = changed.iter_mut().find(|entry| &entry.id == todo_id) {
                *entry = edited(before, todo, &outline);
            }
        }
        (
            TodoChange::Move {
                todo_id,
                parent,
                before: next,
            },
            Some(before),
        ) => {
            check_group(parent.as_deref(), Some(before))?;
            if let Some(next_id) = next {
                let in_place = outline
                    .children(parent.as_deref())
                    .iter()
                    .any(|sibling| &sibling.id == next_id && sibling.id != *todo_id);
                if !in_place {
                    return Err(PlannerError::UnknownTodo(next_id.clone()));
                }
            }
            if let Some(entry) = changed.iter_mut().find(|entry| &entry.id == todo_id) {
                entry.parent = parent.clone();
            }
        }
        (TodoChange::SetAfter { todo_id, after }, Some(_)) => {
            check_after(after, Some(todo_id))?;
            if let Some(entry) = changed.iter_mut().find(|entry| &entry.id == todo_id) {
                entry.after = after.clone();
            }
        }
        (TodoChange::Remove { todo_id }, Some(before)) if before.group => {
            if !outline.children(Some(todo_id)).is_empty() {
                return Err(PlannerError::GroupNotEmpty(before.title.clone()));
            }
            return Ok(());
        }
        _ => return Ok(()),
    }
    // A list that already had a loop (edited by hand) does not block every change.
    match Outline::new(&changed).waiting_loop() {
        Some(titles) if outline.waiting_loop().is_none() => {
            Err(PlannerError::WaitingLoop(titles.join(" → ")))
        }
        _ => Ok(()),
    }
}

/// The rank that puts a new to-do at the end of the group `parent` (`None`: the top).
fn next_rank(outline: &Outline, parent: Option<&str>) -> f64 {
    outline
        .children(parent)
        .iter()
        .map(|todo| todo.rank)
        .fold(0.0, f64::max)
        + 1.0
}

/// `before` waiting for `after` instead of what it waited for.
fn waiting_for(before: &TodoItem, after: &[String]) -> TodoItem {
    TodoItem {
        after: after.to_vec(),
        ..before.clone()
    }
}

/// `before` put into the group `parent` (`None`: the top); its rank comes with the writes.
fn moved(before: &TodoItem, parent: Option<&str>) -> TodoItem {
    TodoItem {
        parent: parent.map(str::to_string),
        ..before.clone()
    }
}

fn clean_change(change: TodoChange, now: DateTime<Utc>) -> Result<TodoChange, PlannerError> {
    let clean = |mut todo: ProposalInput| {
        todo.title = todo.title.split_whitespace().collect::<Vec<_>>().join(" ");
        todo.notes = todo.notes.trim().to_string();
        todo.constraints = todo.constraints.trim().to_string();
        todo.parent = todo.parent.map(|parent| parent.trim().to_string());
        if let Some(after) = &mut todo.after {
            let mut seen = std::collections::BTreeSet::new();
            after
                .retain(|waited_id| !waited_id.trim().is_empty() && seen.insert(waited_id.clone()));
        }
        todo
    };
    let fits = |todo: &ProposalInput| {
        todo.title.chars().count() <= MAX_TITLE_CHARS
            && todo.notes.chars().count() <= MAX_NOTES_CHARS
            && todo.constraints.chars().count() <= MAX_CONSTRAINTS_CHARS
    };
    let change = match change {
        TodoChange::Add { todo } => {
            let mut todo = clean(todo);
            // "" is the top, as when editing.
            todo.parent = todo.parent.filter(|parent| !parent.is_empty());
            TodoChange::Add { todo }
        }
        TodoChange::Edit { todo_id, todo } => TodoChange::Edit {
            todo_id,
            todo: clean(todo),
        },
        TodoChange::Move {
            todo_id,
            parent,
            before,
        } => TodoChange::Move {
            todo_id,
            parent: parent.filter(|parent| !parent.is_empty()),
            before: before.filter(|before| !before.is_empty()),
        },
        TodoChange::SetAfter { todo_id, mut after } => {
            let mut seen = std::collections::BTreeSet::new();
            after
                .retain(|waited_id| !waited_id.trim().is_empty() && seen.insert(waited_id.clone()));
            TodoChange::SetAfter { todo_id, after }
        }
        TodoChange::AddAppointment { mut appointment } => {
            appointment.title = appointment
                .title
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            appointment.notes = appointment.notes.trim().to_string();
            appointment.repeat_weekdays.sort_unstable();
            appointment.repeat_weekdays.dedup();
            let repeats = !appointment.repeat_weekdays.is_empty();
            let minutes = (appointment.end - appointment.start).num_minutes();
            let title_length = appointment.title.chars().count();
            if !(2..=MAX_TITLE_CHARS).contains(&title_length)
                || appointment.notes.chars().count() > MAX_NOTES_CHARS
                || !(1..=MAX_APPOINTMENT_MINUTES).contains(&minutes)
                || (appointment.end <= now && !repeats)
                || appointment
                    .repeat_weekdays
                    .iter()
                    .any(|weekday| *weekday > 6)
            {
                return Err(PlannerError::BadAppointment);
            }
            TodoChange::AddAppointment { appointment }
        }
        TodoChange::EditAppointment {
            appointment_id,
            appointment,
        } => match clean_change(TodoChange::AddAppointment { appointment }, now)? {
            // Editing one occurrence of a repeating appointment edits the appointment.
            TodoChange::AddAppointment { appointment } => TodoChange::EditAppointment {
                appointment_id: series_id(&appointment_id).to_string(),
                appointment,
            },
            _ => unreachable!("an addition stays an addition"),
        },
        TodoChange::Split {
            todo_id,
            parts,
            keep_first,
            in_order,
        } => TodoChange::Split {
            todo_id,
            parts: parts
                .into_iter()
                .map(|part| SplitPart {
                    title: part.title.split_whitespace().collect::<Vec<_>>().join(" "),
                    steps: part
                        .steps
                        .into_iter()
                        .map(|step| TaskStep {
                            text: step.text.trim().chars().take(MAX_TITLE_CHARS).collect(),
                            minutes: step
                                .minutes
                                .filter(|minutes| *minutes > 0)
                                .map(|minutes| minutes.min(6000)),
                            ..step
                        })
                        .filter(|step| !step.text.is_empty())
                        .take(MAX_TASK_STEPS)
                        .collect(),
                })
                .collect(),
            keep_first,
            in_order,
        },
        other @ (TodoChange::Remove { .. } | TodoChange::RemoveAppointment { .. }) => other,
    };
    match &change {
        // A group may be one word of one letter ("집", "몸").
        TodoChange::Add { todo }
            if todo.title.chars().count() < if todo.group { 1 } else { 2 } || !fits(todo) =>
        {
            Err(PlannerError::BadProposal)
        }
        TodoChange::Edit { todo, .. } if !fits(todo) => Err(PlannerError::BadProposal),
        _ => Ok(change),
    }
}

/// A new to-do: what the user filled in, with the defaults for what they left empty (the
/// owner: "할 일 추가할 때 빈칸 auto fill하는 것이 유저 입장에서는 side effect일 수
/// 있겠어"; the AI fills empty fields only when asked, [`TaskPlanner::fill_todo`]).
fn completed_todo(now: DateTime<Utc>, draft: &ProposalInput, outline: &Outline) -> TodoItem {
    let (deadline, deadline_time) = (draft.deadline, draft.deadline.and(draft.deadline_time));
    let notes: String = draft.notes.chars().take(MAX_NOTES_CHARS).collect();
    let constraints = clip(&draft.constraints, MAX_CONSTRAINTS_CHARS);
    let priority = draft.priority.unwrap_or(3).clamp(1, 5);
    let estimate_minutes = draft.estimate_minutes.map(|minutes| minutes.min(6000));
    TodoItem {
        id: format!("p{}", now.timestamp_millis()),
        title: draft.title.clone(),
        notes,
        constraints,
        deadline,
        deadline_time,
        priority,
        estimate_by_ai: false,
        first_estimate_minutes: estimate_minutes,
        estimate_changes: 0,
        estimate_minutes,
        proposed: true,
        repeat: draft.repeat.unwrap_or(false),
        away_from_computer: None,
        group: draft.group,
        parent: draft.parent.clone(),
        rank: next_rank(outline, draft.parent.as_deref()),
        after: draft.after.clone().unwrap_or_default(),
    }
}

/// `chosen` rule ids that are on the owner's list `rules`, in the list's order, once each.
fn known_usage_rules(chosen: &[String], rules: &[UsageRule]) -> Vec<String> {
    rules
        .iter()
        .filter(|rule| chosen.iter().any(|id| id == &rule.id))
        .map(|rule| rule.id.clone())
        .collect()
}

/// `before` with the fields the user set in `draft`; moved into another group, at its end.
#[cfg(test)]
pub(crate) fn edited_for_tests(
    before: &TodoItem,
    draft: &ProposalInput,
    outline: &Outline,
) -> TodoItem {
    edited(before, draft, outline)
}

fn edited(before: &TodoItem, draft: &ProposalInput, outline: &Outline) -> TodoItem {
    let mut item = serde_json::to_value(before).unwrap_or(Value::Null);
    if let Value::Object(item_fields) = &mut item {
        item_fields.extend(edited_fields(draft));
    }
    let mut after: TodoItem = serde_json::from_value(item).unwrap_or_else(|_| before.clone());
    if after.parent != before.parent {
        after.rank = next_rank(outline, after.parent.as_deref());
    }
    if after.estimate_minutes != before.estimate_minutes {
        let record = estimate_record(before, after.estimate_minutes, false);
        let mut item = serde_json::to_value(&after).unwrap_or(Value::Null);
        if let Value::Object(item_fields) = &mut item {
            item_fields.extend(record);
        }
        after = serde_json::from_value(item).unwrap_or(after);
    }
    after
}

/// The record of an estimate that changes from `before`'s to `estimate`: the first estimate
/// is kept, a change of an estimate that was set is counted, and who set it now (`by_ai`),
/// as `planner.json` stores them.
fn estimate_record(before: &TodoItem, estimate: Option<u32>, by_ai: bool) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert(
        "first_estimate_minutes".into(),
        json!(before
            .first_estimate_minutes
            .or(before.estimate_minutes)
            .or(estimate)),
    );
    let changes = before.estimate_changes + u32::from(before.estimate_minutes.is_some());
    fields.insert("estimate_changes".into(), json!(changes));
    fields.insert("estimate_by_ai".into(), json!(by_ai));
    fields
}

/// The minutes spent on `todo`: in total, or since it was last finished for a routine.
fn spent_this_round(state: &PlannerState, todo: &TodoItem, now: DateTime<Utc>) -> i64 {
    let last_done = todo
        .repeat
        .then(|| {
            state
                .done
                .iter()
                .filter(|done| done.todo_id == todo.id)
                .map(|done| done.at)
                .max()
        })
        .flatten();
    state
        .assignment_log
        .iter()
        .cloned()
        .chain(
            state
                .assignment
                .as_ref()
                .map(|current| current.span_until(now)),
        )
        .filter(|span| span.todo_id.as_deref() == Some(todo.id.as_str()))
        .map(|span| {
            let started = match last_done {
                Some(done_at) => span.started.max(done_at),
                None => span.started,
            };
            span.minutes_within(started, span.ended)
        })
        .sum()
}

/// The fields of a to-do that `draft` sets, as `planner.json` stores them: an empty title or
/// notes and a missing value leave the field as it is; an estimate of 0 clears it.
fn edited_fields(draft: &ProposalInput) -> Map<String, Value> {
    let mut changed_fields = Map::new();
    if !draft.title.is_empty() {
        changed_fields.insert("title".into(), json!(draft.title));
    }
    if !draft.notes.is_empty() {
        changed_fields.insert("notes".into(), json!(draft.notes));
    }
    if !draft.constraints.is_empty() {
        changed_fields.insert("constraints".into(), json!(draft.constraints));
    }
    if let Some(deadline) = draft.deadline {
        changed_fields.insert("deadline".into(), json!(deadline));
        // A new date takes its time with it; none clears the old one.
        changed_fields.insert("deadline_time".into(), json!(draft.deadline_time));
    }
    if let Some(priority) = draft.priority {
        changed_fields.insert("priority".into(), json!(priority.clamp(1, 5)));
    }
    if let Some(minutes) = draft.estimate_minutes {
        changed_fields.insert(
            "estimate_minutes".into(),
            json!((minutes > 0).then_some(minutes.min(6000))),
        );
    }
    if let Some(repeat) = draft.repeat {
        changed_fields.insert("repeat".into(), json!(repeat));
    }
    if let Some(parent) = &draft.parent {
        changed_fields.insert(
            "parent".into(),
            json!(Some(parent).filter(|parent| !parent.is_empty())),
        );
    }
    if let Some(after) = &draft.after {
        changed_fields.insert("after".into(), json!(after));
    }
    changed_fields
}

/// `now` in local time as the AI reads it (the real time, or a simulation's).
/// The start of `day` in local time, as UTC.
fn local_midnight_for(day: NaiveDate) -> DateTime<Utc> {
    day.and_hms_opt(0, 0, 0)
        .and_then(|midnight| midnight.and_local_timezone(Local).earliest())
        .map_or_else(
            || day.and_time(chrono::NaiveTime::MIN).and_utc(),
            |midnight| midnight.with_timezone(&Utc),
        )
}

/// What to do and for how many minutes, when the AI let the user work on `todo`.
fn approved_session(todo: &TodoItem, review: &Review) -> (String, u32) {
    let task = if todo.notes.trim().is_empty() {
        todo.title.clone()
    } else {
        format!("{} — {}", todo.title, todo.notes.trim())
    };
    let minutes = if review.minutes > 0 {
        review.minutes
    } else {
        minutes_without_the_ai(todo)
    };
    (task, minutes)
}

/// How long to work on `todo` when no AI says so: its estimate, within what a session may last.
pub fn minutes_without_the_ai(todo: &TodoItem) -> u32 {
    todo.estimate_minutes
        .unwrap_or(DEFAULT_ASSIGNMENT_MINUTES)
        .clamp(MIN_ASSIGNMENT_MINUTES, MAX_ASSIGNMENT_MINUTES)
}

/// The title of the to-do `request` switches to.
fn target_title(request: &ChangeKind, open: &[TodoItem]) -> Option<String> {
    let ChangeKind::SwitchTodo { todo_id } = request else {
        return None;
    };
    open.iter()
        .find(|todo| &todo.id == todo_id)
        .map(|todo| todo.title.clone())
}

fn local_now_text(now: DateTime<Utc>) -> String {
    now.with_timezone(&Local)
        .format("%Y-%m-%d %A %H:%M")
        .to_string()
}
