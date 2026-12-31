//! Responsibility: Remember the windows the weak model found off task and passed on to the medium or
//! the strong one, so that the user can write a program usage rule for them (the owner: "sonnet이랑 Opus로 넘어간
//! 케이스들을 유저가 살펴서 프로그램 사용 규칙으로 explicit하게 넣어주면 Haiku에서 끊겨서 더 싸질
//! 것 같기도 한데. 돌아보기에 이런 걸 쓰도록 유도할 수 있나").
//!
//! One entry per window (program and title) and to-do, kept on this PC only
//! (`passed_up/<user>.json`). A rule saves the calls of a window the larger models let pass; one
//! they found off task too is asked about at every model in any case.

use crate::judge::Verdict;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Entries not seen for this long go.
const KEPT_DAYS: i64 = 14;
const MAX_WINDOWS: usize = 200;

/// Responsibility: Hold one window that went to a larger model while a to-do ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassedWindow {
    pub id: String,
    pub process_name: String,
    pub title: String,
    /// The to-do that ran, as the check read it (its first line).
    pub task: String,
    /// How often the medium model, and the strong one, was asked about it (named after the
    /// models that were fixed until rc.175).
    pub to_sonnet: u32,
    pub to_opus: u32,
    pub last_at: DateTime<Utc>,
    /// What the last check decided, and why.
    pub verdict: Verdict,
    pub reason: String,
    /// The user wrote a rule for it or needs none: not shown again.
    #[serde(default)]
    pub settled: bool,
}

/// Responsibility: Hold the windows passed on lately.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PassedUp {
    pub windows: Vec<PassedWindow>,
}

impl PassedUp {
    /// Add one check; `seen` has the counts of that check.
    pub fn note(&mut self, seen: PassedWindow) {
        let now = seen.last_at;
        self.windows
            .retain(|window| now - window.last_at < Duration::days(KEPT_DAYS));
        let known = self.windows.iter_mut().find(|window| {
            (&window.process_name, &window.title, &window.task)
                == (&seen.process_name, &seen.title, &seen.task)
        });
        match known {
            Some(window) => {
                window.to_sonnet += seen.to_sonnet;
                window.to_opus += seen.to_opus;
                window.last_at = now;
                window.verdict = seen.verdict;
                window.reason = seen.reason;
            }
            None => {
                let mut id = seen.id.clone();
                while self.windows.iter().any(|window| window.id == id) {
                    id.push('x');
                }
                self.windows.push(PassedWindow { id, ..seen });
            }
        }
        if self.windows.len() > MAX_WINDOWS {
            self.windows.sort_by_key(|window| window.last_at);
            let extra = self.windows.len() - MAX_WINDOWS;
            self.windows.drain(..extra);
        }
    }

    /// The ones to show, the most often passed on first.
    pub fn open(&self, now: DateTime<Utc>) -> Vec<PassedWindow> {
        let mut open: Vec<PassedWindow> = self
            .windows
            .iter()
            .filter(|window| !window.settled && now - window.last_at < Duration::days(KEPT_DAYS))
            .cloned()
            .collect();
        open.sort_by_key(|window| {
            (
                std::cmp::Reverse(window.to_sonnet + window.to_opus),
                std::cmp::Reverse(window.last_at),
            )
        });
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(title: &str, at: DateTime<Utc>) -> PassedWindow {
        PassedWindow {
            id: format!("e{}", at.timestamp_millis()),
            process_name: "chrome.exe".into(),
            title: title.into(),
            task: "논문 쓰기".into(),
            to_sonnet: 1,
            to_opus: 0,
            last_at: at,
            verdict: Verdict::OnTask,
            reason: "자료 찾기".into(),
            settled: false,
        }
    }

    #[test]
    fn the_same_window_is_counted_and_old_or_settled_ones_are_not_shown() {
        let now = Utc::now();
        let mut passed = PassedUp::default();
        passed.note(seen("old", now - Duration::days(15)));
        passed.note(seen("once", now));
        passed.note(seen("often", now));
        passed.note(seen("often", now));
        let titles = |passed: &PassedUp| -> Vec<String> {
            passed
                .open(now)
                .into_iter()
                .map(|window| window.title)
                .collect()
        };
        assert_eq!(titles(&passed), ["often", "once"]);
        assert_eq!(passed.open(now)[0].to_sonnet, 2);
        assert_ne!(passed.windows[0].id, passed.windows[1].id);
        passed.windows[1].settled = true;
        passed.note(seen("often", now));
        assert_eq!(titles(&passed), ["once"]);
    }
}
