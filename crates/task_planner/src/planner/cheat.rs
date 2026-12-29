//! Responsibility: Run cheat time: start and end it, keep it to the minutes the owner's charges
//! give (`cheat_wallet`), the hours and the length of one use they set, or to times of day, and
//! show what is left (the owner: "엄격모드에서 치팅시간을 설정할 수 있도록 해줄래?").
//!
//! During cheat time the current task is paused, the focus check and the blocks the AI made
//! rest ([`crate::FocusLink::rest`]), and the screen is not covered even in strict mode
//! (`machine::lockdown`). It needs no AI:
//! the settings are the limit, and they change only in the settings.
//!
//! An appointment neither ends cheat time nor keeps it from starting (the owner: "약속 중 급하게
//! 써야하는 상황이 있을 수도 있으므로 비상사용을 막지 말도록 해."). It is not paused either: it goes
//! on to its fixed end while the check rests.

use super::cheat_wallet::{current_wallet, minutes_left, next_charge, runs_out_at};
use super::{PlannerError, TaskPlanner};
use crate::model::{
    CheatConfig, CheatMode, CheatSession, CheatSpan, CheatView, PlannerState, StrictHours,
    TimetableEntry, TimetableKind,
};
use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use tracing::info;

/// How long ended cheat times are kept (enough for the count of cheat minutes and the timetable).
const CHEAT_LOG_DAYS: i64 = 35;

impl TaskPlanner {
    /// The user starts cheat time ("비상 사용 시작"): only when it is given by charges, for what
    /// is left, and no longer than the hours it may be used in and the longest use allow. A
    /// cheat time already running is returned as it is.
    pub fn start_cheat(&self, now: DateTime<Utc>) -> Result<CheatSession, PlannerError> {
        let _busy = self.busy.lock();
        if let Some(running) = self.state.get().cheat {
            return Ok(running);
        }
        let config = self.config.get().cheat;
        match config.mode {
            CheatMode::Off => return Err(PlannerError::CheatOff),
            CheatMode::Times => return Err(PlannerError::CheatByTimes),
            CheatMode::Charge => {}
        }
        self.settle_wallet(&config, now)?;
        let state = self.state.get();
        let minutes = minutes_left(&config, &state, now).unwrap_or_default();
        if minutes < 1 {
            return Err(PlannerError::NoCheatLeft);
        }
        // Outside the strict hours everything rests already: the minutes are not spent on it.
        if self.off_strict_hours(now) {
            return Err(PlannerError::CheatOffStrictHours);
        }
        let hours = hours_of(&config);
        let hours_change_at = hours.next_change(now);
        if !hours.holds_at(now) {
            return Err(PlannerError::CheatOffHours(
                hours_change_at.map_or_else(String::new, |opens| {
                    format!(". {}부터 쓸 수 있습니다", moment_text(opens))
                }),
            ));
        }
        if let Some(rest_until) = rest_until(&config, &state, now) {
            return Err(PlannerError::CheatResting(moment_text(rest_until)));
        }
        let mut until = now + Duration::minutes(minutes);
        if let Some(closes) = hours_change_at {
            until = until.min(closes);
        }
        if config.use_limited {
            until = until.min(now + Duration::minutes(i64::from(config.use_minutes.max(1))));
        }
        self.begin_cheat(now, until, false)
    }

    /// Keep the wallet in the file up to the rules in force ([`current_wallet`]).
    fn settle_wallet(&self, config: &CheatConfig, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let state = self.state.get();
        let wallet = current_wallet(config, &state, now);
        if wallet != state.cheat_wallet {
            self.state
                .update(|planner_state| planner_state.cheat_wallet = wallet)?;
        }
        Ok(())
    }

    /// The user ends cheat time early ("비상 사용 끝내기"). A time of day ended early does not start
    /// again before its end.
    pub fn end_cheat(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let _busy = self.busy.lock();
        self.finish_cheat(now, true)
    }

    /// Cheat time runs now.
    pub fn cheating(&self) -> bool {
        self.state.get().cheat.is_some()
    }

