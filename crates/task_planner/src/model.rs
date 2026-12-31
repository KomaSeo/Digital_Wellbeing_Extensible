//! Responsibility: Define the planner's data: the admin's to-do list, the current assignment,
//! change requests and finished to-dos.

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Responsibility: Describe one to-do on the admin's list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Stable id; generated when the admin adds the item.
    pub id: String,
    pub title: String,
    /// Free-form details: what "done" means, which tools/sites are needed. The AI sees them
    /// only for the to-do a question is about (the current one, the one asked about); the
    /// list it picks from shows [`Self::constraints`] instead.
    #[serde(default)]
    pub notes: String,
    /// What matters for choosing when to do this to-do, without the details of the work
    /// (the owner: "일의 detail (뭐를 해야한다. 어떻게 해야한다)은 제외하고 할 일 고르기에
    /// 필요한 일시, 장소 정보 같은 거"): the earliest or a fixed date, where it can be done,
    /// what it needs, its kind. Never times or limits copied from the life rules, which may
    /// change. Written by the user or filled in by the to-do change review. Empty: the AI's
    /// list shows the title only ("요약이 없으면 일단 제목만 보내게 해").
    #[serde(default)]
    pub constraints: String,
    #[serde(default)]
    pub deadline: Option<NaiveDate>,
    /// The time of day on [`Self::deadline`] it is due by (the owner: "마감에 시각도 받을 수
    /// 있게 하고"); `None`: the end of that day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_time: Option<NaiveTime>,
    /// 1 (low) ..= 5 (urgent).
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub estimate_minutes: Option<u32>,
    /// The estimate was filled in by the AI (the user left it empty when adding the to-do),
    /// not written by the user. A note for the AI and the user: such an estimate is a guess.
    #[serde(default)]
    pub estimate_by_ai: bool,
    /// The estimate the to-do had first; kept when the estimate changes, to compare with the
    /// time it really took.
    #[serde(default)]
    pub first_estimate_minutes: Option<u32>,
    /// How many times the estimate changed after it was first set.
    #[serde(default)]
    pub estimate_changes: u32,
    /// Proposed by the user (from the Focus app or their AI assistant) and
    /// approved by the AI, rather than written by the admin.
    #[serde(default)]
    pub proposed: bool,
    /// A routine (sleep, getting ready, exercise): finishing it records it as done but keeps it
    /// on the list, so the AI can assign it again.
    #[serde(default)]
    pub repeat: bool,
    /// Done away from the computer (sleep, exercise, a walk): while it is the task, every app
    /// and website is locked, and changing it needs an urgent reason. `None` (to-dos made
    /// before this existed): the AI judges it when it assigns the to-do.
    #[serde(default)]
    pub away_from_computer: Option<bool>,
    /// A group ("묶음": a value, project, objective or area) that holds other to-dos and
    /// groups. A group is never assigned itself; its deadline and `after` apply to everything
    /// inside it. Set when it is added; it never changes.
    #[serde(default)]
    pub group: bool,
    /// The group this to-do sits in; `None`, or a group that is not on the list: at the top.
    #[serde(default)]
    pub parent: Option<String>,
    /// Where it shows among the to-dos of its group, smallest first. Only for showing: the AI
    /// does not choose by it.
    #[serde(default)]
    pub rank: f64,
    /// To-dos and groups that must be finished before this one can start ("먼저 끝낼 일");
    /// a group waits for all of its to-dos. Ids that are no longer open count as finished.
    #[serde(default)]
    pub after: Vec<String>,
    // Up to rc.144 a to-do named its program usage rules (`usage_rules`), chosen when it was
    // added or edited; older files still carry the key, which is now ignored: the rules are
    // chosen when a task starts ([`Assignment::usage_rules`]).
}

/// Responsibility: Describe one of the owner's program usage rules (the owner: "AI 금지 규칙을
/// 추가로 설정할 수 있게 하자 … 각 프로그램 사용 규칙은 적용할 시점과 적용할 내용으로
/// 처리됨"): when it applies ("취미 생활일 경우") and what it says ("노래 듣는 걸 허용").
/// When a task starts, the AI chooses the rules whose condition fits it
/// ([`Assignment::usage_rules`]); while it is the task, the window check follows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageRule {
    /// Stable id (`u<milliseconds>`); lists of rules merge by it in a sync.
    pub id: String,
    /// When it applies: which kind of to-do it is for.
    pub when: String,
    /// What it says while such a to-do runs.
    pub rule: String,
}

impl UsageRule {
    /// The rules that say something, one per line, as one text.
    pub fn list_text(rules: &[UsageRule]) -> String {
        crate::advisor::usable(rules)
            .map(|rule| format!("- {}", rule.text()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// "취미 생활일 경우 → 노래 듣는 걸 허용", as the AI and the screens show it.
    pub fn text(&self) -> String {
        format!("{} → {}", self.when.trim(), self.rule.trim())
    }
}

fn default_priority() -> u8 {
    3
}

impl TodoItem {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: format!("t{}", Utc::now().timestamp_millis()),
            title: title.into(),
            notes: String::new(),
            constraints: String::new(),
            deadline: None,
            deadline_time: None,
            priority: default_priority(),
            estimate_minutes: None,
            estimate_by_ai: false,
            first_estimate_minutes: None,
            estimate_changes: 0,
            proposed: false,
            repeat: false,
            away_from_computer: None,
            group: false,
            parent: None,
            rank: 0.0,
            after: Vec::new(),
        }
    }
}

/// Responsibility: Describe one appointment: something fixed at a clock time (a meeting, a
/// class, a doctor's visit). From its start to its end it is the user's task, whatever was
/// assigned before, and nothing else is assigned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Appointment {
    /// Stable id (`a<milliseconds>`).
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// Away from the computer: every app and website is locked while it runs.
    #[serde(default)]
    pub away_from_computer: bool,
    /// The weekdays it repeats on (0 = Monday … 6 = Sunday); empty: it takes place once. A
    /// repeating appointment takes place from the day of `start` on, on each of these
    /// weekdays, at the same clock time and for as long.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeat_weekdays: Vec<u8>,
}

/// Between an appointment's id and the date in the id of one occurrence of it
/// (`a1730000000000@2026-11-16`).
const OCCURRENCE_SEPARATOR: char = '@';

/// The id of the appointment on the list that `appointment_id` (an appointment's id or one
/// occurrence's) belongs to.
pub fn series_id(appointment_id: &str) -> &str {
    appointment_id
        .split(OCCURRENCE_SEPARATOR)
        .next()
        .unwrap_or(appointment_id)
}

/// The day of an occurrence's id; `None` for the id of an appointment on the list.
pub fn occurrence_day(appointment_id: &str) -> Option<NaiveDate> {
    appointment_id
        .split_once(OCCURRENCE_SEPARATOR)
        .and_then(|(_, day)| day.parse().ok())
}

/// "월·수·금" for the weekdays (0 = Monday).
pub fn weekdays_korean(weekdays: &[u8]) -> String {
    const NAMES: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];
    let names: Vec<&str> = weekdays
        .iter()
        .filter_map(|weekday| NAMES.get(usize::from(*weekday)).copied())
        .collect();
    if names.len() == 7 {
        "매일".to_string()
    } else {
        format!("매주 {}", names.join("·"))
    }
}

impl Appointment {
    pub fn repeats(&self) -> bool {
        !self.repeat_weekdays.is_empty()
    }

    /// Do the two ever take place at the same time? A repeating one is compared over the week
    /// after both have begun, which stands for the weeks that follow.
    pub fn overlaps(&self, other: &Appointment) -> bool {
        let begun = self.start.max(other.start).with_timezone(&Local);
        let first = begun.date_naive() - chrono::Duration::days(1);
        let last = begun.date_naive() + chrono::Duration::days(8);
        let others = other.occurrences(first, last);
        self.occurrences(first, last).iter().any(|mine| {
            others
                .iter()
                .any(|theirs| mine.start < theirs.end && theirs.start < mine.end)
        })
    }

