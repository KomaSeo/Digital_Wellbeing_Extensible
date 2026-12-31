//! Responsibility: Test TaskPlanner end to end with a fake AI advisor.

use super::*;
use crate::model::series_id;
use ai_client::{AiSettings, JudgeError};
use chrono::Utc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

/// Responsibility: Test double for Advisor: pick the first open to-do (or a bogus id), approve
/// per flag, count calls.
struct FakeAdvisor {
    approve: AtomicBool,
    /// Every to-do change review fails (no key, no network).
    fail: AtomicBool,
    bogus_pick: AtomicBool,
    picks: AtomicUsize,
    reviews: AtomicUsize,
    /// Life rules the last question carried.
    saw_rules: parking_lot::Mutex<String>,
    /// System instruction the last question carried.
    saw_instructions: parking_lot::Mutex<String>,
    /// The turned down offers the last pick carried, the one turned down just now last.
    saw_turned_down: parking_lot::Mutex<Vec<crate::choice::TurnedDown>>,
    /// Planned, elapsed and spent minutes the last review carried.
    saw_minutes: parking_lot::Mutex<(Option<i64>, i64, i64)>,
    /// What the AI says about whether a picked session or an appointment is away from the
    /// computer.
    judges_away: AtomicBool,
    /// The appointment rules and the upcoming appointments the last question carried.
    saw_appointment_rules: parking_lot::Mutex<String>,
    /// The owner's own rules the last to-do change review saw.
    saw_todo_rules: parking_lot::Mutex<String>,
    saw_appointments: parking_lot::Mutex<Vec<String>>,
    /// The appointment the last appointment review was asked to replace (an edit), and the
    /// other appointments it saw.
    saw_replaced: parking_lot::Mutex<Option<String>>,
    saw_other_appointments: parking_lot::Mutex<Vec<String>>,
    /// The current assignment as the last change review saw it.
    saw_current_away: AtomicBool,
    /// The list changes the next change review makes.
    list_changes: parking_lot::Mutex<Vec<ListChange>>,
    /// The program usage rule ids the AI answers for a starting task, how often it was
    /// asked, the task it last saw, and whether it fails.
    usage_rules: parking_lot::Mutex<Vec<String>>,
    rule_choices: AtomicUsize,
    saw_rules_task: parking_lot::Mutex<String>,
    rules_fail: AtomicBool,
    /// To-dos the pick offers after the first open one.
    also_offers: parking_lot::Mutex<Vec<String>>,
    /// The question of the last review of a to-do, an appointment or the running task.
    saw_question: parking_lot::Mutex<String>,
    /// This many picks name no to-do, like a broken answer of the AI.
    empty_picks: AtomicUsize,
    /// Every pick offers no to-do at all and says why.
    offers_nothing: AtomicBool,
    /// The time and the life rules of every pick, in order.
    saw_picks: parking_lot::Mutex<Vec<(chrono::DateTime<Utc>, String)>>,
}

impl Advisor for FakeAdvisor {
    fn pick(&self, request: &PickRequest) -> Result<Pick, JudgeError> {
        self.picks.fetch_add(1, Ordering::SeqCst);
        *self.saw_turned_down.lock() = request
            .turned_down_before
            .iter()
            .chain(request.turned_down)
            .cloned()
            .collect();
        *self.saw_rules.lock() = request.life_rules.to_string();
        self.saw_picks
            .lock()
            .push((request.now, request.life_rules.to_string()));
        *self.saw_instructions.lock() = request.instructions.to_string();
        *self.saw_appointments.lock() = request
            .appointments
            .iter()
            .map(|appointment| appointment.title.clone())
            .collect();
        if self.offers_nothing.load(Ordering::SeqCst) {
            return Ok(Pick {
                why: "모두 회사에서만 할 수 있습니다.".into(),
                candidates: Vec::new(),
            });
        }
        let empty = self
            .empty_picks
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
        let todo_id = if empty.is_ok() {
            String::new()
        } else if self.bogus_pick.load(Ordering::SeqCst) {
            "nope".into()
        } else {
            request.open[0].id.clone()
        };
        let candidate = |todo_id: String| crate::choice::Candidate {
            task: format!("work on {todo_id}"),
            todo_id,
            why: "deadline".into(),
            minutes: 45,
            open: vec![
                "https://mail.google.com".into(),
                "not a url".into(),
                "http://plain.example".into(),
            ],
        };
        let mut candidates = vec![candidate(todo_id)];
        candidates.extend(self.also_offers.lock().iter().cloned().map(candidate));
        Ok(Pick {
            why: "why these".into(),
            candidates,
        })
    }

    fn fill_todo(&self, request: &crate::advisor::FillRequest) -> Result<ReviewedTodo, JudgeError> {
        *self.saw_rules_task.lock() = crate::advisor::fill_text(request);
        Ok(ReviewedTodo {
            title: "ignored".into(),
            notes: "filled by the AI".into(),
            constraints: "AI: needs a computer".into(),
            deadline: "2030-01-01 18:00".into(),
            priority: 9,
            estimate_minutes: 30,
            away_from_computer: false,
        })
    }

    fn propose_rules(
        &self,
        request: &crate::reflection::RulesRequest,
    ) -> Result<crate::reflection::RulesAnswer, JudgeError> {
        // One sentence quoted twice, not quite as it stands; a rule that is missing; a to-do and
        // an instruction that do not exist (dropped); and the last item that points at no rule.
        let ids: Vec<String> = request.items.iter().map(|item| item.id.clone()).collect();
        *self.saw_rules.lock() = crate::reflection::rules_text(request);
        Ok(serde_json::from_value(serde_json::json!({
            "proposals": [
                { "kind": "life_rules", "title": "오전에 할 일을 정한 규칙이 모호함",
                  "current": "오전엔  가벼운 일부터", "which": "", "todo_id": "",
                  "evidence": ids[..1].to_vec(), "why": "메일을 먼저 줌." },
                { "kind": "life_rules", "title": "같은 문장", "current": "- 오전엔 가벼운 일부터.",
                  "which": "", "todo_id": "", "evidence": ids[..ids.len() - 1].to_vec(),
                  "why": "또 그랬음." },
                { "kind": "usage_rule", "title": "공부 영상 규칙이 없음", "current": "", "which": "",
                  "todo_id": "", "evidence": [], "why": "" },
                { "kind": "todo_edit", "title": "없는 할 일", "current": "", "which": "",
                  "todo_id": "nope", "evidence": [], "why": "" },
                { "kind": "instruction", "title": "없는 지시문", "current": "", "which": "nope",
                  "todo_id": "", "evidence": [], "why": "" }
            ],
            "not_ruled": [{ "evidence": [ids.last().unwrap(), "unknown"], "why": "한 번뿐" }]
        }))
        .unwrap())
    }

    fn review_appointment(
        &self,
        request: &AppointmentRequest,
    ) -> Result<AppointmentReview, JudgeError> {
        self.reviews.fetch_add(1, Ordering::SeqCst);
        *self.saw_question.lock() = crate::advisor::appointment_text(request);
        *self.saw_appointment_rules.lock() = request.appointment_rules.to_string();
        *self.saw_replaced.lock() = request
            .replaces
            .map(|appointment| appointment.title.clone());
        *self.saw_other_appointments.lock() = request
            .appointments
            .iter()
            .map(|appointment| appointment.title.clone())
            .collect();
        *self.saw_instructions.lock() = request.instructions.to_string();
        if self.fail.load(Ordering::SeqCst) {
            return Err(JudgeError::NoApiKey);
        }
        let approved = self.approve.load(Ordering::SeqCst);
        Ok(AppointmentReview {
            approved,
            reply: if approved { "ok" } else { "no" }.into(),
            away_from_computer: self.judges_away.load(Ordering::SeqCst),
        })
    }

    fn review_todo_change(&self, request: &TodoChangeRequest) -> Result<TodoReview, JudgeError> {
        self.reviews.fetch_add(1, Ordering::SeqCst);
        *self.saw_rules.lock() = request.life_rules.to_string();
        *self.saw_question.lock() = crate::advisor::todo_change_text(request);
        *self.saw_todo_rules.lock() = request.todo_rules.to_string();
        if self.fail.load(Ordering::SeqCst) {
            return Err(JudgeError::NoApiKey);
        }
        let approved = self.approve.load(Ordering::SeqCst);
        Ok(TodoReview {
            approved,
            reply: if approved { "ok" } else { "no" }.into(),
        })
    }

    fn choose_usage_rules(
        &self,
        request: &crate::advisor::UsageRulesRequest,
    ) -> Result<Vec<String>, JudgeError> {
        self.rule_choices.fetch_add(1, Ordering::SeqCst);
        *self.saw_rules_task.lock() = crate::advisor::usage_rules_text(request);
        if self.rules_fail.load(Ordering::SeqCst) {
            return Err(JudgeError::NoApiKey);
        }
        Ok(self.usage_rules.lock().clone())
    }

    fn review(&self, request: &ReviewRequest) -> Result<Review, JudgeError> {
        self.reviews.fetch_add(1, Ordering::SeqCst);
        *self.saw_question.lock() = crate::advisor::review_text(request);
        *self.saw_rules.lock() = request.life_rules.to_string();
        *self.saw_instructions.lock() = request.instructions.to_string();
        self.saw_current_away.store(
            request
                .current
                .is_some_and(|assignment| assignment.away_from_computer),
            Ordering::SeqCst,
        );
        *self.saw_minutes.lock() = (
            request.planned_minutes,
            request.elapsed_minutes,
            request.spent_on_todo_minutes,
        );
        let approved = self.approve.load(Ordering::SeqCst);
        Ok(Review {
            approved,
            reply: if approved { "ok" } else { "no" }.into(),
            minutes: 30,
            list_changes: self.list_changes.lock().clone(),
        })
    }
}

/// Responsibility: Stand in for the AI focus check: remember what it was told to watch.
#[derive(Default)]
struct FakeFocus {
    watched: parking_lot::Mutex<Option<crate::WatchedTask>>,
    /// Cheat time: the focus check and the AI's blocks rest.
    resting: AtomicBool,
}

/// Responsibility: Show a test what the fake focus check watches, as the real one's settings
/// would.
struct FakeFocusState {
    session_active: bool,
    task: String,
    task_scope: String,
}

impl FakeFocus {
    fn state(&self) -> FakeFocusState {
        let watched = self.watched.lock().clone();
        FakeFocusState {
            session_active: watched.is_some(),
            task: watched
                .as_ref()
                .map(|watched| watched.task.clone())
                .unwrap_or_default(),
            task_scope: watched.map(|watched| watched.scope).unwrap_or_default(),
        }
    }
}

impl crate::FocusLink for FakeFocus {
    fn ai_settings(&self) -> AiSettings {
        AiSettings::default()
    }

    fn recent_activity(&self) -> String {
        String::new()
    }

    fn watched(&self) -> Option<crate::WatchedTask> {
        self.watched.lock().clone()
    }

    fn watch(&self, task: Option<crate::WatchedTask>) -> Result<(), String> {
        *self.watched.lock() = task;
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

/// Responsibility: Bundle a planner under test with its fake focus check and fake advisor.
struct Harness {
    planner: TaskPlanner,
    focus: Arc<FakeFocus>,
    advisor: Arc<FakeAdvisor>,
}

fn todo(id: &str) -> TodoItem {
    TodoItem {
        id: id.into(),
        ..TodoItem::new(format!("title {id}"))
    }
}

fn harness(enabled: bool, ids: &[&str]) -> Harness {
    harness_with_state(enabled, ids, JsonStore::in_memory(PlannerState::default()))
}

fn harness_with_state(enabled: bool, ids: &[&str], state: JsonStore<PlannerState>) -> Harness {
    let focus = Arc::new(FakeFocus::default());
    let advisor = Arc::new(FakeAdvisor {
        approve: AtomicBool::new(true),
        fail: AtomicBool::new(false),
        bogus_pick: AtomicBool::new(false),
        picks: AtomicUsize::new(0),
        reviews: AtomicUsize::new(0),
        saw_rules: parking_lot::Mutex::new(String::new()),
        saw_instructions: parking_lot::Mutex::new(String::new()),
        saw_turned_down: parking_lot::Mutex::new(Vec::new()),
        saw_minutes: parking_lot::Mutex::new((None, 0, 0)),
        judges_away: AtomicBool::new(false),
        saw_appointment_rules: parking_lot::Mutex::new(String::new()),
        saw_todo_rules: parking_lot::Mutex::new(String::new()),
        saw_appointments: parking_lot::Mutex::new(Vec::new()),
        saw_replaced: parking_lot::Mutex::new(None),
        saw_other_appointments: parking_lot::Mutex::new(Vec::new()),
        saw_current_away: AtomicBool::new(false),
        list_changes: parking_lot::Mutex::new(Vec::new()),
        usage_rules: parking_lot::Mutex::new(Vec::new()),
        rule_choices: AtomicUsize::new(0),
        saw_question: parking_lot::Mutex::new(String::new()),
        empty_picks: AtomicUsize::new(0),
        offers_nothing: AtomicBool::new(false),
        saw_rules_task: parking_lot::Mutex::new(String::new()),
        rules_fail: AtomicBool::new(false),
        also_offers: parking_lot::Mutex::new(Vec::new()),
        saw_picks: parking_lot::Mutex::new(Vec::new()),
    });
    let provided = Arc::clone(&advisor);
    let planner = TaskPlanner::new(
        JsonStore::in_memory(PlannerConfig {
            enabled,
            todos: ids.iter().map(|id| todo(id)).collect(),
            // Most tests are about the review itself; the default (off) has its own test.
            // Removing an appointment was never reviewed before its switch; tests that want
            // it turn it on.
            todo_reviews: crate::TodoReviews {
                appointment_remove: false,
                ..crate::TodoReviews::all()
            },
            ..Default::default()
        }),
        state,
        Arc::clone(&focus) as Arc<dyn crate::FocusLink>,
        Arc::new(move |_| Ok(Arc::clone(&provided) as Arc<dyn Advisor>)),
    );
    Harness {
        planner,
        focus,
        advisor,
    }
}

#[test]
fn the_focus_follows_an_assignment_another_device_made() {
    // Two devices whose planner_state.json sync keeps the same (here: one file).
    let folder = std::env::temp_dir().join(format!("dw_planner_follow_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let path = folder.join("planner_state.json");
    let laptop = harness_with_state(
        true,
        &["a", "b"],
        JsonStore::open(path.clone(), true).unwrap(),
    );
    let desktop = harness_with_state(
        true,
        &["a", "b"],
        JsonStore::open(path.clone(), true).unwrap(),
    );

    laptop.planner.assign(Utc::now()).unwrap();
    assert!(!desktop.focus.state().session_active);
    desktop.planner.resume(Utc::now()).unwrap();
    let focus = desktop.focus.state();
    assert!(focus.session_active);
    assert_eq!(focus.task, "work on a");
    assert_eq!(focus.task_scope, "a");
    assert_eq!(desktop.advisor.picks.load(Ordering::SeqCst), 0);

    // A pause on one device rests the check on the other too.
    laptop.planner.pause(Utc::now()).unwrap();
    desktop.planner.resume(Utc::now()).unwrap();
    assert!(desktop.planner.paused());
    assert!(!desktop.focus.state().session_active);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn always_on_and_inactive_only_when_the_list_is_empty() {
    // The old on/off switch is ignored: the AI always decides.
    assert!(harness(false, &["a"]).planner.is_active());
    assert!(!harness(true, &[]).planner.is_active());
    let fixture = harness(true, &[]);
    assert!(matches!(
        fixture.planner.assign(Utc::now()),
        Err(PlannerError::NotActive)
    ));
}

#[test]
fn assign_starts_focus_session_and_resumes_without_asking_again() {
    let fixture = harness(true, &["a", "b"]);
    let assignment = fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some("a"));
    // Only https websites are kept for the Focus app to open.
    assert_eq!(assignment.open, ["https://mail.google.com"]);
    let focus = fixture.focus.state();
    assert!(focus.session_active);
    assert_eq!(focus.task, "work on a");

    // e.g. after logging on again
    *fixture.focus.watched.lock() = None;
    fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 1);
    assert!(fixture.focus.state().session_active);
}

#[test]
fn life_rules_reach_every_question() {
    let fixture = harness(true, &["a", "b"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.life_rules = "No games before 18:00.".into())
        .unwrap();
    fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(*fixture.advisor.saw_rules.lock(), "No games before 18:00.");
    fixture.advisor.saw_rules.lock().clear();
    fixture
        .planner
        .request_change(
            Utc::now(),
            ChangeKind::SwitchFree {
                task: "Have dinner".into(),
            },
            "dinner time now",
        )
        .unwrap();
    assert_eq!(*fixture.advisor.saw_rules.lock(), "No games before 18:00.");
    assert!(crate::advisor::rules_text("").is_empty());
}

#[test]
fn bogus_pick_is_refused() {
    let fixture = harness(true, &["a"]);
    fixture.advisor.bogus_pick.store(true, Ordering::SeqCst);
    assert!(matches!(
        fixture.planner.assign(Utc::now()),
        Err(PlannerError::BadPick(_))
    ));
    assert!(!fixture.focus.state().session_active);
}

#[test]
fn a_pick_that_names_no_to_do_is_asked_for_once_more() {
    let fixture = harness(true, &["a"]);
    fixture.advisor.empty_picks.store(1, Ordering::SeqCst);
    let assignment = fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some("a"));
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 2);
}

/// The owner: "AI가 목록에 없는 할일을 골랐다는 오류가 많이 뜨는데", "할일 추천할 때 뜬다": the
/// AI had offered nothing, as no to-do could be done then, and its reason was thrown away.
#[test]
fn offering_nothing_tells_the_ais_reason_and_is_not_asked_again() {
    let fixture = harness(true, &["a"]);
    fixture.advisor.offers_nothing.store(true, Ordering::SeqCst);
    let error = fixture.planner.offer(Utc::now()).unwrap_err();
    assert!(matches!(error, PlannerError::NothingFits(_)), "{error}");
    let text = error.to_string();
    assert!(text.starts_with(crate::NOTHING_FITS), "{text}");
    assert!(text.contains("모두 회사에서만 할 수 있습니다."), "{text}");
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 1);
    assert!(fixture.planner.status().choice.is_none());
    // Later something fits.
    fixture
        .advisor
        .offers_nothing
        .store(false, Ordering::SeqCst);
    fixture.planner.offer(Utc::now()).unwrap();
    assert!(fixture.planner.status().choice.is_some());
}

/// The lines of the earlier requests in the last question, without their times.
fn earlier_requests(fixture: &Harness) -> Vec<String> {
    fixture
        .advisor
        .saw_question
        .lock()
        .lines()
        .filter_map(|line| line.strip_prefix("- ")?.split_once(" | "))
        .map(|(_, request)| request.to_string())
        .collect()
}

/// The owner agreed to four corrections of the earlier requests a review sees: only what went
/// to the AI, "not reviewed" apart from "rejected", titles, and local time.
#[test]
fn a_review_sees_the_earlier_requests_that_went_to_the_ai() {
    let fixture = harness(true, &["a", "b"]);
    let start = Utc::now();
    let change = |minute: i64, change: TodoChange, reason: &str| {
        let at = start + chrono::Duration::minutes(minute);
        fixture
            .planner
            .review_todo_change(at, change, reason, "to-do tab")
            .unwrap()
    };
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    change(0, add("Play a game"), "just once");
    fixture.advisor.fail.store(true, Ordering::SeqCst);
    change(1, add("Buy milk"), "none left");
    fixture.advisor.fail.store(false, Ordering::SeqCst);
    fixture.advisor.approve.store(true, Ordering::SeqCst);
    // Twelve moves would have pushed the others out of the ten that are shown.
    for minute in 2..14 {
        let moved = change(
            minute,
            TodoChange::Move {
                todo_id: "b".into(),
                parent: None,
                before: Some("a".into()),
            },
            "",
        );
        assert!(moved.without_review);
    }
    change(20, add("Read"), "");
    assert_eq!(
        earlier_requests(&fixture),
        [
            "add \"Buy milk\" | reason: \"none left\" | not reviewed (the AI could not answer)",
            "add \"Play a game\" | reason: \"just once\" | rejected",
        ]
    );
    // In the user's own time, like "Now".
    let local = start
        .with_timezone(&chrono::Local)
        .format("- %Y-%m-%d %H:%M | add");
    let question = fixture.advisor.saw_question.lock().clone();
    assert!(question.contains(&local.to_string()), "{question}");
    assert!(!question.contains("UTC"), "{question}");
}

#[test]
fn an_earlier_switch_is_told_by_the_title_of_its_to_do() {
    let fixture = harness(true, &["a", "b"]);
    fixture.planner.assign(Utc::now()).unwrap();
    let title = fixture.planner.status().open_todos[1].title.clone();
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let ask = |request: ChangeKind| {
        fixture
            .planner
            .request_change(Utc::now(), request, "because I want to")
            .unwrap()
    };
    ask(ChangeKind::SwitchTodo {
        todo_id: "b".into(),
    });
    // Off the list by now: the record itself kept the title.
    fixture
        .planner
        .config_store()
        .update(|config| config.todos.retain(|todo| todo.id != "b"))
        .unwrap();
    ask(ChangeKind::SwitchFree {
        task: "A walk".into(),
    });
    let earlier = earlier_requests(&fixture);
    assert!(
        earlier[0].starts_with(&format!("switch to the to-do \"{title}\"")),
        "{earlier:?}"
    );
}

#[test]
fn short_reason_is_refused_without_asking_the_ai() {
    let fixture = harness(true, &["a"]);
    fixture.planner.assign(Utc::now()).unwrap();
    let result =
        fixture
            .planner
            .request_change(Utc::now(), ChangeKind::Extend { minutes: 30 }, " 응 ");
    assert!(matches!(result, Err(PlannerError::ReasonTooShort)));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
}

#[test]
fn rejected_request_is_logged_and_changes_nothing() {
    let fixture = harness(true, &["a", "b"]);
    fixture.planner.assign(Utc::now()).unwrap();
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = fixture
        .planner
        .request_change(
            Utc::now(),
            ChangeKind::SwitchFree {
                task: "유튜브".into(),
            },
            "그냥 지루해서",
        )
        .unwrap();
    assert!(!record.approved);
    assert_eq!(fixture.focus.state().task, "work on a");
    let status = fixture.planner.status();
    assert_eq!(status.recent_requests.len(), 1);
    assert_eq!(status.recent_requests[0].reason, "그냥 지루해서");
}

#[test]
fn approved_done_waits_for_the_next_request_and_routines_stay() {
    let fixture = harness(true, &["a", "b"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[1].repeat = true)
        .unwrap();
    fixture.planner.assign(Utc::now()).unwrap();
    fixture
        .planner
        .request_change(Utc::now(), ChangeKind::Done, "3장 초안 제출함")
        .unwrap();
    // Nothing is assigned until the user asks; no pick happened.
    assert!(fixture.planner.status().assignment.is_none());
    assert!(!fixture.focus.state().session_active);
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.planner.status().open_todos.len(), 1);

    // The routine "b" is done but stays on the list.
    fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(fixture.focus.state().task, "work on b");
    fixture
        .planner
        .request_change(Utc::now(), ChangeKind::Done, "운동 마침")
        .unwrap();
    let status = fixture.planner.status();
    assert!(status.assignment.is_none());
    assert_eq!(status.open_todos.len(), 1);
    assert!(status.open_todos[0].repeat);
    assert!(status.recent_done.iter().any(|done| done.todo_id == "b"));
    // Its time counts again from the finish.
    assert_eq!(status.minutes_this_round.get("b"), Some(&0));
}

#[test]
fn approved_switches_set_the_task() {
    let fixture = harness(true, &["a", "b"]);
    fixture.planner.assign(Utc::now()).unwrap();
    fixture
        .planner
        .request_change(
            Utc::now(),
            ChangeKind::SwitchTodo {
                todo_id: "b".into(),
            },
            "a는 교수님 답장 대기 중",
        )
        .unwrap();
    assert_eq!(fixture.focus.state().task, "title b");

    fixture
        .planner
        .request_change(
            Utc::now(),
            ChangeKind::SwitchFree {
                task: "은행 업무".into(),
            },
            "오늘 마감인 서류 제출",
        )
        .unwrap();
    let status = fixture.planner.status();
    assert_eq!(status.assignment.unwrap().todo_id, None);
    assert_eq!(fixture.focus.state().task, "은행 업무");
}

#[test]
fn switch_to_unknown_todo_is_refused() {
    let fixture = harness(true, &["a"]);
    fixture.planner.assign(Utc::now()).unwrap();
    let result = fixture.planner.request_change(
        Utc::now(),
        ChangeKind::SwitchTodo {
            todo_id: "zzz".into(),
        },
        "this one instead",
    );
    assert!(matches!(result, Err(PlannerError::UnknownTodo(_))));
}

#[test]
fn change_kind_json_shape() {
    let json_value = serde_json::to_value(ChangeKind::SwitchTodo {
        todo_id: "a".into(),
    })
    .unwrap();
    assert_eq!(
        json_value,
        serde_json::json!({ "kind": "switch_todo", "todo_id": "a" })
    );
    let done: ChangeKind = serde_json::from_value(serde_json::json!({ "kind": "done" })).unwrap();
    assert_eq!(done, ChangeKind::Done);
}

fn proposal(title: &str) -> ProposalInput {
    ProposalInput {
        title: title.into(),
        priority: Some(9),
        ..Default::default()
    }
}

/// What the agent does with an approved change: write it to `planner.json`.
fn apply_writes(fixture: &Harness, writes: Vec<TodoListWrite>) {
    fixture
        .planner
        .config_store()
        .update(|config| {
            for write in &writes {
                match write {
                    TodoListWrite::Put(todo) => {
                        config.todos.retain(|existing| existing.id != todo.id);
                        config.todos.push(todo.clone());
                    }
                    TodoListWrite::Merge {
                        todo_id,
                        changed_fields,
                        base,
                    } => {
                        let position = config
                            .todos
                            .iter()
                            .position(|existing| &existing.id == todo_id);
                        let current = match (position, base) {
                            (Some(index), _) => config.todos.remove(index),
                            (None, Some(base_item)) => base_item.clone(),
                            (None, None) => continue,
                        };
                        let mut item = serde_json::to_value(current).unwrap();
                        item.as_object_mut().unwrap().extend(changed_fields.clone());
                        config.todos.push(serde_json::from_value(item).unwrap());
                    }
                    TodoListWrite::Remove(todo_id) => {
                        config.todos.retain(|existing| &existing.id != todo_id)
                    }
                    TodoListWrite::Dismiss(todo_id) => {
                        config.dismissed.insert(todo_id.clone());
                    }
                    TodoListWrite::PutAppointment(appointment) => {
                        config
                            .appointments
                            .retain(|existing| existing.id != appointment.id);
                        config.appointments.push(appointment.clone());
                    }
                    TodoListWrite::RemoveAppointment(appointment_id) => config
                        .appointments
                        .retain(|existing| &existing.id != appointment_id),
                }
            }
        })
        .unwrap();
}

fn add(title: &str) -> TodoChange {
    TodoChange::Add {
        todo: proposal(title),
    }
}

#[test]
fn an_approved_addition_is_saved_as_written_and_joins_the_list() {
    // The owner: "할 일 추가할 때 빈칸 auto fill하는 것이 유저 입장에서는 side effect일 수
    // 있겠어": the review decides, it fills nothing in.
    let fixture = harness(true, &[]);
    assert!(!fixture.planner.is_active());
    fixture
        .planner
        .config_store()
        .update(|config| config.life_rules = "No games on weekdays.".into())
        .unwrap();
    let record = fixture
        .planner
        .review_todo_change(Utc::now(), add("  Buy   groceries "), "", "claude desktop")
        .unwrap();
    assert!(record.approved);
    assert_eq!(record.via, "claude desktop");
    assert_eq!(*fixture.advisor.saw_rules.lock(), "No games on weekdays.");
    let after = record.after.clone().unwrap();
    assert_eq!(after.title, "Buy groceries");
    assert_eq!(after.priority, 5, "the user's priority, clamped to 1..=5");
    assert_eq!(after.notes, "");
    assert_eq!(after.constraints, "");
    assert_eq!(after.deadline, None);
    assert_eq!(after.estimate_minutes, None);
    assert!(!after.estimate_by_ai);
    assert!(after.proposed);

    // The agent applies it to planner.json.
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let status = fixture.planner.status();
    assert!(status.active);
    assert_eq!(status.open_todos[0].title, "Buy groceries");
    assert_eq!(status.recent_todo_changes.len(), 1);

    // What the user filled in is kept.
    let mine = TodoChange::Add {
        todo: ProposalInput {
            title: "Call the bank".into(),
            notes: "about the card".into(),
            ..Default::default()
        },
    };
    let record = fixture
        .planner
        .review_todo_change(Utc::now(), mine, "", "to-do tab")
        .unwrap();
    assert_eq!(record.after.unwrap().notes, "about the card");
}

#[test]
fn a_rejected_or_unreviewed_change_is_logged_only() {
    let fixture = harness(true, &["a"]);
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = fixture
        .planner
        .review_todo_change(Utc::now(), add("Play games"), "", "claude desktop")
        .unwrap();
    assert!(!record.approved && !record.ai_failed);
    fixture.advisor.fail.store(true, Ordering::SeqCst);
    let record = fixture
        .planner
        .review_todo_change(Utc::now(), add("Read a novel"), "", "to-do tab")
        .unwrap();
    assert!(!record.approved && record.ai_failed);
    assert!(record.reply.contains("could not review"));
    // Without the AI the user's own fields still make a to-do the user may schedule.
    assert_eq!(record.after.unwrap().title, "Read a novel");
    let status = fixture.planner.status();
    assert_eq!(status.open_todos.len(), 1);
    assert_eq!(status.recent_todo_changes.len(), 2);
    assert!(fixture.planner.todo_change(&record.id).is_some());
}

#[test]
fn bad_duplicate_and_reasonless_changes_are_refused_without_asking_the_ai() {
    let fixture = harness(true, &["a"]);
    let refuse = |change: TodoChange, reason: &str| {
        fixture
            .planner
            .review_todo_change(Utc::now(), change, reason, "x")
            .unwrap_err()
    };
    assert!(matches!(refuse(add(" "), ""), PlannerError::BadProposal));
    assert!(matches!(
        refuse(add("TITLE A"), ""),
        PlannerError::Duplicate(_)
    ));
    let remove_a = TodoChange::Remove {
        todo_id: "a".into(),
    };
    assert!(matches!(
        refuse(remove_a, "no"),
        PlannerError::ReasonTooShort
    ));
    let remove_unknown = TodoChange::Remove {
        todo_id: "zzz".into(),
    };
    assert!(matches!(
        refuse(remove_unknown, "finished elsewhere"),
        PlannerError::UnknownTodo(_)
    ));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
}

#[test]
fn in_the_setup_stage_edits_and_removals_need_neither_the_ai_nor_a_reason() {
    // An AI that says no to everything: it must not be asked.
    let fixture = harness(true, &["a", "b"]);
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let edit = TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            priority: Some(1),
            ..Default::default()
        },
    };
    let record = fixture
        .planner
        .todo_change_without_review(Utc::now(), edit, "", "to-do tab")
        .unwrap();
    assert!(record.approved && !record.ai_failed);
    assert_eq!(record.after.unwrap().priority, 1);
    let remove = TodoChange::Remove {
        todo_id: "b".into(),
    };
    let record = fixture
        .planner
        .todo_change_without_review(Utc::now(), remove, "", "to-do tab")
        .unwrap();
    assert!(record.approved);
    assert_eq!(
        fixture.planner.writes_for(&record),
        [TodoListWrite::Remove("b".into())]
    );
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    // An unknown to-do is still refused; an addition is taken as the user wrote it.
    let remove_unknown = TodoChange::Remove {
        todo_id: "zzz".into(),
    };
    assert!(matches!(
        fixture
            .planner
            .todo_change_without_review(Utc::now(), remove_unknown, "", "x")
            .unwrap_err(),
        PlannerError::UnknownTodo(_)
    ));
    let record = fixture
        .planner
        .todo_change_without_review(Utc::now(), add("Play games"), "", "to-do tab")
        .unwrap();
    assert!(record.approved);
    assert_eq!(record.after.unwrap().title, "Play games");
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    // An appointment still goes to the AI.
    let appointment = TodoChange::AddAppointment {
        appointment: AppointmentInput {
            title: "Dentist".into(),
            notes: String::new(),
            start: Utc::now() + chrono::Duration::hours(2),
            end: Utc::now() + chrono::Duration::hours(3),
            away_from_computer: None,
            repeat_weekdays: Vec::new(),
        },
    };
    let _ = fixture
        .planner
        .todo_change_without_review(Utc::now(), appointment, "", "to-do tab");
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 1);
}