    /// Start cheat time until `until`: the running task (not an appointment, nor one whose
    /// time is up) is paused, and the focus check rests.
    pub(super) fn begin_cheat(
        &self,
        now: DateTime<Utc>,
        until: DateTime<Utc>,
        by_times: bool,
    ) -> Result<CheatSession, PlannerError> {
        let pause = self
            .state
            .get()
            .assignment
            .as_ref()
            .is_some_and(|assignment| {
                assignment.appointment_id.is_none()
                    && assignment.paused_since.is_none()
                    && !assignment.time_is_up(now)
            });
        let session = CheatSession {
            started: now,
            until,
            paused_task: pause,
            by_times,
        };
        self.state.update(|planner_state| {
            if pause {
                if let Some(assignment) = planner_state.assignment.as_mut() {
                    assignment.paused_since = Some(now);
                }
            }
            planner_state.cheat = Some(session.clone());
        })?;
        info!("cheat time started, until {until}");
        self.focus.rest(true).map_err(super::focus_error)?;
        if let Some(assignment) = self.state.get().assignment {
            // Paused: the focus check stops watching it.
            self.start_focus(&assignment)?;
        }
        Ok(session)
    }

    /// End the cheat time that runs (at `now`, or at its planned end if that came first): it
    /// is logged, the focus check works again, and the task it paused goes on.
    pub(super) fn finish_cheat(
        &self,
        now: DateTime<Utc>,
        by_user: bool,
    ) -> Result<(), PlannerError> {
        let Some(session) = self.state.get().cheat else {
            return Ok(());
        };
        let end = now.min(session.until).max(session.started);
        self.state.update(|planner_state| {
            planner_state.cheat = None;
            planner_state.cheat_log.push_back(CheatSpan {
                start: session.started,
                end,
            });
            while planner_state
                .cheat_log
                .front()
                .is_some_and(|span| now - span.end > Duration::days(CHEAT_LOG_DAYS))
            {
                planner_state.cheat_log.pop_front();
            }
            if by_user && session.by_times {
                planner_state.cheat_declined_until = Some(session.until);
            }
        })?;
        info!("cheat time ended");
        // Outside the strict hours the check goes on resting, and the task cheat time paused
        // waits for them (the strict hours' stretch takes it over).
        let off_hours = self.off_strict_hours(now);
        self.focus.rest(off_hours).map_err(super::focus_error)?;
        let paused_by_it = session.paused_task
            && self
                .state
                .get()
                .assignment
                .is_some_and(|assignment| assignment.paused_since.is_some());
        if paused_by_it && off_hours {
            self.state.update(|planner_state| {
                if let Some(off) = planner_state.off_strict_hours.as_mut() {
                    off.paused_task = true;
                }
            })?;
        } else if paused_by_it {
            self.go_on(end)?;
        }
        Ok(())
    }

    /// The planner loop's part: end cheat time when it is over (or turned off), start the
    /// cheat time of a time of day, and keep the focus check resting exactly while cheat time
    /// runs (after a restart too).
    pub(super) fn keep_cheat(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let config = self.config.get().cheat;
        self.settle_wallet(&config, now)?;
        self.shorten_cheat(&config, now)?;
        let state = self.state.get();
        match &state.cheat {
            Some(session) => {
                let over = now >= session.until
                    || config.mode == CheatMode::Off
                    || (session.by_times && config.mode != CheatMode::Times);
                if over {
                    self.finish_cheat(now, false)?;
                }
            }
            None if config.mode == CheatMode::Times
                && !self.off_strict_hours(now)
                && state
                    .cheat_declined_until
                    .is_none_or(|declined| now >= declined) =>
            {
                if let Some(end) = time_of_day_end(&config.times, now) {
                    self.begin_cheat(now, end, true)?;
                }
            }
            None => {}
        }
        let resting = self.state.get().cheat.is_some() || self.off_strict_hours(now);
        if self.focus.resting() != resting {
            self.focus.rest(resting).map_err(super::focus_error)?;
        }
        Ok(())
    }

    /// Bring the end of the running cheat time forward when less is left than it was started
    /// with: another device used the same minutes and the sync brought that in only now. It is
    /// never made longer, and what was used beyond the minutes is not taken from the next charge
    /// (the owner: "디지털 웰빙은 지난 행동에 대한 처벌이 목적이 아니야").
    fn shorten_cheat(&self, config: &CheatConfig, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let state = self.state.get();
        let Some(session) = state.cheat.as_ref().filter(|session| !session.by_times) else {
            return Ok(());
        };
        let Some(runs_out) = runs_out_at(config, &state, session.started, now)
            .filter(|runs_out| *runs_out < session.until)
        else {
            return Ok(());
        };
        info!("cheat time now ends at {runs_out}: its minutes were used elsewhere too");
        self.state.update(|planner_state| {
            if let Some(session) = planner_state.cheat.as_mut() {
                session.until = runs_out;
            }
        })?;
        Ok(())
    }

