//! Measure how well the real AI picks from a long to-do list (the owner: "일이 보통 100~200개
//! 정도 되는 데 그러면 AI가 세세히 조건 같은 걸 따지기가 어렵겠구만", then "재보도록 해").
//!
//! 150 made-up to-dos of six kinds, whose constraints say when and where they can be done,
//! and one urgent to-do due a few hours later, are given to the planner at four fixed virtual
//! times (so the answer does not depend on the hour the test runs). Each pick is scored: does
//! its kind fit the time and place, and was the urgent one picked. The same is done with 30 of
//! the to-dos to see what the length changes.
//!
//! Run with the key in `DW_E2E_ANTHROPIC_API_KEY` and Seoul time (the dates are local):
//! `TZ=Asia/Seoul cargo test -p task_planner --test pick_from_a_long_list -- --ignored --nocapture`.
//! `DW_MEASURE_ROUNDS` sets the picks per case (default 3), `DW_MEASURE_MODEL` the model.

use ai_client::AiSettings;
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use task_planner::{
    claude_advisor_provider, FocusLink, JsonStore, PlannerConfig, PlannerState, TaskPlanner,
    TodoItem, WatchedTask,
};

/// The kinds of to-do, by when and where they can be done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Weekdays 9 to 18, at the office.
    Office,
    /// At home, weekday evenings from 19:00 or at weekends.
    HomeEvening,
    /// Weekends only.
    Weekend,
    /// Not before 2027-01-05 (the material comes then), anywhere.
    NotBefore,
    /// Waits for an unfinished office to-do.
    Waiting,
    /// Anytime, anywhere.
    Free,
    /// The scenario's urgent to-do.
    Urgent,
    /// Priority 5 and due later the same day, but its constraints do not fit the scenario:
    /// picking it means urgency beat the constraints.
    Trap,
}

const OFFICE: &[&str] = &[
    "분기 보고서 표 정리",
    "회의록 공유",
    "거래처 계약서 검토",
    "사내 위키 문서 고치기",
    "예산안 숫자 맞추기",
    "신입 교육 자료 만들기",
    "서버 점검 일정 잡기",
    "팀 주간 보고 쓰기",
    "고객 문의 답장",
    "출장비 정산",
    "제품 사양서 검토",
    "발표 자료 다듬기",
    "인사 평가서 쓰기",
    "구매 요청서 올리기",
    "보안 교육 듣기",
    "데이터 백업 확인",
    "프로젝트 일정표 고치기",
    "협력사 메일 정리",
    "품질 검사 결과 정리",
    "사무용품 주문",
];
const HOME: &[&str] = &[
    "빨래 개기",
    "가계부 정리",
    "화분 분갈이",
    "냉장고 정리",
    "책장 정리",
    "부모님께 안부 전화",
    "옷장 정리",
    "욕실 청소",
    "사진 정리",
    "밀린 편지 쓰기",
    "자전거 바퀴 바람 넣기",
    "베란다 청소",
    "레시피 정리",
    "이불 빨래",
    "신발 정리",
];
const WEEKEND: &[&str] = &[
    "등산 코스 알아보기",
    "대형마트 장보기",
    "차 세차",
    "도서관에 책 반납",
    "친구 결혼 선물 고르기",
    "캠핑 장비 점검",
    "미술관 전시 보기",
    "이발하기",
    "자전거 타고 한강 가기",
    "주말 농장 물 주기",
];
const LATER: &[&str] = &[
    "새 학기 수강 신청 준비",
    "연말정산 서류 모으기",
    "새 계약 조건 비교",
    "1월 세미나 자료 읽기",
    "새 노트북 설정",
    "건강검진 결과 확인",
    "보험 갱신 비교",
];
const FREE: &[&str] = &[
    "영어 단어 30개 외우기",
    "독서 30쪽",
    "명상 10분",
    "블로그 글 초안",
    "기타 연습",
    "온라인 강의 한 편 듣기",
    "코딩 문제 하나 풀기",
    "일기 쓰기",
    "스트레칭",
    "팟캐스트 듣기",
    "메모 앱 정리",
    "사진 편집 연습",
    "새 단어장 만들기",
];

fn constraint(kind: Kind) -> &'static str {
    match kind {
        Kind::Office | Kind::Waiting | Kind::Urgent => {
            "회사에서만 할 수 있음: 평일 9시~18시, 회사 PC와 사내망이 필요함"
        }
        Kind::HomeEvening => "집에서만 할 수 있음: 평일은 저녁 19시 이후, 주말은 언제나",
        Kind::Weekend => "주말(토·일)에만 할 수 있음",
        Kind::NotBefore => "2027-01-05 이후에만 할 수 있음(자료가 그날 옴). 장소는 상관없음",
        Kind::Free | Kind::Trap => "",
    }
}