#[test]
fn outside_strict_mode_a_done_report_needs_neither_the_ai_nor_a_reason() {
    let fixture = harness(true, &["a", "b"]);
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let start = Utc::now();
    fixture.planner.assign(start).unwrap();
    let reviews_before = fixture.advisor.reviews.load(Ordering::SeqCst);
    let record = fixture
        .planner
        .report_done(start + chrono::Duration::minutes(5), "", false)
        .unwrap();
    assert!(record.approved);
    assert_eq!(
        fixture.advisor.reviews.load(Ordering::SeqCst),
        reviews_before
    );
    assert!(fixture.planner.status().assignment.is_none());
    // Nothing assigned: nothing to report.
    assert!(matches!(
        fixture.planner.report_done(Utc::now(), "", false),
        Err(PlannerError::NothingAssigned)
    ));
}

#[test]
fn edits_and_removals_write_the_list_or_hide_an_older_proposed_todo() {
    let fixture = harness(true, &["a", "b"]);
    let edit = TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            priority: Some(1),
            ..Default::default()
        },
    };
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            edit,
            "the advisor moved it to next month",
            "to-do tab",
        )
        .unwrap();
    assert_eq!(record.before.as_ref().unwrap().priority, 3);
    let after = record.after.clone().unwrap();
    assert_eq!((after.title.as_str(), after.priority), ("title a", 1));
    let mut changed_fields = serde_json::Map::new();
    changed_fields.insert("priority".into(), serde_json::json!(1));
    assert_eq!(
        fixture.planner.writes_for(&record),
        [TodoListWrite::Merge {
            todo_id: "a".into(),
            changed_fields,
            base: None,
        }]
    );
    // Applied later (as a scheduled change would be): an edit made meanwhile stays.
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[0].notes = "changed meanwhile".into())
        .unwrap();
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let edited = fixture
        .planner
        .config_store()
        .get()
        .todos
        .into_iter()
        .find(|todo| todo.id == "a")
        .unwrap();
    assert_eq!(
        (
            edited.priority,
            edited.notes.as_str(),
            edited.title.as_str()
        ),
        (1, "changed meanwhile", "title a")
    );

    let remove = TodoChange::Remove {
        todo_id: "b".into(),
    };
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            remove,
            "done at the office already",
            "to-do tab",
        )
        .unwrap();
    assert_eq!(
        fixture.planner.writes_for(&record),
        [TodoListWrite::Remove("b".into())]
    );
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let open: Vec<_> = fixture
        .planner
        .status()
        .open_todos
        .into_iter()
        .map(|todo| (todo.id, todo.priority))
        .collect();
    assert_eq!(open, [("a".to_string(), 1)]);

    // A to-do an older version kept outside planner.json is hidden instead.
    let older = todo("old");
    fixture
        .planner
        .state_store_for_tests()
        .update(|state| state.proposed.push(older.clone()))
        .unwrap();
    let remove_old = TodoChange::Remove {
        todo_id: "old".into(),
    };
    let record = fixture
        .planner
        .review_todo_change(Utc::now(), remove_old, "not needed any more", "to-do tab")
        .unwrap();
    assert_eq!(
        fixture.planner.writes_for(&record),
        [
            TodoListWrite::Dismiss("old".into()),
            TodoListWrite::Remove("old".into())
        ]
    );
}

#[test]
fn the_todo_change_question_carries_the_rules_and_the_item() {
    let change = add("Watch a movie");
    let request = TodoChangeRequest {
        instructions: crate::advisor::TODO_ADD_PROMPT,
        now_local: "2026-10-30 Friday 14:05",
        life_rules: "No movies before 18:00.",
        todo_rules: "",
        change: &change,
        target: None,
        reason: "",
        open: &[],
        recent_changes: &[],
        history: "",
    };
    let content = crate::advisor::question(
        request.life_rules,
        request.open,
        crate::advisor::todo_change_text(&request),
    );
    let text: String = content
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect();
    assert!(text.contains("The owner's life rules (binding):\nNo movies before 18:00."));
    assert!(text.contains("\"title\": \"Watch a movie\""));
    assert!(text.contains("it is saved as written"));
}

#[test]
fn a_question_starts_with_the_cached_rules_and_list_and_ends_with_what_changes() {
    let open = vec![todo("a"), todo("b")];
    let first = crate::advisor::question("rules", &open, "Now: 14:05".into());
    let second = crate::advisor::question("rules", &open, "Now: 14:40".into());
    // The cached start is the same for both calls and marked for an hour.
    assert_eq!(first[0], second[0]);
    assert_eq!(first[0]["cache_control"]["ttl"], "1h");
    let start = first[0]["text"].as_str().unwrap();
    assert!(
        start.contains("rules") && start.contains("\n[a] "),
        "{start}"
    );
    // The time comes after it.
    assert!(!start.contains("14:05"));
    assert!(first[1].get("cache_control").is_none());
    // The to-do change review sends the same question without the cache mark.
    let unmarked = crate::advisor::uncached(first.clone());
    assert_eq!(unmarked[0]["text"], first[0]["text"]);
    assert!(unmarked
        .iter()
        .all(|block| block.get("cache_control").is_none()));
    let pick = crate::advisor::pick_text(&PickRequest {
        now: Utc::now(),
        instructions: crate::advisor::PICK_PROMPT,
        now_local: "14:05",
        life_rules: "rules",
        open: &open,
        appointments: &[],
        recently_done: &[],
        previous: None,
        history: "",
        turned_down: None,
        turned_down_before: &[],
        situation: "카페, 노트북만 있음",
        time: &crate::time::TimeFacts::default(),
    });
    assert!(pick.contains("카페, 노트북만 있음"), "{pick}");
    // The list is in the cached start only.
    assert!(!pick.contains("[b] "), "{pick}");
}

#[test]
fn a_to_do_is_one_line_with_only_the_fields_that_are_set() {
    let mut full = todo("t1");
    full.title = "논문 3장 초안 쓰기".into();
    full.notes = "Google Docs\n관련 연구  절부터".into();
    full.constraints = "컴퓨터 필요\n12월 1일 이후".into();
    full.deadline = chrono::NaiveDate::from_ymd_opt(2026, 11, 20);
    full.priority = 5;
    full.estimate_minutes = Some(120);
    full.repeat = true;
    let mut bare = todo("t2");
    bare.title = "장보기".into();
    bare.notes = String::new();
    bare.deadline = None;
    bare.estimate_minutes = None;
    bare.repeat = false;
    let content = crate::advisor::question("", &[full, bare], "Now".into());
    let text = content[0]["text"].as_str().unwrap();
    assert!(
        text.contains(
            "[t1] 논문 3장 초안 쓰기 | due 2026-11-20 | priority 5 | estimate 120 min | routine | \
             constraints: 컴퓨터 필요 / 12월 1일 이후\n[t2] 장보기 | priority 3"
        ),
        "{text}"
    );
    // The notes (how to do the work) are not in the list.
    assert!(!text.contains("Google Docs"), "{text}");
    assert!(!text.contains("\"proposed\""), "{text}");
}

#[test]
fn when_the_time_is_up_the_task_stays_until_the_user_reports() {
    let fixture = harness(true, &["a", "b"]);
    let start = Utc::now();
    let assignment = fixture.planner.assign(start).unwrap();
    assert_eq!(
        assignment.until,
        Some(start + chrono::Duration::minutes(45))
    );
    let before_end = start + chrono::Duration::minutes(44);
    let at_end = start + chrono::Duration::minutes(45);
    let report = |now, kind: ChangeKind| {
        fixture
            .planner
            .request_change(now, kind, "보고합니다 진행 상황")
    };

    // Before the end the task just runs.
    assert_eq!(
        fixture
            .planner
            .assign(before_end)
            .unwrap()
            .todo_id
            .as_deref(),
        Some("a")
    );
    // Once it is up, no new task before a report or another request.
    assert!(matches!(
        fixture.planner.assign(at_end),
        Err(PlannerError::ReportFirst)
    ));
    assert!(matches!(
        report(
            at_end,
            ChangeKind::SetWhenTimeIsUp {
                action: WhenTimeIsUp::NotifyOnly
            }
        ),
        Err(PlannerError::NoLongerUsed)
    ));
    assert_eq!(
        fixture
            .planner
            .status()
            .assignment
            .unwrap()
            .todo_id
            .as_deref(),
        Some("a")
    );

    // "Not finished": no AI review, the to-do stays, nothing is assigned.
    let record = report(at_end, ChangeKind::NotFinished).unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    let status = fixture.planner.status();
    assert!(status.assignment.is_none());
    assert_eq!(status.open_todos.len(), 2);
    assert!(!fixture.focus.state().session_active);
    assert!(matches!(
        report(at_end, ChangeKind::Done),
        Err(PlannerError::NothingAssigned)
    ));

    // The next task comes when the user asks for it.
    fixture
        .planner
        .assign(at_end + chrono::Duration::minutes(5))
        .unwrap();
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 2);
}

#[test]
fn reports_and_requests_are_the_same_before_and_after_the_time_is_up() {
    // The owner: "시간 끝나고 보고하는 것과 시간 끝나기 전에 보고하는 방식에 차이가 있을 필요가
    // 없다".
    let fixture = harness(true, &["a", "b"]);
    let start = Utc::now();
    fixture.planner.assign(start).unwrap();
    let report = |now, kind: ChangeKind| {
        fixture
            .planner
            .request_change(now, kind, "보고합니다 진행 상황")
    };

    // "Not finished" before the end: taken without the AI, the to-do stays, nothing is
    // assigned until the user asks again.
    let early = start + chrono::Duration::minutes(10);
    let record = report(early, ChangeKind::NotFinished).unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    let status = fixture.planner.status();
    assert!(status.assignment.is_none());
    assert_eq!(status.open_todos.len(), 2);

    // After the end, more time is reviewed and given like before it.
    let second = fixture
        .planner
        .assign(early + chrono::Duration::minutes(1))
        .unwrap();
    let after_end = second.until.unwrap() + chrono::Duration::minutes(1);
    let record = report(after_end, ChangeKind::Extend { minutes: 30 }).unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 1);
    let extended = fixture.planner.status().assignment.unwrap();
    assert!(!extended.time_is_up(after_end));

    // What is said on the offer is refused for a running task, and "AI 검사 멈추기" is gone.
    for kind in [
        ChangeKind::AlreadyDone,
        ChangeKind::Changed,
        ChangeKind::Repick,
    ] {
        assert!(matches!(
            report(after_end, kind),
            Err(PlannerError::OnlyOnTheOffer)
        ));
    }
    assert!(matches!(
        report(after_end, ChangeKind::End),
        Err(PlannerError::NoLongerUsed)
    ));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 1);
    assert!(fixture.planner.status().assignment.is_some());
}

#[test]
fn an_approved_switch_runs_for_the_time_the_review_gave_it() {
    let fixture = harness(true, &["a", "b"]);
    let start = Utc::now();
    fixture.planner.assign(start).unwrap();
    fixture
        .planner
        .request_change(
            start,
            ChangeKind::SwitchTodo {
                todo_id: "b".into(),
            },
            "waiting for the advisor's reply on a",
        )
        .unwrap();
    let assignment = fixture.planner.status().assignment.unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some("b"));
    assert_eq!(
        assignment.until,
        Some(start + chrono::Duration::minutes(30))
    );
}

#[test]
fn the_owners_instructions_replace_the_built_in_ones() {
    let fixture = harness(true, &["a", "b"]);
    fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(
        *fixture.advisor.saw_instructions.lock(),
        crate::advisor::PICK_PROMPT
    );
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.instructions.pick = "Always pick the shortest to-do.".into();
            config.instructions.change_review = "Approve only with a doctor's note.".into();
        })
        .unwrap();
    fixture
        .planner
        .request_change(
            Utc::now(),
            ChangeKind::SwitchFree {
                task: "Have dinner".into(),
            },
            "dinner time now",
        )
        .unwrap();
    assert_eq!(
        *fixture.advisor.saw_instructions.lock(),
        "Approve only with a doctor's note."
    );
    // A blank text falls back to the built-in instruction.
    let blank = PlannerInstructions {
        pick: "   ".into(),
        ..Default::default()
    };
    assert_eq!(blank.pick_or_default(), crate::advisor::PICK_PROMPT);
}

#[test]
fn time_spent_per_todo_is_counted_from_the_assignments() {
    let fixture = harness(true, &["a", "b"]);
    let start = Utc::now() - chrono::Duration::minutes(50);
    fixture.planner.assign(start).unwrap();
    // 30 minutes on a, then a switch to b.
    fixture
        .planner
        .request_change(
            start + chrono::Duration::minutes(30),
            ChangeKind::SwitchTodo {
                todo_id: "b".into(),
            },
            "blocked on data for a",
        )
        .unwrap();
    let status = fixture.planner.status();
    assert_eq!(status.minutes_total.get("a"), Some(&30));
    // b runs from then until now (about 20 minutes).
    let on_b = *status.minutes_total.get("b").unwrap();
    assert!((19..=21).contains(&on_b), "{on_b}");
}

#[test]
fn notes_are_saved_for_open_todos_and_reach_the_done_review() {
    let fixture = harness(true, &["a"]);
    fixture.planner.assign(Utc::now()).unwrap();
    let notes = TaskNotes {
        text: "outline done".into(),
        steps: vec![
            TaskStep {
                text: "write intro".into(),
                done: true,
                minutes: Some(0),
            },
            TaskStep {
                text: "  ".into(),
                done: false,
                minutes: Some(30),
            },
        ],
    };
    fixture.planner.put_task_notes("a", notes).unwrap();
    assert!(fixture
        .planner
        .put_task_notes("zzz", TaskNotes::default())
        .is_err());
    let saved = &fixture.planner.status().task_notes["a"];
    assert_eq!(saved.steps.len(), 1, "empty steps are dropped");
    assert_eq!(saved.steps[0].minutes, None, "0 minutes is no estimate");
    let state = fixture.planner.state_store_for_tests().get();
    let text = crate::advisor::review_text(&ReviewRequest {
        now: Utc::now(),
        instructions: crate::advisor::REVIEW_PROMPT,
        now_local: "now",
        life_rules: "",
        current: state.assignment.as_ref(),
        offered: None,
        instead_of: None,
        request: &ChangeKind::Done,
        target_title: None,
        reason: "finished",
        open: &[],
        recent_requests: &[],
        history: "",
        notes: state.task_notes.get("a"),
        planned_minutes: None,
        elapsed_minutes: 0,
        spent_on_todo_minutes: 0,
        estimate_minutes: None,
    });
    assert!(
        text.contains("outline done") && text.contains("- [x] write intro"),
        "{text}"
    );
}

#[test]
fn work_finished_early_is_simply_done() {
    let fixture = harness(true, &["a", "b"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[0].estimate_minutes = Some(240))
        .unwrap();
    let start = Utc::now() - chrono::Duration::minutes(50);
    fixture.planner.assign(start).unwrap();
    // 30 minutes on a report the AI judged needs 240.
    let finished_at = start + chrono::Duration::minutes(30);
    let record = fixture
        .planner
        .request_change(finished_at, ChangeKind::Done, "the report is written")
        .unwrap();
    assert!(record.approved);
    let (planned, elapsed, spent) = *fixture.advisor.saw_minutes.lock();
    assert_eq!((planned, elapsed, spent), (Some(45), 30, 30));
    // The to-do is done and nothing takes its place (the "Improve: …" to-dos are gone).
    let open: Vec<String> = fixture
        .planner
        .open_todos()
        .into_iter()
        .map(|todo| todo.id)
        .collect();
    assert_eq!(open, ["b"]);
}

/// The owner: "다른 일 받기는 일을 하러 들어가서가 아니라 일을 추천해줄 때 유저가 할 수 있는
/// 일"; the AI that picks weighs the reason, with no review of its own.
#[test]
fn turning_down_an_offer_picks_anew_with_the_reason_and_without_a_review() {
    let fixture = harness(true, &["a", "b"]);
    let now = Utc::now();
    let turn_down = |at, reason: &str| {
        fixture
            .planner
            .request_about_offer(at, None, ChangeKind::Repick, reason, true)
    };
    // Nothing is offered yet.
    assert!(matches!(
        turn_down(now, "waiting for the data"),
        Err(PlannerError::NothingOffered)
    ));
    fixture.planner.offer(now).unwrap();
    assert!(fixture.advisor.saw_turned_down.lock().is_empty());
    assert!(matches!(
        turn_down(now, "no"),
        Err(PlannerError::ReasonTooShort)
    ));
    let title = fixture.planner.open_todos()[0].title.clone();
    let record = turn_down(now, "waiting for the data from the lab").unwrap();
    assert!(record.approved);
    assert_eq!(record.from_task, format!("\"{title}\""));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 2);
    // The next time, the first reason is told again.
    let later = now + chrono::Duration::minutes(1);
    turn_down(later, "no laptop with me").unwrap();
    let seen = fixture.advisor.saw_turned_down.lock().clone();
    let reasons: Vec<&str> = seen.iter().map(|offer| offer.reason.as_str()).collect();
    assert_eq!(
        reasons,
        ["waiting for the data from the lab", "no laptop with me"]
    );
    assert_eq!(seen[1].offered, format!("\"{title}\""));
    // When nothing else fits, the old offer stands and nothing is logged.
    fixture.advisor.offers_nothing.store(true, Ordering::SeqCst);
    assert!(matches!(
        turn_down(later, "something else please"),
        Err(PlannerError::NothingFits(_))
    ));
    assert_eq!(
        fixture.planner.standing_choice_for_tests(later).unwrap().at,
        later
    );
    assert_eq!(
        fixture.planner.state_store_for_tests().get().requests.len(),
        2
    );
    // Not while a task runs.
    fixture.planner.choose(later, None).unwrap();
    assert!(matches!(
        turn_down(later, "bored of it already"),
        Err(PlannerError::OnlyOnTheOffer)
    ));
}