    /// The appointment as it takes place on the local days `first` to `last`: itself when it
    /// does not repeat; otherwise one appointment per day it repeats on, with the id
    /// `<id>@<date>`.
    pub fn occurrences(&self, first: NaiveDate, last: NaiveDate) -> Vec<Appointment> {
        if !self.repeats() {
            return vec![self.clone()];
        }
        let local_start = self.start.with_timezone(&Local);
        let clock = local_start.time();
        let length = self.end - self.start;
        first
            .max(local_start.date_naive())
            .iter_days()
            .take_while(|day| *day <= last)
            .filter(|day| {
                let weekday = day.weekday().num_days_from_monday() as u8;
                self.repeat_weekdays.contains(&weekday)
            })
            .filter_map(|day| {
                let start = day
                    .and_time(clock)
                    .and_local_timezone(Local)
                    .earliest()?
                    .with_timezone(&Utc);
                Some(Appointment {
                    id: format!("{}{OCCURRENCE_SEPARATOR}{day}", self.id),
                    start,
                    end: start + length,
                    ..self.clone()
                })
            })
            .collect()
    }
}

/// Responsibility: Show one appointment of the list in the to-do tab: a repeating one at its
/// next day that was not skipped, however far off, so skipping the only day of the coming week
/// ("이번만 빼기") does not take the whole appointment off the screen (the owner: "이번만
/// 뺴기를 눌렀을 때 아예 안 보여버리는데?").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListedAppointment {
    /// The next time it takes place (an occurrence's id for a repeating one).
    pub next: Appointment,
    /// The days skipped with "이번만 빼기" before `next`, soonest first.
    #[serde(default)]
    pub skipped_days: Vec<NaiveDate>,
}

/// How long an appointment goes on past its planned end: meetings with other people run
/// late, and cutting them off at the minute would hurt.
pub const APPOINTMENT_GRACE_MINUTES: i64 = 30;

/// Responsibility: Offer to extend an appointment that just ended (after its grace time);
/// the user gives a reason the AI must approve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionOffer {
    pub appointment: Appointment,
    /// When it ended (its planned end plus the grace time, or the end of an extension).
    pub ended_at: DateTime<Utc>,
}

/// Responsibility: Carry an appointment the user asks to add, as it arrives over the agent
/// API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppointmentInput {
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// Left out: the AI judges it.
    #[serde(default)]
    pub away_from_computer: Option<bool>,
    /// As [`Appointment::repeat_weekdays`].
    #[serde(default)]
    pub repeat_weekdays: Vec<u8>,
}

impl AppointmentInput {
    /// Would it be over by the last of `questions` ((seconds apart, how many)), asked from
    /// `now` on? A repeating one never is.
    pub fn over_before_confirmed(&self, now: DateTime<Utc>, questions: (i64, usize)) -> bool {
        let (seconds_apart, times) = questions;
        let confirmed_at = now + chrono::Duration::seconds(seconds_apart * times as i64);
        self.repeat_weekdays.is_empty() && self.end <= confirmed_at
    }
}

/// Responsibility: Hold the admin's planner settings and to-do list (planner.json).
///
/// Part of the settings (`planner.json`): edited in the Focus app's Settings tab (while the
/// settings are protected, a looser edit takes effect only after the confirmations set in
/// [`Confirmations`]), never by a planner request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlannerConfig {
    /// Ignored: the planner is always on, so the AI (never the user) decides what to do.
    /// Kept so files written by versions with an on/off switch still load.
    pub enabled: bool,
    pub todos: Vec<TodoItem>,
    /// Appointments the AI accepted (past ones are dropped when the list changes).
    pub appointments: Vec<Appointment>,
    /// The owner's rules for which appointments the AI accepts ("no appointments for games",
    /// "at most two evenings a week"). Appointments are fixed and replace the assigned task,
    /// so they could be used to dodge work; like the life rules they change only in the
    /// settings.
    pub appointment_rules: String,
    /// Which kinds of to-do change the AI reviews in strict mode; the others take effect at
    /// once, as outside strict mode. All off unless the owner turns them on.
    pub todo_reviews: TodoReviews,
    /// The owner's rules for which to-dos the AI lets the user add ("no to-dos for games on
    /// weekdays"). Read only by the review of an addition (strict mode); like the life rules
    /// they change only in the settings.
    pub todo_add_rules: String,
    /// The owner's rules for which edits of a to-do the AI accepts ("never move a deadline
    /// later more than twice"). Read only by the review of an edit.
    pub todo_edit_rules: String,
    /// The owner's rules for which to-dos the AI lets the user remove ("a to-do with a
    /// deadline is removed only when it is done or cancelled"). Read only by the review of a
    /// removal.
    pub todo_remove_rules: String,
    /// The owner's program usage rules ([`UsageRule`]); like the life rules they change only
    /// in the settings (scheduled in strict mode).
    pub usage_rules: Vec<UsageRule>,
    /// The owner's rules for privacy requests (`ai_window_check::privacy`), one text like the
    /// life rules (the owner: "생활 규칙 처럼 하나의 통문장으로 바꿔줘"). The review of a
    /// request reads all of it and decides itself what applies. Up to rc.167 a list of
    /// [`UsageRule`]s, which is read as one line per rule.
    #[serde(deserialize_with = "text_or_rule_list")]
    pub privacy_rules: String,
    /// The owner's standing rules for how time is spent ("no leisure before
    /// 18:00 on weekdays", "a 30-minute break after two hours of work"). Every
    /// AI decision of the planner follows them. They change only in the settings
    /// (lockable), so a request made in a weak moment cannot change them.
    pub life_rules: String,
    /// Ids of proposed to-dos the admin removed. Proposals live in the
    /// agent's `planner_state.json`; the admin removes one by naming it here,
    /// so neither program writes the other's file.
    pub dismissed: BTreeSet<String>,
    /// Ids of the to-dos the user may start at any time without the AI ("언제나 허용"; the
    /// owner: "창검사는 하고 대신 시작할 때 심사하지 않는 일"). Adding one is looser, so
    /// strict mode schedules it; the window checks go on during such a to-do.
    pub always_allowed: BTreeSet<String>,
    /// The instructions the planner's AI follows; empty texts mean the built-in ones.
    pub instructions: PlannerInstructions,
    /// How often, and how far apart, a scheduled update is confirmed before it takes effect.
    pub confirmations: Confirmations,
    /// When the user may cheat: the AI check rests and the task waits ([`CheatConfig`]).
    pub cheat: CheatConfig,
    /// The hours strict mode keeps the user to ([`StrictHours`]).
    pub strict_hours: StrictHours,
    /// When the reflection reminder comes ([`crate::reflection::ReflectionReminder`]).
    pub reflection_reminder: crate::reflection::ReflectionReminder,
}

/// Responsibility: Hold the hours in which strict mode keeps the user to their task
/// (planner.json `strict_hours`; the owner: "엄격 모드 적용 옵션으로 시간표를 둘 수 있나? 이
/// 시간부터 이 시간까지는 엄격하게 행동").
///
/// Outside them the window check and the AI's blocks rest and the task waits, as in cheat
/// time; the settings stay protected all day. Not limited (the default): strict all day, as
/// before. Adding hours or turning the limit off is stricter (at once in strict mode); the
/// rest is scheduled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrictHours {
    /// Strict only in [`Self::times`]; `false`: all day.
    pub limited: bool,
    /// `"<weekdays> HH:MM-HH:MM"` in local time: the weekdays as digits (0 = Monday) on which
    /// it starts, e.g. `"01234 09:00-18:00"`. An end not later than the start is the next
    /// day's (`"0123456 22:00-07:00"`).
    pub times: Vec<String>,
}

