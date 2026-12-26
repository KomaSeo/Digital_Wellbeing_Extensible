//! Responsibility: Keep the strict hours (the owner: "엄격 모드 적용 옵션으로 시간표를 둘 수
//! 있나? 이 시간부터 이 시간까지는 엄격하게 행동"): say whether they hold now and when that
//! changes, and outside them rest the window check and the AI's blocks and pause the task, as
//! cheat time does, until they start again. The settings stay protected all day; the hours
//! change only in the settings, so leaving them is no way around strict mode.

use super::{PlannerError, TaskPlanner};
use crate::model::{OffStrictHours, StrictHours, StrictHoursView};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use tracing::info;

/// How far ahead the Focus app is told when the strict hours start or end.
const NEXT_CHANGE_DAYS: i64 = 8;

/// One entry of [`StrictHours::times`]: the weekdays it starts on (0 = Monday), its start, and
/// its end (the next day's when not later than the start: "00:00-00:00" is the whole day).
/// `None` when malformed.
pub fn parse_strict_span(text: &str) -> Option<(Vec<u8>, NaiveTime, NaiveTime)> {
    let (weekdays, clock) = text.trim().split_once(' ')?;
    let mut days: Vec<u8> = weekdays
        .chars()
        .map(|digit| {
            digit
                .to_digit(10)
                .filter(|day| *day < 7)
                .map(|day| day as u8)
        })
        .collect::<Option<Vec<u8>>>()?;
    days.sort_unstable();
    days.dedup();
    let (start, end) = clock.trim().split_once('-')?;
    let start = NaiveTime::parse_from_str(start.trim(), "%H:%M").ok()?;
    let end = NaiveTime::parse_from_str(end.trim(), "%H:%M").ok()?;
    (!days.is_empty()).then_some((days, start, end))
}

/// `day` at `time` in local time, as UTC (the earlier one in a fold; a time skipped by a
/// clock change is taken an hour later).
pub(super) fn local_moment(day: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
    let naive = day.and_time(time);
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            Local
                .from_local_datetime(&(naive + Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| naive.and_utc(), |moment| moment.with_timezone(&Utc))
}

/// The stretches of `times` that touch `from`..`to`, merged and in order.
pub(super) fn strict_stretches(
    times: &[String],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let spans: Vec<(Vec<u8>, NaiveTime, NaiveTime)> = times
        .iter()
        .filter_map(|text| parse_strict_span(text))
        .collect();
    let mut stretches = Vec::new();
    // A day earlier: a stretch over midnight may reach into `from`.
    let first_day = from.with_timezone(&Local).date_naive() - Duration::days(1);
    let last_day = to.with_timezone(&Local).date_naive();
    for day in first_day.iter_days().take_while(|day| *day <= last_day) {
        let weekday = day.weekday().num_days_from_monday() as u8;
        for (days, start, end) in &spans {
            if !days.contains(&weekday) {
                continue;
            }
            let begins = local_moment(day, *start);
            let ends = if end > start {
                local_moment(day, *end)
            } else {
                local_moment(day + Duration::days(1), *end)
            };
            if ends > from && begins < to {
                stretches.push((begins, ends));
            }
        }
    }
    stretches.sort();
    let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for (begins, ends) in stretches {
        match merged.last_mut() {
            Some(last) if begins <= last.1 => last.1 = last.1.max(ends),
            _ => merged.push((begins, ends)),
        }
    }
    merged
}

impl StrictHours {
    /// Strict mode keeps the user to their task at `now`: always when not limited.
    pub fn holds_at(&self, now: DateTime<Utc>) -> bool {
        !self.limited
            || strict_stretches(
                &self.times,
                now - Duration::days(2),
                now + Duration::days(1),
            )
            .iter()
            .any(|(begins, ends)| *begins <= now && now < *ends)
    }

    /// When the strict hours next start or end after `now`, within [`NEXT_CHANGE_DAYS`].
    pub fn next_change(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !self.limited {
            return None;
        }
        let horizon = now + Duration::days(NEXT_CHANGE_DAYS);
        strict_stretches(&self.times, now - Duration::days(2), horizon)
            .into_iter()
            .find_map(|(begins, ends)| {
                if begins > now {
                    Some(begins)
                } else if ends > now {
                    Some(ends)
                } else {
                    None
                }
            })
            .filter(|change| *change <= horizon)
    }
}

impl TaskPlanner {
    /// Outside the strict hours at `now`.
    pub fn off_strict_hours(&self, now: DateTime<Utc>) -> bool {
        !self.config.get().strict_hours.holds_at(now)
    }

    /// The window check and the AI's blocks rest now: cheat time runs, or it is outside the
    /// strict hours.
    pub fn resting(&self, now: DateTime<Utc>) -> bool {
        self.cheating() || self.off_strict_hours(now)
    }

    /// The planner loop's part: when the strict hours end, pause the task (as cheat time
    /// does); when they start again, it goes on. Run before [`Self::keep_cheat`], which keeps
    /// the window check resting while either holds.
    pub(super) fn keep_strict_hours(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let off = self.off_strict_hours(now);
        let state = self.state.get();
        match (&state.off_strict_hours, off) {
            (None, true) => {
                // Not an appointment (it runs as set), nor a task already paused (by the user
                // or by cheat time, which goes on with it), nor one whose time is up.
                let pause = state.cheat.is_none()
                    && state.assignment.as_ref().is_some_and(|assignment| {
                        assignment.appointment_id.is_none()
                            && assignment.paused_since.is_none()
                            && !assignment.time_is_up(now)
                    });
                self.state.update(|planner_state| {
                    if pause {
                        if let Some(assignment) = planner_state.assignment.as_mut() {
                            assignment.paused_since = Some(now);
                        }
                    }
                    planner_state.off_strict_hours = Some(OffStrictHours {
                        since: now,
                        paused_task: pause,
                    });
                })?;
                info!("outside the strict hours; the window check rests");
                if pause {
                    if let Some(assignment) = self.state.get().assignment {
                        // Paused: the focus check stops watching it.
                        self.start_focus(&assignment)?;
                    }
                }
            }
            (Some(off_hours), false) => {
                let paused_by_it = off_hours.paused_task
                    && state.cheat.is_none()
                    && state
                        .assignment
                        .as_ref()
                        .is_some_and(|assignment| assignment.paused_since.is_some());
                self.state
                    .update(|planner_state| planner_state.off_strict_hours = None)?;
                info!("the strict hours started again");
                if paused_by_it {
                    self.go_on(now)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// What the Focus app shows about the strict hours.
    pub(super) fn strict_hours_view(&self, now: DateTime<Utc>) -> StrictHoursView {
        let hours = self.config.get().strict_hours;
        StrictHoursView {
            limited: hours.limited,
            strict_now: hours.holds_at(now),
            next_change: hours.next_change(now),
            times: hours.times,
        }
    }
}