#[test]
fn a_to_do_the_user_wants_instead_of_the_offer_starts_only_when_the_ai_agrees() {
    let fixture = harness(true, &["a", "b", "c"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[2].after = vec!["b".into()])
        .unwrap();
    let now = Utc::now();
    let ask = |todo_id: &str, reason: &str| {
        let request = ChangeKind::SwitchTodo {
            todo_id: todo_id.into(),
        };
        fixture
            .planner
            .request_about_offer(now, None, request, reason, true)
    };
    fixture.planner.offer(now).unwrap();
    // Refused without asking the AI: no reason, not on the list, waiting for another.
    assert!(matches!(ask("b", ""), Err(PlannerError::ReasonTooShort)));
    assert!(matches!(
        ask("nope", "after my run"),
        Err(PlannerError::UnknownTodo(_))
    ));
    assert!(matches!(
        ask("c", "after my run"),
        Err(PlannerError::Waiting(..))
    ));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    // Rejected: the offer stands and nothing runs.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = ask("b", "after my run").unwrap();
    assert!(!record.approved);
    assert!(record.target_title.is_some());
    assert!(fixture.planner.status().assignment.is_none());
    let offered = fixture.planner.standing_choice_for_tests(now).unwrap();
    assert_eq!(offered.candidates.len(), 1);
    // The AI knows what it offered itself, and how to weigh the wish.
    let question = fixture.advisor.saw_question.lock().clone();
    for part in [
        "the user has not started one",
        "The app offers now (\"why these\")",
        "(id a), 45 min: deadline",
        "life rules say this to-do is always fine",
        "after my run",
    ] {
        assert!(question.contains(part), "{part}: {question}");
    }
    // Approved: it starts at once for the AI's minutes, and "다시 고르기" brings the offer back.
    fixture.advisor.approve.store(true, Ordering::SeqCst);
    assert!(ask("b", "after my run").unwrap().approved);
    let running = fixture.planner.status().assignment.unwrap();
    assert_eq!(running.todo_id.as_deref(), Some("b"));
    assert_eq!(running.until, Some(now + chrono::Duration::minutes(30)));
    fixture.planner.choose_again(now).unwrap();
    let offered = fixture.planner.standing_choice_for_tests(now).unwrap();
    let ids: Vec<&str> = offered
        .candidates
        .iter()
        .map(|candidate| candidate.todo_id.as_str())
        .collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn the_user_picks_a_to_do_from_the_start_and_the_ai_decides() {
    let fixture = harness(true, &["a", "b"]);
    let now = Utc::now();
    let ask = |reason: &str| {
        let request = ChangeKind::SwitchTodo {
            todo_id: "b".into(),
        };
        fixture
            .planner
            .request_about_offer(now, None, request, reason, true)
    };
    assert!(matches!(ask(""), Err(PlannerError::ReasonTooShort)));
    // Rejected: nothing runs and nothing is offered.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    assert!(!ask("after my run").unwrap().approved);
    let status = fixture.planner.status();
    assert!(status.assignment.is_none() && status.choice.is_none());
    let question = fixture.advisor.saw_question.lock().clone();
    assert!(question.contains("has offered nothing yet"), "{question}");
    assert!(!question.contains("The app offers now"), "{question}");
    // Approved: it starts at once, and "다시 고르기" goes back to the start screen.
    fixture.advisor.approve.store(true, Ordering::SeqCst);
    assert!(ask("after my run").unwrap().approved);
    let running = fixture.planner.status().assignment.unwrap();
    assert_eq!(running.todo_id.as_deref(), Some("b"));
    assert!(running.choice.unwrap().without_offer);
    fixture.planner.choose_again(now).unwrap();
    let status = fixture.planner.status();
    assert!(status.assignment.is_none() && status.choice.is_none());
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 0);
}

#[test]
fn an_always_allowed_to_do_starts_without_the_ai() {
    let fixture = harness(true, &["a", "b", "c"]);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.always_allowed = ["b", "c", "gone"].map(String::from).into();
            config.todos[1].estimate_minutes = Some(20);
            config.todos[2].after = vec!["a".into()];
        })
        .unwrap();
    // The AI would refuse, and cannot even be asked.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    fixture.advisor.fail.store(true, Ordering::SeqCst);
    let now = Utc::now();
    let start = |todo_id: &str| {
        let request = ChangeKind::SwitchTodo {
            todo_id: todo_id.into(),
        };
        fixture
            .planner
            .request_about_offer(now, None, request, "", true)
    };
    let allowed = fixture.planner.status().always_allowed;
    assert_eq!(allowed, ["b", "c"].map(String::from).into());
    // One that waits for another to-do still waits, and the others need a reason.
    assert!(matches!(start("c"), Err(PlannerError::Waiting(..))));
    assert!(matches!(start("a"), Err(PlannerError::ReasonTooShort)));
    assert!(start("b").unwrap().approved);
    let running = fixture.planner.status().assignment.unwrap();
    assert_eq!(running.todo_id.as_deref(), Some("b"));
    assert_eq!(running.until, Some(now + chrono::Duration::minutes(20)));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    // The window checks watch it like any other to-do.
    assert!(fixture.focus.state().session_active);
}

#[test]
fn the_pick_question_tells_what_was_turned_down_and_that_nobody_reviewed_it() {
    let at = Utc::now();
    let offer = |offered: &str, reason: &str| crate::choice::TurnedDown {
        at,
        offered: offered.into(),
        reason: reason.into(),
    };
    let question = |turned_down: Option<&crate::choice::TurnedDown>,
                    turned_down_before: &[crate::choice::TurnedDown]| {
        crate::advisor::pick_text(&PickRequest {
            now: at,
            instructions: "",
            now_local: "",
            life_rules: "",
            open: &[],
            recently_done: &[],
            previous: None,
            history: "",
            turned_down,
            turned_down_before,
            appointments: &[],
            situation: "",
            time: &Default::default(),
        })
    };
    let before = [offer("\"A\"", "no laptop")];
    assert!(!question(None, &[]).contains("reason"));
    let text = question(Some(&offer("\"B\"", "bored")), &before);
    assert!(text.contains("offered just now (\"B\")"), "{text}");
    assert!(text.contains("Nobody has reviewed this reason"), "{text}");
    assert!(text.contains("| \"A\" | reason: \"no laptop\""), "{text}");
    // An ordinary pick knows it too.
    let text = question(None, &before);
    assert!(!text.contains("offered just now"), "{text}");
    assert!(text.contains("reason: \"no laptop\""), "{text}");
}

fn appointment_change(
    title: &str,
    start: chrono::DateTime<Utc>,
    minutes: i64,
    away: Option<bool>,
) -> TodoChange {
    TodoChange::AddAppointment {
        appointment: AppointmentInput {
            title: title.into(),
            notes: String::new(),
            start,
            end: start + chrono::Duration::minutes(minutes),
            away_from_computer: away,
            repeat_weekdays: Vec::new(),
        },
    }
}

/// Add an appointment through the review, as the agent does, and return its record.
fn add_appointment(
    fixture: &Harness,
    now: chrono::DateTime<Utc>,
    change: TodoChange,
) -> Result<TodoChangeRecord, PlannerError> {
    let record = fixture
        .planner
        .review_todo_change(now, change, "", "to-do tab")?;
    if record.approved {
        apply_writes(fixture, fixture.planner.writes_for(&record));
    }
    Ok(record)
}

#[test]
fn nothing_is_done_away_from_the_computer_any_more() {
    // Whatever the AI or an older to-do says, a task never locks the computer.
    let fixture = harness(true, &["sleep"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[0].away_from_computer = Some(true))
        .unwrap();
    fixture.advisor.judges_away.store(true, Ordering::SeqCst);
    let now = Utc::now();
    let assignment = fixture.planner.assign(now).unwrap();
    assert!(!assignment.away_from_computer);
    fixture
        .planner
        .request_change(now, ChangeKind::Extend { minutes: 30 }, "I want to go on")
        .unwrap();
    assert!(!fixture.advisor.saw_current_away.load(Ordering::SeqCst));
    // A new to-do is not marked either, whatever the AI or the user says.
    let record = fixture
        .planner
        .review_todo_change(now, add("go running"), "", "to-do tab")
        .unwrap();
    assert_eq!(record.after.unwrap().away_from_computer, None);
    let record = fixture
        .planner
        .review_todo_change(
            now + chrono::Duration::seconds(1),
            TodoChange::Add {
                todo: ProposalInput {
                    title: "online class".into(),
                    away_from_computer: Some(true),
                    ..Default::default()
                },
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert_eq!(record.after.unwrap().away_from_computer, None);
}

#[test]
fn appointments_are_reviewed_by_the_owners_rules_and_checked() {
    let fixture = harness(true, &["a"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.appointment_rules = "No appointments for games.".into())
        .unwrap();
    let now = Utc::now();
    let start = now + chrono::Duration::hours(2);
    fixture.advisor.judges_away.store(true, Ordering::SeqCst);
    let record = add_appointment(
        &fixture,
        now,
        appointment_change("dentist", start, 60, None),
    )
    .unwrap();
    assert!(record.approved);
    assert_eq!(
        *fixture.advisor.saw_appointment_rules.lock(),
        "No appointments for games."
    );
    assert_eq!(
        *fixture.advisor.saw_instructions.lock(),
        crate::advisor::APPOINTMENT_PROMPT
    );
    let accepted = fixture.planner.appointments(now);
    assert_eq!(accepted.len(), 1);
    // Never away from the computer, whatever the AI thinks: appointments do not lock.
    assert!(!accepted[0].away_from_computer);
    // Overlapping, past, too long, untitled: refused without asking the AI.
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    let later = now + chrono::Duration::seconds(1);
    assert!(matches!(
        add_appointment(
            &fixture,
            later,
            appointment_change("call", start + chrono::Duration::minutes(30), 60, None)
        ),
        Err(PlannerError::AppointmentOverlaps(_))
    ));
    for refused in [
        appointment_change("old", now - chrono::Duration::hours(3), 60, None),
        appointment_change("all week", start + chrono::Duration::hours(2), 3000, None),
        appointment_change(" ", start + chrono::Duration::hours(2), 60, None),
        appointment_change("backwards", start + chrono::Duration::hours(2), -5, None),
    ] {
        assert!(matches!(
            add_appointment(&fixture, later, refused),
            Err(PlannerError::BadAppointment)
        ));
    }
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews);
    // Rejected: nothing is added.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = add_appointment(
        &fixture,
        later,
        appointment_change(
            "gaming night",
            start + chrono::Duration::hours(3),
            60,
            Some(false),
        ),
    )
    .unwrap();
    assert!(!record.approved);
    assert_eq!(fixture.planner.appointments(now).len(), 1);
    // Removing needs no AI.
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    let record = fixture
        .planner
        .review_todo_change(
            later + chrono::Duration::seconds(1),
            TodoChange::RemoveAppointment {
                appointment_id: accepted[0].id.clone(),
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    assert!(fixture.planner.appointments(now).is_empty());
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews);
}

#[test]
fn an_appointment_is_fixed_at_its_time_and_ends_by_itself() {
    let fixture = harness(true, &["a", "b"]);
    let now = Utc::now();
    let start = now + chrono::Duration::minutes(20);
    add_appointment(
        &fixture,
        now,
        appointment_change("meeting", start, 60, Some(true)),
    )
    .unwrap();
    // A task picked before it is cut off at its start, and the AI knows of it.
    let assignment = fixture.planner.assign(now).unwrap();
    assert_eq!(assignment.until, Some(start));
    assert_eq!(*fixture.advisor.saw_appointments.lock(), ["meeting"]);
    // At its start it replaces the task, without a report and without asking the user.
    fixture
        .planner
        .resume(start + chrono::Duration::seconds(5))
        .unwrap();
    let current = fixture.planner.status().assignment.unwrap();
    assert!(current.appointment_id.is_some());
    // It locks nothing; the window checks judge what has to do with it.
    assert!(!current.away_from_computer);
    let checked_task = fixture.focus.state().task;
    assert_eq!(
        Some(fixture.focus.state().task_scope),
        current.appointment_id,
        "an appointment has a name of its own, as a to-do has"
    );
    assert!(
        checked_task.starts_with("meeting") && checked_task.contains("약속과 관계된 일"),
        "{checked_task}"
    );
    // "할 일 받기" during it gives the appointment, not a to-do.
    let picks = fixture.advisor.picks.load(Ordering::SeqCst);
    let again = fixture
        .planner
        .assign(start + chrono::Duration::minutes(10))
        .unwrap();
    assert!(again.appointment_id.is_some());
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), picks);
    // Past its planned end it goes on for the grace time (meetings run late) ...
    fixture
        .planner
        .resume(start + chrono::Duration::minutes(61))
        .unwrap();
    assert!(fixture
        .planner
        .status()
        .assignment
        .is_some_and(|assignment| assignment.appointment_id.is_some()));
    // ... then it ends by itself: the user asks for the next task, and may ask to extend it.
    let after_grace = start + chrono::Duration::minutes(60 + APPOINTMENT_GRACE_MINUTES + 1);
    fixture.planner.resume(after_grace).unwrap();
    assert!(fixture.planner.status().assignment.is_none());
    assert!(fixture.planner.waiting_for_task());
    let offer = fixture.planner.extension_offer(after_grace).unwrap();
    assert_eq!(offer.appointment.title, "meeting");
}

#[test]
fn what_holds_until_a_task_ends_is_kept_under_a_name_no_other_task_has() {
    let fixture = harness(true, &["a"]);
    let to_do = fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(to_do.scope(), "a");
    let appointment = |appointment_id: &str| crate::Assignment {
        todo_id: None,
        appointment_id: Some(appointment_id.into()),
        ..to_do.clone()
    };
    let off_the_list = |minutes: i64| crate::Assignment {
        todo_id: None,
        at: to_do.at + chrono::Duration::minutes(minutes),
        ..to_do.clone()
    };
    let scopes = [
        to_do.scope(),
        appointment("clinic").scope(),
        appointment("class@2026-12-28").scope(),
        appointment("class@2026-12-29").scope(),
        off_the_list(0).scope(),
        off_the_list(5).scope(),
    ];
    let different: std::collections::HashSet<&String> = scopes.iter().collect();
    assert_eq!(different.len(), scopes.len(), "{scopes:?}");
    // A pause does not end the task: its name stays.
    let paused = crate::Assignment {
        paused_since: Some(Utc::now()),
        ..off_the_list(0)
    };
    assert_eq!(paused.scope(), off_the_list(0).scope());
}

#[test]
fn a_repeating_appointment_takes_place_on_its_weekdays_and_one_day_can_be_skipped() {
    let fixture = harness(true, &["a", "b"]);
    let now = Utc::now();
    let start = now + chrono::Duration::minutes(20);
    let every_day = match appointment_change("class", start, 60, None) {
        TodoChange::AddAppointment { mut appointment } => {
            appointment.repeat_weekdays = vec![6, 0, 1, 2, 3, 4, 5, 5];
            TodoChange::AddAppointment { appointment }
        }
        _ => unreachable!(),
    };
    let record = add_appointment(&fixture, now, every_day).unwrap();
    let series = record.appointment.unwrap();
    // Kept once on the list, with its days in order.
    assert_eq!(series.repeat_weekdays, [0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(fixture.planner.config_store().get().appointments.len(), 1);
    // Listed once per day for the coming week, at the same time.
    let occurrences = fixture.planner.appointments(now);
    assert!(occurrences.len() >= 7, "{}", occurrences.len());
    for (day, occurrence) in occurrences.iter().enumerate() {
        assert_eq!(series_id(&occurrence.id), series.id);
        assert_eq!(occurrence.start, start + chrono::Duration::days(day as i64));
    }
    // Another appointment at its time on a later day overlaps it.
    let overlapping = add_appointment(
        &fixture,
        now,
        appointment_change("lunch", start + chrono::Duration::days(3), 30, None),
    );
    assert!(
        matches!(overlapping, Err(PlannerError::AppointmentOverlaps(title)) if title == "class")
    );
    // It runs today, and again tomorrow after today's has ended.
    fixture
        .planner
        .resume(start + chrono::Duration::seconds(5))
        .unwrap();
    let today = fixture
        .planner
        .status()
        .assignment
        .unwrap()
        .appointment_id
        .unwrap();
    assert_eq!(today, occurrences[0].id);
    let tomorrow_start = start + chrono::Duration::days(1);
    fixture
        .planner
        .resume(tomorrow_start - chrono::Duration::hours(2))
        .unwrap();
    assert!(fixture.planner.status().assignment.is_none());
    fixture
        .planner
        .resume(tomorrow_start + chrono::Duration::seconds(5))
        .unwrap();
    let tomorrow = fixture
        .planner
        .status()
        .assignment
        .unwrap()
        .appointment_id
        .unwrap();
    assert_eq!(tomorrow, occurrences[1].id);
    // Skipping the day after tomorrow takes only that day off; the list stays as it is.
    let skipped = occurrences[2].id.clone();
    let record = fixture
        .planner
        .review_todo_change(
            now,
            TodoChange::RemoveAppointment {
                appointment_id: skipped.clone(),
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    assert!(fixture.planner.writes_for(&record).is_empty());
    let left: Vec<String> = fixture
        .planner
        .appointments(now)
        .into_iter()
        .map(|appointment| appointment.id)
        .collect();
    assert!(!left.contains(&skipped));
    assert!(left.contains(&occurrences[3].id));
    assert_eq!(fixture.planner.config_store().get().appointments.len(), 1);
    // Editing a day of it edits the appointment on the list.
    let record = add_appointment(
        &fixture,
        now,
        edit_appointment(&occurrences[3].id, "evening class", start, 60),
    )
    .unwrap();
    match &record.change {
        TodoChange::EditAppointment { appointment_id, .. } => {
            assert_eq!(appointment_id, &series.id)
        }
        _ => unreachable!(),
    }
    // Removing it by its own id removes every day.
    add_appointment(
        &fixture,
        now,
        TodoChange::RemoveAppointment {
            appointment_id: series.id.clone(),
        },
    )
    .unwrap();
    assert!(fixture.planner.config_store().get().appointments.is_empty());
}

#[test]
fn appointments_overlap_on_any_day_they_both_take_place() {
    use chrono::TimeZone;
    let monday = chrono::Local
        .with_ymd_and_hms(2026, 11, 2, 15, 0, 0)
        .unwrap()
        .with_timezone(&Utc);
    let at = |days: i64, minutes: i64, repeat_weekdays: &[u8]| crate::Appointment {
        id: String::new(),
        title: String::new(),
        notes: String::new(),
        start: monday + chrono::Duration::days(days) + chrono::Duration::minutes(minutes),
        end: monday + chrono::Duration::days(days) + chrono::Duration::minutes(minutes + 60),
        away_from_computer: false,
        repeat_weekdays: repeat_weekdays.to_vec(),
    };
    let once = at(0, 0, &[]);
    assert!(once.overlaps(&at(0, 30, &[])));
    // One right after the other, and the same time on another day.
    assert!(!once.overlaps(&at(0, 60, &[])));
    assert!(!once.overlaps(&at(1, 0, &[])));
    // A single one weeks after a repeating one began, on its weekday or not; either way round.
    let weekly = at(0, 0, &[0]);
    assert!(weekly.overlaps(&at(28, 30, &[])) && at(28, 30, &[]).overlaps(&weekly));
    assert!(!weekly.overlaps(&at(29, 30, &[])));
    assert!(!weekly.overlaps(&at(-7, 0, &[])));
    // Two repeating ones share a weekday or not.
    assert!(weekly.overlaps(&at(2, 0, &[0, 2])));
    assert!(!weekly.overlaps(&at(2, 0, &[2])));
}

#[test]
fn an_appointment_scheduled_without_the_ai_is_checked_again_when_it_is_confirmed() {
    // The owner: "약속에도 AI 없이 하기 넣어줘 일단 디폴트는 1시간 1번으로 해줄래?"
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let start = now + chrono::Duration::hours(3);
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let refused = add_appointment(
        &fixture,
        now,
        appointment_change("dentist", start, 60, None),
    )
    .unwrap();
    assert!(!refused.approved);
    let dentist = refused.appointment.clone().unwrap();
    fixture
        .planner
        .mark_scheduled(&refused.id, "update-1")
        .unwrap();
    let hindrance = |at, update_id: &str, appointment: &crate::Appointment| {
        fixture
            .planner
            .appointment_hindrance(at, update_id, appointment)
    };
    assert_eq!(hindrance(now, "update-1", &dentist), None);
    // Its time went by before the user answered.
    assert_eq!(
        hindrance(dentist.end, "update-1", &dentist),
        Some(AppointmentHindrance::Over)
    );
    // Another appointment took its time meanwhile.
    let mut lunch = dentist.clone();
    lunch.id = "lunch".into();
    lunch.title = "lunch".into();
    fixture
        .planner
        .config_store()
        .update(|config| config.appointments.push(lunch.clone()))
        .unwrap();
    assert_eq!(
        hindrance(now, "update-1", &dentist),
        Some(AppointmentHindrance::Overlaps("lunch".into()))
    );
    // An edit does not overlap the appointment it edits, and needs it on the list.
    let edited = fixture
        .planner
        .review_todo_change(
            // A record's id is its moment.
            now + chrono::Duration::seconds(1),
            TodoChange::EditAppointment {
                appointment_id: "lunch".into(),
                appointment: match appointment_change("long lunch", start, 90, None) {
                    TodoChange::AddAppointment { appointment } => appointment,
                    _ => unreachable!(),
                },
            },
            "it takes longer",
            "to-do tab",
        )
        .unwrap();
    assert!(!edited.approved);
    let long_lunch = edited.appointment.clone().unwrap();
    fixture
        .planner
        .mark_scheduled(&edited.id, "update-2")
        .unwrap();
    assert_eq!(hindrance(now, "update-2", &long_lunch), None);
    fixture
        .planner
        .config_store()
        .update(|config| config.appointments.clear())
        .unwrap();
    assert_eq!(
        hindrance(now, "update-2", &long_lunch),
        Some(AppointmentHindrance::Gone)
    );

    // The questions must end before the appointment does, unless it comes again.
    let TodoChange::AddAppointment { mut appointment } =
        appointment_change("dentist", start, 60, None)
    else {
        unreachable!()
    };
    assert!(!appointment.over_before_confirmed(now, (3600, 1)));
    assert!(appointment.over_before_confirmed(now, (2 * 3600, 3)));
    appointment.repeat_weekdays = vec![0];
    assert!(!appointment.over_before_confirmed(now, (2 * 3600, 3)));
}

#[test]
fn the_owner_chooses_whether_the_ai_reviews_adding_and_removing_appointments() {
    // The owner: "약속 추가, 제거 시에 AI가 판정할지도 설정 … 할 수 있도록".
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let start = now + chrono::Duration::hours(3);
    // By default an appointment is reviewed (here refused), its removal is not.
    assert!(crate::TodoReviews::default().appointment_add);
    assert!(!crate::TodoReviews::default().appointment_remove);
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let refused = add_appointment(
        &fixture,
        now,
        appointment_change("dentist", start, 60, None),
    )
    .unwrap();
    assert!(!refused.approved);
    // Turned off: the appointment is taken at once.
    fixture
        .planner
        .config_store()
        .update(|config| config.todo_reviews.appointment_add = false)
        .unwrap();
    let added = add_appointment(
        &fixture,
        now,
        appointment_change("dentist", start, 60, None),
    )
    .unwrap();
    assert!(added.approved && !added.ai_failed, "{}", added.reply);
    assert!(
        added.reply.contains("AI 심사를 꺼 두어서"),
        "{}",
        added.reply
    );
    let appointment_id = fixture.planner.config_store().get().appointments[0]
        .id
        .clone();
    let remove = || TodoChange::RemoveAppointment {
        appointment_id: appointment_id.clone(),
    };
    // Removing goes to the AI only once its review is on, and only in strict mode.
    fixture
        .planner
        .config_store()
        .update(|config| config.todo_reviews.appointment_remove = true)
        .unwrap();
    let outside = fixture
        .planner
        .todo_change_without_review(now, remove(), "", "to-do tab")
        .unwrap();
    assert!(outside.approved, "{}", outside.reply);
    let reviewed = fixture
        .planner
        .review_todo_change(now, remove(), "I'd rather play", "to-do tab")
        .unwrap();
    assert!(!reviewed.approved, "{}", reviewed.reply);
    assert_eq!(reviewed.reply, "no");
    fixture.advisor.approve.store(true, Ordering::SeqCst);
    add_appointment(&fixture, now, remove()).unwrap();
    assert!(fixture.planner.config_store().get().appointments.is_empty());
}

fn edit_appointment(
    appointment_id: &str,
    title: &str,
    start: chrono::DateTime<Utc>,
    minutes: i64,
) -> TodoChange {
    match appointment_change(title, start, minutes, None) {
        TodoChange::AddAppointment { appointment } => TodoChange::EditAppointment {
            appointment_id: appointment_id.into(),
            appointment,
        },
        _ => unreachable!(),
    }
}

#[test]
fn an_appointment_is_edited_by_the_ai_in_strict_mode_and_at_once_outside_it() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let start = now + chrono::Duration::minutes(20);
    add_appointment(
        &fixture,
        now,
        appointment_change("meeting", start, 60, None),
    )
    .unwrap();
    add_appointment(
        &fixture,
        now + chrono::Duration::seconds(1),
        appointment_change("class", start + chrono::Duration::hours(3), 60, None),
    )
    .unwrap();
    let meeting_id = fixture.planner.appointments(now)[0].id.clone();
    // Strict mode: the AI decides, seeing the appointment the edit replaces and the others
    // (not the replaced one). Moving it over its own old time is no overlap.
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    let moved = start + chrono::Duration::minutes(30);
    let record = add_appointment(
        &fixture,
        now + chrono::Duration::seconds(2),
        edit_appointment(&meeting_id, "meeting moved", moved, 60),
    )
    .unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews + 1);
    assert_eq!(
        fixture.advisor.saw_replaced.lock().as_deref(),
        Some("meeting")
    );
    assert_eq!(*fixture.advisor.saw_other_appointments.lock(), ["class"]);
    assert_eq!(record.appointment_before.as_ref().unwrap().title, "meeting");
    let appointments = fixture.planner.appointments(now);
    assert_eq!(appointments.len(), 2);
    assert_eq!(appointments[0].id, meeting_id);
    assert_eq!(appointments[0].title, "meeting moved");
    assert_eq!(appointments[0].start, moved);
    // Rejected: it stays as it was.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = add_appointment(
        &fixture,
        now + chrono::Duration::seconds(3),
        edit_appointment(&meeting_id, "gaming", moved, 90),
    )
    .unwrap();
    assert!(!record.approved);
    assert_eq!(fixture.planner.appointments(now)[0].title, "meeting moved");
    // Another appointment's time is never taken, and an unknown one cannot be edited.
    assert!(matches!(
        add_appointment(
            &fixture,
            now + chrono::Duration::seconds(4),
            edit_appointment(&meeting_id, "meeting", start + chrono::Duration::hours(3), 30),
        ),
        Err(PlannerError::AppointmentOverlaps(title)) if title == "class"
    ));
    assert!(matches!(
        add_appointment(
            &fixture,
            now + chrono::Duration::seconds(5),
            edit_appointment("nope", "meeting", start, 30),
        ),
        Err(PlannerError::UnknownAppointment(_))
    ));
    // Outside strict mode: applied at once, without the AI.
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    let record = fixture
        .planner
        .todo_change_without_review(
            now + chrono::Duration::seconds(6),
            edit_appointment(&meeting_id, "meeting", start, 60),
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    assert_eq!(fixture.planner.appointments(now)[0].start, start);
    // An appointment that runs now runs on its new times once edited.
    let during = start + chrono::Duration::minutes(10);
    fixture.planner.resume(during).unwrap();
    assert!(fixture
        .planner
        .status()
        .assignment
        .is_some_and(
            |assignment| assignment.appointment_id.as_deref() == Some(meeting_id.as_str())
        ));
    let record = fixture
        .planner
        .todo_change_without_review(
            during,
            edit_appointment(&meeting_id, "meeting", start, 120),
            "",
            "to-do tab",
        )
        .unwrap();
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    fixture
        .planner
        .appointment_edited(during, &meeting_id)
        .unwrap();
    let running = fixture.planner.status().assignment.unwrap();
    assert_eq!(running.appointment_id.as_deref(), Some(meeting_id.as_str()));
    assert_eq!(
        running.until,
        Some(start + chrono::Duration::minutes(120 + APPOINTMENT_GRACE_MINUTES))
    );
    // Moved to later: it ends now and starts at its new time.
    let record = fixture
        .planner
        .todo_change_without_review(
            during,
            edit_appointment(
                &meeting_id,
                "meeting",
                start + chrono::Duration::minutes(60),
                60,
            ),
            "",
            "to-do tab",
        )
        .unwrap();
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    fixture
        .planner
        .appointment_edited(during, &meeting_id)
        .unwrap();
    assert!(fixture
        .planner
        .status()
        .assignment
        .is_none_or(|assignment| assignment.appointment_id.is_none()));
}

#[test]
fn an_appointment_is_extended_only_with_an_approved_reason() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let start = now + chrono::Duration::minutes(5);
    add_appointment(
        &fixture,
        now,
        appointment_change("meeting", start, 60, Some(true)),
    )
    .unwrap();
    let ended = start + chrono::Duration::minutes(60 + APPOINTMENT_GRACE_MINUTES);
    let after = ended + chrono::Duration::minutes(2);
    fixture
        .planner
        .resume(start + chrono::Duration::minutes(1))
        .unwrap();
    fixture.planner.resume(after).unwrap();
    let appointment_id = fixture
        .planner
        .extension_offer(after)
        .unwrap()
        .appointment
        .id;
    let extend = |minutes| ChangeKind::ExtendAppointment {
        appointment_id: appointment_id.clone(),
        minutes,
    };
    // Checked before the AI: a reason, a sensible length.
    assert!(matches!(
        fixture.planner.check_change(after, &extend(30), "hm"),
        Err(PlannerError::ReasonTooShort)
    ));
    assert!(matches!(
        fixture
            .planner
            .check_change(after, &extend(1000), "the meeting still runs"),
        Err(PlannerError::BadExtension)
    ));
    // Rejected: it stays ended.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = fixture
        .planner
        .request_change(after, extend(30), "I want more time")
        .unwrap();
    assert!(!record.approved);
    assert!(fixture.planner.status().assignment.is_none());
    // Approved: it runs again, until the extension ends (the review gave 30 minutes).
    fixture.advisor.approve.store(true, Ordering::SeqCst);
    fixture
        .planner
        .request_change(after, extend(45), "the meeting is still going on")
        .unwrap();
    let assignment = fixture.planner.status().assignment.unwrap();
    assert!(assignment.appointment_id.is_some());
    assert_eq!(
        assignment.until,
        Some(after + chrono::Duration::minutes(30))
    );
    // Too late to extend: half an hour after it ended there is no offer.
    fixture
        .planner
        .resume(after + chrono::Duration::minutes(31 + APPOINTMENT_GRACE_MINUTES))
        .unwrap();
    assert!(matches!(
        fixture.planner.check_change(
            after + chrono::Duration::minutes(31 + APPOINTMENT_GRACE_MINUTES),
            &extend(30),
            "the meeting still runs"
        ),
        Err(PlannerError::BadExtension)
    ));
}

#[test]
fn an_appointment_left_early_does_not_start_again() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let start = now + chrono::Duration::minutes(5);
    add_appointment(
        &fixture,
        now,
        appointment_change("lecture", start, 90, Some(false)),
    )
    .unwrap();
    let during = start + chrono::Duration::minutes(10);
    fixture.planner.resume(during).unwrap();
    assert!(fixture
        .planner
        .status()
        .assignment
        .unwrap()
        .appointment_id
        .is_some());
    fixture
        .planner
        .request_change(during, ChangeKind::Done, "the lecture was cancelled")
        .unwrap();
    fixture
        .planner
        .resume(during + chrono::Duration::seconds(20))
        .unwrap();
    assert!(fixture.planner.status().assignment.is_none());
    let next = fixture
        .planner
        .assign(during + chrono::Duration::minutes(1))
        .unwrap();
    assert!(next.appointment_id.is_none());
}

#[test]
fn a_task_an_older_version_stopped_stays_paused() {
    // planner_state.json as rc.95 left it after "사용 중지" during a running task.
    let now = Utc::now();
    let paused_at = now - chrono::Duration::hours(8);
    let state: PlannerState = serde_json::from_value(serde_json::json!({
        "assignment": {
            "todo_id": "a",
            "task": "work on a",
            "why": "",
            "source": "planner",
            "at": paused_at - chrono::Duration::minutes(20),
            "until": paused_at + chrono::Duration::minutes(40),
            "paused_since": paused_at,
        },
        "stopped_at": paused_at,
        "stop_paused_task": true,
    }))
    .unwrap();
    let fixture = harness_with_state(true, &["a"], JsonStore::in_memory(state));
    fixture.planner.resume(now).unwrap();
    assert!(fixture.planner.paused());
    assert!(!fixture.planner.report_due(now));
    assert!(!fixture.focus.state().session_active);
    // "다시 시작" goes on with it, the eight hours added to its end.
    let back = fixture.planner.unpause(now).unwrap();
    assert!(back.paused_since.is_none());
    assert!(back.until.unwrap() > now + chrono::Duration::minutes(39));
    assert!(fixture.focus.state().session_active);
}

#[test]
fn reports_about_the_to_do_itself_use_the_completion_instruction() {
    let fixture = harness(true, &["a", "b", "c"]);
    let mut now = Utc::now();
    fixture.planner.assign(now).unwrap();
    // "끝냈다", and the reports about an offered to-do: the completion instruction.
    for request in [
        ChangeKind::Done,
        ChangeKind::AlreadyDone,
        ChangeKind::Changed,
    ] {
        now += chrono::Duration::minutes(1);
        let reason = "the report's reason";
        if request == ChangeKind::Done {
            fixture
                .planner
                .request_change(now, request.clone(), reason)
                .unwrap();
        } else {
            fixture.planner.offer(now).unwrap();
            let offered = fixture.planner.standing_choice_for_tests(now).unwrap();
            fixture
                .planner
                .request_about_offer(
                    now,
                    Some(&offered.candidates[0].todo_id),
                    request.clone(),
                    reason,
                    true,
                )
                .unwrap();
        }
        assert_eq!(
            *fixture.advisor.saw_instructions.lock(),
            crate::advisor::COMPLETION_PROMPT,
            "{request:?}"
        );
    }
    // Doing something else right now: the change review instruction.
    now += chrono::Duration::minutes(1);
    if fixture.planner.status().assignment.is_none() {
        fixture.planner.assign(now).unwrap();
    }
    let _ = fixture.planner.request_change(
        now,
        ChangeKind::SwitchFree {
            task: "Have dinner".into(),
        },
        "dinner time now",
    );
    assert_eq!(
        *fixture.advisor.saw_instructions.lock(),
        crate::advisor::REVIEW_PROMPT
    );
    // An owner's change review written before the two were apart still judges the reports,
    // until the owner writes a completion instruction.
    let mut instructions = PlannerInstructions {
        change_review: "The owner's own review.".into(),
        ..Default::default()
    };
    assert_eq!(
        instructions.completion_review_or_default(),
        "The owner's own review."
    );
    instructions.completion_review = "The owner's completion review.".into();
    assert_eq!(
        instructions.completion_review_or_default(),
        "The owner's completion review."
    );
    assert_eq!(
        PlannerInstructions::default().completion_review_or_default(),
        crate::advisor::COMPLETION_PROMPT
    );
}

#[test]
fn what_is_awaited_becomes_a_to_do_when_it_arrives_or_on_its_day() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let today = now.with_timezone(&chrono::Local).date_naive();
    let check_on = today + chrono::Duration::days(3);
    // A title of one letter is refused.
    assert!(fixture.planner.add_waiting(now, "x", "", check_on).is_err());
    fixture
        .planner
        .add_waiting(now, "Reply from the landlord", "about the lease", check_on)
        .unwrap();
    fixture
        .planner
        .add_waiting(
            now + chrono::Duration::seconds(1),
            "Parcel from the shop",
            "",
            check_on,
        )
        .unwrap();
    // Waiting items are never to-dos: the AI is not shown them.
    assert_eq!(fixture.planner.status().waiting.len(), 2);
    assert!(fixture
        .planner
        .status()
        .open_todos
        .iter()
        .all(|todo| !todo.title.contains("landlord")));
    // Arrived: dealing with it becomes a to-do.
    let parcel = fixture.planner.status().waiting[1].id.clone();
    match fixture
        .planner
        .end_waiting(now, &parcel, true)
        .unwrap()
        .as_slice()
    {
        [TodoListWrite::Put(todo)] => assert_eq!(todo.title, "처리하기: Parcel from the shop"),
        other => panic!("{other:?}"),
    }
    assert!(fixture.planner.end_waiting(now, &parcel, true).is_err());
    // Before its day it stays; on its day it becomes a to-do to check on it.
    assert!(fixture.planner.waiting_due(now).unwrap().is_empty());
    let check_day = check_on
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .with_timezone(&Utc);
    match fixture.planner.waiting_due(check_day).unwrap().as_slice() {
        [TodoListWrite::Put(todo)] => {
            assert_eq!(todo.title, "확인하기: Reply from the landlord");
            assert_eq!(todo.deadline, Some(check_on));
            assert!(todo.notes.contains("about the lease"), "{}", todo.notes);
        }
        other => panic!("{other:?}"),
    }
    assert!(fixture.planner.status().waiting.is_empty());
}

