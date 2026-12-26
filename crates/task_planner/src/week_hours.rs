//! Responsibility: Hold hours of the week minute by minute, to compare, change and write the
//! `"<weekdays> HH:MM-HH:MM"` lists of `planner.json` (the strict hours and the hours cheat time
//! may be used in).

/// The end of a day in minutes.
pub const MINUTES_PER_DAY: u32 = 24 * 60;
const MINUTES: usize = MINUTES_PER_DAY as usize;

/// Responsibility: Hold which minutes of each weekday (Monday first) are in a set of hours
/// (the strict hours, or the hours cheat time may be used in).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeekHours(Vec<Vec<bool>>);

impl WeekHours {
    pub fn empty() -> Self {
        Self(vec![vec![false; MINUTES]; 7])
    }

    /// The minutes `times` covers; an entry over midnight goes on into the next day.
    pub fn of(times: &[String]) -> Self {
        let mut covered = Self::empty();
        for text in times {
            let Some((days, start, end)) = crate::parse_strict_span(text) else {
                continue;
            };
            let start = minute_of(start);
            let end = minute_of(end);
            for day in days {
                let day = usize::from(day);
                if end > start {
                    covered.set(day, start, end, true);
                } else {
                    covered.set(day, start, MINUTES_PER_DAY, true);
                    covered.set((day + 1) % 7, 0, end, true);
                }
            }
        }
        covered
    }

    pub fn set(&mut self, day: usize, start: u32, end: u32, inside: bool) {
        for minute in start.min(MINUTES_PER_DAY)..end.min(MINUTES_PER_DAY) {
            self.0[day][minute as usize] = inside;
        }
    }

    /// The stretches of `day`, in order.
    pub fn ranges(&self, day: usize) -> Vec<(u32, u32)> {
        let mut ranges = Vec::new();
        let mut start = None;
        for minute in 0..=MINUTES {
            let inside = minute < MINUTES && self.0[day][minute];
            match (inside, start) {
                (true, None) => start = Some(minute as u32),
                (false, Some(begun)) => {
                    ranges.push((begun, minute as u32));
                    start = None;
                }
                _ => {}
            }
        }
        ranges
    }

    pub fn contains(&self, other: &WeekHours) -> bool {
        self.0.iter().zip(&other.0).all(|(mine, theirs)| {
            mine.iter()
                .zip(theirs)
                .all(|(mine, theirs)| *mine || !*theirs)
        })
    }

    /// Minutes here and not in `other`.
    pub fn without(&self, other: &WeekHours) -> WeekHours {
        WeekHours(
            self.0
                .iter()
                .zip(&other.0)
                .map(|(mine, theirs)| {
                    mine.iter()
                        .zip(theirs)
                        .map(|(mine, theirs)| *mine && !*theirs)
                        .collect()
                })
                .collect(),
        )
    }

    /// Minutes both here and in `other`.
    pub fn within(&self, other: &WeekHours) -> WeekHours {
        self.without(&self.without(other))
    }

    /// Is `minute` of `day` inside?
    pub fn holds(&self, day: usize, minute: usize) -> bool {
        self.0[day][minute]
    }

    /// As entries of [`crate::StrictHours::times`]: one per stretch, the days with the same stretch
    /// together; a stretch to midnight ends at "00:00" (the next day's).
    pub fn entries(&self) -> Vec<String> {
        let mut by_range: Vec<((u32, u32), String)> = Vec::new();
        for day in 0..7 {
            for range in self.ranges(day) {
                let digit = char::from(b'0' + day as u8);
                match by_range.iter_mut().find(|(existing, _)| *existing == range) {
                    Some((_, days)) => days.push(digit),
                    None => by_range.push((range, digit.to_string())),
                }
            }
        }
        by_range.sort();
        by_range
            .into_iter()
            .map(|((start, end), days)| {
                let end = if end == MINUTES_PER_DAY { 0 } else { end };
                format!("{days} {}-{}", clock_text(start), clock_text(end))
            })
            .collect()
    }
}

pub(crate) fn minute_of(time: chrono::NaiveTime) -> u32 {
    use chrono::Timelike;
    time.hour() * 60 + time.minute()
}

/// "09:05" for a minute of the day.
fn clock_text(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}
