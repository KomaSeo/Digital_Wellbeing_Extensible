//! Responsibility: Work out how many cheat minutes the user has: the charges the owner set, what
//! gathers and what was used (the owner: "하루에 여러번 충전된다든지, 몰아서 쓸 수 있다든지"), and
//! what a week with a set of rules looks like.
//!
//! The file keeps one count and the rules it was made under ([`CheatWallet`]). When the rules
//! change, a new count is made at that moment from the old one, so a larger charge never
//! counts backwards.

use super::strict_hours::local_moment;
use crate::model::{ChargeRules, CheatConfig, CheatMode, CheatSpan, CheatWallet, PlannerState};
use crate::week_hours::{minute_of, WeekHours, MINUTES_PER_DAY};
use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, Utc};
use std::collections::BTreeMap;

/// Every charge comes at least this often (once a week, and a day for a clock change).
const LONGEST_WAIT_DAYS: i64 = 8;
/// A count older than this is made anew, while the cheat times it needs are still kept
/// (`CHEAT_LOG_DAYS`).
const RECOUNT_DAYS: i64 = 14;
const MINUTES_PER_WEEK: usize = 7 * MINUTES_PER_DAY as usize;

/// One entry of [`CheatConfig::charges`]: the weekdays (0 = Monday), the time and the minutes;
/// `None` when malformed.
pub fn parse_charge(text: &str) -> Option<(Vec<u8>, NaiveTime, u32)> {
    let mut parts = text.split_whitespace();
    let mut weekdays: Vec<u8> = parts
        .next()?
        .chars()
        .map(|digit| {
            digit
                .to_digit(10)
                .filter(|weekday| *weekday < 7)
                .map(|weekday| weekday as u8)
        })
        .collect::<Option<Vec<u8>>>()?;
    weekdays.sort_unstable();
    weekdays.dedup();
    let time = NaiveTime::parse_from_str(parts.next()?, "%H:%M").ok()?;
    let minutes = parts.next()?.parse().ok()?;
    (!weekdays.is_empty() && parts.next().is_none()).then_some((weekdays, time, minutes))
}

/// Responsibility: Hold the minutes that come at each weekday and time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChargeTable(BTreeMap<(NaiveTime, u8), u32>);

impl ChargeTable {
    /// Charges of the same moment add up.
    pub fn of(charges: &[String]) -> Self {
        let mut table = Self::default();
        for (weekdays, time, minutes) in charges.iter().filter_map(|text| parse_charge(text)) {
            for weekday in weekdays {
                table.add(weekday, time, minutes);
            }
        }
        table
    }

    pub fn add(&mut self, weekday: u8, time: NaiveTime, minutes: u32) {
        if minutes > 0 {
            let slot = self.0.entry((time, weekday)).or_default();
            *slot = slot.saturating_add(minutes);
        }
    }

    /// As entries of [`CheatConfig::charges`], the weekdays with the same time and minutes
    /// together.
    pub fn entries(&self) -> Vec<String> {
        let mut together: Vec<((NaiveTime, u32), String)> = Vec::new();
        for ((time, weekday), minutes) in &self.0 {
            let digit = char::from(b'0' + weekday);
            match together
                .iter_mut()
                .find(|(existing, _)| *existing == (*time, *minutes))
            {
                Some((_, weekdays)) => weekdays.push(digit),
                None => together.push(((*time, *minutes), digit.to_string())),
            }
        }
        together
            .into_iter()
            .map(|((time, minutes), weekdays)| {
                format!("{weekdays} {} {minutes}", time.format("%H:%M"))
            })
            .collect()
    }

    /// At every moment the smaller of the two.
    pub fn smaller_of(&self, other: &Self) -> Self {
        Self(
            self.0
                .iter()
                .filter_map(|(moment, minutes)| {
                    let smaller = (*minutes).min(*other.0.get(moment)?);
                    Some((*moment, smaller))
                })
                .collect(),
        )
    }

    fn largest(&self) -> u32 {
        self.0.values().copied().max().unwrap_or_default()
    }