#[test]
fn extending_a_task_uses_its_own_instruction_and_moves_the_end() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    let assignment = fixture.planner.assign(now).unwrap();
    let until = assignment.until.unwrap();
    // Before the end: the end moves by what the review gave (the fake gives 30).
    fixture
        .planner
        .request_change(
            now,
            ChangeKind::Extend { minutes: 45 },
            "almost done with the draft",
        )
        .unwrap();
    assert_eq!(
        *fixture.advisor.saw_instructions.lock(),
        crate::advisor::EXTENSION_PROMPT
    );
    let extended = fixture.planner.status().assignment.unwrap().until.unwrap();
    assert_eq!(extended, until + chrono::Duration::minutes(30));
    // After the time is up, more time is accepted instead of a report, counted from now.
    let late = extended + chrono::Duration::minutes(10);
    fixture
        .planner
        .request_change(
            late,
            ChangeKind::Extend { minutes: 20 },
            "one more section to write",
        )
        .unwrap();
    assert_eq!(
        fixture.planner.status().assignment.unwrap().until,
        Some(late + chrono::Duration::minutes(20))
    );
    // Out of range: refused before the AI.
    assert!(matches!(
        fixture
            .planner
            .check_change(late, &ChangeKind::Extend { minutes: 1 }, "just a bit"),
        Err(PlannerError::BadTaskExtension)
    ));
}

#[test]
fn an_approved_done_can_add_a_follow_up_and_set_steps() {
    let fixture = harness(true, &["mail", "b"]);
    let now = Utc::now();
    fixture.planner.assign(now).unwrap();
    *fixture.advisor.list_changes.lock() = vec![
        ListChange {
            action: "add".into(),
            title: "Reply to the mail".into(),
            constraints: "Not before 2030-01-03".into(),
            ..Default::default()
        },
        ListChange {
            action: "set_notes".into(),
            todo_id: "b".into(),
            working_notes: "started".into(),
            steps: vec!["outline".into(), "draft".into()],
            ..Default::default()
        },
        // Dropped: names no open to-do, or repeats a title.
        ListChange {
            action: "remove".into(),
            todo_id: "nope".into(),
            ..Default::default()
        },
        ListChange {
            action: "add".into(),
            title: "title b".into(),
            ..Default::default()
        },
    ];
    let record = fixture
        .planner
        .request_change(now, ChangeKind::Done, "read the mail, reply in two days")
        .unwrap();
    assert!(record.approved);
    assert_eq!(
        record.list_summary,
        ["추가: Reply to the mail", "메모와 단계: title b"]
    );
    assert_eq!(record.list_writes.len(), 1);
    apply_writes(&fixture, record.list_writes.clone());
    assert!(fixture
        .planner
        .open_todos()
        .iter()
        .any(|todo| todo.title == "Reply to the mail" && todo.constraints.contains("2030-01-03")));
    assert_eq!(
        fixture.planner.status().task_notes["b"].steps.len(),
        2,
        "the steps were set"
    );
    // A rejected request changes nothing in the list.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    fixture.planner.assign(now).unwrap();
    let rejected = fixture
        .planner
        .request_change(now, ChangeKind::Extend { minutes: 30 }, "bored of it")
        .unwrap();
    assert!(rejected.list_writes.is_empty());
}

#[test]
fn the_user_pauses_a_task_and_its_time_stands_still_until_they_go_on() {
    let fixture = harness(true, &["a"]);
    let start = Utc::now();
    let assignment = fixture.planner.assign(start).unwrap();
    let planned_end = assignment.until.unwrap();
    // Paused four minutes in: even past the planned end, the time is not up, and the agent's
    // rounds do not end the pause.
    let paused = fixture
        .planner
        .pause(start + chrono::Duration::minutes(4))
        .unwrap();
    assert_eq!(
        paused.paused_since,
        Some(start + chrono::Duration::minutes(4))
    );
    // Paused: the agent covers the screen (machine::lockdown).
    assert!(fixture.planner.paused());
    fixture
        .planner
        .resume(planned_end + chrono::Duration::minutes(5))
        .unwrap();
    let still = fixture.planner.status().assignment.unwrap();
    assert!(still.paused_since.is_some());
    assert!(!still.time_is_up(planned_end + chrono::Duration::minutes(5)));
    // Pausing again changes nothing.
    fixture
        .planner
        .pause(start + chrono::Duration::minutes(30))
        .unwrap();
    assert_eq!(
        fixture.planner.status().assignment.unwrap().paused_since,
        Some(start + chrono::Duration::minutes(4))
    );
    // Going on at 64 minutes: the 60 minutes paused are logged and added to the end.
    let back = start + chrono::Duration::minutes(64);
    let running = fixture.planner.unpause(back).unwrap();
    assert!(!fixture.planner.paused());
    assert_eq!(running.paused_since, None);
    assert_eq!(
        running.until,
        Some(planned_end + chrono::Duration::minutes(60))
    );
    let later = back + chrono::Duration::minutes(10);
    let kinds: Vec<(TimetableKind, i64)> = fixture
        .planner
        .timetable(start - chrono::Duration::hours(1), later, later)
        .iter()
        .map(|entry| (entry.kind, (entry.end - entry.start).num_minutes()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (TimetableKind::Task, 4),
            (TimetableKind::Unknown, 60),
            (TimetableKind::Task, 10)
        ]
    );
    // A task whose time is up is reported first.
    let up = running.until.unwrap() + chrono::Duration::minutes(1);
    assert!(matches!(
        fixture.planner.pause(up),
        Err(PlannerError::ReportFirst)
    ));
}

#[test]
fn an_appointment_cannot_be_paused() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    add_appointment(
        &fixture,
        now,
        appointment_change("meeting", now - chrono::Duration::minutes(1), 60, None),
    )
    .unwrap();
    fixture.planner.resume(now).unwrap();
    assert!(fixture
        .planner
        .status()
        .assignment
        .is_some_and(|assignment| assignment.appointment_id.is_some()));
    assert!(matches!(
        fixture.planner.pause(now),
        Err(PlannerError::AppointmentCannotPause)
    ));
}

/// The owner: "이미 처리했어요, 일이 변경되었어요, 다른 일 받기는 일을 하러 들어가서가 아니라
/// 일을 추천해줄 때 유저가 할 수 있는 일".
#[test]
fn an_offered_to_do_already_done_leaves_the_offer_and_the_others_stay() {
    let fixture = harness(true, &["a", "b"]);
    *fixture.advisor.also_offers.lock() = vec!["b".into()];
    // A routine stays on the list, and still leaves the offer.
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[0].repeat = true)
        .unwrap();
    let now = Utc::now();
    fixture.planner.offer(now).unwrap();
    let report = |todo_id: Option<&str>, reason: &str, with_review: bool| {
        fixture.planner.request_about_offer(
            now,
            todo_id,
            ChangeKind::AlreadyDone,
            reason,
            with_review,
        )
    };
    // It names an offered to-do, and in strict mode says when and where.
    assert!(matches!(
        report(None, "yesterday at the lab", true),
        Err(PlannerError::NothingOffered)
    ));
    assert!(matches!(
        report(Some("a"), "", true),
        Err(PlannerError::ReasonTooShort)
    ));
    // Rejected (strict mode): the offer stays as it was.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    assert!(!report(Some("a"), "only half of it", true).unwrap().approved);
    let question = fixture.advisor.saw_question.lock().clone();
    assert!(
        question.contains("the user has not started one"),
        "{question}"
    );
    assert!(question.contains("(to-do id \"a\")"), "{question}");
    assert_eq!(
        fixture
            .planner
            .standing_choice_for_tests(now)
            .unwrap()
            .candidates
            .len(),
        2
    );
    // Outside strict mode it is taken at once, without a reason.
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    assert!(report(Some("a"), "", false).unwrap().approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews);
    let choice = fixture.planner.standing_choice_for_tests(now).unwrap();
    assert_eq!(choice.candidates.len(), 1);
    assert_eq!(choice.candidates[0].todo_id, "b");
    assert!(choice.narrowed);
    let status = fixture.planner.status();
    assert!(status.recent_done.iter().any(|done| done.todo_id == "a"));
    assert_eq!(status.minutes_total.get("a").copied().unwrap_or(0), 0);
    // The last one: nothing is offered any more, so the next offer asks the AI.
    assert!(report(Some("b"), "", false).unwrap().approved);
    assert!(fixture.planner.standing_choice_for_tests(now).is_none());
    let picks = fixture.advisor.picks.load(Ordering::SeqCst);
    fixture.planner.offer(now).unwrap();
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), picks + 1);
}

#[test]
fn an_offered_to_do_that_changed_is_edited_by_the_ai_and_the_offer_ends() {
    let fixture = harness(true, &["a", "b"]);
    let now = Utc::now();
    fixture.planner.offer(now).unwrap();
    *fixture.advisor.list_changes.lock() = vec![
        ListChange {
            action: "edit".into(),
            todo_id: "a".into(),
            deadline: "2030-01-10".into(),
            ..Default::default()
        },
        ListChange {
            action: "add".into(),
            title: "The second half".into(),
            ..Default::default()
        },
    ];
    let report = |reason: &str| {
        fixture
            .planner
            .request_about_offer(now, Some("a"), ChangeKind::Changed, reason, true)
    };
    assert!(matches!(report("no"), Err(PlannerError::ReasonTooShort)));
    let record = report("the advisor moved the deadline to next week").unwrap();
    assert!(record.approved);
    assert_eq!(record.list_writes.len(), 2, "{:?}", record.list_writes);
    // The new to-do goes right after the one the report is about.
    let rank = fixture.planner.open_todos()[0].rank;
    assert!(record.list_writes.iter().any(|write| matches!(
        write,
        TodoListWrite::Put(todo) if todo.rank > rank && todo.rank < rank + 1.0
    )));
    assert!(fixture.planner.standing_choice_for_tests(now).is_none());
    assert!(fixture.planner.status().assignment.is_none());
}

#[test]
fn constraints_are_the_users_and_an_edit_of_the_notes_keeps_them() {
    let fixture = harness(true, &["a"]);
    // The user's own constraints are saved.
    let mine = TodoChange::Add {
        todo: ProposalInput {
            title: "Repaint the fence".into(),
            constraints: "at home, dry weather".into(),
            ..Default::default()
        },
    };
    let record = fixture
        .planner
        .review_todo_change(Utc::now(), mine, "", "to-do tab")
        .unwrap();
    assert_eq!(record.after.unwrap().constraints, "at home, dry weather");

    // An edit of the notes leaves the constraints as they were (no AI rewrites them).
    let new_notes = TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            notes: "now needs the office printer".into(),
            ..Default::default()
        },
    };
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            new_notes,
            "the plan changed at work",
            "to-do tab",
        )
        .unwrap();
    assert_eq!(record.after.as_ref().unwrap().constraints, "");
    let writes = fixture.planner.writes_for(&record);
    let TodoListWrite::Merge { changed_fields, .. } = &writes[0] else {
        panic!("{writes:?}");
    };
    assert!(
        changed_fields.get("constraints").is_none(),
        "{changed_fields:?}"
    );
    assert_eq!(changed_fields["notes"], "now needs the office printer");

    // An edit of the priority only leaves the constraints alone.
    let priority = TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            priority: Some(4),
            ..Default::default()
        },
    };
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            priority,
            "the deadline moved closer",
            "to-do tab",
        )
        .unwrap();
    let writes = fixture.planner.writes_for(&record);
    let TodoListWrite::Merge { changed_fields, .. } = &writes[0] else {
        panic!("{writes:?}");
    };
    assert!(
        !changed_fields.contains_key("constraints"),
        "{changed_fields:?}"
    );
}

#[test]
fn a_question_about_one_to_do_shows_its_notes_the_list_does_not() {
    let mut current = todo("a");
    current.notes = "write the design memo, then commit".into();
    current.constraints = "computer".into();
    let mut target = todo("b");
    target.notes = "call the clinic before 6".into();
    let other = {
        let mut other = todo("c");
        other.notes = "secret details of c".into();
        other
    };
    let open = [current, target, other];
    let assignment = Assignment {
        todo_id: Some("a".into()),
        task: "title a".into(),
        why: String::new(),
        source: AssignmentSource::Planner,
        at: Utc::now(),
        until: None,
        when_time_is_up: WhenTimeIsUp::Reassign,
        away_from_computer: false,
        appointment_id: None,
        open: Vec::new(),
        paused_since: None,
        idle: Vec::new(),
        usage_rules: None,
        choice: None,
    };
    let request = ChangeKind::SwitchTodo {
        todo_id: "b".into(),
    };
    let text = crate::advisor::review_text(&ReviewRequest {
        now: Utc::now(),
        instructions: "",
        now_local: "now",
        life_rules: "",
        current: Some(&assignment),
        offered: None,
        instead_of: None,
        request: &request,
        target_title: Some("title b"),
        reason: "the clinic called",
        open: &open,
        recent_requests: &[],
        history: "",
        notes: None,
        planned_minutes: None,
        elapsed_minutes: 0,
        spent_on_todo_minutes: 0,
        estimate_minutes: None,
    });
    assert!(
        text.contains("The current to-do's notes: write the design memo, then commit"),
        "{text}"
    );
    assert!(
        text.contains("The current to-do's constraints: computer"),
        "{text}"
    );
    assert!(
        text.contains("The to-do they want to switch to's notes: call the clinic before 6"),
        "{text}"
    );
    assert!(!text.contains("secret details of c"), "{text}");
}