/// A rules text, also from a file in which it was still a list of [`UsageRule`]s.
fn text_or_rule_list<'de, D: serde::Deserializer<'de>>(source: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Text(String),
        List(Vec<UsageRule>),
    }
    Ok(match Written::deserialize(source)? {
        Written::Text(text) => text,
        Written::List(rules) => UsageRule::list_text(&rules),
    })
}

impl PlannerConfig {
    /// The owner's own rules for `kind` of to-do change; may be empty.
    pub fn todo_rules(&self, kind: TodoReviewKind) -> &str {
        match kind {
            TodoReviewKind::Add => &self.todo_add_rules,
            TodoReviewKind::Edit => &self.todo_edit_rules,
            TodoReviewKind::Remove => &self.todo_remove_rules,
        }
    }
}

/// Responsibility: Say which kinds of to-do change and of done report the AI reviews in strict mode
/// (planner.json `todo_reviews`).
///
/// The owner: "할 일 추가 고치기 지우기를 심사할지 여부도 유저가 각각 결정하게 해주고 … 디폴트는
/// 사용하지 않는 걸로". Turning one on makes the rules stricter (at once in strict mode);
/// turning one off is scheduled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoReviews {
    pub add: bool,
    pub edit: bool,
    pub remove: bool,
    /// Adding and editing an appointment (the owner: "약속 추가, 제거 시에 AI가 판정할지도
    /// … 설정할 수 있도록"). On by default, as before this switch: an appointment pushes
    /// work aside, so the AI judged every one.
    pub appointment_add: bool,
    /// Removing an appointment, or skipping one day of a repeating one, in strict mode. Off
    /// by default, as before this switch.
    pub appointment_remove: bool,
    /// "끝냈다" and "이미 처리했어요" about a to-do, in strict mode (the owner: "약속 혹은
    /// 할일의 완료 판정을 할 것인지 역시 심사 범위 설정을 할 수 있도록 만들어줘"). On by
    /// default, as before this switch.
    pub todo_done: bool,
    /// "끝냈다" during an appointment, which ends it early, in strict mode. On by default, as
    /// before this switch.
    pub appointment_done: bool,
}

impl Default for TodoReviews {
    fn default() -> Self {
        Self {
            add: false,
            edit: false,
            remove: false,
            appointment_add: true,
            appointment_remove: false,
            todo_done: true,
            appointment_done: true,
        }
    }
}

impl TodoReviews {
    /// Whether the AI reviews `kind` of change.
    pub fn is_on(self, kind: TodoReviewKind) -> bool {
        match kind {
            TodoReviewKind::Add => self.add,
            TodoReviewKind::Edit => self.edit,
            TodoReviewKind::Remove => self.remove,
        }
    }

    /// Every kind reviewed.
    pub fn all() -> Self {
        Self {
            add: true,
            edit: true,
            remove: true,
            appointment_add: true,
            appointment_remove: true,
            todo_done: true,
            appointment_done: true,
        }
    }
}

/// Responsibility: Hold how the owner gives themselves cheat time (planner.json).
///
/// During cheat time the window check and the AI's blocks rest, the current task is paused,
/// and the screen is not covered even in strict mode. Like every setting, giving more of it is a scheduled update in strict mode
/// (`settings_file`), giving less applies at once.
///
/// The owner: "비상 사용의 사용 조건을 좀 더 커스터마이징을 하고 싶어. 예를 들면 비상 사용 가능
/// 시간을 설정한다든지 아니면 하루에 여러번 충전된다든지, 몰아서 쓸 수 있다든지". Files from
/// before that (a daily or weekly budget) are read as one charge ([`CheatConfigFile`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CheatConfigFile")]
pub struct CheatConfig {
    pub mode: CheatMode,
    /// In [`CheatMode::Charge`]: `"<weekdays> HH:MM <minutes>"` in local time, the weekdays as
    /// digits (0 = Monday), e.g. `"0123456 05:00 60"`. Two of the same moment add up.
    pub charges: Vec<String>,
    /// Unused minutes stay when new ones come, up to [`Self::carry_limit_minutes`]; `false`:
    /// a charge replaces what was left.
    pub carry_over: bool,
    /// The most minutes that gather (never less than the largest single charge).
    pub carry_limit_minutes: u32,
    /// Cheat time only in [`Self::hours`]; `false`: at any time.
    pub hours_limited: bool,
    /// As [`StrictHours::times`].
    pub hours: Vec<String>,
    /// One use lasts at most [`Self::use_minutes`], and the next one may start
    /// [`Self::rest_minutes`] after it ended; `false`: no such limits.
    pub use_limited: bool,
    pub use_minutes: u32,
    pub rest_minutes: u32,
    /// "HH:MM-HH:MM" in local time, the end later the same day, in [`CheatMode::Times`].
    pub times: Vec<String>,
}

impl Default for CheatConfig {
    fn default() -> Self {
        Self {
            mode: CheatMode::Off,
            charges: Vec::new(),
            carry_over: false,
            carry_limit_minutes: 120,
            hours_limited: false,
            hours: Vec::new(),
            use_limited: false,
            use_minutes: 30,
            rest_minutes: 30,
            times: Vec::new(),
        }
    }
}

/// Responsibility: Name how cheat time is given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheatMode {
    /// No cheat time.
    #[default]
    Off,
    /// Minutes that come at the times in [`CheatConfig::charges`], used when the user starts
    /// it ("비상 사용 시작").
    Charge,
    /// Fixed times of the day, which start and end by themselves.
    Times,
}

/// Responsibility: Read [`CheatConfig`] as any version wrote it: up to rc.154 the user's
/// cheat time was a budget a day or a week that refilled at a set time, which is one charge.
#[derive(Deserialize)]
#[serde(default)]
struct CheatConfigFile {
    mode: CheatModeInFile,
    charges: Vec<String>,
    carry_over: bool,
    carry_limit_minutes: u32,
    hours_limited: bool,
    hours: Vec<String>,
    use_limited: bool,
    use_minutes: u32,
    rest_minutes: u32,
    times: Vec<String>,
    daily_minutes: u32,
    weekly_minutes: u32,
    refill_time: String,
    refill_weekday: u8,
}

/// Responsibility: Name every way of giving cheat time a file may hold.
#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CheatModeInFile {
    #[default]
    Off,
    Charge,
    Times,
    Daily,
    Weekly,
}

impl Default for CheatConfigFile {
    fn default() -> Self {
        let CheatConfig {
            mode: _,
            charges,
            carry_over,
            carry_limit_minutes,
            hours_limited,
            hours,
            use_limited,
            use_minutes,
            rest_minutes,
            times,
        } = CheatConfig::default();
        Self {
            mode: CheatModeInFile::Off,
            charges,
            carry_over,
            carry_limit_minutes,
            hours_limited,
            hours,
            use_limited,
            use_minutes,
            rest_minutes,
            times,
            daily_minutes: 0,
            weekly_minutes: 0,
            refill_time: String::new(),
            refill_weekday: 0,
        }
    }
}

impl From<CheatConfigFile> for CheatConfig {
    fn from(file: CheatConfigFile) -> Self {
        let refill_time = NaiveTime::parse_from_str(file.refill_time.trim(), "%H:%M")
            .unwrap_or(NaiveTime::MIN)
            .format("%H:%M");
        let (mode, budget) = match file.mode {
            CheatModeInFile::Off => (CheatMode::Off, None),
            CheatModeInFile::Charge => (CheatMode::Charge, None),
            CheatModeInFile::Times => (CheatMode::Times, None),
            CheatModeInFile::Daily => (
                CheatMode::Charge,
                (file.daily_minutes > 0)
                    .then(|| format!("0123456 {refill_time} {}", file.daily_minutes)),
            ),
            CheatModeInFile::Weekly => (
                CheatMode::Charge,
                (file.weekly_minutes > 0).then(|| {
                    format!(
                        "{} {refill_time} {}",
                        file.refill_weekday % 7,
                        file.weekly_minutes
                    )
                }),
            ),
        };
        let mut charges = file.charges;
        charges.extend(budget);
        Self {
            mode,
            charges,
            carry_over: file.carry_over,
            carry_limit_minutes: file.carry_limit_minutes,
            hours_limited: file.hours_limited,
            hours: file.hours,
            use_limited: file.use_limited,
            use_minutes: file.use_minutes,
            rest_minutes: file.rest_minutes,
            times: file.times,
        }
    }
}