    /// The charges after `from` up to `to`, in order.
    fn between(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<(DateTime<Utc>, u32)> {
        let first_day = from.with_timezone(&Local).date_naive() - Duration::days(1);
        let last_day = to.with_timezone(&Local).date_naive();
        let mut charges = Vec::new();
        for day in first_day.iter_days().take_while(|day| *day <= last_day) {
            let today = day.weekday().num_days_from_monday() as u8;
            for ((time, weekday), minutes) in &self.0 {
                if *weekday == today {
                    let moment = local_moment(day, *time);
                    if moment > from && moment <= to {
                        charges.push((moment, *minutes));
                    }
                }
            }
        }
        charges.sort_unstable();
        charges
    }
}

/// The rules of `config`; while cheat time does not come by charges, rules under which what is
/// left neither grows nor goes.
fn rules_of(config: &CheatConfig) -> ChargeRules {
    if config.mode == CheatMode::Charge {
        ChargeRules {
            charges: config.charges.clone(),
            carry_over: config.carry_over,
            carry_limit_minutes: config.carry_limit_minutes,
        }
    } else {
        ChargeRules {
            charges: Vec::new(),
            carry_over: true,
            carry_limit_minutes: u32::MAX,
        }
    }
}

/// The most minutes there can be: one charge, or what may gather. A gathering limit below a
/// single charge does not cut that charge, so gathering is never less than not gathering.
fn capacity(rules: &ChargeRules, table: &ChargeTable) -> u32 {
    if rules.carry_over {
        rules.carry_limit_minutes.max(table.largest())
    } else {
        table.largest()
    }
}

/// The most minutes that gather under `config`.
pub(super) fn capacity_minutes(config: &CheatConfig) -> u32 {
    capacity(&rules_of(config), &ChargeTable::of(&config.charges))
}

/// What there is after a charge of `minutes` on top of `left` (both in seconds).
fn after_charge(rules: &ChargeRules, capacity_minutes: u32, left: i64, minutes: u32) -> i64 {
    let charged = i64::from(minutes) * 60;
    if rules.carry_over {
        (left + charged).min(i64::from(capacity_minutes) * 60)
    } else {
        charged
    }
}

/// The count to go on from at `now`: the one in `state` while its rules are those of `config`,
/// else a new one made from it. The first one ever holds the last charge that came, less what
/// was used since (a budget of an older version goes on where it was). `None`: there never
/// were charges.
pub(crate) fn current_wallet(
    config: &CheatConfig,
    state: &PlannerState,
    now: DateTime<Utc>,
) -> Option<CheatWallet> {
    let rules = rules_of(config);
    match &state.cheat_wallet {
        Some(wallet)
            if wallet.rules == rules && now - wallet.since < Duration::days(RECOUNT_DAYS) =>
        {
            Some(wallet.clone())
        }
        Some(wallet) => {
            let table = ChargeTable::of(&rules.charges);
            let most = i64::from(capacity(&rules, &table)) * 60;
            Some(CheatWallet {
                since: now,
                seconds: seconds_left(wallet, state, now).min(most),
                rules,
            })
        }
        None if config.mode == CheatMode::Charge => {
            let last_charge = ChargeTable::of(&rules.charges)
                .between(now - Duration::days(LONGEST_WAIT_DAYS), now)
                .pop();
            let (since, minutes) = last_charge.unwrap_or((now, 0));
            Some(CheatWallet {
                since,
                seconds: i64::from(minutes) * 60,
                rules,
            })
        }
        None => None,
    }
}

/// What `wallet` holds at `now`, in seconds: its count, the charges since, and less every cheat
/// time since, the running one up to `now`.
fn seconds_left(wallet: &CheatWallet, state: &PlannerState, now: DateTime<Utc>) -> i64 {
    let spans: Vec<CheatSpan> = state
        .cheat_log
        .iter()
        .cloned()
        .chain(state.cheat.as_ref().map(|running| CheatSpan {
            start: running.started,
            end: now.min(running.until),
        }))
        .collect();
    let used = |from: DateTime<Utc>, to: DateTime<Utc>| -> i64 {
        spans
            .iter()
            .map(|span| {
                (span.end.min(to) - span.start.max(from))
                    .num_seconds()
                    .max(0)
            })
            .sum()
    };
    let table = ChargeTable::of(&wallet.rules.charges);
    let most = capacity(&wallet.rules, &table);
    let mut left = wallet.seconds;
    let mut from = wallet.since;
    for (moment, minutes) in table.between(wallet.since, now) {
        left = (left - used(from, moment)).max(0);
        left = after_charge(&wallet.rules, most, left, minutes);
        from = moment;
    }
    (left - used(from, now)).max(0)
}

/// The whole minutes left at `now` (a started minute counts as used); `None` unless cheat time
/// comes by charges.
pub(crate) fn minutes_left(
    config: &CheatConfig,
    state: &PlannerState,
    now: DateTime<Utc>,
) -> Option<i64> {
    if config.mode != CheatMode::Charge {
        return None;
    }
    let wallet = current_wallet(config, state, now)?;
    Some(seconds_left(&wallet, state, now) / 60)
}

/// When the minutes of the running cheat time (`started`) run out, counted anew at `now`: what
/// another device used comes in by sync only after this one started. Counted from the start in
/// whole seconds, so every device and every moment gives the same answer. `None` unless cheat
/// time comes by charges.
pub(super) fn runs_out_at(
    config: &CheatConfig,
    state: &PlannerState,
    started: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if config.mode != CheatMode::Charge {
        return None;
    }
    let wallet = current_wallet(config, state, now)?;
    let elapsed = (now - started).num_seconds().max(0);
    Some(started + Duration::seconds(elapsed + seconds_left(&wallet, state, now)))
}

/// The next charge after `now` and its minutes.
pub(super) fn next_charge(
    config: &CheatConfig,
    now: DateTime<Utc>,
) -> Option<(DateTime<Utc>, u32)> {
    if config.mode != CheatMode::Charge {
        return None;
    }
    ChargeTable::of(&config.charges)
        .between(now, now + Duration::days(LONGEST_WAIT_DAYS))
        .into_iter()
        .next()
}

/// Responsibility: Say what one weekday of a set of rules gives: the minutes that come, and the
/// longest single use when nothing was used since an empty start on Monday.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayOutlook {
    pub charged_minutes: u32,
    pub longest_minutes: u32,
}