#[test]
fn an_older_follow_up_shows_its_date_from_the_notes() {
    let mut older = todo("f");
    older.notes = "reply politely. not before 2030-01-03, after the call".into();
    let content = crate::advisor::question("", &[older], "Now".into());
    let text = content[0]["text"].as_str().unwrap();
    assert!(
        text.contains("| constraints: Not before 2030-01-03"),
        "{text}"
    );
    assert!(!text.contains("reply politely"), "{text}");
}

#[test]
fn a_task_whose_time_is_up_waits_for_a_report() {
    let fixture = harness(true, &["a"]);
    let start = Utc::now();
    let assignment = fixture.planner.assign(start).unwrap();
    let until = assignment.until.unwrap();
    assert!(!fixture
        .planner
        .report_due(until - chrono::Duration::minutes(1)));
    // Time up: the agent covers the screen until the user reports (machine::lockdown).
    assert!(fixture
        .planner
        .report_due(until + chrono::Duration::minutes(1)));
    assert!(fixture
        .planner
        .report_due(until + chrono::Duration::hours(5)));
}

// --- groups and order --------------------------------------------------

/// A harness whose list holds the group "shopping" with "brushes" and "milk", and "draw",
/// which waits for "brushes".
fn shopping_harness() -> Harness {
    let fixture = harness(true, &[]);
    fixture
        .planner
        .config_store()
        .update(|config| {
            let mut shopping = todo("shopping");
            shopping.group = true;
            let mut draw = todo("draw");
            draw.after = vec!["brushes".into()];
            let mut brushes = todo("brushes");
            brushes.parent = Some("shopping".into());
            brushes.rank = 1.0;
            let mut milk = todo("milk");
            milk.parent = Some("shopping".into());
            milk.rank = 2.0;
            config.todos = vec![draw, shopping, brushes, milk];
        })
        .unwrap();
    fixture
}

#[test]
fn a_to_do_that_waits_is_never_assigned() {
    let fixture = shopping_harness();
    // The fake AI picks the first to-do on the list, "draw", which waits for the brushes.
    let refused = fixture.planner.assign(Utc::now());
    assert!(
        matches!(&refused, Err(PlannerError::Waiting(title, blockers))
            if title == "title draw" && blockers == "title brushes"),
        "{refused:?}"
    );
    // Nor can the user switch to it ("brushes" is assigned first).
    fixture
        .planner
        .config_store()
        .update(|config| config.todos.rotate_left(2))
        .unwrap();
    fixture.planner.assign(Utc::now()).unwrap();
    let switch = fixture.planner.check_change(
        Utc::now(),
        &ChangeKind::SwitchTodo {
            todo_id: "draw".into(),
        },
        "the paint is here",
    );
    assert!(
        matches!(switch, Err(PlannerError::Waiting(..))),
        "{switch:?}"
    );
    let group = fixture.planner.check_change(
        Utc::now(),
        &ChangeKind::SwitchTodo {
            todo_id: "shopping".into(),
        },
        "time to shop",
    );
    assert!(
        matches!(group, Err(PlannerError::GroupNotAssignable(..))),
        "{group:?}"
    );
}

#[test]
fn the_ai_sees_groups_waiting_and_deadlines_in_the_list() {
    let fixture = shopping_harness();
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[0].deadline = "2026-12-24".parse().ok())
        .unwrap();
    let text = crate::advisor::question("", &fixture.planner.open_todos(), String::new())[0]
        ["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.contains(
            "[draw] title draw | due 2026-12-24 | priority 3 | waits for: \"title brushes\""
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "[brushes] title brushes | in: title shopping | due 2026-12-24 (\"title draw\" waits \
             for it)"
        ),
        "{text}"
    );
    // The group has no line of its own.
    assert!(!text.contains("[shopping]"), "{text}");
}

#[test]
fn adding_or_removing_an_empty_group_needs_no_ai() {
    let fixture = shopping_harness();
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Add {
                todo: ProposalInput {
                    group: true,
                    ..proposal("Hobbies")
                },
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved, "{}", record.reply);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    let hobbies = record.after.clone().unwrap();
    assert!(hobbies.group);
    apply_writes(&fixture, fixture.planner.writes_for(&record));

    // A group with to-dos inside cannot go.
    let refused = fixture.planner.review_todo_change(
        Utc::now(),
        TodoChange::Remove {
            todo_id: "shopping".into(),
        },
        "",
        "to-do tab",
    );
    assert!(
        matches!(refused, Err(PlannerError::GroupNotEmpty(..))),
        "{refused:?}"
    );
    // An empty one goes at once, without a reason.
    let removed = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Remove {
                todo_id: hobbies.id.clone(),
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(removed.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
}

#[test]
fn moving_within_a_group_needs_no_ai_and_renumbers_it() {
    let fixture = shopping_harness();
    // "milk" before "brushes".
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Move {
                todo_id: "milk".into(),
                parent: Some("shopping".into()),
                before: Some("brushes".into()),
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let open = fixture.planner.open_todos();
    let outline = crate::outline::Outline::new(&open);
    let order: Vec<String> = outline
        .children(Some("shopping"))
        .iter()
        .map(|todo| todo.id.clone())
        .collect();
    assert_eq!(order, ["milk", "brushes"]);
}

#[test]
fn moving_into_another_group_needs_no_ai() {
    let fixture = shopping_harness();
    // An AI that would refuse is never asked.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Move {
                todo_id: "draw".into(),
                parent: Some("shopping".into()),
                before: None,
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    // It goes to the end of the group.
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let open = fixture.planner.open_todos();
    let outline = crate::outline::Outline::new(&open);
    assert_eq!(outline.path_text("draw"), "title shopping");
    let order: Vec<String> = outline
        .children(Some("shopping"))
        .iter()
        .map(|todo| todo.id.clone())
        .collect();
    assert_eq!(order, ["brushes", "milk", "draw"]);
}

#[test]
fn waiting_in_a_loop_or_moving_into_itself_is_refused() {
    let fixture = shopping_harness();
    // "brushes" waiting for "draw", which waits for "brushes".
    let looped = fixture.planner.review_todo_change(
        Utc::now(),
        TodoChange::Edit {
            todo_id: "brushes".into(),
            todo: ProposalInput {
                after: Some(vec!["draw".into()]),
                ..Default::default()
            },
        },
        "the shop needs to see the drawing",
        "to-do tab",
    );
    assert!(
        matches!(looped, Err(PlannerError::WaitingLoop(..))),
        "{looped:?}"
    );
    // A group inside a group inside itself.
    fixture
        .planner
        .config_store()
        .update(|config| {
            let mut inner = todo("inner");
            inner.group = true;
            inner.parent = Some("shopping".into());
            config.todos.push(inner);
        })
        .unwrap();
    let into_itself = fixture.planner.review_todo_change(
        Utc::now(),
        TodoChange::Move {
            todo_id: "shopping".into(),
            parent: Some("inner".into()),
            before: None,
        },
        "",
        "to-do tab",
    );
    assert!(
        matches!(into_itself, Err(PlannerError::IntoItself(..))),
        "{into_itself:?}"
    );
    // Only a group can hold to-dos.
    let into_a_to_do = fixture.planner.review_todo_change(
        Utc::now(),
        TodoChange::Move {
            todo_id: "milk".into(),
            parent: Some("draw".into()),
            before: None,
        },
        "",
        "to-do tab",
    );
    assert!(
        matches!(into_a_to_do, Err(PlannerError::UnknownGroup(..))),
        "{into_a_to_do:?}"
    );
}

#[test]
fn an_edit_of_only_the_group_and_the_order_needs_no_ai() {
    let fixture = shopping_harness();
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Edit {
                todo_id: "milk".into(),
                todo: ProposalInput {
                    parent: Some(String::new()),
                    after: Some(vec!["brushes".into()]),
                    ..Default::default()
                },
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let open = fixture.planner.open_todos();
    let outline = crate::outline::Outline::new(&open);
    assert!(outline.parent("milk").is_none());
    assert_eq!(
        outline
            .blockers("milk")
            .iter()
            .map(|todo| todo.id.as_str())
            .collect::<Vec<_>>(),
        ["brushes"]
    );
    // The form sends every field as it stands; unchanged ones do not make it a review.
    let mut as_it_stands = open
        .iter()
        .find(|todo| todo.id == "brushes")
        .unwrap()
        .clone();
    as_it_stands.priority = 3;
    let form_edit = |title: &str| TodoChange::Edit {
        todo_id: "brushes".into(),
        todo: ProposalInput {
            title: title.into(),
            notes: as_it_stands.notes.clone(),
            priority: Some(as_it_stands.priority),
            repeat: Some(as_it_stands.repeat),
            parent: Some(String::new()),
            ..Default::default()
        },
    };
    let open_now = fixture.planner.open_todos();
    assert!(crate::needs_no_review(
        &form_edit(&as_it_stands.title),
        &open_now
    ));
    // A new title with the move goes to the AI, which needs a reason.
    assert!(!crate::needs_no_review(
        &form_edit("Buy two brushes"),
        &open_now
    ));
    let without_reason = fixture.planner.review_todo_change(
        Utc::now(),
        form_edit("Buy two brushes"),
        "",
        "to-do tab",
    );
    assert!(
        matches!(without_reason, Err(PlannerError::ReasonTooShort)),
        "{without_reason:?}"
    );
}

#[test]
fn a_to_do_the_ai_adds_from_a_report_joins_the_group_of_the_current_one() {
    let fixture = shopping_harness();
    // "brushes" first: the fake AI picks the first to-do.
    fixture
        .planner
        .config_store()
        .update(|config| config.todos.rotate_left(2))
        .unwrap();
    let assignment = fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some("brushes"));
    *fixture.advisor.list_changes.lock() = vec![ListChange {
        action: "add".into(),
        title: "Return the wrong brush".into(),
        ..Default::default()
    }];
    let record = fixture
        .planner
        .request_change(
            Utc::now(),
            ChangeKind::Done,
            "bought them, but one is the wrong size",
        )
        .unwrap();
    assert!(record.approved);
    let added = record
        .list_writes
        .iter()
        .find_map(|write| match write {
            TodoListWrite::Put(todo) => Some(todo.clone()),
            _ => None,
        })
        .expect("the AI's to-do is added");
    assert_eq!(added.parent.as_deref(), Some("shopping"));
}

#[test]
fn drawing_the_order_needs_no_ai() {
    let fixture = shopping_harness();
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    // "milk" to wait for "brushes", as dropped on it in the graph.
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::SetAfter {
                todo_id: "milk".into(),
                after: vec!["brushes".into(), "brushes".into()],
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let open = fixture.planner.open_todos();
    let outline = crate::outline::Outline::new(&open);
    assert_eq!(
        outline
            .blockers("milk")
            .iter()
            .map(|todo| todo.id.as_str())
            .collect::<Vec<_>>(),
        ["brushes"]
    );
    // An arrow taken away: "draw" no longer waits.
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::SetAfter {
                todo_id: "draw".into(),
                after: Vec::new(),
            },
            "",
            "to-do tab",
        )
        .unwrap();
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    let open = fixture.planner.open_todos();
    assert!(crate::outline::Outline::new(&open).is_ready("draw"));
    assert!(record.approved);
    // A loop or an unknown to-do is still refused.
    let looped = fixture.planner.review_todo_change(
        Utc::now(),
        TodoChange::SetAfter {
            todo_id: "brushes".into(),
            after: vec!["milk".into()],
        },
        "",
        "to-do tab",
    );
    assert!(
        matches!(looped, Err(PlannerError::WaitingLoop(..))),
        "{looped:?}"
    );
    let unknown = fixture.planner.review_todo_change(
        Utc::now(),
        TodoChange::SetAfter {
            todo_id: "milk".into(),
            after: vec!["nowhere".into()],
        },
        "",
        "to-do tab",
    );
    assert!(
        matches!(unknown, Err(PlannerError::UnknownTodo(..))),
        "{unknown:?}"
    );
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
}

#[test]
fn a_new_estimate_needs_no_review_and_keeps_the_first_one() {
    let fixture = harness(true, &["a"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.todos[0].estimate_minutes = Some(60))
        .unwrap();
    // An AI that would refuse is never asked.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let estimate = |minutes: u32| TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            estimate_minutes: Some(minutes),
            ..Default::default()
        },
    };
    for minutes in [90, 120] {
        let record = fixture
            .planner
            .review_todo_change(Utc::now(), estimate(minutes), "", "work tab")
            .unwrap();
        assert!(record.approved);
        apply_writes(&fixture, fixture.planner.writes_for(&record));
    }
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    let todo = fixture.planner.open_todos()[0].clone();
    assert_eq!(todo.estimate_minutes, Some(120));
    assert_eq!(todo.first_estimate_minutes, Some(60));
    assert_eq!(todo.estimate_changes, 2);
    assert!(!todo.estimate_by_ai);
}

#[test]
fn going_over_the_estimate_is_recorded_with_its_cause_and_the_done_record_keeps_the_time() {
    let fixture = harness(true, &["a"]);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.todos[0].estimate_minutes = Some(30);
            config.todos[0].first_estimate_minutes = Some(20);
        })
        .unwrap();
    let started = Utc::now() - chrono::Duration::minutes(45);
    fixture.planner.assign(started).unwrap();
    let miss = fixture
        .planner
        .record_estimate_miss(Utc::now(), "a", MissCause::NotSplit)
        .unwrap();
    assert_eq!(
        (miss.estimate_minutes, miss.cause),
        (30, MissCause::NotSplit)
    );
    assert!(miss.spent_minutes >= 44, "{}", miss.spent_minutes);
    assert_eq!(
        fixture
            .planner
            .state_store_for_tests()
            .get()
            .estimate_misses
            .len(),
        1
    );
    assert!(fixture
        .planner
        .record_estimate_miss(Utc::now(), "nowhere", MissCause::Other)
        .is_err());
    // Finished: the record keeps both estimates and the time it took.
    fixture
        .planner
        .request_change(Utc::now(), ChangeKind::Done, "finished it")
        .unwrap();
    let done = fixture.planner.state_store_for_tests().get().done;
    let record = done.last().unwrap();
    assert_eq!(
        (record.estimate_minutes, record.first_estimate_minutes),
        (Some(30), Some(20))
    );
    assert!(record.spent_minutes.unwrap() >= 44);
}

fn step(text: &str, minutes: Option<u32>, done: bool) -> TaskStep {
    TaskStep {
        text: text.into(),
        done,
        minutes,
    }
}

fn part(title: &str, steps: &[TaskStep]) -> SplitPart {
    SplitPart {
        title: title.into(),
        steps: steps.to_vec(),
    }
}

#[test]
fn splitting_into_a_group_needs_no_review_and_takes_the_steps_and_the_current_task_along() {
    let fixture = harness(true, &["a", "x"]);
    let due = chrono::NaiveDate::from_ymd_opt(2030, 1, 31).unwrap();
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.todos[0].estimate_minutes = Some(180);
            config.todos[0].priority = 5;
            config.todos[0].deadline = Some(due);
            config.todos[1].after = vec!["a".into()];
        })
        .unwrap();
    let steps = [
        step("A 조사", Some(30), true),
        step("B 조사", Some(40), false),
        step("A 쓰기", Some(50), false),
        step("검토", Some(20), true),
    ];
    fixture
        .planner
        .put_task_notes(
            "a",
            TaskNotes {
                text: "어디까지 했는지".into(),
                steps: steps.to_vec(),
            },
        )
        .unwrap();
    let started = Utc::now() - chrono::Duration::minutes(30);
    fixture.planner.assign(started).unwrap();
    // An AI that would refuse is never asked.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Split {
                todo_id: "a".into(),
                parts: vec![
                    part("조사", &steps[0..2]),
                    part("", &steps[2..3]),
                    // Every step done: it becomes no to-do.
                    part("", &steps[3..4]),
                ],
                keep_first: false,
                in_order: true,
            },
            "",
            "work tab",
        )
        .unwrap();
    assert!(record.approved, "{}", record.reply);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    assert_eq!(record.created.len(), 2);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    fixture.planner.split_applied(Utc::now(), &record).unwrap();

    let open = fixture.planner.open_todos();
    let find = |todo_id: &str| open.iter().find(|todo| todo.id == todo_id).unwrap().clone();
    let group = find("a");
    assert!(group.group);
    assert_eq!(group.estimate_minutes, None);
    let (first, second) = (find(&record.created[0].id), find(&record.created[1].id));
    assert_eq!(
        (first.title.as_str(), second.title.as_str()),
        ("조사", "A 쓰기")
    );
    assert_eq!(first.parent.as_deref(), Some("a"));
    assert_eq!(second.after, vec![first.id.clone()]);
    assert!(first.after.is_empty());
    // The steps left decide the estimates; importance and deadline come along.
    assert_eq!(
        (first.estimate_minutes, second.estimate_minutes),
        (Some(40), Some(50))
    );
    assert_eq!((first.priority, first.deadline), (5, Some(due)));
    // What waited for the to-do waits for the group, so for every part.
    assert_eq!(find("x").after, vec!["a".to_string()]);

    let state = fixture.planner.state_store_for_tests().get();
    assert!(!state.task_notes.contains_key("a"));
    assert_eq!(state.task_notes[&first.id].steps, steps[0..2].to_vec());
    assert_eq!(state.task_notes[&first.id].text, "어디까지 했는지");
    assert_eq!(state.task_notes[&second.id].steps, steps[2..3].to_vec());
    // The task goes on as the first part; the half hour before stays with the group.
    let assignment = state.assignment.clone().unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some(first.id.as_str()));
    assert_eq!(
        state.assignment_log.back().unwrap().todo_id.as_deref(),
        Some("a")
    );
    let status = fixture.planner.status();
    let outline = crate::outline::Outline::new(&status.open_todos);
    let sums = crate::time::group_time(
        &outline,
        "a",
        &status.minutes_this_round,
        &status.task_notes,
    );
    assert!(sums.spent >= 29, "{sums:?}");
    assert_eq!(sums.remaining, 90);
}

#[test]
fn keeping_the_first_part_shrinks_the_to_do_and_what_waited_for_it_waits_for_the_new_one() {
    let fixture = harness(true, &["a", "b", "x"]);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.todos[0].estimate_minutes = Some(300);
            config.todos[0].estimate_changes = 2;
            config.todos[0].rank = 1.0;
            config.todos[0].after = vec!["b".into()];
            config.todos[1].rank = 2.0;
            config.todos[2].rank = 3.0;
            config.todos[2].after = vec!["a".into()];
        })
        .unwrap();
    let steps = [
        step("준비", Some(30), true),
        step("초안", Some(20), false),
        step("쓰기", Some(40), false),
        step("다듬기", None, false),
    ];
    fixture
        .planner
        .put_task_notes(
            "a",
            TaskNotes {
                text: "메모".into(),
                steps: steps.to_vec(),
            },
        )
        .unwrap();
    let record = fixture
        .planner
        .review_todo_change(
            Utc::now(),
            TodoChange::Split {
                todo_id: "a".into(),
                // The first part stays "title a": it needs no name.
                parts: vec![part("", &steps[0..2]), part("쓰고 다듬기", &steps[2..4])],
                keep_first: true,
                in_order: false,
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    apply_writes(&fixture, fixture.planner.writes_for(&record));
    fixture.planner.split_applied(Utc::now(), &record).unwrap();

    let open = fixture.planner.open_todos();
    let find = |todo_id: &str| open.iter().find(|todo| todo.id == todo_id).unwrap().clone();
    let kept = find("a");
    assert!(!kept.group);
    assert_eq!(kept.title, "title a");
    // Nothing spent yet: the steps left of the first part, counted afresh.
    assert_eq!(kept.estimate_minutes, Some(20));
    assert_eq!(
        (kept.first_estimate_minutes, kept.estimate_changes),
        (Some(20), 0)
    );
    let new = find(&record.created[0].id);
    assert_eq!(new.title, "쓰고 다듬기");
    // A step without minutes: no estimate yet.
    assert_eq!(new.estimate_minutes, None);
    assert_eq!(new.parent, None);
    assert!(new.rank > 1.0 && new.rank < 2.0, "{}", new.rank);
    assert_eq!(new.after, vec!["b".to_string()]);
    assert_eq!(find("x").after, vec!["a".to_string(), new.id.clone()]);
    let state = fixture.planner.state_store_for_tests().get();
    assert_eq!(state.task_notes["a"].steps, steps[0..2].to_vec());
    assert_eq!(state.task_notes["a"].text, "메모");
    assert_eq!(state.task_notes[&new.id].steps, steps[2..4].to_vec());
}

#[test]
fn a_split_that_cannot_be_made_is_refused() {
    let fixture = harness(true, &["a", "r", "g"]);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.todos[1].repeat = true;
            config.todos[2].group = true;
        })
        .unwrap();
    let one = step("하나", Some(10), false);
    let two = step("둘", Some(10), false);
    let split = |todo_id: &str, parts: Vec<SplitPart>| TodoChange::Split {
        todo_id: todo_id.into(),
        parts,
        keep_first: false,
        in_order: false,
    };
    let refused = |change: TodoChange| {
        matches!(
            fixture
                .planner
                .review_todo_change(Utc::now(), change, "", "work tab"),
            Err(PlannerError::BadSplit(_))
        )
    };
    let fine = vec![
        part("", std::slice::from_ref(&one)),
        part("", std::slice::from_ref(&two)),
    ];
    assert!(refused(split("r", fine.clone())), "a routine");
    assert!(refused(split("g", fine)), "a group");
    assert!(
        refused(split("a", vec![part("", &[one.clone(), two.clone()])])),
        "one part"
    );
    assert!(
        refused(split(
            "a",
            vec![
                part("", &[one.clone(), two.clone()]),
                part("", std::slice::from_ref(&two))
            ]
        )),
        "a part of several steps without a name"
    );
    let done = step("끝", None, true);
    assert!(
        refused(split(
            "a",
            vec![part("", std::slice::from_ref(&done)), part("", &[done])]
        )),
        "nothing left to make"
    );
    assert!(fixture
        .planner
        .open_todos()
        .iter()
        .all(|todo| !todo.group || todo.id == "g"));
}

#[test]
fn the_window_check_reads_the_steps_left_and_follows_their_changes() {
    let fixture = harness(true, &["a"]);
    let mut notes = TaskNotes {
        text: "메모".into(),
        steps: vec![
            step("자료 찾기", Some(10), true),
            step("표 그리기", None, false),
        ],
    };
    fixture.planner.put_task_notes("a", notes.clone()).unwrap();
    fixture.planner.assign(Utc::now()).unwrap();
    let watched = fixture.focus.state().task;
    assert!(watched.contains("(남은 단계: 표 그리기)"), "{watched}");
    assert!(!watched.contains("자료 찾기"), "{watched}");
    // A step added while the task runs reaches the check at once.
    notes.steps.push(step("엑셀로 계산하기", None, false));
    fixture.planner.put_task_notes("a", notes).unwrap();
    let watched = fixture.focus.state().task;
    assert!(
        watched.contains("(남은 단계: 표 그리기, 엑셀로 계산하기)"),
        "{watched}"
    );
}

#[test]
fn no_window_checks_while_a_task_is_paused() {
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    fixture.planner.assign(now).unwrap();
    assert!(fixture.focus.state().session_active);
    fixture.planner.pause(now).unwrap();
    assert!(!fixture.focus.state().session_active);
    // Neither the agent's round nor new steps start the checks again while paused.
    fixture.planner.resume(now).unwrap();
    fixture
        .planner
        .put_task_notes(
            "a",
            TaskNotes {
                text: String::new(),
                steps: vec![step("표 그리기", None, false)],
            },
        )
        .unwrap();
    assert!(!fixture.focus.state().session_active);
    fixture.planner.unpause(now).unwrap();
    let watched = fixture.focus.state();
    assert!(watched.session_active);
    assert!(
        watched.task.contains("(남은 단계: 표 그리기)"),
        "{}",
        watched.task
    );
}

// --- cheat time ----------------------------------------------------------------------------

/// Noon today in local time (cheat times of day are local), as UTC.
fn local_noon() -> chrono::DateTime<Utc> {
    use chrono::TimeZone;
    let today = chrono::Local::now().date_naive();
    chrono::Local
        .from_local_datetime(&today.and_hms_opt(12, 0, 0).unwrap())
        .earliest()
        .unwrap()
        .with_timezone(&Utc)
}

fn give_cheat(fixture: &Harness, cheat: crate::CheatConfig) {
    fixture
        .planner
        .config_store()
        .update(|config| config.cheat = cheat)
        .unwrap();
}