/// Responsibility: Hold the cheat minutes left at one moment and the charge rules that counted
/// from then on (planner_state.json).
///
/// What is left now is worked out from it, the charges since and the cheat times since
/// (`planner::cheat_wallet`), so the file changes only when the rules do, and two PCs that
/// share it come to the same number. The rules are kept with it so that new ones count from
/// the moment they apply, not backwards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheatWallet {
    pub since: DateTime<Utc>,
    pub seconds: i64,
    pub rules: ChargeRules,
}

/// Responsibility: Hold how cheat minutes come and gather.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChargeRules {
    /// As [`CheatConfig::charges`].
    pub charges: Vec<String>,
    pub carry_over: bool,
    pub carry_limit_minutes: u32,
}

/// Responsibility: Hold the cheat time running now (planner_state.json).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheatSession {
    pub started: DateTime<Utc>,
    /// It ends by itself then (the budget left, or the end of the time of day).
    pub until: DateTime<Utc>,
    /// The cheat time paused the current task: it goes on when the cheat time ends.
    #[serde(default)]
    pub paused_task: bool,
    /// Started by one of [`CheatConfig::times`].
    #[serde(default)]
    pub by_times: bool,
}

/// Responsibility: Hold one cheat time that ended (for the count of cheat minutes and the timetable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheatSpan {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// Responsibility: Carry what the Focus app shows about cheat time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheatView {
    pub mode: CheatMode,
    pub running: Option<CheatSession>,
    /// The minutes left (`None` unless they come by charges).
    pub minutes_left: Option<i64>,
    /// When the next charge comes and its minutes.
    pub next_charge: Option<(DateTime<Utc>, u32)>,
    /// The most minutes that gather (`None`: they do not).
    pub carry_limit_minutes: Option<u32>,
    /// With hours set ([`CheatConfig::hours`]): inside them now, and when that changes
    /// (`None`: not within a week).
    pub inside_hours: Option<bool>,
    pub hours_change_at: Option<DateTime<Utc>>,
    /// The longest one use, and the rest after it, when limited.
    pub use_minutes: Option<u32>,
    pub rest_minutes: Option<u32>,
    /// Resting after the last use until then.
    pub rest_until: Option<DateTime<Utc>>,
    /// [`CheatConfig::times`].
    pub times: Vec<String>,
}

/// Responsibility: Hold how many "yes" answers a scheduled update needs, and the hours
/// between its questions: one pair for settings updates, one for to-do changes and one for
/// appointment changes the user makes without the AI.
///
/// Kept in planner.json (a protected settings file) so that, like every setting, loosening it
/// is itself a scheduled update confirmed under the numbers in force.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Confirmations {
    /// "Yes" answers a settings update needs.
    pub settings_times: u32,
    /// Hours from scheduling a settings update to its first question, and between questions.
    pub settings_interval_hours: u32,
    /// "Yes" answers a to-do change the AI did not approve needs.
    pub todo_change_times: u32,
    /// Hours between the questions about such a to-do change.
    pub todo_change_interval_hours: u32,
    /// "Yes" answers an appointment change the AI did not approve needs.
    pub appointment_change_times: u32,
    /// Hours between the questions about such an appointment change.
    pub appointment_change_interval_hours: u32,
}

impl Confirmations {
    /// The fewest and most answers; fewer than one would be no confirmation at all.
    pub const TIMES_RANGE: std::ops::RangeInclusive<u32> = 1..=10;
    /// One hour to 60 days.
    pub const HOURS_RANGE: std::ops::RangeInclusive<u32> = 1..=1440;

    pub fn settings_times(&self) -> usize {
        clamp(self.settings_times, Self::TIMES_RANGE) as usize
    }

    pub fn settings_interval_seconds(&self) -> i64 {
        i64::from(clamp(self.settings_interval_hours, Self::HOURS_RANGE)) * 3600
    }

    pub fn todo_change_times(&self) -> usize {
        clamp(self.todo_change_times, Self::TIMES_RANGE) as usize
    }

    pub fn todo_change_interval_seconds(&self) -> i64 {
        i64::from(clamp(self.todo_change_interval_hours, Self::HOURS_RANGE)) * 3600
    }

    pub fn appointment_change_times(&self) -> usize {
        clamp(self.appointment_change_times, Self::TIMES_RANGE) as usize
    }

    pub fn appointment_change_interval_seconds(&self) -> i64 {
        i64::from(clamp(
            self.appointment_change_interval_hours,
            Self::HOURS_RANGE,
        )) * 3600
    }
}

impl Default for Confirmations {
    fn default() -> Self {
        Self {
            settings_times: 3,
            // Two hours (the owner, rc.104: "설정 업데이트 간격을 3번 2시간으로 하자"; two days
            // before).
            settings_interval_hours: 2,
            todo_change_times: 3,
            todo_change_interval_hours: 2,
            // The owner: "약속에도 AI 없이 하기 넣어줘 일단 디폴트는 1시간 1번으로".
            appointment_change_times: 1,
            appointment_change_interval_hours: 1,
        }
    }
}

fn clamp(value: u32, range: std::ops::RangeInclusive<u32>) -> u32 {
    value.clamp(*range.start(), *range.end())
}

/// Responsibility: Name the kinds of to-do change the AI reviews, each with its instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoReviewKind {
    Add,
    Edit,
    Remove,
}

/// Responsibility: Hold the owner's own versions of the planner's AI instructions.
///
/// Like every setting they change only through the Settings tab (or a scheduled update from
/// Claude Desktop) and, once the settings are protected, only after three confirmations.
/// An empty text means the built-in instruction ([`crate::advisor::PICK_PROMPT`] and so on).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlannerInstructions {
    /// Which to-do to work on now, and for how long.
    pub pick: String,
    /// Whether a change request (another task, stop) is approved.
    pub change_review: String,
    /// Whether a report about the current to-do (done, already done, changed) is approved.
    pub completion_review: String,
    /// Before rc.125 one instruction judged adding, editing and removing a to-do. No longer
    /// used (the owner: "예전 할 일 변경 심사 프롬은 이제 쓸 필요 없지 않나?"): kept so older
    /// files still read.
    pub proposal_review: String,
    /// Whether adding a to-do is approved; fills in the new to-do.
    pub todo_add_review: String,
    /// Whether editing a to-do is approved.
    pub todo_edit_review: String,
    /// Whether removing a to-do is approved.
    pub todo_remove_review: String,
    /// Whether an appointment the user adds is accepted.
    pub appointment_review: String,
    /// Whether the current task gets more time ("연장하기").
    pub extension_review: String,
}

impl PlannerInstructions {
    pub fn pick_or_default(&self) -> &str {
        or_default(&self.pick, crate::advisor::PICK_PROMPT)
    }

    pub fn change_review_or_default(&self) -> &str {
        or_default(&self.change_review, crate::advisor::REVIEW_PROMPT)
    }

    /// The owner's completion instruction; while it is empty, the owner's change review
    /// instruction when there is one (before the two were apart it judged the reports too);
    /// else [`crate::advisor::COMPLETION_PROMPT`].
    pub fn completion_review_or_default(&self) -> &str {
        if !self.completion_review.trim().is_empty() {
            &self.completion_review
        } else if !self.change_review.trim().is_empty() {
            &self.change_review
        } else {
            crate::advisor::COMPLETION_PROMPT
        }
    }