/// What a week under `config` gives, Monday first (for the settings screen).
pub fn week_outlook(config: &CheatConfig) -> [DayOutlook; 7] {
    let rules = rules_of(config);
    let table = ChargeTable::of(&rules.charges);
    let most = capacity(&rules, &table);
    let hours = WeekHours::of(&config.hours);
    let day_length = MINUTES_PER_DAY as usize;
    let allowed = |minute: usize| {
        let minute = minute % MINUTES_PER_WEEK;
        !config.hours_limited || hours.holds(minute / day_length, minute % day_length)
    };
    // How long the hours still last at each minute, over the end of the week too.
    let mut lasting = vec![0_u32; MINUTES_PER_WEEK];
    let mut stretch = 0;
    for minute in (0..2 * MINUTES_PER_WEEK).rev() {
        stretch = if allowed(minute) { stretch + 1 } else { 0 };
        if minute < MINUTES_PER_WEEK {
            lasting[minute] = stretch;
        }
    }
    let mut coming = vec![0_u32; MINUTES_PER_WEEK];
    for ((time, weekday), minutes) in &table.0 {
        coming[usize::from(*weekday) * day_length + minute_of(*time) as usize] += minutes;
    }
    let mut days = [DayOutlook::default(); 7];
    let mut left = 0_i64;
    for minute in 0..MINUTES_PER_WEEK {
        let day = &mut days[minute / day_length];
        if coming[minute] > 0 {
            left = after_charge(&rules, most, left, coming[minute]);
            day.charged_minutes += coming[minute];
        }
        let mut longest = u32::try_from(left / 60)
            .unwrap_or(u32::MAX)
            .min(lasting[minute]);
        if config.use_limited {
            longest = longest.min(config.use_minutes.max(1));
        }
        day.longest_minutes = day.longest_minutes.max(longest);
    }
    days
}
