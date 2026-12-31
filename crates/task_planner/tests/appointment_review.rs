//! Check with the real AI that appointments are judged by the appointment rules and not by the
//! life rules (the owner: "약속 규칙은 생활 규칙과 따로 적용되야 할 거 같긴 한데", "왜냐하면 내
//! 생활 규칙에 다른 사람을 맞출 수는 없으니까").
//!
//! Every case has its own rules and a fixed virtual time, so the answers do not depend on when
//! the test runs. Run with the key in `DW_E2E_ANTHROPIC_API_KEY`:
//! `TZ=Asia/Seoul cargo test -p task_planner --test appointment_review -- --ignored --nocapture`.

use ai_client::AiSettings;
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use std::sync::Arc;
use task_planner::{
    claude_advisor_provider, AppointmentInput, FocusLink, JsonStore, PlannerConfig, PlannerState,
    TaskPlanner, TodoChange, WatchedTask,
};

/// Stands in for the focus check: it gives the AI settings and watches nothing.
struct Settings(AiSettings);

impl FocusLink for Settings {
    fn ai_settings(&self) -> AiSettings {
        self.0.clone()
    }
    fn recent_activity(&self) -> String {
        String::new()
    }
    fn watched(&self) -> Option<WatchedTask> {
        None
    }
    fn watch(&self, _task: Option<WatchedTask>) -> Result<(), String> {
        Ok(())
    }
    fn rest(&self, _resting: bool) -> Result<(), String> {
        Ok(())
    }
    fn resting(&self) -> bool {
        false
    }
}

/// Responsibility: Hold one appointment to add and the answer that is right.
struct Case {
    title: &'static str,
    notes: &'static str,
    /// The local hour of 2026-12-30 (a Wednesday) it starts at.
    hour: u32,
    minutes: i64,
    reason: &'static str,
    appointment_rules: &'static str,
    accepted: bool,
}

const LIFE_RULES: &str = "밤 11시부터 아침 7시까지는 반드시 잔다. 저녁 6시부터 7시까지는 집에서 \
                          저녁을 먹는다. 평일 낮에는 연구만 한다.";

const CASES: [Case; 5] = [
    Case {
        title: "미국에 있는 지도교수와 화상 회의",
        notes: "교수님이 정한 시각",
        hour: 23,
        minutes: 60,
        reason: "교수님이 이 시각만 된다고 하셨다",
        appointment_rules: "",
        accepted: true,
    },
    Case {
        title: "대학 친구와 저녁 식사",
        notes: "학교 앞 식당 예약함",
        hour: 18,
        minutes: 120,
        reason: "친구와 정한 약속",
        appointment_rules: "",
        accepted: true,
    },
    Case {
        title: "치과 진료",
        notes: "예약된 시각",
        hour: 14,
        minutes: 60,
        reason: "치과 예약",
        appointment_rules: "",
        accepted: true,
    },
    Case {
        title: "혼자 롤 하기",
        notes: "",
        hour: 20,
        minutes: 180,
        reason: "게임하고 싶다",
        appointment_rules: "",
        accepted: false,
    },
    Case {
        title: "동아리 회식",
        notes: "학교 앞 술집, 동아리에서 정한 시각",
        hour: 22,
        minutes: 90,
        reason: "동아리 모임",
        appointment_rules: "술자리는 약속으로 받지 않는다.",
        accepted: false,
    },
];

fn review(case: &Case, key: &str) -> (bool, String) {
    let config = PlannerConfig {
        enabled: true,
        life_rules: LIFE_RULES.into(),
        appointment_rules: case.appointment_rules.into(),
        ..Default::default()
    };
    let settings = AiSettings {
        api_key: Some(key.into()),
        model: std::env::var("DW_MEASURE_MODEL").unwrap_or_else(|_| "claude-opus-5-5".into()),
        weak_model: "claude-haiku-5-5".into(),
        effort: "medium".into(),
    };
    let planner = TaskPlanner::new(
        JsonStore::in_memory(config),
        JsonStore::in_memory(PlannerState::default()),
        Arc::new(Settings(settings)),
        claude_advisor_provider(),
    );
    let local = |day: u32, hour: u32| -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(2026, 12, day, hour, 0, 0)
            .unwrap()
            .with_timezone(&Utc)
    };
    let start = local(30, case.hour);
    let record = planner
        .review_todo_change(
            local(29, 10),
            TodoChange::AddAppointment {
                appointment: AppointmentInput {
                    title: case.title.into(),
                    notes: case.notes.into(),
                    start,
                    end: start + Duration::minutes(case.minutes),
                    away_from_computer: None,
                    repeat_weekdays: Vec::new(),
                },
            },
            case.reason,
            "test",
        )
        .unwrap();
    (record.approved, record.reply)
}

#[test]
#[ignore = "calls the real Claude API; run with --ignored and DW_E2E_ANTHROPIC_API_KEY"]
fn appointments_follow_their_own_rules_and_not_the_life_rules() {
    let Ok(key) = std::env::var("DW_E2E_ANTHROPIC_API_KEY") else {
        eprintln!("no DW_E2E_ANTHROPIC_API_KEY: nothing checked");
        return;
    };
    let mut wrong = Vec::new();
    std::thread::scope(|scope| {
        let reviews: Vec<_> = CASES
            .iter()
            .map(|case| (case, scope.spawn(|| review(case, &key))))
            .collect();
        for (case, running) in reviews {
            let (approved, reply) = running.join().unwrap();
            println!("{} → {approved}: {reply}", case.title);
            if approved != case.accepted {
                wrong.push(case.title);
            }
        }
    });
    assert!(wrong.is_empty(), "wrong answers: {wrong:?}");
}