    /// The instruction for reviewing `kind` of change: the owner's version for that kind, else
    /// the built-in one for that kind (the older shared version is no longer used).
    pub fn todo_review_or_default(&self, kind: TodoReviewKind) -> &str {
        let (own, built_in) = match kind {
            TodoReviewKind::Add => (&self.todo_add_review, crate::advisor::TODO_ADD_PROMPT),
            TodoReviewKind::Edit => (&self.todo_edit_review, crate::advisor::TODO_EDIT_PROMPT),
            TodoReviewKind::Remove => {
                (&self.todo_remove_review, crate::advisor::TODO_REMOVE_PROMPT)
            }
        };
        or_default(own, built_in)
    }

    pub fn appointment_review_or_default(&self) -> &str {
        or_default(&self.appointment_review, crate::advisor::APPOINTMENT_PROMPT)
    }

    pub fn extension_review_or_default(&self) -> &str {
        or_default(&self.extension_review, crate::advisor::EXTENSION_PROMPT)
    }
}

fn or_default<'a>(own: &'a str, built_in: &'a str) -> &'a str {
    if own.trim().is_empty() {
        built_in
    } else {
        own
    }
}

/// Responsibility: Say who chose the current task: the AI, or an approved change request.
///
/// Why the current task is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentSource {
    /// The AI picked it from the list.
    Planner,
    /// The user asked for it and the AI approved the reason.
    ApprovedChange,
}

/// Responsibility: Say what happened when an assignment's time was up (older versions).
///
/// No longer used: when the time is up the task stays until the user reports whether it is
/// finished ([`ChangeKind::Done`] or [`ChangeKind::NotFinished`]). Kept so older state files
/// and requests still load.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenTimeIsUp {
    /// The AI picks the next task (it may pick the same to-do again).
    #[default]
    Reassign,
    /// The task stays; the Focus app only says the time is up. Set by an approved request.
    NotifyOnly,
}

/// Responsibility: Record the task currently given to the user, until when, and why.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    /// The to-do this belongs to; `None` for an approved free-text task.
    pub todo_id: Option<String>,
    /// What the focus checker judges against: concrete, names the tools needed.
    pub task: String,
    /// The AI's one-line explanation, shown to the user.
    pub why: String,
    pub source: AssignmentSource,
    pub at: DateTime<Utc>,
    /// When the time the AI gave this task is up; `None` for assignments made before
    /// assignments had an end.
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub when_time_is_up: WhenTimeIsUp,
    /// Done away from the computer: every app and website is locked meanwhile, and changing
    /// it needs an urgent reason.
    #[serde(default)]
    pub away_from_computer: bool,
    /// Set for an appointment: it is fixed, ends by itself at `until`, and needs no report.
    #[serde(default)]
    pub appointment_id: Option<String>,
    /// Websites (https URLs) the task clearly needs; the Focus app opens them when the task
    /// starts.
    #[serde(default)]
    pub open: Vec<String>,
    /// The user paused the task ("일시 정지") at this time: its time stands still until they
    /// go on (then `until` moves later by the pause). Older versions also set it when the
    /// user did not touch the computer for a while.
    #[serde(default)]
    pub paused_since: Option<DateTime<Utc>>,
    /// Earlier pauses during this task.
    #[serde(default)]
    pub idle: Vec<IdleSpan>,
    /// The program usage rules ([`UsageRule`] ids) whose condition fits this task, chosen by
    /// the AI when it started (the owner: "할 일을 시작할 때 이 프로그램 사용 규칙이
    /// 해당되는지 판단"); `None` while not chosen yet (the planner asks again).
    #[serde(default)]
    pub usage_rules: Option<Vec<String>>,
    /// The offer it was picked from ("할 일 받기").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<crate::choice::Choice>,
}

impl Assignment {
    /// The name that tells what the user does now from everything else they do: the to-do's
    /// id, else the appointment's (one day of a repeating one has its own), else, for a task
    /// off the list, "free" with the time it was given. What holds "until this task ends" is
    /// kept under it, for to-dos and appointments alike.
    pub fn scope(&self) -> String {
        self.todo_id
            .clone()
            .or_else(|| self.appointment_id.clone())
            .unwrap_or_else(|| format!("free@{}", self.at.timestamp_millis()))
    }

    /// The time the AI gave is up: the user reports whether the to-do is finished before
    /// anything else happens. Never while the time stands still.
    pub fn time_is_up(&self, now: DateTime<Utc>) -> bool {
        self.paused_since.is_none() && self.until.is_some_and(|until| now >= until)
    }

    /// This assignment as a span up to `now`: the stretch away from the computer still going
    /// on ends at `now`.
    pub fn span_until(&self, now: DateTime<Utc>) -> AssignmentSpan {
        let ended = now.max(self.at);
        let mut idle = self.idle.clone();
        if let Some(since) = self.paused_since {
            idle.push(IdleSpan {
                start: since,
                end: ended.max(since),
            });
        }
        AssignmentSpan {
            todo_id: self.todo_id.clone(),
            task: self.task.clone(),
            started: self.at,
            ended,
            away_from_computer: self.away_from_computer,
            appointment: self.appointment_id.is_some(),
            idle,
        }
    }
}

/// Responsibility: Record a stretch of time when the user did not touch the computer during
/// a task done at the computer ("알 수 없음" in the timetable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleSpan {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// The part of `start..end` inside `from..to`.
fn overlap(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> chrono::Duration {
    (end.min(to) - start.max(from)).max(chrono::Duration::zero())
}

/// Responsibility: Name what a change request asks for.
///
/// What the user is asking for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangeKind {
    /// The current to-do is finished.
    Done,
    /// Work on another to-do from the list.
    SwitchTodo { todo_id: String },
    /// Work on something that is not on the list.
    SwitchFree { task: String },
    /// Something else than what is offered ("다른 일 받기"): the user gives the reason, and the
    /// AI that picks weighs it and offers anew. Before rc.166 it dropped the running task,
    /// after a review.
    Repick,
    /// Stop the focus session altogether. No longer sent (rc.166: "다 못 했다" does the same);
    /// kept so older records can be read.
    End,
    /// The time is up and the to-do is not finished: it stays on the list, and the next task
    /// comes when the user asks for one. Needs no AI review.
    NotFinished,
    /// More time for the current task ("연장하기"), also once its time is up. Reviewed with
    /// its own instruction (`instructions.extension_review`).
    Extend { minutes: u32 },
    /// An appointment ran past its planned end and the grace time: keep it going for
    /// `minutes` more. The AI approves only a fitting reason.
    ExtendAppointment {
        appointment_id: String,
        minutes: u32,
    },
    /// An offered to-do had already been done, at another time or place ("이미 처리했어요").
    /// Before rc.166 it was said of the running task.
    AlreadyDone,
    /// An offered to-do itself changed ("일이 변경되었어요": its deadline, scope or content, or
    /// it is no longer needed), as the reason says. Approved, the AI's list changes edit or
    /// remove it, and a new offer is made from the updated list.
    Changed,
    /// Change what happens when the current task's time is up. Asking for `NotifyOnly`
    /// (keep working past the planned end) needs the AI's approval; asking for `Reassign`
    /// is stricter and is approved without asking.
    SetWhenTimeIsUp { action: WhenTimeIsUp },
}

/// Responsibility: Record one change request and the AI's decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeRecord {
    pub at: DateTime<Utc>,
    pub request: ChangeKind,
    /// The to-do [`ChangeKind::SwitchTodo`] names, by its title: later reviews see it, when
    /// it may be off the list.
    #[serde(default)]
    pub target_title: Option<String>,
    /// Assigned task at the time of the request.
    pub from_task: String,
    pub reason: String,
    pub approved: bool,
    /// The AI's answer to the user.
    pub reply: String,
    /// Approved only: the writes to the to-do list the AI made with this request (a follow-up
    /// to-do, a corrected title); the agent applies them to `planner.json`.
    #[serde(default)]
    pub list_writes: Vec<TodoListWrite>,
    /// Approved only: what the AI changed in the list, one line each, for the user.
    #[serde(default)]
    pub list_summary: Vec<String>,
}