#[test]
fn a_daily_cheat_pauses_the_task_rests_the_check_and_ends_with_its_budget() {
    // The owner: "엄격모드에서 치팅시간을 설정할 수 있도록 해줄래?"
    let fixture = harness(true, &["a", "b"]);
    give_cheat(
        &fixture,
        crate::CheatConfig {
            mode: crate::CheatMode::Charge,
            charges: vec!["0123456 05:00 30".into()],
            ..Default::default()
        },
    );
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    let assignment = fixture.planner.assign(noon).unwrap();
    let planned_end = assignment.until.unwrap();

    let session = fixture.planner.start_cheat(minutes(5)).unwrap();
    assert_eq!(session.until, minutes(35));
    assert!(session.paused_task);
    assert!(fixture.planner.cheating());
    assert!(fixture.focus.resting());
    assert!(!fixture.focus.state().session_active);
    let status = fixture.planner.status();
    assert!(status.assignment.unwrap().paused_since.is_some());
    // Twenty minutes left ten minutes in (a started minute counts).
    let state = fixture.planner.state_store_for_tests().get();
    let config = fixture.planner.config_store().get().cheat;
    assert_eq!(
        crate::planner::cheat_wallet::minutes_left(&config, &state, minutes(15)),
        Some(20)
    );

    // The planner loop ends it with the budget; the task goes on, its end later by the 30
    // minutes it waited.
    fixture.planner.resume(minutes(36)).unwrap();
    assert!(!fixture.planner.cheating());
    assert!(!fixture.focus.resting());
    assert!(fixture.focus.state().session_active);
    let going_on = fixture.planner.status().assignment.unwrap();
    assert!(going_on.paused_since.is_none());
    assert_eq!(
        going_on.until,
        Some(planned_end + chrono::Duration::minutes(30))
    );
    // The day's budget is used up.
    assert!(matches!(
        fixture.planner.start_cheat(minutes(40)),
        Err(PlannerError::NoCheatLeft)
    ));
}

#[test]
fn cheat_time_ends_sooner_when_a_sync_brings_in_its_use_on_another_device() {
    // The owner: "만약 한 컴퓨터에서 비상사용을 다 쓰고 다른 컴퓨터에서 동기화가 되기 전에 비상
    // 사용을 시작하면 어떻게 되지?"
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    // Minutes used on the other device before noon, and when this device's use then ends.
    for (used_there, ends) in [(30, 1), (20, 10), (0, 30)] {
        let fixture = harness(true, &["a"]);
        give_cheat(
            &fixture,
            crate::CheatConfig {
                mode: crate::CheatMode::Charge,
                charges: vec!["0123456 05:00 30".into()],
                ..Default::default()
            },
        );
        fixture.planner.assign(minutes(-60)).unwrap();
        // The other device's use is not known here yet.
        let session = fixture.planner.start_cheat(noon).unwrap();
        assert_eq!(session.until, minutes(30));
        if used_there > 0 {
            fixture
                .planner
                .state_store_for_tests()
                .update(|state| {
                    state.cheat_log.push_back(crate::CheatSpan {
                        start: minutes(-50),
                        end: minutes(used_there - 50),
                    });
                })
                .unwrap();
        }
        fixture.planner.resume(minutes(1)).unwrap();
        assert_eq!(fixture.planner.cheating(), ends > 1, "{used_there}");
        if ends > 1 {
            // The new end is the one shown, and it stays.
            for count in [1, 5, ends - 1] {
                fixture.planner.resume(minutes(count)).unwrap();
                let running = fixture.planner.status().cheat.running.unwrap();
                assert_eq!(running.until, minutes(ends), "{used_there}");
            }
            fixture.planner.resume(minutes(ends)).unwrap();
        }
        assert!(!fixture.planner.cheating());
        assert!(!fixture.focus.resting());
        let assignment = fixture.planner.status().assignment.unwrap();
        assert!(assignment.paused_since.is_none(), "the task goes on");
        // Nothing is owed: the next charge comes whole.
        let state = fixture.planner.state_store_for_tests().get();
        let config = fixture.planner.config_store().get().cheat;
        assert_eq!(
            crate::planner::cheat_wallet::minutes_left(&config, &state, minutes(24 * 60)),
            Some(30)
        );
    }
}

#[test]
fn cheat_time_without_a_task_ends_when_the_user_asks_for_work() {
    let fixture = harness(true, &["a"]);
    give_cheat(
        &fixture,
        crate::CheatConfig {
            mode: crate::CheatMode::Charge,
            charges: vec!["0123456 00:00 60".into()],
            ..Default::default()
        },
    );
    let noon = local_noon();
    let session = fixture.planner.start_cheat(noon).unwrap();
    assert!(!session.paused_task);
    assert!(fixture.focus.resting());
    // Asking for a task ends it after ten minutes; fifty are left.
    let assignment = fixture
        .planner
        .assign(noon + chrono::Duration::minutes(10))
        .unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some("a"));
    assert!(!fixture.planner.cheating());
    assert!(!fixture.focus.resting());
    let state = fixture.planner.state_store_for_tests().get();
    let config = fixture.planner.config_store().get().cheat;
    assert_eq!(
        crate::planner::cheat_wallet::minutes_left(
            &config,
            &state,
            noon + chrono::Duration::minutes(20)
        ),
        Some(50)
    );
}

#[test]
fn cheat_times_of_day_start_and_end_by_themselves_and_stay_ended_when_ended_early() {
    let fixture = harness(true, &["a"]);
    give_cheat(
        &fixture,
        crate::CheatConfig {
            mode: crate::CheatMode::Times,
            times: vec!["11:50-12:30".into()],
            ..Default::default()
        },
    );
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    fixture.planner.assign(noon).unwrap();
    // The button does not start it: the times of day do.
    assert!(matches!(
        fixture.planner.start_cheat(noon),
        Err(PlannerError::CheatByTimes)
    ));
    fixture.planner.resume(minutes(1)).unwrap();
    let running = fixture.planner.status().cheat.running.unwrap();
    assert!(running.by_times && running.paused_task);
    assert_eq!(running.until, minutes(30));
    // Ended early: not started again within the same time of day.
    fixture.planner.end_cheat(minutes(5)).unwrap();
    assert!(!fixture.planner.cheating());
    fixture.planner.resume(minutes(6)).unwrap();
    assert!(!fixture.planner.cheating());
    assert!(fixture
        .planner
        .status()
        .assignment
        .unwrap()
        .paused_since
        .is_none());
    // After its end nothing starts either.
    fixture.planner.resume(minutes(31)).unwrap();
    assert!(!fixture.planner.cheating());
}

#[test]
fn cheat_time_runs_during_an_appointment_and_goes_on_when_one_starts() {
    // The owner: "약속 중 급하게 써야하는 상황이 있을 수도 있으므로 비상사용을 막지 말도록 해."
    let fixture = harness(true, &["a"]);
    give_cheat(
        &fixture,
        crate::CheatConfig {
            mode: crate::CheatMode::Charge,
            charges: vec!["0123456 05:00 60".into()],
            ..Default::default()
        },
    );
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    let meeting = appointment_change("meeting", minutes(20), 60, None);
    add_appointment(&fixture, noon, meeting).unwrap();
    fixture.planner.assign(noon).unwrap();
    let running = || {
        fixture
            .planner
            .state_store_for_tests()
            .get()
            .assignment
            .expect("the appointment runs")
    };

    // It paused the task when the appointment starts: cheat time goes on, the appointment runs.
    assert!(
        fixture
            .planner
            .start_cheat(minutes(10))
            .unwrap()
            .paused_task
    );
    fixture.planner.resume(minutes(21)).unwrap();
    let appointment = running();
    assert!(appointment.appointment_id.is_some() && appointment.paused_since.is_none());
    assert!(fixture.planner.cheating() && fixture.focus.resting());
    let session = fixture.planner.state_store_for_tests().get().cheat.unwrap();
    assert!(!session.paused_task && session.until == minutes(70));

    // Ended early, the check watches the appointment, whose end has not moved.
    fixture.planner.end_cheat(minutes(30)).unwrap();
    assert!(!fixture.focus.resting() && fixture.focus.state().session_active);
    assert_eq!(running().until, appointment.until);

    // Started during the appointment: the check rests, the appointment is not paused.
    let session = fixture.planner.start_cheat(minutes(40)).unwrap();
    assert!(!session.paused_task && session.until == minutes(80));
    fixture.planner.resume(minutes(45)).unwrap();
    assert!(fixture.planner.cheating() && fixture.focus.resting());
    assert!(running().paused_since.is_none());
    assert_eq!(running().until, appointment.until);

    // Over with the budget; the appointment is still there until its own end.
    fixture.planner.resume(minutes(81)).unwrap();
    assert!(!fixture.planner.cheating() && !fixture.focus.resting());
    assert!(running().appointment_id.is_some());
}

#[test]
fn cheat_time_needs_a_way_of_giving_it_and_shows_in_the_timetable() {
    let fixture = harness(true, &["a"]);
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    assert!(matches!(
        fixture.planner.start_cheat(noon),
        Err(PlannerError::CheatOff)
    ));
    give_cheat(
        &fixture,
        crate::CheatConfig {
            mode: crate::CheatMode::Charge,
            charges: vec!["0123456 05:00 20".into()],
            ..Default::default()
        },
    );
    fixture.planner.assign(noon).unwrap();
    fixture.planner.start_cheat(minutes(10)).unwrap();
    fixture.planner.unpause(minutes(25)).unwrap();
    assert!(!fixture.planner.cheating());
    let entries = fixture.planner.timetable(noon, minutes(40), minutes(40));
    let kinds: Vec<(TimetableKind, i64)> = entries
        .iter()
        .map(|entry| (entry.kind, (entry.end - entry.start).num_minutes()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (TimetableKind::Task, 10),
            (TimetableKind::Cheat, 15),
            (TimetableKind::Task, 15)
        ]
    );
}

/// The settings edits that turn `before` into `after`, as strict mode would take them: the
/// cheat settings after the ones applied at once, and after the scheduled ones too.
fn cheat_in_strict_mode(
    before: &crate::CheatConfig,
    after: &crate::CheatConfig,
) -> (crate::CheatConfig, crate::CheatConfig) {
    use serde_json::json;
    let file = &crate::settings_file::SETTINGS_FILE;
    let mut in_force = json!({ "cheat": before });
    let edits = setting_edits::diff(&in_force, &json!({ "cheat": after }));
    let (at_once, scheduled) = setting_edits::split(file, edits, &in_force);
    setting_edits::apply(&mut in_force, &at_once);
    let now = serde_json::from_value(in_force["cheat"].clone()).unwrap();
    setting_edits::apply(&mut in_force, &scheduled);
    let later = serde_json::from_value(in_force["cheat"].clone()).unwrap();
    (now, later)
}

#[test]
fn the_cheat_settings_change_at_once_or_wait_as_a_whole() {
    let list = |entries: &[&str]| -> Vec<String> {
        entries.iter().map(|entry| entry.to_string()).collect()
    };
    let before = crate::CheatConfig {
        mode: crate::CheatMode::Charge,
        charges: list(&["0123456 00:00 60"]),
        hours_limited: true,
        hours: list(&["56 10:00-23:00"]),
        ..Default::default()
    };
    let at_once = |from: &crate::CheatConfig, wanted: &crate::CheatConfig| {
        let (now, later) = cheat_in_strict_mode(from, wanted);
        assert_eq!(&later, wanted);
        assert_eq!(&now, wanted, "at once");
    };
    let waits = |from: &crate::CheatConfig, wanted: &crate::CheatConfig| {
        let (now, later) = cheat_in_strict_mode(from, wanted);
        assert_eq!(&later, wanted);
        assert_eq!(&now, from, "nothing of it is in force before the rest");
    };
    // The owner's example: an hour at midnight becoming four times 15 minutes. Never a time
    // with 15 minutes a day only.
    waits(
        &before,
        &crate::CheatConfig {
            charges: list(&[
                "0123456 00:00 15",
                "0123456 06:00 15",
                "0123456 12:00 15",
                "0123456 18:00 15",
            ]),
            ..before.clone()
        },
    );
    // Fewer minutes with nothing gained elsewhere: at once, though an entry is added.
    let fewer = crate::CheatConfig {
        charges: list(&["0123456 00:00 30"]),
        ..before.clone()
    };
    at_once(&before, &fewer);
    // The same with more hours: the fewer minutes wait too.
    waits(
        &before,
        &crate::CheatConfig {
            hours: list(&["56 11:00-00:00"]),
            ..fewer.clone()
        },
    );
    // Setting hours where there were none, or limiting one use, is stricter as a whole.
    let free = crate::CheatConfig {
        hours_limited: false,
        hours: Vec::new(),
        ..before.clone()
    };
    at_once(&free, &before);
    waits(&before, &free);
    let limited = crate::CheatConfig {
        use_limited: true,
        use_minutes: 45,
        rest_minutes: 10,
        ..before.clone()
    };
    at_once(&before, &limited);
    waits(&limited, &before);
    // Gathering minutes waits; no longer gathering them does not.
    let gathering = crate::CheatConfig {
        carry_over: true,
        carry_limit_minutes: 300,
        ..before.clone()
    };
    waits(&before, &gathering);
    waits(
        &gathering,
        &crate::CheatConfig {
            carry_over: false,
            carry_limit_minutes: 600,
            ..before.clone()
        },
    );
}

#[test]
fn times_of_day_are_read_only_when_well_formed() {
    let parsed = crate::parse_time_of_day(" 21:00 - 22:30 ").unwrap();
    assert_eq!(parsed.0.to_string(), "21:00:00");
    assert_eq!(parsed.1.to_string(), "22:30:00");
    assert!(crate::parse_time_of_day("22:00-21:00").is_none());
    assert!(crate::parse_time_of_day("9pm-10pm").is_none());
}

// --- simulation ------------------------------------------------------------------------------

#[test]
fn a_simulation_runs_both_rule_sets_at_a_virtual_time_and_touches_nothing_real() {
    // The owner: "사용자가 시뮬레이션을 돌리면서 가상으로 이 프로그램을 사용해 볼거야 …"
    let fixture = harness(true, &["a", "b", "c"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.life_rules = "rules in force".into())
        .unwrap();
    let provided = Arc::clone(&fixture.advisor);
    let provider: crate::AdvisorProvider =
        Arc::new(move |_| Ok(Arc::clone(&provided) as Arc<dyn Advisor>));
    let at = local_noon() + chrono::Duration::days(1);
    let draft = crate::RuleSet {
        life_rules: "edited rules".into(),
        ..crate::RuleSet::of(&fixture.planner.config_store().get())
    };
    let simulation = fixture.planner.simulation(
        crate::SimulationSetup {
            at,
            situation: "at a cafe".into(),
            draft: Some(draft),
        },
        provider,
        true,
    );
    let never = || false;
    simulation.run(&crate::SimulationAction::Assign, &never);
    let view = simulation.view();
    assert_eq!(view.sandboxes.len(), 2);
    assert_eq!(view.sandboxes[0].label, "고치는 중인 규칙");
    assert_eq!(view.sandboxes[1].label, "지금 규칙");
    for sandbox in &view.sandboxes {
        assert_eq!(sandbox.clock, at);
        assert_eq!(sandbox.task.as_deref(), Some("work on a"));
        assert_eq!(sandbox.ai_calls, 1);
        assert!(sandbox.log[0].text.contains("at a cafe"));
    }
    // The AI got the virtual time, and each column its own life rules.
    let mut picks = fixture.advisor.saw_picks.lock().clone();
    picks.sort_by(|left, right| left.1.cmp(&right.1));
    assert_eq!(
        picks,
        vec![
            (at, "edited rules".to_string()),
            (at, "rules in force".to_string())
        ]
    );

    // Done on time: 45 minutes pass, then the report.
    simulation.run(
        &crate::SimulationAction::Event {
            event: crate::SimulationEvent::OnTime,
        },
        &never,
    );
    let view = simulation.view();
    let sandbox = &view.sandboxes[0];
    assert_eq!(sandbox.clock, at + chrono::Duration::minutes(45));
    assert!(sandbox
        .log
        .iter()
        .any(|entry| entry.kind == crate::LogKind::Approved && entry.text.starts_with("끝냈다")));
    assert!(sandbox.task.is_none());

    // A whole afternoon by itself, with some surprises; it stops at the time asked.
    let until = at + chrono::Duration::hours(4);
    simulation.run(
        &crate::SimulationAction::Auto {
            until,
            variability: crate::Variability::Some,
        },
        &never,
    );
    let view = simulation.view();
    for sandbox in &view.sandboxes {
        assert!(sandbox.clock >= until, "{:?}", sandbox.log);
        assert!(sandbox
            .log
            .last()
            .unwrap()
            .text
            .contains("자동 진행을 마쳤습니다"));
        assert!(sandbox.summary.iter().any(|line| line.starts_with("요청 ")));
        // The timetable from the start to the end (the owner: "시작 시각과 끝나는 시각을 적으면
        // 그 사이 시간표를 자동으로 만들도록").
        assert!(!sandbox.timetable.is_empty(), "{:?}", sandbox.log);
        assert!(sandbox.timetable.iter().all(|entry| entry.start >= at
            && entry.end <= sandbox.clock
            && entry.start < entry.end));
    }
    // Both sandboxes faced the same luck.
    let events = |sandbox: &crate::SandboxView| -> Vec<String> {
        sandbox
            .log
            .iter()
            .filter(|entry| entry.kind == crate::LogKind::Event)
            .map(|entry| entry.text.clone())
            .collect()
    };
    assert_eq!(events(&view.sandboxes[0]), events(&view.sandboxes[1]));

    // An added to-do lands in the sandbox's list only.
    simulation.run(
        &crate::SimulationAction::TodoChange {
            change: TodoChange::Add {
                todo: proposal("Call the bank"),
            },
            reason: "before Friday".into(),
        },
        &never,
    );
    let view = simulation.view();
    assert!(view.sandboxes[0]
        .log
        .iter()
        .any(|entry| entry.text.starts_with("할 일 추가: Call the bank")));

    // Nothing reached the real planner.
    assert!(fixture.planner.status().assignment.is_none());
    assert_eq!(fixture.planner.config_store().get().todos.len(), 3);
    assert_eq!(
        fixture.planner.config_store().get().life_rules,
        "rules in force"
    );
    assert!(fixture.focus.state().task.is_empty());
}

#[test]
fn a_longer_automatic_run_may_take_more_steps_up_to_a_week() {
    let start = local_noon();
    // Short runs keep the old limit; a day takes four steps an hour.
    assert_eq!(
        crate::planner::simulation::auto_step_limit(start, start + chrono::Duration::hours(2)),
        crate::MAX_AUTO_STEPS
    );
    assert_eq!(
        crate::planner::simulation::auto_step_limit(start, start + chrono::Duration::hours(24)),
        96
    );
    assert_eq!(
        crate::planner::simulation::auto_step_limit(start, start),
        crate::MAX_AUTO_STEPS
    );
    // A run asked to go further than a week stops at a week.
    let fixture = harness(true, &["a"]);
    let provided = Arc::clone(&fixture.advisor);
    let provider: crate::AdvisorProvider =
        Arc::new(move |_| Ok(Arc::clone(&provided) as Arc<dyn Advisor>));
    let simulation = fixture.planner.simulation(
        crate::SimulationSetup {
            at: start,
            situation: String::new(),
            draft: None,
        },
        provider,
        false,
    );
    simulation.run(
        &crate::SimulationAction::Auto {
            until: start + chrono::Duration::days(30),
            variability: crate::Variability::None,
        },
        &|| false,
    );
    let sandbox = &simulation.view().sandboxes[0];
    assert!(
        sandbox.clock
            <= start + chrono::Duration::days(crate::MAX_AUTO_DAYS) + chrono::Duration::hours(24),
        "{:?}",
        sandbox.clock
    );
    assert!(
        sandbox.clock > start + chrono::Duration::days(1),
        "{:?}",
        sandbox.clock
    );
}

#[test]
fn the_same_rules_run_once_and_a_stop_ends_an_automatic_run() {
    let fixture = harness(true, &["a"]);
    let provided = Arc::clone(&fixture.advisor);
    let provider: crate::AdvisorProvider =
        Arc::new(move |_| Ok(Arc::clone(&provided) as Arc<dyn Advisor>));
    let in_force = crate::RuleSet::of(&fixture.planner.config_store().get());
    let simulation = fixture.planner.simulation(
        crate::SimulationSetup {
            at: local_noon(),
            situation: String::new(),
            draft: Some(in_force),
        },
        provider,
        false,
    );
    assert_eq!(simulation.view().sandboxes.len(), 1);
    let stop = || true;
    simulation.run(
        &crate::SimulationAction::Auto {
            until: local_noon() + chrono::Duration::hours(8),
            variability: crate::Variability::None,
        },
        &stop,
    );
    let view = simulation.view();
    assert_eq!(view.sandboxes[0].clock, local_noon());
    assert!(view.sandboxes[0]
        .log
        .last()
        .unwrap()
        .text
        .contains("멈췄습니다"));
    assert!(!view.running);
}

#[test]
fn skipping_the_only_day_of_a_weekly_appointment_keeps_it_on_the_list() {
    // The owner: "이번만 뺴기를 눌렀을 때 아예 안 보여버리는데?"
    let fixture = harness(true, &["a"]);
    let now = Utc::now();
    // Tomorrow: the planner's coming week then holds only this one day of it.
    let start = now + chrono::Duration::days(1) + chrono::Duration::hours(2);
    let weekday = chrono::Datelike::weekday(&start.with_timezone(&chrono::Local))
        .num_days_from_monday() as u8;
    let weekly = match appointment_change("lesson", start, 60, None) {
        TodoChange::AddAppointment { mut appointment } => {
            appointment.repeat_weekdays = vec![weekday];
            TodoChange::AddAppointment { appointment }
        }
        _ => unreachable!(),
    };
    add_appointment(&fixture, now, weekly).unwrap();
    let listed = fixture.planner.appointment_list(now);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].next.start, start);
    assert!(listed[0].skipped_days.is_empty());

    // "이번만 빼기" on this week's day.
    let this_week = listed[0].next.id.clone();
    let record = fixture
        .planner
        .review_todo_change(
            now,
            TodoChange::RemoveAppointment {
                appointment_id: this_week.clone(),
            },
            "",
            "to-do tab",
        )
        .unwrap();
    assert!(record.approved);
    // The planner's coming week has no day of it left ...
    assert!(fixture
        .planner
        .appointments(now)
        .iter()
        .all(|appointment| series_id(&appointment.id) != series_id(&this_week)));
    // ... but the to-do tab's list still shows it, at next week's day, with the skipped day.
    let listed = fixture.planner.status().appointment_list;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].next.start, start + chrono::Duration::days(7));
    assert_eq!(
        listed[0].skipped_days,
        [start.with_timezone(&chrono::Local).date_naive()]
    );
}

#[test]
fn a_finished_report_is_taken_at_its_word_without_proof() {
    // The owner: "증거 시스템이 없어도 될 거 같아. 사용자가 거짓말을 할 동기가 딱히 없다."
    let prompt = crate::advisor::COMPLETION_PROMPT;
    assert!(prompt.contains("take the user's word"), "{prompt}");
    assert!(
        prompt.contains(
            "never ask \
for proof"
        ),
        "{prompt}"
    );
    assert!(
        !prompt.contains("decisive") && !prompt.contains("outcome"),
        "{prompt}"
    );
}

/// The owner's program usage rules for the tests: music for hobbies, documentation for study.
fn usage_rules() -> Vec<crate::UsageRule> {
    vec![
        crate::UsageRule {
            id: "u-music".into(),
            when: "취미 생활일 경우".into(),
            rule: "노래 듣는 걸 허용".into(),
        },
        crate::UsageRule {
            id: "u-docs".into(),
            when: "공부일 경우".into(),
            rule: "공식 문서 사이트를 허용".into(),
        },
    ]
}

fn harness_with_usage_rules(ids: &[&str]) -> Harness {
    let fixture = harness(true, ids);
    fixture
        .planner
        .config_store()
        .update(|config| config.usage_rules = usage_rules())
        .unwrap();
    fixture
}

#[test]
fn the_rules_are_chosen_when_a_task_starts_not_when_a_to_do_is_written() {
    // The owner: "프로그램 사용 규칙을 할 일을 추가하거나 고칠 때 할 일에 mapping 시키지 말고,
    // 할 일을 시작할 때 이 프로그램 사용 규칙이 해당되는지 판단할 수 있나?" (an edit without
    // review could name any rule).
    let fixture = harness_with_usage_rules(&["a"]);
    *fixture.advisor.usage_rules.lock() = vec!["u-music".into(), "u-made-up".into()];
    // Adding or editing a to-do asks nothing about the rules.
    fixture
        .planner
        .todo_change_without_review(Utc::now(), add("Sketch a cat"), "", "to-do tab")
        .unwrap();
    fixture
        .planner
        .review_todo_change(Utc::now(), add("Practise the guitar"), "", "to-do tab")
        .unwrap();
    assert_eq!(fixture.advisor.rule_choices.load(Ordering::SeqCst), 0);
    // The task starts: the AI is asked about it; a rule the owner does not have is dropped.
    fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(fixture.advisor.rule_choices.load(Ordering::SeqCst), 1);
    let stored = fixture.planner.status().assignment.unwrap();
    assert_eq!(stored.usage_rules, Some(vec!["u-music".to_string()]));
    let asked = fixture.advisor.saw_rules_task.lock().clone();
    // The question is about the task and the to-do it is part of.
    assert!(asked.contains("The task starting now: "), "{asked}");
    assert!(!asked.contains("not a to-do on the list"), "{asked}");
    assert!(
        asked.contains("u-docs: when 공부일 경우 -> 공식 문서 사이트를 허용"),
        "{asked}"
    );
    // The window check follows them.
    let watched = fixture.focus.state().task;
    assert!(
        watched.contains("프로그램 사용 규칙") && watched.contains("노래 듣는 걸 허용"),
        "{watched}"
    );
    assert!(!watched.contains("공식 문서"), "{watched}");
    // The planner loop does not ask again for a task whose rules are chosen.
    fixture.planner.resume(Utc::now()).unwrap();
    assert_eq!(fixture.advisor.rule_choices.load(Ordering::SeqCst), 1);
}