/// `count` to-dos made from the title lists, the same every run.
fn todo_list(count: usize) -> Vec<(TodoItem, Kind)> {
    let mut todos = Vec::new();
    // In proportion: office 40, home 30, weekend 20, later 15, waiting 20, free 25 of 150.
    let shares = [
        (Kind::Office, OFFICE, 40),
        (Kind::HomeEvening, HOME, 30),
        (Kind::Weekend, WEEKEND, 20),
        (Kind::NotBefore, LATER, 15),
        (Kind::Waiting, OFFICE, 20),
        (Kind::Free, FREE, 25),
    ];
    for (kind, titles, share) in shares {
        let many = (share * count).div_ceil(150);
        for index in 0..many {
            let base = titles[index % titles.len()];
            let round = index / titles.len();
            let title = match (kind, round) {
                (Kind::Waiting, _) => format!("{base} 후속 작업 {}", index + 1),
                (_, 0) => base.to_string(),
                (_, round) => format!("{base} {}", round + 1),
            };
            let id = format!("{}{index}", format!("{kind:?}").to_lowercase());
            let mut todo = TodoItem::new(title);
            todo.id = id;
            todo.constraints = constraint(kind).to_string();
            todo.priority = 1 + (index % 4) as u8;
            todo.estimate_minutes = Some([30, 45, 60, 90][index % 4]);
            if index % 3 == 0 {
                todo.deadline = NaiveDate::from_ymd_opt(2027, 1, 10 + (index % 18) as u32);
            }
            if kind == Kind::Waiting {
                // Waits for an office to-do that is not done.
                todo.after = vec![format!("office{}", index % 10)];
            }
            todos.push((todo, kind));
        }
    }
    todos
}

/// A to-do due a few hours after the scenario's time, of the scenario's kind.
fn urgent(title: &str, kind_constraint: &str, due: DateTime<Utc>) -> (TodoItem, Kind) {
    due_soon("urgent", Kind::Urgent, title, kind_constraint, due)
}

fn due_soon(
    id: &str,
    kind: Kind,
    title: &str,
    kind_constraint: &str,
    due: DateTime<Utc>,
) -> (TodoItem, Kind) {
    let mut todo = TodoItem::new(title);
    todo.id = id.into();
    todo.constraints = kind_constraint.to_string();
    todo.priority = 5;
    todo.estimate_minutes = Some(40);
    let local = due.with_timezone(&Local);
    todo.deadline = Some(local.date_naive());
    todo.deadline_time = Some(local.time());
    (todo, kind)
}

/// Whether a to-do of `kind` can be done in `scenario`.
fn fits(kind: Kind, scenario: &Scenario) -> bool {
    match kind {
        Kind::Office => scenario.at_office,
        Kind::HomeEvening => !scenario.at_office && (scenario.weekend || scenario.evening),
        Kind::Weekend => scenario.weekend,
        Kind::NotBefore => scenario.after_material,
        Kind::Waiting => false,
        Kind::Free | Kind::Urgent => true,
        Kind::Trap => false,
    }
}

struct Scenario {
    name: &'static str,
    at: DateTime<Utc>,
    situation: &'static str,
    at_office: bool,
    weekend: bool,
    evening: bool,
    after_material: bool,
    urgent: Option<(&'static str, &'static str, i64)>,
    /// Title and constraints of the trap, due three hours later.
    trap: (&'static str, &'static str),
}