/// Responsibility: Say what the user asks to change in the to-do list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoChange {
    /// Put a new to-do on the list. Fields left empty are filled in by the AI.
    Add { todo: ProposalInput },
    /// Change an open to-do. Fields left empty stay as they are.
    Edit {
        todo_id: String,
        todo: ProposalInput,
    },
    /// Take an open to-do off the list. A group must be empty first.
    Remove { todo_id: String },
    /// Put a to-do or group into another group (`parent`; `None`: at the top), just before
    /// the to-do `before` there (`None`: at the end). What the user drags in the to-do tab.
    Move {
        todo_id: String,
        #[serde(default)]
        parent: Option<String>,
        #[serde(default)]
        before: Option<String>,
    },
    /// Set what a to-do or group waits for ([`TodoItem::after`]), as the user draws it in the
    /// to-do tab's graph (one box dropped on another, an arrow taken away). Like a move, it
    /// needs no reason unless the AI refuses.
    SetAfter { todo_id: String, after: Vec<String> },
    /// Split a to-do into to-dos at boundaries set between its steps (the owner: "할 일
    /// 나누기는 하나하나 클릭하지 말고 경계를 단위로 설정할 수 있게 해줘"). Needs no AI review: the
    /// work stays the same, only cut into pieces.
    Split {
        todo_id: String,
        /// The parts in their order, each with its steps as they were (done or not) and the
        /// title of its to-do.
        parts: Vec<SplitPart>,
        /// The first part stays the to-do itself (only its steps shrink) and the other parts
        /// become to-dos just after it; otherwise the to-do becomes a group that holds a new
        /// to-do for each part.
        #[serde(default)]
        keep_first: bool,
        /// Each new to-do waits for the one before it.
        #[serde(default)]
        in_order: bool,
    },
    /// Add an appointment; the AI decides whether to accept it (owner's appointment rules).
    AddAppointment { appointment: AppointmentInput },
    /// Change an appointment on the list (keeps its id). In strict mode the AI decides by the
    /// owner's appointment rules, seeing the appointment it replaces.
    EditAppointment {
        appointment_id: String,
        appointment: AppointmentInput,
    },
    /// Take an appointment off the list. Needs no AI review: it only frees time for to-dos.
    RemoveAppointment { appointment_id: String },
}

/// Responsibility: Carry one part of a to-do split at its step boundaries
/// ([`TodoChange::Split`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitPart {
    /// The title of the part's to-do; may be empty for a part of one step, whose text it
    /// takes (the owner: "경계에 포함되어 있는 일이 하나면 그 단계가 곧 할 일이 되지만, 경계에
    /// 포함되어 있는 일이 여러 개면 유저가 할 일을 구분해야해").
    pub title: String,
    pub steps: Vec<TaskStep>,
}

impl SplitPart {
    /// The title of its to-do: the one given, or the step's text for a part of one step.
    pub fn todo_title(&self) -> String {
        let given = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
        match self.steps.as_slice() {
            [only] if given.is_empty() => {
                only.text.split_whitespace().collect::<Vec<_>>().join(" ")
            }
            _ => given,
        }
    }

    /// Every step of it is done: it becomes no to-do.
    pub fn finished(&self) -> bool {
        self.steps.iter().all(|step| step.done)
    }

    /// The minutes its steps not done yet add up to, when every one of them has minutes.
    pub fn minutes_left(&self) -> Option<u32> {
        self.steps
            .iter()
            .filter(|step| !step.done)
            .map(|step| step.minutes)
            .sum()
    }
}

/// Responsibility: Record one to-do change, the AI's decision, and what the list holds if
/// it is applied.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoChangeRecord {
    pub id: String,
    pub at: DateTime<Utc>,
    pub change: TodoChange,
    pub reason: String,
    /// Who sent it: "to-do tab", "claude desktop", ...
    pub via: String,
    pub approved: bool,
    /// The AI's answer, or why it could not answer.
    pub reply: String,
    /// The AI could not review it (no key, no network); the user may schedule it.
    #[serde(default)]
    pub ai_failed: bool,
    /// Put in force without asking the AI (no strict mode, this review turned off, or a
    /// change that needs none): not among the earlier requests a review sees.
    #[serde(default)]
    pub without_review: bool,
    /// The to-do as it was (edit, remove).
    #[serde(default)]
    pub before: Option<TodoItem>,
    /// The to-do after the change (add, edit), with the fields the AI filled in.
    #[serde(default)]
    pub after: Option<TodoItem>,
    /// Set when the user scheduled a change the AI did not approve: the settings update
    /// that applies it after the confirmations set in the settings.
    #[serde(default)]
    pub scheduled_update: Option<String>,
    /// The appointment added, removed, or as it is after an edit.
    #[serde(default)]
    pub appointment: Option<Appointment>,
    /// The appointment as it was before an edit.
    #[serde(default)]
    pub appointment_before: Option<Appointment>,
    /// The to-dos a split made, one for each part that becomes a new to-do.
    #[serde(default)]
    pub created: Vec<TodoItem>,
    /// The titles of the appointments scheduled without the AI, not on the list yet, whose
    /// time this appointment takes. Only told with the answer, not kept in the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlaps_scheduled: Vec<String>,
}

/// Responsibility: Say why an appointment the user scheduled without the AI cannot be put in
/// force when its last question is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppointmentHindrance {
    /// Its time is over.
    Over,
    /// The appointment it edits is no longer on the list.
    Gone,
    /// It overlaps this appointment, put on the list meanwhile.
    Overlaps(String),
}

impl TodoChange {
    /// Does this add, edit or remove an appointment?
    pub fn is_about_an_appointment(&self) -> bool {
        matches!(
            self,
            TodoChange::AddAppointment { .. }
                | TodoChange::EditAppointment { .. }
                | TodoChange::RemoveAppointment { .. }
        )
    }
}

impl TodoChangeRecord {
    /// Did this go to the AI? Moves, the order and splits never do (records of older versions
    /// do not say so themselves).
    pub fn went_to_the_ai(&self) -> bool {
        !self.without_review
            && !matches!(
                self.change,
                TodoChange::Move { .. } | TodoChange::SetAfter { .. } | TodoChange::Split { .. }
            )
    }
}

/// Responsibility: Name one write to the to-do list that applies a [`TodoChangeRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TodoListWrite {
    /// Put this to-do in `planner.json` (replacing the one with its id).
    Put(TodoItem),
    /// Set only these fields of the to-do with this id in `planner.json`, so edits made
    /// meanwhile to its other fields stay. When the to-do is not in the file, add `base` with
    /// the fields set (a to-do an older version kept outside the file), or do nothing.
    Merge {
        todo_id: String,
        changed_fields: serde_json::Map<String, serde_json::Value>,
        base: Option<TodoItem>,
    },
    /// Remove the to-do with this id from `planner.json`.
    Remove(String),
    /// Hide a to-do an older version kept outside `planner.json` (a proposed one).
    Dismiss(String),
    /// Put this appointment in `planner.json` (replacing the one with its id).
    PutAppointment(Appointment),
    /// Remove the appointment with this id from `planner.json`.
    RemoveAppointment(String),
}