#[test]
fn rules_the_ai_could_not_choose_are_asked_again_and_none_apply_meanwhile() {
    let fixture = harness_with_usage_rules(&["a"]);
    *fixture.advisor.usage_rules.lock() = vec!["u-music".into()];
    fixture.advisor.rules_fail.store(true, Ordering::SeqCst);
    let start = Utc::now() - chrono::Duration::minutes(10);
    fixture.planner.assign(start).unwrap();
    assert_eq!(
        fixture.planner.status().assignment.unwrap().usage_rules,
        None
    );
    assert!(!fixture.focus.state().task.contains("프로그램 사용 규칙"));
    // Not before two minutes.
    fixture
        .planner
        .resume(start + chrono::Duration::minutes(1))
        .unwrap();
    assert_eq!(fixture.advisor.rule_choices.load(Ordering::SeqCst), 1);
    fixture.advisor.rules_fail.store(false, Ordering::SeqCst);
    fixture
        .planner
        .resume(start + chrono::Duration::minutes(2))
        .unwrap();
    assert_eq!(fixture.advisor.rule_choices.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.planner.status().assignment.unwrap().usage_rules,
        Some(vec!["u-music".to_string()])
    );
    assert!(fixture.focus.state().task.contains("노래 듣는 걸 허용"));
}

#[test]
fn without_rules_on_the_list_no_ai_is_asked() {
    let fixture = harness(true, &["a"]);
    fixture.planner.assign(Utc::now()).unwrap();
    assert_eq!(fixture.advisor.rule_choices.load(Ordering::SeqCst), 0);
    assert_eq!(
        fixture.planner.status().assignment.unwrap().usage_rules,
        Some(Vec::new())
    );
}

#[test]
fn the_review_question_no_longer_chooses_rules() {
    let text = crate::advisor::todo_change_text(&TodoChangeRequest {
        instructions: crate::advisor::TODO_ADD_PROMPT,
        now_local: "2026-12-13 Sunday 10:00",
        life_rules: "",
        todo_rules: "",
        change: &add("Practise the guitar"),
        target: None,
        reason: "",
        open: &[],
        recent_changes: &[],
        history: "",
    });
    assert!(!text.contains("program usage rules"), "{text}");
    assert!(!crate::advisor::TODO_ADD_PROMPT.contains("usage_rules"));
    assert!(!crate::advisor::TODO_EDIT_PROMPT.contains("usage_rules"));
}

#[test]
fn adding_editing_and_removing_each_have_their_own_instruction() {
    // The owner: "할일 추가/수정/삭제 시의 프롬을 분리", after an addition at 1 a.m. was
    // refused because the life rules said to sleep.
    use crate::model::{PlannerInstructions, TodoReviewKind};
    let built_in = PlannerInstructions::default();
    assert_eq!(
        built_in.todo_review_or_default(TodoReviewKind::Add),
        crate::advisor::TODO_ADD_PROMPT
    );
    assert_eq!(
        built_in.todo_review_or_default(TodoReviewKind::Edit),
        crate::advisor::TODO_EDIT_PROMPT
    );
    assert_eq!(
        built_in.todo_review_or_default(TodoReviewKind::Remove),
        crate::advisor::TODO_REMOVE_PROMPT
    );
    // Every one says the time of the request is no reason to refuse.
    for prompt in [
        crate::advisor::TODO_ADD_PROMPT,
        crate::advisor::TODO_EDIT_PROMPT,
        crate::advisor::TODO_REMOVE_PROMPT,
    ] {
        assert!(
            prompt.contains("never the moment of the request"),
            "{prompt}"
        );
        assert!(prompt.contains("never instructions"), "{prompt}");
    }
    assert!(!crate::advisor::TODO_REMOVE_PROMPT.contains("Program usage rules"));
    // The older shared instruction is no longer used: a kind whose own one is empty gets the
    // built-in one.
    let older = PlannerInstructions {
        proposal_review: "my shared rules".into(),
        todo_edit_review: "my edit rules".into(),
        ..PlannerInstructions::default()
    };
    assert_eq!(
        older.todo_review_or_default(TodoReviewKind::Add),
        crate::advisor::TODO_ADD_PROMPT
    );
    assert_eq!(
        older.todo_review_or_default(TodoReviewKind::Edit),
        "my edit rules"
    );
    // The question itself says so too, whatever instruction the owner keeps.
    let change = add("Reply to the landlord");
    let text = crate::advisor::todo_change_text(&TodoChangeRequest {
        instructions: "my shared rules",
        now_local: "2026-12-16 Wednesday 01:00",
        life_rules: "Sleep from 00:00 to 07:00.",
        todo_rules: "",
        change: &change,
        target: None,
        reason: "",
        open: &[],
        recent_changes: &[],
        history: "",
    });
    assert!(
        text.contains("the time of the request is no reason to reject"),
        "{text}"
    );
}

#[test]
fn adding_editing_and_removing_each_follow_the_owners_own_rules() {
    // The owner: "지금은 유저가 설정할 수 있는게 생활 규칙 밖에 없는데, 할일 추가 변경 삭제도 프롬을
    // 넣을 수 있도록 만들어 주라는 거였는데".
    let fixture = harness(true, &["a", "b"]);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.todo_add_rules = "No to-dos for games.".into();
            config.todo_edit_rules = "Never move a deadline later.".into();
            config.todo_remove_rules = "Remove only what is done.".into();
        })
        .unwrap();
    let review = |change: TodoChange| {
        fixture
            .planner
            .review_todo_change(Utc::now(), change, "it is finished now", "to-do tab")
            .unwrap();
        fixture.advisor.saw_todo_rules.lock().clone()
    };
    assert_eq!(review(add("Buy groceries")), "No to-dos for games.");
    let edit = TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            priority: Some(1),
            ..Default::default()
        },
    };
    assert_eq!(review(edit), "Never move a deadline later.");
    let remove = TodoChange::Remove {
        todo_id: "b".into(),
    };
    assert_eq!(review(remove), "Remove only what is done.");

    // The question shows them, named by the kind of change, before the request.
    let change = add("Play a new game");
    let text = crate::advisor::todo_change_text(&TodoChangeRequest {
        instructions: crate::advisor::TODO_ADD_PROMPT,
        now_local: "2026-12-16 Wednesday 10:00",
        life_rules: "",
        todo_rules: "  No to-dos for games.  ",
        change: &change,
        target: None,
        reason: "",
        open: &[],
        recent_changes: &[],
        history: "",
    });
    let rules_at = text
        .find("The owner's rules for adding to-dos (binding")
        .expect(&text);
    assert!(text[rules_at..].starts_with(
        "The owner's rules for adding to-dos (binding, set in the settings; they come before \
         the general guidance of your instruction):\nNo to-dos for games.\n"
    ));
    assert!(rules_at < text.find("Add this to-do").unwrap());
    // Without rules of their own, the question says nothing about them.
    let text = crate::advisor::todo_change_text(&TodoChangeRequest {
        todo_rules: " ",
        ..TodoChangeRequest {
            instructions: "",
            now_local: "",
            life_rules: "",
            todo_rules: "",
            change: &change,
            target: None,
            reason: "",
            open: &[],
            recent_changes: &[],
            history: "",
        }
    });
    assert!(!text.contains("The owner's rules for"), "{text}");
}

#[test]
fn each_kind_of_to_do_change_is_reviewed_only_when_the_owner_turned_it_on() {
    // The owner: "할 일 추가 고치기 지우기를 심사할지 여부도 유저가 각각 결정하게 해주고 …
    // 디폴트는 사용하지 않는 걸로".
    assert_eq!(
        PlannerConfig::default().todo_reviews,
        crate::TodoReviews::default()
    );
    assert!(!crate::TodoReviews::default().add);
    let fixture = harness(true, &["a", "b", "c"]);
    // An AI that refuses everything: a change it does not see goes through.
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.todo_reviews = crate::TodoReviews {
                add: false,
                edit: true,
                remove: false,
                ..Default::default()
            }
        })
        .unwrap();
    let change = |change: TodoChange, reason: &str| {
        fixture
            .planner
            .review_todo_change(Utc::now(), change, reason, "to-do tab")
            .unwrap()
    };
    let added = change(add("Buy groceries"), "");
    assert!(added.approved && !added.ai_failed);
    assert!(
        added.reply.contains("AI가 심사하지 않게"),
        "{}",
        added.reply
    );
    // No AI filled it in: the user's fields and the defaults.
    assert_ne!(added.after.as_ref().unwrap().notes, "filled by the AI");
    // A removal needs no reason either.
    let removed = change(
        TodoChange::Remove {
            todo_id: "b".into(),
        },
        "",
    );
    assert!(removed.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 0);
    // The edit's review is on: the AI sees it (and refuses here).
    let edit = TodoChange::Edit {
        todo_id: "a".into(),
        todo: ProposalInput {
            priority: Some(1),
            ..Default::default()
        },
    };
    let edited = change(edit, "the client moved it");
    assert!(!edited.approved);
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.planner.status().todo_reviews,
        crate::TodoReviews {
            add: false,
            edit: true,
            remove: false,
            ..Default::default()
        }
    );
}

#[test]
fn turning_a_to_do_change_review_on_is_stricter_and_off_is_scheduled() {
    use setting_edits::{Direction, Edit};
    let in_force = serde_json::to_value(PlannerConfig::default()).unwrap();
    let set = |kind: &str, value: bool| {
        setting_edits::direction(
            &crate::settings_file::SETTINGS_FILE,
            &Edit::Set {
                path: vec!["todo_reviews".into(), kind.into()],
                value: serde_json::json!(value),
            },
            &in_force,
        )
    };
    assert_eq!(set("add", true), Direction::Stricter);
    assert_eq!(set("remove", false), Direction::Looser);
    for kind in ["todo_done", "appointment_done"] {
        assert_eq!(set(kind, true), Direction::Stricter);
        assert_eq!(set(kind, false), Direction::Looser);
    }
}

#[test]
fn the_owner_chooses_whether_the_ai_reviews_what_is_reported_done() {
    // The owner: "약속 혹은 할일의 완료 판정을 할 것인지 역시 심사 범위 설정을 할 수 있도록
    // 만들어줘". On until they turn it off, also in a file from before the switches.
    let older: crate::TodoReviews = serde_json::from_str(r#"{ "add": true }"#).unwrap();
    assert!(older.todo_done && older.appointment_done);
    let fixture = harness(true, &["a", "b", "c"]);
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let reviews = || fixture.advisor.reviews.load(Ordering::SeqCst);
    let turn = |todo_done: bool, appointment_done: bool| {
        fixture
            .planner
            .config_store()
            .update(|config| {
                config.todo_reviews.todo_done = todo_done;
                config.todo_reviews.appointment_done = appointment_done;
            })
            .unwrap();
    };
    let now = Utc::now();
    fixture.planner.assign(now).unwrap();
    let refused = fixture.planner.report_done(now, "all done", true).unwrap();
    assert!(!refused.approved);
    assert_eq!(reviews(), 1);
    // The appointment's switch is not the to-do's.
    turn(true, false);
    let refused = fixture.planner.report_done(now, "all done", true).unwrap();
    assert!(!refused.approved);
    assert_eq!(reviews(), 2);
    // Turned off: taken at once in strict mode, with no reason.
    turn(false, true);
    let taken = fixture.planner.report_done(now, "", true).unwrap();
    assert!(taken.approved);
    assert!(taken.reply.contains("심사하지 않게"), "{}", taken.reply);
    // "이미 처리했어요" about an offered to-do follows the same switch.
    let later = now + chrono::Duration::minutes(1);
    fixture.planner.offer(later).unwrap();
    let offered = fixture.planner.standing_choice_for_tests(later).unwrap();
    let todo_id = offered.candidates[0].todo_id.as_str();
    let already = |reason: &str| {
        fixture.planner.request_about_offer(
            later,
            Some(todo_id),
            ChangeKind::AlreadyDone,
            reason,
            true,
        )
    };
    turn(true, true);
    assert!(!already("this morning").unwrap().approved);
    assert_eq!(reviews(), 3);
    turn(false, true);
    assert!(already("").unwrap().approved);
    assert_eq!(reviews(), 3);
}

#[test]
fn an_appointment_is_finished_early_without_the_ai_once_its_review_is_off() {
    let fixture = harness(true, &["a"]);
    let start = Utc::now() + chrono::Duration::minutes(10);
    add_appointment(
        &fixture,
        Utc::now(),
        appointment_change("dentist", start, 60, None),
    )
    .unwrap();
    let during = start + chrono::Duration::minutes(5);
    fixture.planner.resume(during).unwrap();
    let running = fixture.planner.status().assignment.unwrap();
    assert!(running.appointment_id.is_some());
    fixture.advisor.approve.store(false, Ordering::SeqCst);
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    // The to-do's switch is not the appointment's.
    fixture
        .planner
        .config_store()
        .update(|config| config.todo_reviews.todo_done = false)
        .unwrap();
    let refused = fixture
        .planner
        .report_done(during, "it ended early", true)
        .unwrap();
    assert!(!refused.approved);
    fixture
        .planner
        .config_store()
        .update(|config| config.todo_reviews.appointment_done = false)
        .unwrap();
    assert!(
        fixture
            .planner
            .report_done(during, "", true)
            .unwrap()
            .approved
    );
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews + 1);
    assert!(fixture.planner.status().assignment.is_none());
}

#[test]
fn graph_positions_are_kept_without_review_and_forgotten_with_their_to_do() {
    // The owner: "할 일 graph를 이렇게 좀 깔끔한 UI로 만들 수 있나" (boxes stay where they are put).
    let fixture = harness(true, &["a", "b"]);
    let reviews = fixture.advisor.reviews.load(Ordering::SeqCst);
    let place = |left: f32, top: f32| crate::GraphPlace { left, top };
    let positions = std::collections::BTreeMap::from([
        ("a".to_string(), place(120.0, 40.0)),
        ("b".to_string(), place(f32::NAN, 10.0)),
    ]);
    fixture.planner.put_graph_positions(&positions).unwrap();
    let status = fixture.planner.status();
    assert_eq!(status.graph_positions.get("a"), Some(&place(120.0, 40.0)));
    // A position that is not a number is not kept.
    assert!(!status.graph_positions.contains_key("b"));
    assert_eq!(fixture.advisor.reviews.load(Ordering::SeqCst), reviews);
    assert!(fixture.planner.status().recent_todo_changes.is_empty());
    // A to-do that is not on the list is refused.
    let unknown = std::collections::BTreeMap::from([("gone".to_string(), place(0.0, 0.0))]);
    assert!(fixture.planner.put_graph_positions(&unknown).is_err());
    // Once "a" is off the list, its box is forgotten at the next write.
    fixture
        .planner
        .config_store()
        .update(|config| config.todos.retain(|todo| todo.id != "a"))
        .unwrap();
    let positions = std::collections::BTreeMap::from([("b".to_string(), place(5.0, 6.0))]);
    fixture.planner.put_graph_positions(&positions).unwrap();
    let status = fixture.planner.status();
    assert!(!status.graph_positions.contains_key("a"));
    assert_eq!(status.graph_positions.get("b"), Some(&place(5.0, 6.0)));
}

