//! Responsibility: Describe what "할 일 받기" offers: the to-dos the AI finds right for now, of
//! which the user picks one (the owner: "할일은 무조건 세 개를 뽑는 게 아니라, 지금 해야하는
//! 일이 분명히 하나 밖에 없으면 그걸 뽑고 아니면 여러 개를 뽑아주는 걸로", "해야할 일이
//! 하나일 때도 고르는 창이 나오도록 통일하고, 하나만 추천하는 이유 … 가 나오도록 해줘").

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// The most candidates offered at once.
pub const MAX_CANDIDATES: usize = 5;
/// How long after the first pick "다시 고르기" brings the same candidates back. Counted from
/// the first pick, so picking again and again does not go on for ever.
pub const CHOOSE_AGAIN_MINUTES: i64 = 5;
/// How long an offer stands: later the time of day and the deadlines may call for other work.
pub const OFFER_MINUTES: i64 = 60;

/// Responsibility: Hold one to-do the AI offers, with the session it would be.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Candidate {
    pub todo_id: String,
    /// What to do in the session, for the user and the window check.
    pub task: String,
    /// Why this to-do fits now.
    pub why: String,
    pub minutes: u32,
    /// Websites (https URLs) the session needs at its start.
    pub open: Vec<String>,
}

/// Responsibility: Hold an offer: its candidates, best first, and what the AI says about them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub at: DateTime<Utc>,
    /// One candidate: why only this one. Several: why it makes no difference which.
    #[serde(default)]
    pub why: String,
    pub candidates: Vec<Candidate>,
    /// When the user first picked one of them.
    #[serde(default)]
    pub first_picked: Option<DateTime<Utc>>,
    /// The user picked the running one (not "AI가 하나 골라 주기").
    #[serde(default)]
    pub by_user: bool,
    /// Some of the candidates offered at first are gone (already done, removed): `why` was
    /// written about all of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub narrowed: bool,
    /// The AI offered nothing: the user named the to-do themselves ("직접 고르기"). "다시
    /// 고르기" goes back to the start screen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub without_offer: bool,
}

/// Responsibility: Hold an offer the user turned down ("다른 일 받기"), for the next pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnedDown {
    pub at: DateTime<Utc>,
    /// The titles of the to-dos that were offered.
    pub offered: String,
    pub reason: String,
}

impl Choice {
    /// What the user's own to-do joins when the AI has offered nothing.
    pub fn without_offer(now: DateTime<Utc>) -> Self {
        Self {
            at: now,
            why: String::new(),
            candidates: Vec::new(),
            first_picked: None,
            by_user: true,
            narrowed: false,
            without_offer: true,
        }
    }

    pub fn stands(&self, now: DateTime<Utc>) -> bool {
        now - self.at < Duration::minutes(OFFER_MINUTES)
    }

    /// Until when the user may go back to this offer; `None` before one was picked. With one
    /// candidate too: what can be said about it ("이미 처리했어요") is said on the offer.
    pub fn again_until(&self) -> Option<DateTime<Utc>> {
        self.first_picked
            .map(|picked| picked + Duration::minutes(CHOOSE_AGAIN_MINUTES))
    }
}