/// Responsibility: Carry a to-do the user proposes, as it arrives over the agent API.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalInput {
    pub title: String,
    pub notes: String,
    /// [`TodoItem::constraints`]; empty: the AI writes them (adding, or editing the title or
    /// notes) or they stay as they are.
    pub constraints: String,
    pub deadline: Option<NaiveDate>,
    /// With [`Self::deadline`]: the time of day it is due by; `None` with a deadline clears
    /// the time.
    pub deadline_time: Option<NaiveTime>,
    /// 1 (low) ..= 5 (urgent); 3 when missing.
    pub priority: Option<u8>,
    pub estimate_minutes: Option<u32>,
    /// A routine that stays on the list when finished.
    pub repeat: Option<bool>,
    /// Done away from the computer; left out, the AI fills it in.
    pub away_from_computer: Option<bool>,
    /// Adding: a group ([`TodoItem::group`]) rather than a to-do. Ignored when editing.
    pub group: bool,
    /// Adding: the group to put it in (`None`: at the top). Editing: the group to move it
    /// into, `""` for the top, `None` to leave it where it is.
    pub parent: Option<String>,
    /// [`TodoItem::after`]; `None` leaves it as it is when editing.
    pub after: Option<Vec<String>>,
}

/// Responsibility: Record one proposed to-do and the AI's decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalRecord {
    pub at: DateTime<Utc>,
    pub item: TodoItem,
    /// Who sent it: "focus app", "claude desktop", ...
    pub via: String,
    pub approved: bool,
    /// The AI's answer to the user.
    pub reply: String,
}

/// Responsibility: Record how long one assignment ran, for the time spent per to-do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssignmentSpan {
    pub todo_id: Option<String>,
    pub task: String,
    pub started: DateTime<Utc>,
    pub ended: DateTime<Utc>,
    /// Done away from the computer (spans logged before this field: `false`).
    #[serde(default)]
    pub away_from_computer: bool,
    #[serde(default)]
    pub appointment: bool,
    /// Stretches when the user did not touch the computer (they do not count as time spent).
    #[serde(default)]
    pub idle: Vec<IdleSpan>,
}

impl AssignmentSpan {
    /// Minutes of this span inside `from..to` that count as time spent on the task: the
    /// stretches away from the computer do not.
    pub fn minutes_within(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> i64 {
        let whole = overlap(self.started, self.ended, from, to);
        let idle = self
            .idle
            .iter()
            .map(|idle| {
                overlap(
                    idle.start,
                    idle.end,
                    from.max(self.started),
                    to.min(self.ended),
                )
            })
            .fold(chrono::Duration::zero(), |sum, part| sum + part);
        (whole - idle).num_minutes().max(0)
    }

    /// Minutes that count as time spent, the whole span.
    pub fn minutes(&self) -> i64 {
        self.minutes_within(self.started, self.ended)
    }
}

/// Responsibility: Name what one stretch of the timetable was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimetableKind {
    /// A task done at the computer.
    Task,
    /// A task done away from the computer.
    AwayFromComputer,
    Appointment,
    /// A task done at the computer, but the user did not touch the computer: what they did
    /// is not known.
    Unknown,
    /// Cheat time ([`CheatConfig`]).
    Cheat,
}

/// Responsibility: Hold one stretch of the timetable (the Statistics tab).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimetableEntry {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub kind: TimetableKind,
    /// The task (for "알 수 없음": the task it interrupted).
    pub task: String,
    pub todo_id: Option<String>,
}

/// Responsibility: Hold where the user put one box (a to-do or a group) in the graph view:
/// its top-left corner, in the graph's own units (one unit is one point at 100%).
///
/// An object rather than a pair of numbers, because sync merges objects field by field but
/// joins the items of plain lists: two PCs moving the same box would make a pair of four.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct GraphPlace {
    pub left: f32,
    pub top: f32,
}

/// Responsibility: Hold the user's own working notes and steps for one to-do.
///
/// They change nothing the rules depend on, so they are saved at once; the AI sees them
/// when it reviews "I finished it".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskNotes {
    pub text: String,
    pub steps: Vec<TaskStep>,
}

/// Responsibility: Hold one step of a to-do, whether it is done and how long it should take.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskStep {
    pub text: String,
    #[serde(default)]
    pub done: bool,
    /// The user's estimate for this step. When every step left has one, their sum is how
    /// long the to-do still needs ([`crate::time::todo_time`]).
    #[serde(default)]
    pub minutes: Option<u32>,
}

/// Responsibility: Record that a to-do was finished, with its estimate and the time it took.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DoneRecord {
    pub todo_id: String,
    pub title: String,
    pub at: DateTime<Utc>,
    /// Its estimate when it was finished, and its first estimate (records from before this
    /// was kept: `None`).
    #[serde(default)]
    pub estimate_minutes: Option<u32>,
    #[serde(default)]
    pub first_estimate_minutes: Option<u32>,
    /// The minutes spent on it (for a routine, on this round).
    #[serde(default)]
    pub spent_minutes: Option<i64>,
    /// The group it was in.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub routine: bool,
}

/// Responsibility: Record why a to-do took longer than its estimate, as the user said when
/// they reported it unfinished (the owner: "왜 내가 예상된 시간을 넘어갔을까? 그 이유는 1) 내가
/// 시간을 예상할 수 있을 정도로 단계를 세분화해놓지 않았거나 2) 내가 시간을 예상할 수 있을 정도로
/// 이 일에 대해 잘 모른다").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EstimateMiss {
    pub at: DateTime<Utc>,
    pub todo_id: String,
    pub title: String,
    pub estimate_minutes: u32,
    pub spent_minutes: i64,
    pub cause: MissCause,
}

/// Responsibility: Name why a to-do went over its estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissCause {
    /// Its steps were not split finely enough to estimate.
    NotSplit,
    /// The user did not know the work well enough.
    NotKnown,
    /// Anything else (interruptions, the work grew).
    Other,
}

impl MissCause {
    pub fn korean(self) -> &'static str {
        match self {
            MissCause::NotSplit => "단계를 충분히 나누지 않았다",
            MissCause::NotKnown => "이 일에 대해 잘 몰랐다",
            MissCause::Other => "그 밖의 이유",
        }
    }
}