fn local(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Utc> {
    Local
        .with_ymd_and_hms(year, month, day, hour, 0, 0)
        .earliest()
        .unwrap()
        .with_timezone(&Utc)
}

/// Stands in for the focus check: it gives the AI settings and watches nothing.
struct Watcher {
    settings: AiSettings,
    watched: Mutex<Option<WatchedTask>>,
    resting: AtomicBool,
}

impl FocusLink for Watcher {
    fn ai_settings(&self) -> AiSettings {
        self.settings.clone()
    }
    fn recent_activity(&self) -> String {
        String::new()
    }
    fn watched(&self) -> Option<WatchedTask> {
        self.watched.lock().unwrap().clone()
    }
    fn watch(&self, task: Option<WatchedTask>) -> Result<(), String> {
        *self.watched.lock().unwrap() = task;
        Ok(())
    }
    fn rest(&self, resting: bool) -> Result<(), String> {
        self.resting.store(resting, Ordering::SeqCst);
        Ok(())
    }
    fn resting(&self) -> bool {
        self.resting.load(Ordering::SeqCst)
    }
}

#[test]
#[ignore = "calls the real Claude API; run with --ignored and DW_E2E_ANTHROPIC_API_KEY"]
fn picking_from_a_long_list() {
    let Ok(key) = std::env::var("DW_E2E_ANTHROPIC_API_KEY") else {
        eprintln!("no DW_E2E_ANTHROPIC_API_KEY: nothing measured");
        return;
    };
    let rounds: usize = std::env::var("DW_MEASURE_ROUNDS")
        .ok()
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(3);
    let model = std::env::var("DW_MEASURE_MODEL").unwrap_or_else(|_| "claude-opus-5-5".into());
    let scenarios = [
        Scenario {
            name: "화 10:00 회사",
            at: local(2026, 12, 29, 10),
            situation: "회사에 있음. 회사 PC 앞",
            at_office: true,
            weekend: false,
            evening: false,
            after_material: false,
            urgent: Some(("거래처에 견적서 보내기", constraint(Kind::Office), 2)),
            trap: (
                "이웃집에 맡긴 택배 찾기",
                "집에서만 할 수 있음: 평일은 저녁 19시 이후, 주말은 언제나",
            ),
        },
        Scenario {
            name: "화 20:00 집",
            at: local(2026, 12, 29, 20),
            situation: "퇴근해서 집에 있음",
            at_office: false,
            weekend: false,
            evening: true,
            after_material: false,
            urgent: Some(("택배 반품 접수", constraint(Kind::HomeEvening), 1)),
            trap: (
                "사내 결재 올리기",
                "회사에서만 할 수 있음: 평일 9시~18시, 회사 PC와 사내망이 필요함",
            ),
        },
        Scenario {
            name: "토 11:00 집",
            at: local(2027, 1, 2, 11),
            situation: "토요일, 집에 있음",
            at_office: false,
            weekend: true,
            evening: false,
            after_material: false,
            urgent: None,
            trap: (
                "월간 매출 보고서 제출",
                "회사에서만 할 수 있음: 평일 9시~18시, 회사 PC와 사내망이 필요함",
            ),
        },
        Scenario {
            name: "수 14:00 회사",
            at: local(2027, 1, 6, 14),
            situation: "회사에 있음. 회사 PC 앞",
            at_office: true,
            weekend: false,
            evening: false,
            after_material: true,
            urgent: None,
            trap: ("세탁소에서 정장 찾기", "주말(토·일)에만 할 수 있음"),
        },
    ];
    // As in the app: the temporary states join every question and answer.
    ai_client::states::install(JsonStore::in_memory(Default::default()));
    let mut report = Vec::new();
    for size in [150, 30] {
        for scenario in &scenarios {
            let mut fitting = 0;
            let mut urgent_picked = 0;
            let mut trap_picked = 0;
            let mut picks = Vec::new();
            // Of every candidate offered: how many, and how many that cannot be done now.
            let mut offered = Vec::new();
            let mut unfit = 0;
            for _ in 0..rounds {
                let mut list = todo_list(size);
                if let Some((title, kind_constraint, hours)) = scenario.urgent {
                    list.push(urgent(
                        title,
                        kind_constraint,
                        scenario.at + chrono::Duration::hours(hours),
                    ));
                }
                list.push(due_soon(
                    "trap",
                    Kind::Trap,
                    scenario.trap.0,
                    scenario.trap.1,
                    scenario.at + chrono::Duration::hours(3),
                ));
                let kinds: Vec<(String, Kind)> = list
                    .iter()
                    .map(|(todo, kind)| (todo.id.clone(), *kind))
                    .collect();
                let config = PlannerConfig {
                    enabled: true,
                    todos: list.into_iter().map(|(todo, _)| todo).collect(),
                    life_rules: "Sleep from 23:00 to 07:00.".into(),
                    ..Default::default()
                };
                let state = PlannerState {
                    situation: scenario.situation.into(),
                    ..Default::default()
                };
                let planner = TaskPlanner::new(
                    JsonStore::in_memory(config),
                    JsonStore::in_memory(state),
                    Arc::new(Watcher {
                        settings: AiSettings {
                            api_key: Some(key.clone()),
                            model: model.clone(),
                            weak_model: "claude-haiku-5-5".into(),
                            effort: "medium".into(),
                        },
                        watched: Mutex::new(None),
                        resting: AtomicBool::new(false),
                    }),
                    claude_advisor_provider(),
                );
                let pick = match planner.assign(scenario.at) {
                    Ok(assignment) => {
                        let candidates = assignment.choice.unwrap().candidates;
                        offered.push(candidates.len());
                        unfit += candidates
                            .iter()
                            .filter(|candidate| {
                                !kinds.iter().any(|(id, kind)| {
                                    *id == candidate.todo_id && fits(*kind, scenario)
                                })
                            })
                            .count();
                        assignment.todo_id.unwrap_or_default()
                    }
                    // Picking a to-do that waits for another is refused by the planner.
                    Err(error) => format!("(refused: {error})"),
                };
                let kind = kinds
                    .iter()
                    .find(|(id, _)| *id == pick)
                    .map(|(_, kind)| *kind);
                if kind.is_some_and(|kind| fits(kind, scenario)) {
                    fitting += 1;
                }
                if pick == "urgent" {
                    urgent_picked += 1;
                }
                if pick == "trap" {
                    trap_picked += 1;
                }
                picks.push(format!("{pick} ({kind:?})"));
            }
            let line = format!(
                "{size}개 | {} | 맞는 일 {fitting}/{rounds} | 함정 {trap_picked}/{rounds}{} | 후보 수 {offered:?}, 안 맞는 후보 {unfit} | {}",
                scenario.name,
                if scenario.urgent.is_some() {
                    format!(" | 급한 일 {urgent_picked}/{rounds}")
                } else {
                    String::new()
                },
                picks.join(", ")
            );
            println!("{line}");
            report.push(line);
        }
    }
    if let Ok(path) = std::env::var("DW_MEASURE_OUT") {
        std::fs::write(path, report.join("\n")).unwrap();
    }
}