    /// What the Focus app shows about cheat time.
    pub(super) fn cheat_view(&self, state: &PlannerState, now: DateTime<Utc>) -> CheatView {
        let config = self.config.get().cheat;
        let charged = config.mode == CheatMode::Charge;
        let hours = hours_of(&config);
        let with_hours = charged && config.hours_limited;
        let limited = charged && config.use_limited;
        CheatView {
            mode: config.mode,
            running: state.cheat.clone(),
            minutes_left: minutes_left(&config, state, now),
            next_charge: next_charge(&config, now),
            carry_limit_minutes: (charged && config.carry_over)
                .then(|| super::cheat_wallet::capacity_minutes(&config)),
            inside_hours: with_hours.then(|| hours.holds_at(now)),
            hours_change_at: with_hours.then(|| hours.next_change(now)).flatten(),
            use_minutes: limited.then_some(config.use_minutes.max(1)),
            rest_minutes: limited.then_some(config.rest_minutes),
            rest_until: rest_until(&config, state, now),
            times: config.times,
        }
    }
}

/// The hours cheat time may be used in, as the strict hours are kept.
fn hours_of(config: &CheatConfig) -> StrictHours {
    StrictHours {
        limited: config.hours_limited,
        times: config.hours.clone(),
    }
}

/// The end of the rest after the last use, while it lasts. Every use is followed by it, also
/// one ended early, or ending one a minute early would get around the longest use.
fn rest_until(
    config: &CheatConfig,
    state: &PlannerState,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if config.mode != CheatMode::Charge || !config.use_limited || state.cheat.is_some() {
        return None;
    }
    let last_end = state.cheat_log.iter().map(|span| span.end).max()?;
    let rested = last_end + Duration::minutes(i64::from(config.rest_minutes));
    (rested > now).then_some(rested)
}

/// "12-26 18:00" in local time.
fn moment_text(moment: DateTime<Utc>) -> String {
    moment
        .with_timezone(&Local)
        .format("%m-%d %H:%M")
        .to_string()
}

/// A time of day "HH:MM-HH:MM" (the end later the same day); `None` when malformed.
pub fn parse_time_of_day(text: &str) -> Option<(NaiveTime, NaiveTime)> {
    let (start, end) = text.trim().split_once('-')?;
    let start = NaiveTime::parse_from_str(start.trim(), "%H:%M").ok()?;
    let end = NaiveTime::parse_from_str(end.trim(), "%H:%M").ok()?;
    (end > start).then_some((start, end))
}

/// The end of the time of day `now` falls in (local time), if any.
fn time_of_day_end(times: &[String], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let local_now = now.with_timezone(&Local);
    let clock = local_now.time();
    times
        .iter()
        .filter_map(|text| parse_time_of_day(text))
        .filter(|(start, end)| *start <= clock && clock < *end)
        .map(|(_, end)| end)
        .max()
        .and_then(|end| {
            Local
                .from_local_datetime(&local_now.date_naive().and_time(end))
                .earliest()
                .map(|moment| moment.with_timezone(&Utc))
        })
}

/// Cheat time takes its stretches out of `entries` and shows as its own kind (a task it
/// paused would show as "unknown" there).
pub(super) fn with_cheat_times(
    mut entries: Vec<TimetableEntry>,
    state: &PlannerState,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Vec<TimetableEntry> {
    let spans = state
        .cheat_log
        .iter()
        .cloned()
        .chain(state.cheat.as_ref().map(|running| CheatSpan {
            start: running.started,
            end: now.min(running.until),
        }));
    for span in spans {
        let start = span.start.max(from);
        let end = span.end.min(to);
        if end <= start {
            continue;
        }
        let mut carved = Vec::new();
        for entry in entries {
            if entry.end <= start || entry.start >= end {
                carved.push(entry);
                continue;
            }
            if entry.start < start {
                carved.push(TimetableEntry {
                    end: start,
                    ..entry.clone()
                });
            }
            if entry.end > end {
                carved.push(TimetableEntry {
                    start: end,
                    ..entry.clone()
                });
            }
        }
        carved.push(TimetableEntry {
            start,
            end,
            kind: TimetableKind::Cheat,
            task: "비상 사용".into(),
            todo_id: None,
        });
        entries = carved;
    }
    entries.sort_by_key(|entry| entry.start);
    entries
}