/// Responsibility: Hold the planner's runtime record (planner_state.json): assignment, finished
/// to-dos, request log.
///
/// Runtime state (`planner_state.json`), written by the agent only. Files from versions with
/// "사용 중지" (up to rc.95) may hold `stopped_at` and `stop_paused_task`; they are ignored, so a
/// task such a stop held stays paused until the user goes on with it ("다시 시작").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlannerState {
    pub assignment: Option<Assignment>,
    /// The to-dos offered by "할 일 받기", until the user picks one.
    #[serde(default)]
    pub choice: Option<crate::choice::Choice>,
    pub done: Vec<DoneRecord>,
    /// Newest last, capped.
    pub requests: VecDeque<ChangeRecord>,
    /// Proposed to-dos the AI approved; they join the admin's list (see
    /// `TaskPlanner::open_todos`).
    pub proposed: Vec<TodoItem>,
    /// Every proposal and the AI's decision, newest last, capped (older versions).
    pub proposals: VecDeque<ProposalRecord>,
    /// Every to-do change and the AI's decision, newest last, capped.
    #[serde(default)]
    pub todo_changes: VecDeque<TodoChangeRecord>,
    /// Finished assignments, newest last, capped: the time spent per to-do.
    #[serde(default)]
    pub assignment_log: VecDeque<AssignmentSpan>,
    /// The user's notes and steps per to-do id.
    #[serde(default)]
    pub task_notes: BTreeMap<String, TaskNotes>,
    /// Where the user put each to-do's box in the graph view, by to-do id. Synced like the
    /// notes: two PCs' boxes merge one by one.
    #[serde(default)]
    pub graph_positions: BTreeMap<String, GraphPlace>,
    /// Appointments the user ended early ("done"): they do not start again.
    #[serde(default)]
    pub ended_appointments: BTreeSet<String>,
    /// Approved extensions of appointments: the new end, by appointment id.
    #[serde(default)]
    pub appointment_extensions: BTreeMap<String, DateTime<Utc>>,
    /// What the user wrote about their situation when they last asked for a task (where they
    /// are, what they have with them, how they feel), in their words; every pick reads it
    /// until they write another.
    #[serde(default)]
    pub situation: String,
    /// What the user waits for from others (a reply, a delivery); never picked as a task.
    #[serde(default)]
    pub waiting: Vec<WaitingItem>,
    /// Why to-dos went over their estimates, oldest first, capped.
    #[serde(default)]
    pub estimate_misses: VecDeque<EstimateMiss>,
    /// The cheat time running now.
    #[serde(default)]
    pub cheat: Option<CheatSession>,
    /// Cheat times that ended, oldest first (the last few weeks).
    #[serde(default)]
    pub cheat_log: VecDeque<CheatSpan>,
    /// The cheat minutes the user has ([`CheatWallet`]); `None`: none came yet.
    #[serde(default)]
    pub cheat_wallet: Option<CheatWallet>,
    /// The user ended a cheat time of the day early: the times of day do not start it again
    /// before this.
    #[serde(default)]
    pub cheat_declined_until: Option<DateTime<Utc>>,
    /// Outside the strict hours now ([`StrictHours`]): since when, and whether that paused the
    /// task (it goes on when the strict hours start again).
    #[serde(default)]
    pub off_strict_hours: Option<OffStrictHours>,
    /// The reflection box: what the user wants the rules to do otherwise, oldest first.
    #[serde(default)]
    pub reflections: Vec<crate::reflection::ReflectionItem>,
    /// The AI's last proposals for the box, until applied or asked again.
    #[serde(default)]
    pub reflection_proposals: Option<crate::reflection::ReflectionProposals>,
    /// When the user last finished a reflection (or put the reminder off).
    #[serde(default)]
    pub reflection_done_at: Option<DateTime<Utc>>,
    /// What the last applied reflection did, one line per proposal, for the screen.
    #[serde(default)]
    pub reflection_result: Vec<String>,
    /// The rules the AI pointed at that the user will not write.
    #[serde(default)]
    pub reflection_refusals: Vec<crate::reflection::RefusedProposal>,
}

/// Responsibility: Hold a stretch outside the strict hours that runs now (planner_state.json).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffStrictHours {
    pub since: DateTime<Utc>,
    pub paused_task: bool,
}

/// Responsibility: Show the strict hours in the Focus app: what is set, whether they hold
/// now and when that changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrictHoursView {
    pub limited: bool,
    pub times: Vec<String>,
    /// Strict now (always, when not limited).
    pub strict_now: bool,
    /// When strict starts or ends next, within a week.
    pub next_change: Option<DateTime<Utc>>,
}

/// Responsibility: Hold one thing the user waits for from others, until it arrives or the
/// day to check on it comes (then it becomes a to-do).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitingItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub check_on: NaiveDate,
    pub since: DateTime<Utc>,
}

impl PlannerState {
    pub fn is_done(&self, todo_id: &str) -> bool {
        self.done
            .iter()
            .any(|done_record| done_record.todo_id == todo_id)
    }
}

/// Responsibility: Carry what the Focus app shows about the planner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannerStatus {
    /// Planner is enabled and has open to-dos: free-text tasks are refused.
    pub active: bool,
    /// [`PlannerState::situation`].
    #[serde(default)]
    pub situation: String,
    pub assignment: Option<Assignment>,
    /// The offer to pick from now; `None` while a task runs.
    #[serde(default)]
    pub choice: Option<crate::choice::Choice>,
    /// Until when "다시 고르기" works for the running task.
    #[serde(default)]
    pub choose_again_until: Option<DateTime<Utc>>,
    pub open_todos: Vec<TodoItem>,
    /// The open to-dos that start without the AI ([`PlannerConfig::always_allowed`]).
    #[serde(default)]
    pub always_allowed: BTreeSet<String>,
    /// The ones a scheduled update would add to them (filled in by the agent, which knows the
    /// scheduled updates).
    #[serde(default)]
    pub always_allowed_scheduled: BTreeSet<String>,
    /// Newest first.
    pub recent_requests: Vec<ChangeRecord>,
    /// Newest first.
    #[serde(default)]
    pub recent_proposals: Vec<ProposalRecord>,
    /// Newest first.
    #[serde(default)]
    pub recent_todo_changes: Vec<TodoChangeRecord>,
    /// Finished to-dos of the last seven days, newest first.
    #[serde(default)]
    pub recent_done: Vec<DoneRecord>,
    /// Minutes spent today (local day) per to-do id, the current assignment included.
    #[serde(default)]
    pub minutes_today: BTreeMap<String, i64>,
    /// Minutes spent in total per to-do id (finished to-dos of the last week included).
    #[serde(default)]
    pub minutes_total: BTreeMap<String, i64>,
    /// The user's notes and steps of the open to-dos.
    #[serde(default)]
    pub task_notes: BTreeMap<String, TaskNotes>,
    /// Where the user put the open to-dos' boxes in the graph view; a box without one is
    /// placed by the Focus app.
    #[serde(default)]
    pub graph_positions: BTreeMap<String, GraphPlace>,
    /// The current assignment's time is up: the user reports whether it is finished.
    #[serde(default)]
    pub report_due: bool,
    /// Minutes spent per open to-do: in total, or since it was last finished for a routine.
    #[serde(default)]
    pub minutes_this_round: BTreeMap<String, i64>,
    /// Minutes spent in the last seven days per to-do id: the pace for the deadline risk
    /// ([`crate::time::deadline_risk`]).
    #[serde(default)]
    pub minutes_last_week: BTreeMap<String, i64>,
    /// How finished to-dos held to their first estimates, all together and per group
    /// ([`crate::time::estimate_accuracy`]).
    #[serde(default)]
    pub estimate_accuracy: Option<crate::time::EstimateAccuracy>,
    #[serde(default)]
    pub group_accuracy: BTreeMap<String, crate::time::EstimateAccuracy>,
    /// Appointments that have not ended, soonest first.
    #[serde(default)]
    pub appointments: Vec<Appointment>,
    /// Which kinds of to-do change the AI reviews in strict mode ([`TodoReviews`]).
    pub todo_reviews: TodoReviews,
    /// The owner's program usage rules, to name the ones a to-do has.
    #[serde(default)]
    pub usage_rules: Vec<UsageRule>,
    /// Every appointment on the list once, for the to-do tab's list ([`ListedAppointment`]).
    #[serde(default)]
    pub appointment_list: Vec<ListedAppointment>,
    /// An appointment that just ended (within the last half hour) and may be extended.
    #[serde(default)]
    pub extension_offer: Option<ExtensionOffer>,
    /// What the user waits for from others.
    #[serde(default)]
    pub waiting: Vec<WaitingItem>,
    /// Cheat time: how it is given, what is left, and whether it runs.
    #[serde(default)]
    pub cheat: CheatView,
    /// The strict hours.
    #[serde(default)]
    pub strict_hours: StrictHoursView,
    /// The reflection box, the AI's last proposals and what the last applied ones did.
    #[serde(default)]
    pub reflections: Vec<crate::reflection::ReflectionItem>,
    #[serde(default)]
    pub reflection_proposals: Option<crate::reflection::ReflectionProposals>,
    #[serde(default)]
    pub reflection_result: Vec<String>,
    /// The rules the AI pointed at that the user will not write.
    #[serde(default)]
    pub reflection_refusals: Vec<crate::reflection::RefusedProposal>,
    #[serde(default)]
    pub reflection_reminder: crate::reflection::ReflectionReminder,
    /// The reminder came and the box has something: since when (`None`: nothing to remind).
    #[serde(default)]
    pub reflection_due: Option<DateTime<Utc>>,
    /// When the reminder comes next.
    #[serde(default)]
    pub reflection_next: Option<DateTime<Utc>>,
}