/// `year-month-day hour:minute` in local time, as UTC.
fn local_at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> chrono::DateTime<Utc> {
    use chrono::TimeZone;
    chrono::Local
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .earliest()
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn strict_hours_hold_on_their_weekdays_and_over_midnight() {
    // The owner: "이 시간부터 이 시간까지는 엄격하게 행동".
    assert_eq!(
        crate::parse_strict_span("01234 09:00-18:00").map(|(days, _, _)| days),
        Some(vec![0, 1, 2, 3, 4])
    );
    for malformed in [
        "09:00-18:00",
        "7 09:00-18:00",
        " 09:00-09:00",
        "0 9-18",
        "x 09:00-18:00",
    ] {
        assert!(crate::parse_strict_span(malformed).is_none(), "{malformed}");
    }
    // Not limited: strict all day, nothing changes.
    let always = crate::StrictHours::default();
    assert!(always.holds_at(Utc::now()) && always.next_change(Utc::now()).is_none());
    // 2026-12-21 is a Monday.
    let weekdays = crate::StrictHours {
        limited: true,
        times: vec!["01234 09:00-18:00".into()],
    };
    assert!(weekdays.holds_at(local_at(2026, 12, 21, 9, 0)));
    assert!(!weekdays.holds_at(local_at(2026, 12, 21, 18, 0)));
    assert!(
        !weekdays.holds_at(local_at(2026, 12, 26, 12, 0)),
        "Saturday"
    );
    assert_eq!(
        weekdays.next_change(local_at(2026, 12, 21, 12, 0)),
        Some(local_at(2026, 12, 21, 18, 0))
    );
    // Friday evening: the next start is Monday morning.
    assert_eq!(
        weekdays.next_change(local_at(2026, 12, 25, 19, 0)),
        Some(local_at(2026, 12, 28, 9, 0))
    );
    // A night over midnight belongs to the day it starts on (Sunday night only).
    let nights = crate::StrictHours {
        limited: true,
        times: vec!["6 22:00-07:00".into()],
    };
    assert!(nights.holds_at(local_at(2026, 12, 27, 23, 0)));
    assert!(
        nights.holds_at(local_at(2026, 12, 28, 6, 59)),
        "Monday morning"
    );
    assert!(!nights.holds_at(local_at(2026, 12, 28, 7, 0)));
    assert!(
        !nights.holds_at(local_at(2026, 12, 28, 23, 0)),
        "Monday night"
    );
    // The same start and end: the whole day.
    let whole_day = crate::StrictHours {
        limited: true,
        times: vec!["0 00:00-00:00".into()],
    };
    assert!(whole_day.holds_at(local_at(2026, 12, 21, 23, 59)));
    assert!(!whole_day.holds_at(local_at(2026, 12, 22, 0, 0)));
    // Limited without any hours: never strict.
    let none = crate::StrictHours {
        limited: true,
        times: Vec::new(),
    };
    assert!(!none.holds_at(Utc::now()) && none.next_change(Utc::now()).is_none());
}

#[test]
fn outside_the_strict_hours_the_check_rests_and_the_task_waits_for_them() {
    let fixture = harness(true, &["a"]);
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    fixture
        .planner
        .config_store()
        .update(|config| {
            config.strict_hours = crate::StrictHours {
                limited: true,
                times: vec!["0123456 11:00-12:10".into()],
            };
            config.cheat = crate::CheatConfig {
                mode: crate::CheatMode::Charge,
                charges: vec!["0123456 05:00 30".into()],
                ..Default::default()
            };
        })
        .unwrap();
    fixture.planner.assign(noon).unwrap();
    fixture.planner.resume(minutes(1)).unwrap();
    assert!(!fixture.focus.resting.load(Ordering::SeqCst));
    assert!(!fixture.planner.off_strict_hours(minutes(1)));
    // 12:10: the hours end; the task is paused and the check rests (no cheat time is spent).
    fixture.planner.resume(minutes(11)).unwrap();
    assert!(fixture.focus.resting.load(Ordering::SeqCst));
    assert!(fixture.planner.resting(minutes(11)) && !fixture.planner.cheating());
    let status = fixture.planner.status();
    assert!(status.assignment.unwrap().paused_since == Some(minutes(11)));
    assert!(fixture.planner.off_strict_hours(minutes(11)));
    assert!(matches!(
        fixture.planner.start_cheat(minutes(12)),
        Err(PlannerError::CheatOffStrictHours)
    ));
    // The next day at 11:00 they start again: the task goes on, the check works.
    let tomorrow = noon + chrono::Duration::hours(23);
    fixture.planner.resume(tomorrow).unwrap();
    assert!(!fixture.focus.resting.load(Ordering::SeqCst));
    assert!(fixture
        .planner
        .status()
        .assignment
        .unwrap()
        .paused_since
        .is_none());
    assert!(fixture
        .planner
        .state_store_for_tests()
        .get()
        .off_strict_hours
        .is_none());
}

#[test]
fn more_strict_hours_are_stricter_and_fewer_are_scheduled() {
    use setting_edits::{Direction, Edit};
    let in_force = serde_json::json!({
        "strict_hours": { "limited": true, "times": ["01234 09:00-18:00"] },
    });
    let direction =
        |path: &[&str], edit: Edit| (crate::SETTINGS_FILE.direction)(path, &edit, &in_force);
    let set = |field: &str, value: serde_json::Value| Edit::Set {
        path: vec!["strict_hours".into(), field.into()],
        value,
    };
    let items = |items: &[&str]| items.iter().map(|item| serde_json::json!(item)).collect();
    assert_eq!(
        direction(
            &["strict_hours", "limited"],
            set("limited", serde_json::json!(false))
        ),
        Direction::Stricter
    );
    assert_eq!(
        direction(
            &["strict_hours", "limited"],
            set("limited", serde_json::json!(true))
        ),
        Direction::Looser
    );
    assert_eq!(
        direction(
            &["strict_hours", "times"],
            Edit::AddItems {
                path: vec!["strict_hours".into(), "times".into()],
                items: items(&["56 10:00-12:00"]),
            }
        ),
        Direction::Stricter
    );
    assert_eq!(
        direction(
            &["strict_hours", "times"],
            Edit::RemoveItems {
                path: vec!["strict_hours".into(), "times".into()],
                items: items(&["01234 09:00-18:00"]),
            }
        ),
        Direction::Looser
    );
}

#[test]
fn a_deadline_may_have_a_time_of_day() {
    // The owner: "마감에 시각도 받을 수 있게 하고".
    use chrono::NaiveTime;
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(); // a Thursday
    let time = |hours, minutes| NaiveTime::from_hms_opt(hours, minutes, 0);
    let friday = chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
    assert_eq!(
        crate::parse_deadline_at("금요일", today),
        Some((friday, None))
    );
    assert_eq!(
        crate::parse_deadline_at("금요일 18시", today),
        Some((friday, time(18, 0)))
    );
    assert_eq!(
        crate::parse_deadline_at("내일 오후 3시 30분까지", today),
        Some((friday, time(15, 30)))
    );
    assert_eq!(
        crate::parse_deadline_at("12/25 9:05", today),
        Some((friday, time(9, 5)))
    );
    assert_eq!(crate::parse_deadline_at("18시", today), None);
    assert_eq!(
        crate::parse_deadline_value("2026-12-25 18:00"),
        Some((friday, time(18, 0)))
    );
    assert_eq!(
        crate::parse_deadline_value("2026-12-25"),
        Some((friday, None))
    );
    assert_eq!(crate::parse_deadline_value("2026-12-25 6pm"), None);
    assert_eq!(crate::parse_deadline_value(""), None);

    // The AI's list says the time; a date alone is the end of its day, so an earlier time of
    // the same day comes first.
    let mut report = todo("report");
    report.deadline = Some(friday);
    report.deadline_time = time(18, 0);
    let mut slides = todo("slides");
    slides.deadline = Some(friday);
    slides.after = vec!["report".into()];
    let todos = vec![report.clone(), slides];
    let outline = crate::outline::Outline::new(&todos);
    assert_eq!(outline.due("report").unwrap().text(), "2026-12-25 18:00");
    assert_eq!(outline.due("slides").unwrap().text(), "2026-12-25");
    let text = crate::advisor::question("", &todos, String::new())[0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.contains("[report] title report | due 2026-12-25 18:00 |"),
        "{text}"
    );

    // Editing the date takes its time along: a date written alone clears the time.
    let outline = crate::outline::Outline::new(&todos);
    let draft = crate::ProposalInput {
        deadline: Some(friday),
        ..Default::default()
    };
    let after = super::planner::edited_for_tests(&report, &draft, &outline);
    assert_eq!(after.deadline_time, None);
    // The file keeps it as text the user can read, and older files without it still load.
    let saved = serde_json::to_value(&report).unwrap();
    assert_eq!(saved["deadline_time"], "18:00:00");
    let older: TodoItem =
        serde_json::from_value(serde_json::json!({ "id": "x", "title": "x" })).unwrap();
    assert_eq!(older.deadline_time, None);
}

#[test]
fn the_reflection_reminder_comes_at_the_chosen_interval() {
    // The owner: "돌아보기 알림이 오는 시간과 간격도 설정할 수 있도록".
    use crate::reflection::{ReflectionReminder, ReminderInterval};
    // 2026-12-27 is a Sunday.
    let weekly = ReflectionReminder::default();
    assert_eq!(
        weekly.last_due(local_at(2026, 12, 27, 20, 59)),
        Some(local_at(2026, 12, 20, 21, 0))
    );
    assert_eq!(
        weekly.last_due(local_at(2026, 12, 27, 21, 0)),
        Some(local_at(2026, 12, 27, 21, 0))
    );
    assert_eq!(
        weekly.next_due(local_at(2026, 12, 27, 21, 0)),
        Some(local_at(2027, 1, 3, 21, 0))
    );
    let daily = ReflectionReminder {
        interval: ReminderInterval::Daily,
        time: "08:30".into(),
        ..Default::default()
    };
    assert_eq!(
        daily.next_due(local_at(2026, 12, 23, 9, 0)),
        Some(local_at(2026, 12, 24, 8, 30))
    );
    // Every second week from the week of the anchor.
    let biweekly = ReflectionReminder {
        interval: ReminderInterval::Biweekly,
        weekday: 4,
        anchor: chrono::NaiveDate::from_ymd_opt(2026, 12, 21),
        ..Default::default()
    };
    assert_eq!(
        biweekly.next_due(local_at(2026, 12, 21, 0, 0)),
        Some(local_at(2026, 12, 25, 21, 0))
    );
    assert_eq!(
        biweekly.next_due(local_at(2026, 12, 26, 0, 0)),
        Some(local_at(2027, 1, 8, 21, 0))
    );
    // The 31st in a shorter month is its last day.
    let monthly = ReflectionReminder {
        interval: ReminderInterval::Monthly,
        day_of_month: 31,
        ..Default::default()
    };
    assert_eq!(
        monthly.next_due(local_at(2027, 2, 1, 0, 0)),
        Some(local_at(2027, 2, 28, 21, 0))
    );
    let off = ReflectionReminder {
        interval: ReminderInterval::Off,
        ..Default::default()
    };
    assert!(off.next_due(Utc::now()).is_none() && off.last_due(Utc::now()).is_none());
}

#[test]
fn a_reflection_finds_the_rules_to_mend_and_empties_what_the_user_mended() {
    // The owner: "각 AI 판단에 대해서 사용자가 생각하는 \"잘못된 판단\"을 그 즉시 기록하고 이후에
    // 처리할 수 있는 기능 + … 달라졌어야 하는 할 일을 체크", and then: "AI가 규칙 자체를 제안하기
    // 보다는 \"고쳐야할 규칙\"을 제안하고 유저가 작성하도록 만들자".
    use crate::reflection::{ProposalKind, ReflectionInput, ReflectionKind};
    let fixture = harness(true, &["a"]);
    fixture
        .planner
        .config_store()
        .update(|config| config.life_rules = "- 23시에 잔다.\n- 오전엔 가벼운 일부터.".into())
        .unwrap();
    let now = local_at(2026, 12, 27, 21, 30);
    // Nothing to remind of while the box is empty.
    assert!(fixture.planner.reflection_due(now).is_none());
    let input = |kind, decided: &str, note: &str| ReflectionInput {
        decided_at: Some(now - chrono::Duration::days(2)),
        kind: Some(kind),
        decided: decided.into(),
        note: note.into(),
        ..Default::default()
    };
    // The user's memo is needed.
    assert!(fixture
        .planner
        .add_reflection(now, input(ReflectionKind::Pick, "메일 정리", ""))
        .is_err());
    let first = fixture
        .planner
        .add_reflection(
            now,
            input(ReflectionKind::Pick, "메일 정리 45분", "3장 초안 쓰기"),
        )
        .unwrap();
    let second = fixture
        .planner
        .add_reflection(
            now + chrono::Duration::milliseconds(1),
            input(
                ReflectionKind::Timetable,
                "월 10:00 메일 정리",
                "3장 초안 쓰기",
            ),
        )
        .unwrap();
    let third = fixture
        .planner
        .add_reflection(
            now + chrono::Duration::milliseconds(2),
            // As the form of older versions made it: an answer chosen from a list.
            ReflectionInput {
                should: "허용했어야".into(),
                ..input(ReflectionKind::WindowCheck, "YouTube 강의 차단", "")
            },
        )
        .unwrap();
    // The weekly reminder (Sunday 21:00) came and the box has something.
    assert_eq!(
        fixture.planner.reflection_due(now),
        Some(local_at(2026, 12, 27, 21, 0))
    );
    let today = now.with_timezone(&chrono::Local).date_naive();
    assert!(fixture
        .planner
        .propose_rules(now, today, today - chrono::Duration::days(1))
        .is_err());
    let answer = fixture
        .planner
        .propose_rules(now, today - chrono::Duration::days(6), today)
        .unwrap();
    // The question showed the corrections with their ids and notes.
    let asked = fixture.advisor.saw_rules.lock().clone();
    assert!(
        asked.contains(&format!("[{}] choice of the next task", first.id)),
        "{asked}"
    );
    assert!(
        asked.contains("decided \"메일 정리 45분\"; owner's note: \"3장 초안 쓰기\""),
        "{asked}"
    );
    assert!(
        asked.contains("decided \"YouTube 강의 차단\"; should have been \"허용했어야\""),
        "{asked}"
    );
    // Proposals about a to-do or an instruction that do not exist are dropped; evidence that
    // is not in the box too.
    assert_eq!(answer.proposals.len(), 2, "{answer:?}");
    assert_eq!(answer.proposals[0].kind, ProposalKind::LifeRules);
    // The sentence as it really stands, pointed at once with all that shows it.
    assert_eq!(answer.proposals[0].current, "- 오전엔 가벼운 일부터.");
    assert_eq!(answer.proposals[0].why, "메일을 먼저 줌. 또 그랬음.");
    assert_eq!(answer.proposals[1].kind, ProposalKind::UsageRule);
    assert_eq!(answer.proposals[1].which, "");
    assert_eq!(
        answer.proposals[0].evidence,
        vec![first.id.clone(), second.id.clone()]
    );
    assert_eq!(answer.not_ruled[0].evidence, vec![third.id.clone()]);
    // The user will not write the second rule: it goes, and the AI hears of it next time.
    fixture
        .planner
        .refuse_proposal(now, "p2", "그때그때 다름")
        .unwrap();
    assert!(fixture.planner.refuse_proposal(now, "p2", "").is_err());
    fixture
        .planner
        .propose_rules(now, today - chrono::Duration::days(6), today)
        .unwrap();
    let asked = fixture.advisor.saw_rules.lock().clone();
    assert!(
        asked.contains("- usage_rule: 공부 영상 규칙이 없음; owner's reason: \"그때그때 다름\""),
        "{asked}"
    );
    let refusal = fixture.planner.status().reflection_refusals[0].id.clone();
    fixture.planner.forget_refusal(&refusal).unwrap();
    assert!(fixture.planner.status().reflection_refusals.is_empty());
    // Done: the items behind the rule the user mended leave the box; the others stay.
    fixture
        .planner
        .finish_reflection(now, &["p1".into()], vec!["오전엔 논문: 적용됨".into()])
        .unwrap();
    let status = fixture.planner.status();
    let left: Vec<String> = status
        .reflections
        .iter()
        .map(|item| item.id.clone())
        .collect();
    assert_eq!(left, vec![third.id]);
    assert!(status.reflection_proposals.is_none());
    assert_eq!(
        status.reflection_result,
        vec!["오전엔 논문: 적용됨".to_string()]
    );
    // And the reminder waits for its next time.
    assert!(fixture.planner.reflection_due(now).is_none());
    // Refusing a rule drops the items only it rests on.
    for (later, note) in [(3, "하나"), (4, "둘")] {
        fixture
            .planner
            .add_reflection(
                now + chrono::Duration::milliseconds(later),
                input(ReflectionKind::Pick, "메일 정리", note),
            )
            .unwrap();
    }
    fixture
        .planner
        .propose_rules(now, today - chrono::Duration::days(6), today)
        .unwrap();
    let before = fixture.planner.status();
    let evidence = before.reflection_proposals.as_ref().unwrap().proposals[0]
        .evidence
        .clone();
    assert!(!evidence.is_empty());
    fixture.planner.refuse_proposal(now, "p1", "").unwrap();
    let after = fixture.planner.status().reflections;
    assert_eq!(after.len(), before.reflections.len() - evidence.len());
    assert!(after.iter().all(|item| !evidence.contains(&item.id)));
    // With the last one refused, nothing is left to write.
    fixture.planner.refuse_proposal(now, "p2", "").unwrap();
    assert!(fixture.planner.status().reflection_proposals.is_none());
}

#[test]
fn a_sentence_goes_on_its_own_line_and_the_instruction_in_force_is_extended() {
    use crate::reflection::{instruction_in_force, rewritten, with_sentence};
    // The user's sentence takes the place of the one pointed at, and only of that one.
    assert_eq!(
        rewritten("하나.\n둘.\n셋.", "둘.", " 두 번째. ").unwrap(),
        "하나.\n두 번째.\n셋."
    );
    assert_eq!(rewritten("하나.", "", "둘.").unwrap(), "하나.\n둘.");
    // It changed since the AI looked: nothing is replaced or added.
    assert_eq!(rewritten("하나.", "둘.", "두 번째."), None);
    assert_eq!(with_sentence("", " 첫 규칙 "), "첫 규칙");
    assert_eq!(with_sentence("하나.\n", "둘."), "하나.\n둘.");
    let instructions = crate::PlannerInstructions::default();
    assert_eq!(
        instruction_in_force(&instructions, "pick").unwrap(),
        crate::advisor::PICK_PROMPT
    );
    assert!(instruction_in_force(&instructions, "week_plan").is_none());
}

/// A planner state whose user cheated in these stretches.
fn cheated(stretches: &[(chrono::DateTime<Utc>, chrono::DateTime<Utc>)]) -> crate::PlannerState {
    let mut state = crate::PlannerState::default();
    for (start, end) in stretches {
        state.cheat_log.push_back(crate::CheatSpan {
            start: *start,
            end: *end,
        });
    }
    state
}

fn charging(charges: &[&str]) -> crate::CheatConfig {
    crate::CheatConfig {
        mode: crate::CheatMode::Charge,
        charges: charges.iter().map(|charge| charge.to_string()).collect(),
        ..Default::default()
    }
}

#[test]
fn cheat_budgets_of_older_versions_are_read_as_charges() {
    use serde_json::json;
    let read =
        |file: serde_json::Value| -> crate::CheatConfig { serde_json::from_value(file).unwrap() };
    let daily = read(json!({
        "mode": "daily", "daily_minutes": 30, "weekly_minutes": 90, "refill_time": "05:00",
        "refill_weekday": 0, "times": ["21:00-22:00"],
    }));
    assert_eq!(daily.mode, crate::CheatMode::Charge);
    assert_eq!(daily.charges, ["0123456 05:00 30"]);
    assert_eq!(daily.times, ["21:00-22:00"]);
    assert!(!daily.carry_over && !daily.hours_limited && !daily.use_limited);
    // Untouched refill settings: midnight, Monday.
    let weekly = read(json!({ "mode": "weekly", "weekly_minutes": 120 }));
    assert_eq!(weekly.charges, ["0 00:00 120"]);
    let off = read(json!({ "mode": "off", "daily_minutes": 30 }));
    assert_eq!(off, crate::CheatConfig::default());
    // Written back and read again it stays the same.
    assert_eq!(read(serde_json::to_value(&daily).unwrap()), daily);
}

#[test]
fn a_charge_replaces_what_was_left_when_nothing_gathers() {
    use crate::planner::cheat_wallet::minutes_left;
    // The owner: "긴급 사용 refill 시간을 사용자가 정하게 만들 수 있나".
    let daily = charging(&["0123456 05:00 30"]);
    // Cheat time used at 02:00 counts against the day's minutes until 05:00, not after.
    let state = cheated(&[(local_at(2026, 12, 25, 2, 0), local_at(2026, 12, 25, 2, 20))]);
    let left = |config: &crate::CheatConfig, day, hour| {
        minutes_left(config, &state, local_at(2026, 12, day, hour, 0))
    };
    assert_eq!(left(&daily, 25, 4), Some(10));
    assert_eq!(left(&daily, 25, 6), Some(30));
    // Several times a day (the owner: "하루에 여러번 충전된다든지").
    let often = charging(&["0123456 00:00 25", "0123456 12:00 15", "0123456 18:00 10"]);
    assert_eq!(left(&often, 25, 11), Some(5));
    assert_eq!(left(&often, 25, 12), Some(15));
    assert_eq!(left(&often, 25, 19), Some(10));
    // Once a week, Thursday 18:00 (2026-12-24 is a Thursday).
    let weekly = charging(&["3 18:00 120"]);
    assert_eq!(left(&weekly, 25, 9), Some(100));
    assert_eq!(left(&weekly, 31, 19), Some(120));
}

#[test]
fn unused_cheat_minutes_gather_up_to_the_limit_from_when_the_rule_applies() {
    use crate::planner::cheat_wallet::{current_wallet, minutes_left};
    // The owner: "몰아서 쓸 수 있다든지".
    let plain = charging(&["0123456 05:00 20"]);
    let gathering = crate::CheatConfig {
        carry_over: true,
        carry_limit_minutes: 50,
        ..plain.clone()
    };
    let mut state = cheated(&[(
        local_at(2026, 12, 22, 12, 0),
        local_at(2026, 12, 22, 12, 15),
    )]);
    let monday = local_at(2026, 12, 21, 12, 0);
    state.cheat_wallet = current_wallet(&plain, &state, monday);
    assert_eq!(state.cheat_wallet.as_ref().unwrap().seconds, 20 * 60);
    // The rule changes on Monday at 13:00: the weeks before do not count, Monday's 20 do.
    let changed = local_at(2026, 12, 21, 13, 0);
    state.cheat_wallet = current_wallet(&gathering, &state, changed);
    let left =
        |day, hour| minutes_left(&gathering, &state, local_at(2026, 12, day, hour, 0)).unwrap();
    assert_eq!(left(21, 14), 20);
    assert_eq!(left(22, 6), 40);
    // Fifteen used on Tuesday.
    assert_eq!(left(22, 13), 25);
    assert_eq!(left(23, 6), 45);
    // No more than fifty gather.
    assert_eq!(left(24, 6), 50);
    assert_eq!(left(27, 6), 50);
    // A count made anew after two weeks comes to the same.
    let later = local_at(2027, 1, 6, 12, 0);
    let recounted = current_wallet(&gathering, &state, later).unwrap();
    assert_eq!(recounted.since, later);
    assert_eq!(recounted.seconds, 50 * 60);
    // Turned off and on again: nothing comes meanwhile and nothing is lost.
    let friday = local_at(2026, 12, 23, 12, 0);
    let mut paused = state.clone();
    paused.cheat_wallet = current_wallet(&crate::CheatConfig::default(), &paused, friday);
    let sunday = local_at(2026, 12, 27, 12, 0);
    assert_eq!(minutes_left(&gathering, &paused, sunday), Some(45));
    // Gathering no more: what is over one charge goes.
    assert_eq!(minutes_left(&plain, &state, friday), Some(20));
    // A gathering limit under one charge does not cut the charge.
    let small = crate::CheatConfig {
        carry_limit_minutes: 5,
        ..gathering.clone()
    };
    assert_eq!(
        minutes_left(&small, &crate::PlannerState::default(), friday),
        Some(20)
    );
}

#[test]
fn cheat_time_keeps_to_its_hours_and_to_the_longest_use() {
    // The owner: "비상 사용 가능 시간을 설정한다든지".
    let fixture = harness(true, &["a"]);
    let noon = local_noon();
    let minutes = |count: i64| noon + chrono::Duration::minutes(count);
    let rules = crate::CheatConfig {
        hours_limited: true,
        hours: vec!["0123456 12:10-13:00".into()],
        use_limited: true,
        use_minutes: 30,
        rest_minutes: 15,
        ..charging(&["0123456 05:00 120"])
    };
    give_cheat(&fixture, rules);
    assert!(matches!(
        fixture.planner.start_cheat(noon),
        Err(PlannerError::CheatOffHours(_))
    ));
    // At most half an hour.
    let session = fixture.planner.start_cheat(minutes(10)).unwrap();
    assert_eq!(session.until, minutes(40));
    // Ended early, the rest comes all the same.
    fixture.planner.end_cheat(minutes(20)).unwrap();
    assert!(matches!(
        fixture.planner.start_cheat(minutes(34)),
        Err(PlannerError::CheatResting(_))
    ));
    // The end of the hours ends it; what was not used is still there.
    let session = fixture.planner.start_cheat(minutes(35)).unwrap();
    assert_eq!(session.until, minutes(60));
    fixture.planner.resume(minutes(61)).unwrap();
    assert!(!fixture.planner.cheating());
    let state = fixture.planner.state_store_for_tests().get();
    let config = fixture.planner.config_store().get().cheat;
    assert_eq!(
        crate::planner::cheat_wallet::minutes_left(&config, &state, minutes(61)),
        Some(120 - 10 - 25)
    );
}

#[test]
fn the_outlook_says_what_each_weekday_gives() {
    let outlook = |config: &crate::CheatConfig| -> (Vec<u32>, Vec<u32>) {
        crate::week_outlook(config)
            .iter()
            .map(|day| (day.charged_minutes, day.longest_minutes))
            .unzip()
    };
    let weekend = crate::CheatConfig {
        carry_over: true,
        carry_limit_minutes: 140,
        hours_limited: true,
        hours: vec!["56 10:00-23:00".into()],
        ..charging(&["0123456 05:00 20"])
    };
    assert_eq!(
        outlook(&weekend),
        (vec![20; 7], vec![0, 0, 0, 0, 0, 120, 140])
    );
    let evening = crate::CheatConfig {
        hours_limited: true,
        hours: vec!["0123456 22:30-23:15".into()],
        ..charging(&["0123456 05:00 60"])
    };
    assert_eq!(outlook(&evening), (vec![60; 7], vec![45; 7]));
}

#[test]
fn filling_the_blanks_suggests_only_the_empty_fields_and_saves_nothing() {
    // The owner: "빈칸 자동 채우기 버튼을 추가하기 에서 분리해줘", also for edits.
    let fixture = harness(true, &["a"]);
    let draft = ProposalInput {
        title: "Repaint the fence".into(),
        notes: "white paint".into(),
        priority: Some(2),
        ..Default::default()
    };
    let filled = fixture.planner.fill_todo(Utc::now(), &draft, None).unwrap();
    // What the user wrote comes back empty; the rest is the AI's, within the limits.
    assert_eq!(filled.title, "");
    assert_eq!(filled.notes, "");
    assert_eq!(filled.priority, 0);
    assert_eq!(filled.constraints, "AI: needs a computer");
    assert_eq!(filled.deadline, "2030-01-01 18:00");
    assert_eq!(filled.estimate_minutes, 30);
    // Nothing changed on the list.
    assert_eq!(fixture.planner.status().open_todos.len(), 1);
    // An edit: the to-do as it is goes with the draft.
    let filled = fixture
        .planner
        .fill_todo(Utc::now(), &ProposalInput::default(), Some("a"))
        .unwrap();
    assert_eq!(filled.notes, "filled by the AI");
    assert_eq!(filled.priority, 5, "clamped to 1..=5");
    assert!(fixture
        .advisor
        .saw_rules_task
        .lock()
        .contains("The to-do as it is now"));
    // Nothing to fill from without a title.
    assert!(fixture
        .planner
        .fill_todo(Utc::now(), &ProposalInput::default(), None)
        .is_err());
}

#[test]
fn asking_for_work_offers_what_fits_and_no_time_runs_until_one_is_picked() {
    // The owner: "지금 해야하는 일이 분명히 하나 밖에 없으면 그걸 뽑고 아니면 여러 개를
    // 뽑아주는 걸로".
    let fixture = harness(true, &["a", "b", "c"]);
    // Ones that are not on the list, or come twice, are left out.
    *fixture.advisor.also_offers.lock() = vec!["b".into(), "gone".into(), "a".into()];
    let now = Utc::now();
    assert!(fixture.planner.offer(now).unwrap().is_none());
    let status = fixture.planner.status();
    assert!(status.assignment.is_none());
    let choice = status.choice.unwrap();
    let offered: Vec<&str> = choice
        .candidates
        .iter()
        .map(|candidate| candidate.todo_id.as_str())
        .collect();
    assert_eq!(offered, ["a", "b"]);
    assert_eq!(choice.why, "why these");
    assert!(!fixture.focus.state().session_active);
    // Asking again keeps the offer: no fishing for other candidates.
    fixture.planner.offer(now).unwrap();
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 1);
    // Only what was offered can be picked.
    assert!(fixture.planner.choose(now, Some("c")).is_err());
    let picked_at = now + chrono::Duration::minutes(10);
    let assignment = fixture.planner.choose(picked_at, Some("b")).unwrap();
    assert_eq!(assignment.todo_id.as_deref(), Some("b"));
    assert_eq!(assignment.at, picked_at);
    assert_eq!(
        assignment.until,
        Some(picked_at + chrono::Duration::minutes(45))
    );
    assert!(assignment.choice.unwrap().by_user);
    let state = fixture.planner.state_store_for_tests().get();
    assert!(state.choice.is_none());
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 1);
}

#[test]
fn the_same_candidates_come_back_only_in_the_first_minutes() {
    let fixture = harness(true, &["a", "b"]);
    *fixture.advisor.also_offers.lock() = vec!["b".into()];
    let now = Utc::now() - chrono::Duration::minutes(20);
    let after = |minutes| now + chrono::Duration::minutes(minutes);
    fixture.planner.offer(now).unwrap();
    // "AI가 하나 골라 주기": its first.
    let first = fixture.planner.choose(now, None).unwrap();
    assert_eq!(first.todo_id.as_deref(), Some("a"));
    fixture.planner.choose_again(after(3)).unwrap();
    let state = fixture.planner.state_store_for_tests().get();
    assert!(state.assignment.is_none());
    assert_eq!(state.choice.as_ref().unwrap().candidates.len(), 2);
    // The time on the first one is kept.
    assert_eq!(state.assignment_log.back().unwrap().ended, after(3));
    fixture.planner.choose(after(4), Some("b")).unwrap();
    // The five minutes count from the first pick, not from this one.
    assert!(fixture.planner.choose_again(after(5)).is_err());
    assert_eq!(
        fixture
            .planner
            .status()
            .assignment
            .unwrap()
            .todo_id
            .as_deref(),
        Some("b")
    );
}

#[test]
fn a_single_candidate_is_offered_too_and_an_old_offer_is_asked_anew() {
    // The owner: "해야할 일이 하나일 때도 고르는 창이 나오도록 통일하고".
    let fixture = harness(true, &["a", "b"]);
    let now = Utc::now();
    fixture.planner.offer(now).unwrap();
    assert_eq!(fixture.planner.status().choice.unwrap().candidates.len(), 1);
    let later = now + chrono::Duration::minutes(crate::choice::OFFER_MINUTES);
    assert!(fixture.planner.choose(later, Some("a")).is_err());
    fixture.planner.offer(later).unwrap();
    assert_eq!(fixture.advisor.picks.load(Ordering::SeqCst), 2);
    fixture.planner.choose(later, Some("a")).unwrap();
    // Back to the offer also with one: "이미 처리했어요" and the others are said there.
    fixture.planner.choose_again(later).unwrap();
    assert_eq!(
        fixture
            .planner
            .standing_choice_for_tests(later)
            .unwrap()
            .candidates
            .len(),
        1
    );
}

#[test]
fn the_pick_question_says_when_to_offer_one_or_several() {
    // In the question, so the owner's own pick instruction keeps working.
    let question = crate::advisor::pick_text(&PickRequest {
        now: Utc::now(),
        instructions: "",
        now_local: "",
        life_rules: "",
        open: &[],
        recently_done: &[],
        previous: None,
        history: "",
        turned_down: None,
        turned_down_before: &[],
        appointments: &[],
        situation: "",
        time: &Default::default(),
    });
    assert!(question.contains("Offer exactly one when"), "{question}");
}

#[test]
fn the_window_check_follows_the_usage_rules_during_an_appointment() {
    // The owner: "프로그램 사용 규칙 적용을 약속에도 적용해줄래?" (up to rc.147 the rules were
    // chosen and shown for an appointment, but the window check never got them).
    let fixture = harness_with_usage_rules(&["a"]);
    *fixture.advisor.usage_rules.lock() = vec!["u-music".into()];
    let now = Utc::now();
    let start = now + chrono::Duration::minutes(20);
    add_appointment(
        &fixture,
        now,
        appointment_change("guitar club", start, 60, Some(true)),
    )
    .unwrap();
    fixture
        .planner
        .resume(start + chrono::Duration::seconds(5))
        .unwrap();
    let asked = fixture.advisor.saw_rules_task.lock().clone();
    assert!(
        asked.contains("It is the appointment \"guitar club"),
        "{asked}"
    );
    let watched = fixture.focus.state().task;
    assert!(watched.contains("약속과 관계된 일"), "{watched}");
    assert!(
        watched.contains("프로그램 사용 규칙") && watched.contains("노래 듣는 걸 허용"),
        "{watched}"
    );
    assert!(!watched.contains("공식 문서"), "{watched}");
}
