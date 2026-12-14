//! Responsibility: Let the user answer an installer's or uninstaller's windows without ever
//! touching them: the service runs the program where nobody can see it, reads each window's
//! text and controls, shows them in the Focus app, and presses what the user picked.
//!
//! The owner wanted installs and uninstalls that ask questions to work in strict mode without
//! opening a way around it (a window with administrator rights can open other programs from
//! its "browse" window). The owner: "아니면 AI가 내부에서 cmd로 돌리고 유저가 응답하게 만들 수는
//! 없나", then "좋아. 해봐". No AI decides anything: Windows tells what a standard window
//! holds (texts, buttons, check boxes, text fields, lists), and this module only copies it.
//! - **Nothing to escape through.** The user sees a copy, not the window. Buttons that open
//!   another window ("찾아보기…", "변경…", [`is_blocked_button`]) cannot be pressed. A Windows
//!   file or folder chooser is never copied: the user types (or picks with the Focus app's own
//!   chooser, which runs with the user's rights) a path, and the service writes it into the
//!   chooser's name field ([`RelayScreen::path_prompt`], [`valid_path`]).
//! - **Every answer is checked** against the window it answers ([`check_answer`]).
//! - **Limits.** [`RelayLimits`]: a question unanswered for 5 minutes is cancelled; the whole
//!   run stops after 30 minutes.
//! - A window whose controls cannot be read (drawn by the program itself) stops the run
//!   ([`RelayScreen::unreadable`]); the visible way (`visible`) is left for those.
//!
//! Files in the data folder: `relay.json` (the question now, written by the service) and
//! `relay_answer.json` (the answer, written by the agent). Walkthrough (Korean):
//! `docs/multi_account.md` 6.5.

use crate::visible::{VisibleAction, VisibleRequest};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

pub const RELAY_FILE: &str = "relay.json";
pub const ANSWER_FILE: &str = "relay_answer.json";
/// The longest text a field may receive.
const MAX_FIELD_CHARACTERS: usize = 1024;

/// Responsibility: Describe one part of an installer's window, as the Focus app shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayItem {
    /// A label.
    Text { text: String },
    /// A long read-only text, such as a licence agreement.
    LongText { text: String },
    /// A push button. `blocked`: it would open another window, so it cannot be pressed.
    Button {
        text: String,
        enabled: bool,
        blocked: bool,
    },
    Check {
        text: String,
        checked: bool,
        enabled: bool,
    },
    /// One choice of a group; choosing it unchooses the others of its group.
    Radio {
        text: String,
        checked: bool,
        enabled: bool,
    },
    /// A text field (an installation folder, a name, ...).
    Field {
        text: String,
        password: bool,
        enabled: bool,
    },
    /// A drop-down or list to choose one entry from.
    Choice {
        options: Vec<String>,
        selected: Option<usize>,
        enabled: bool,
    },
}

/// Responsibility: Hold one window of the program as read: its title and its parts, top to
/// bottom. Answers name parts by their index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayScreen {
    pub title: String,
    pub items: Vec<RelayItem>,
    /// A Windows file or folder chooser: only its name field and its OK and Cancel buttons are
    /// copied, and the field takes a path only.
    pub path_prompt: bool,
    /// Nothing in it could be read (the program draws its window itself).
    pub unreadable: bool,
}

impl RelayScreen {
    /// What decides whether a changed window is a new question: the title and the kinds and
    /// button texts of its parts. A changing label (a progress percentage) is not.
    fn shape(&self) -> Vec<String> {
        let mut shape = vec![self.title.clone(), self.path_prompt.to_string()];
        shape.extend(self.items.iter().map(|item| match item {
            RelayItem::Text { .. } => "text".to_string(),
            RelayItem::LongText { .. } => "long".to_string(),
            RelayItem::Button { text, .. } => format!("button:{text}"),
            RelayItem::Check { text, .. } => format!("check:{text}"),
            RelayItem::Radio { text, .. } => format!("radio:{text}"),
            RelayItem::Field { .. } => "field".to_string(),
            RelayItem::Choice { options, .. } => format!("choice:{}", options.len()),
        }));
        shape
    }

    /// The text of button `index`, if it is one.
    pub fn button_text(&self, index: usize) -> Option<&str> {
        match self.items.get(index) {
            Some(RelayItem::Button { text, .. }) => Some(text),
            _ => None,
        }
    }
}

/// Responsibility: Say what the relay is doing now (`relay.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum RelayPhase {
    /// The program starts; no window yet.
    Starting,
    /// A window waits for the user's answer.
    Asking {
        /// Grows with every new question, so an answer cannot land on a later window.
        number: u64,
        screen: RelayScreen,
        /// When the window is cancelled if nobody answers.
        answer_by: DateTime<Utc>,
    },
    /// The program works without a window to answer (installing, removing).
    Working,
}

/// Responsibility: Hold the relay's state for the Focus app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayState {
    pub request_id: String,
    pub action: VisibleAction,
    pub started_at: DateTime<Utc>,
    #[serde(flatten)]
    pub phase: RelayPhase,
    /// The answers given so far ("창 1: 예").
    pub answered: Vec<String>,
}

/// Responsibility: Carry the user's answer to one question, from the agent to the service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayAnswer {
    pub request_id: String,
    /// The question answered ([`RelayPhase::Asking`]'s `number`).
    pub number: u64,
    /// The button to press (its item index).
    pub button: usize,
    /// New texts of fields, by item index.
    pub fields: BTreeMap<usize, String>,
    /// New states of check boxes, by item index.
    pub checks: BTreeMap<usize, bool>,
    /// The radio button to choose, by item index.
    pub radio: Option<usize>,
    /// The entries to choose in lists, by item index.
    pub choices: BTreeMap<usize, usize>,
}

/// A button that opens another window (a file chooser, mostly), which the user must not get:
/// "찾아보기…", "변경…", "Browse...", or any text ending in an ellipsis.
pub fn is_blocked_button(text: &str) -> bool {
    let text = text.trim().replace('&', "");
    let lower = text.to_lowercase();
    text.ends_with("...")
        || text.ends_with('…')
        || ["찾아보기", "변경", "browse", "change", "参照", "選択"]
            .iter()
            .any(|word| lower.contains(word))
}

/// A path for a file or folder chooser: a full path on a drive (`C:\…`), nothing that names
/// another kind of place (`shell:`, a web address, a network share) or many files.
pub fn valid_path(text: &str) -> Result<(), String> {
    let text = text.trim();
    let mut characters = text.chars();
    let drive = characters
        .next()
        .is_some_and(|letter| letter.is_ascii_alphabetic())
        && characters.next() == Some(':')
        && characters.next() == Some('\\');
    if !drive {
        return Err("경로는 C:\\처럼 드라이브부터 적어 주세요".into());
    }
    if text.chars().count() > 260 {
        return Err("경로가 너무 깁니다".into());
    }
    if text
        .chars()
        .any(|character| "*?\"<>|".contains(character) || character.is_control())
        || text[2..].contains(':')
    {
        return Err("경로에 쓸 수 없는 글자가 있습니다".into());
    }
    Ok(())
}

/// Is `answer` a possible answer to `screen`? Only enabled parts of the right kind, a button
/// that may be pressed, and safe texts.
pub fn check_answer(screen: &RelayScreen, answer: &RelayAnswer) -> Result<(), String> {
    match screen.items.get(answer.button) {
        Some(RelayItem::Button {
            enabled: true,
            blocked: false,
            ..
        }) => {}
        Some(RelayItem::Button { blocked: true, .. }) => {
            return Err("다른 창을 여는 단추는 누를 수 없습니다".into())
        }
        _ => return Err("누를 수 있는 단추가 아닙니다".into()),
    }
    for (index, text) in &answer.fields {
        if !matches!(
            screen.items.get(*index),
            Some(RelayItem::Field { enabled: true, .. })
        ) {
            return Err("고칠 수 있는 글자 칸이 아닙니다".into());
        }
        if text.chars().count() > MAX_FIELD_CHARACTERS || text.chars().any(char::is_control) {
            return Err("글자 칸에 넣을 수 없는 글입니다".into());
        }
        if screen.path_prompt {
            valid_path(text)?;
        }
    }
    for index in answer.checks.keys() {
        if !matches!(
            screen.items.get(*index),
            Some(RelayItem::Check { enabled: true, .. })
        ) {
            return Err("바꿀 수 있는 체크 상자가 아닙니다".into());
        }
    }
    if let Some(index) = answer.radio {
        if !matches!(
            screen.items.get(index),
            Some(RelayItem::Radio { enabled: true, .. })
        ) {
            return Err("고를 수 있는 선택지가 아닙니다".into());
        }
    }
    for (index, choice) in &answer.choices {
        match screen.items.get(*index) {
            Some(RelayItem::Choice {
                options,
                enabled: true,
                ..
            }) if *choice < options.len() => {}
            _ => return Err("고를 수 있는 목록이 아닙니다".into()),
        }
    }
    Ok(())
}

/// Responsibility: Do the Windows side of a relay: read the program's window, press, cancel,
/// and watch its programs (`relay_windows` in production, a script in tests).
pub trait RelayDriver {
    /// The window the program shows now (`None`: no window of it is showing).
    fn screen(&mut self) -> Option<RelayScreen>;
    /// Apply `answer` to the window last read by [`Self::screen`] and press its button.
    fn answer(&mut self, screen: &RelayScreen, answer: &RelayAnswer) -> Result<(), String>;
    /// Cancel the window last read (its cancel button, or close it).
    fn cancel(&mut self);
    /// Any program of the run still running?
    fn running(&mut self) -> bool;
    /// The program started first has ended (its helpers may still run).
    fn main_exited(&mut self) -> bool;
    /// Stop every program of the run.
    fn stop_all(&mut self);
    /// The first program's exit code, once it ended.
    fn exit_code(&mut self) -> Option<i32>;
}

/// Responsibility: Hold the relay's time limits.
#[derive(Debug, Clone, Copy)]
pub struct RelayLimits {
    /// The whole run.
    pub total: Duration,
    /// One question without an answer: then it is cancelled.
    pub answer: Duration,
    /// After the first program ended, this long without any window ends the run (what still
    /// runs then is a helper left behind).
    pub quiet_after_exit: Duration,
    /// How often the windows are read.
    pub tick: Duration,
}

impl Default for RelayLimits {
    fn default() -> Self {
        RelayLimits {
            total: Duration::from_secs(30 * 60),
            answer: Duration::from_secs(5 * 60),
            quiet_after_exit: Duration::from_secs(120),
            tick: Duration::from_millis(300),
        }
    }
}

fn write_state(data_directory: &Path, state: &RelayState) {
    let path = data_directory.join(RELAY_FILE);
    let temporary = path.with_extension("json.tmp");
    let written = serde_json::to_vec_pretty(state)
        .map_err(std::io::Error::other)
        .and_then(|bytes| fs::write(&temporary, bytes))
        .and_then(|_| fs::rename(&temporary, &path));
    if let Err(error) = written {
        tracing::warn!("could not save {RELAY_FILE}: {error}");
    }
}

/// The relay going on now, if any.
pub fn read_state(data_directory: &Path) -> Option<RelayState> {
    serde_json::from_str(&fs::read_to_string(data_directory.join(RELAY_FILE)).ok()?).ok()
}

/// Hand the user's answer to the service (agent side), when it answers the question shown now.
pub fn send_answer(data_directory: &Path, answer: &RelayAnswer) -> Result<(), String> {
    let state = read_state(data_directory).ok_or("지금 답을 기다리는 설치·지우기가 없습니다")?;
    let RelayPhase::Asking { number, screen, .. } = &state.phase else {
        return Err("지금은 답을 기다리는 창이 없습니다".into());
    };
    if state.request_id != answer.request_id || *number != answer.number {
        return Err("창이 바뀌었습니다. 새 창을 보고 다시 답해 주세요".into());
    }
    check_answer(screen, answer)?;
    let path = data_directory.join(ANSWER_FILE);
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(answer).map_err(|error| error.to_string())?;
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, &path).map_err(|error| error.to_string())
}

fn take_answer(data_directory: &Path) -> Option<RelayAnswer> {
    let path = data_directory.join(ANSWER_FILE);
    let answer = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok();
    let _ = fs::remove_file(&path);
    answer
}

/// Run one relay (service side): ask the user about each window `driver` reads, press what
/// they answer, until every program of the run has ended or a limit is reached. The first
/// program's exit code and what to tell the user (the answers given, what was cancelled).
/// `clock` and `sleep` are the real ones in production.
pub fn run_relay(
    data_directory: &Path,
    request: &VisibleRequest,
    driver: &mut dyn RelayDriver,
    limits: RelayLimits,
    clock: &dyn Fn() -> Instant,
    sleep: &dyn Fn(Duration),
) -> (Option<i32>, String) {
    let started = clock();
    let mut state = RelayState {
        request_id: request.id.clone(),
        action: request.action.clone(),
        started_at: Utc::now(),
        phase: RelayPhase::Starting,
        answered: Vec::new(),
    };
    write_state(data_directory, &state);
    let _ = fs::remove_file(data_directory.join(ANSWER_FILE));
    let mut notes: Vec<String> = Vec::new();
    let mut number = 0u64;
    // The question shown now: its shape and when it was asked.
    let mut asking: Option<(Vec<String>, Instant)> = None;
    let mut last_window = started;
    let ended = loop {
        if !driver.running() {
            break true;
        }
        let now = clock();
        if now.duration_since(started) > limits.total {
            driver.stop_all();
            notes.push(format!(
                "{}분 안에 끝나지 않아 멈췄습니다.",
                limits.total.as_secs() / 60
            ));
            break false;
        }
        match driver.screen() {
            Some(screen) if screen.unreadable => {
                driver.stop_all();
                notes.push(
                    "이 프로그램의 창은 글자와 단추를 읽을 수 없어서 대신 눌러 줄 수 없습니다. \
                     멈췄습니다. '창을 보여 주고' 다시 해 보세요."
                        .into(),
                );
                break false;
            }
            Some(screen) => {
                last_window = now;
                let shape = screen.shape();
                let same_question = asking.as_ref().is_some_and(|(asked, _)| *asked == shape);
                if !same_question {
                    number += 1;
                    asking = Some((shape, now));
                    let _ = fs::remove_file(data_directory.join(ANSWER_FILE));
                }
                let asked_at = asking.as_ref().map_or(now, |(_, at)| *at);
                let answer_by = Utc::now()
                    + chrono::Duration::from_std(limits.answer.saturating_sub(now - asked_at))
                        .unwrap_or_default();
                state.phase = RelayPhase::Asking {
                    number,
                    screen: screen.clone(),
                    answer_by,
                };
                write_state(data_directory, &state);
                if let Some(answer) = take_answer(data_directory)
                    .filter(|answer| answer.request_id == request.id && answer.number == number)
                {
                    match check_answer(&screen, &answer)
                        .and_then(|()| driver.answer(&screen, &answer))
                    {
                        Ok(()) => {
                            let button = screen.button_text(answer.button).unwrap_or_default();
                            state.answered.push(format!("창 {number}: {button}"));
                            // Even the same window again is a new question now.
                            asking = None;
                            state.phase = RelayPhase::Working;
                            write_state(data_directory, &state);
                        }
                        Err(error) => tracing::warn!("relay answer refused: {error}"),
                    }
                } else if now.duration_since(asked_at) > limits.answer {
                    driver.cancel();
                    notes.push(format!(
                        "창 {number}에 {}분 동안 답이 없어 취소했습니다.",
                        limits.answer.as_secs() / 60
                    ));
                    asking = None;
                }
            }
            None => {
                if asking.take().is_some() || state.phase == RelayPhase::Starting {
                    state.phase = RelayPhase::Working;
                    write_state(data_directory, &state);
                }
                if driver.main_exited() && now.duration_since(last_window) > limits.quiet_after_exit
                {
                    // Only helpers without windows are left.
                    driver.stop_all();
                    break true;
                }
            }
        }
        sleep(limits.tick);
    };
    let _ = fs::remove_file(data_directory.join(RELAY_FILE));
    let _ = fs::remove_file(data_directory.join(ANSWER_FILE));
    let mut message = Vec::new();
    if !state.answered.is_empty() {
        message.push(format!("답한 창: {}.", state.answered.join(", ")));
    }
    message.extend(notes);
    let code = if ended { driver.exit_code() } else { None };
    (code, message.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dw_relay_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn button(text: &str) -> RelayItem {
        RelayItem::Button {
            text: text.into(),
            enabled: true,
            blocked: is_blocked_button(text),
        }
    }

    fn remove_question() -> RelayScreen {
        RelayScreen {
            title: "CLIP STUDIO PAINT - InstallShield Wizard".into(),
            items: vec![
                RelayItem::Text {
                    text: "선택한 애플리케이션과 모든 기능을 완전히 제거하시겠습니까?".into(),
                },
                button("예(&Y)"),
                button("아니요(&N)"),
            ],
            ..RelayScreen::default()
        }
    }

    fn folder_question() -> RelayScreen {
        RelayScreen {
            title: "CLIP STUDIO PAINT - InstallShield Wizard".into(),
            items: vec![
                RelayItem::Text {
                    text: "설치 위치를 선택하십시오.".into(),
                },
                RelayItem::Field {
                    text: r"C:\Program Files\CELSYS\".into(),
                    password: false,
                    enabled: true,
                },
                button("변경(&C)..."),
                RelayItem::Check {
                    text: "바탕 화면에 바로 가기 만들기".into(),
                    checked: true,
                    enabled: true,
                },
                button("< 뒤로(&B)"),
                button("다음(&N) >"),
                button("취소"),
            ],
            ..RelayScreen::default()
        }
    }

    fn request() -> VisibleRequest {
        VisibleRequest {
            id: "r1".into(),
            action: VisibleAction::Uninstall {
                program: "Celsys.ClipStudioPaint".into(),
                name: "CLIP STUDIO PAINT 5.1.5".into(),
            },
            label: String::new(),
            requested_at: Utc::now(),
            requested_by: "owner".into(),
            mode: crate::visible::VisibleMode::Relayed,
        }
    }

    #[test]
    fn buttons_that_open_another_window_are_blocked() {
        for text in [
            "변경(&C)...",
            "찾아보기",
            "Browse…",
            "&Change",
            "Options...",
        ] {
            assert!(is_blocked_button(text), "{text} should be blocked");
        }
        for text in ["예(&Y)", "다음(&N) >", "취소", "Next >", "Finish", "제거"] {
            assert!(!is_blocked_button(text), "{text} should not be blocked");
        }
    }

    #[test]
    fn paths_must_be_plain_drive_paths() {
        assert!(valid_path(r"C:\Program Files\CELSYS\").is_ok());
        assert!(valid_path(r"D:\Apps").is_ok());
        for bad in [
            "shell:startup",
            r"\\server\share",
            "https://example.com/x.bat",
            r"C:\Windows\*.exe",
            "cmd",
            r"C:\a\b:stream",
            "",
        ] {
            assert!(valid_path(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn answers_are_checked_against_the_window() {
        let screen = folder_question();
        let next = RelayAnswer {
            button: 5,
            ..RelayAnswer::default()
        };
        assert!(check_answer(&screen, &next).is_ok());
        // The "변경..." button opens a file chooser: refused.
        let change = RelayAnswer {
            button: 2,
            ..RelayAnswer::default()
        };
        assert!(check_answer(&screen, &change)
            .unwrap_err()
            .contains("다른 창을 여는 단추"));
        // A label is not a button; a check box index is not a field.
        assert!(check_answer(&screen, &RelayAnswer::default()).is_err());
        let wrong_field = RelayAnswer {
            button: 5,
            fields: BTreeMap::from([(3, "x".into())]),
            ..RelayAnswer::default()
        };
        assert!(check_answer(&screen, &wrong_field).is_err());
        let new_folder = RelayAnswer {
            button: 5,
            fields: BTreeMap::from([(1, r"D:\CELSYS\".into())]),
            checks: BTreeMap::from([(3, false)]),
            ..RelayAnswer::default()
        };
        assert!(check_answer(&screen, &new_folder).is_ok());
        // In a Windows chooser, the field takes plain paths only.
        let chooser = RelayScreen {
            path_prompt: true,
            ..screen.clone()
        };
        let shell = RelayAnswer {
            button: 5,
            fields: BTreeMap::from([(1, "shell:startup".into())]),
            ..RelayAnswer::default()
        };
        assert!(check_answer(&chooser, &shell).is_err());
        assert!(check_answer(&screen, &shell).is_ok());
    }

    /// A program that shows `windows` one after the other: each answered window goes away.
    struct Script {
        windows: Vec<RelayScreen>,
        pressed: Vec<String>,
        cancelled: usize,
        stopped: bool,
    }

    impl RelayDriver for Script {
        fn screen(&mut self) -> Option<RelayScreen> {
            self.windows.first().cloned()
        }
        fn answer(&mut self, screen: &RelayScreen, answer: &RelayAnswer) -> Result<(), String> {
            self.pressed
                .push(screen.button_text(answer.button).unwrap().to_string());
            self.windows.remove(0);
            Ok(())
        }
        fn cancel(&mut self) {
            self.cancelled += 1;
            self.windows.clear();
        }
        fn running(&mut self) -> bool {
            !self.windows.is_empty() && !self.stopped
        }
        fn main_exited(&mut self) -> bool {
            self.windows.is_empty()
        }
        fn stop_all(&mut self) {
            self.stopped = true;
        }
        fn exit_code(&mut self) -> Option<i32> {
            Some(0)
        }
    }

    #[test]
    fn each_window_is_asked_and_answered_in_turn() {
        let data_directory = folder("turns");
        let mut script = Script {
            windows: vec![remove_question(), folder_question()],
            pressed: Vec::new(),
            cancelled: 0,
            stopped: false,
        };
        let time = Cell::new(Instant::now());
        let seen = RefCell::new(Vec::new());
        // The user: answers the first button that is not blocked... "예" then "다음".
        let user = |_: Duration| {
            time.set(time.get() + Duration::from_millis(300));
            let Some(state) = read_state(&data_directory) else {
                return;
            };
            if let RelayPhase::Asking { number, screen, .. } = state.phase {
                if seen.borrow().contains(&number) {
                    return;
                }
                seen.borrow_mut().push(number);
                let button = if number == 1 { 1 } else { 5 };
                // An answer to an old question is ignored.
                let stale = RelayAnswer {
                    request_id: "r1".into(),
                    number: number + 7,
                    button,
                    ..RelayAnswer::default()
                };
                assert!(send_answer(&data_directory, &stale).is_err());
                assert!(screen.button_text(button).is_some());
                send_answer(
                    &data_directory,
                    &RelayAnswer {
                        request_id: "r1".into(),
                        number,
                        button,
                        ..RelayAnswer::default()
                    },
                )
                .unwrap();
            }
        };
        let (code, message) = run_relay(
            &data_directory,
            &request(),
            &mut script,
            RelayLimits::default(),
            &|| time.get(),
            &user,
        );
        assert_eq!(script.pressed, ["예(&Y)", "다음(&N) >"]);
        assert_eq!(code, Some(0));
        assert!(message.contains("창 1: 예(&Y)"));
        assert!(message.contains("창 2: 다음(&N) >"));
        // Nothing is left behind for the Focus app.
        assert!(read_state(&data_directory).is_none());
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn an_unanswered_window_is_cancelled_and_an_unreadable_one_stops_the_run() {
        let data_directory = folder("timeouts");
        let time = Cell::new(Instant::now());
        let tick = |_: Duration| time.set(time.get() + Duration::from_secs(10));
        let mut silent = Script {
            windows: vec![remove_question()],
            pressed: Vec::new(),
            cancelled: 0,
            stopped: false,
        };
        let (_, message) = run_relay(
            &data_directory,
            &request(),
            &mut silent,
            RelayLimits::default(),
            &|| time.get(),
            &tick,
        );
        assert_eq!(silent.cancelled, 1);
        assert!(message.contains("답이 없어 취소했습니다"));
        let mut drawn = Script {
            windows: vec![RelayScreen {
                unreadable: true,
                ..RelayScreen::default()
            }],
            pressed: Vec::new(),
            cancelled: 0,
            stopped: false,
        };
        let (code, message) = run_relay(
            &data_directory,
            &request(),
            &mut drawn,
            RelayLimits::default(),
            &|| time.get(),
            &tick,
        );
        assert!(drawn.stopped);
        assert_eq!(code, None);
        assert!(message.contains("읽을 수 없어서"));
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn a_changing_label_is_not_a_new_question() {
        let mut progress = remove_question();
        let first = progress.shape();
        progress.items[0] = RelayItem::Text {
            text: "제거하는 중... 40%".into(),
        };
        assert_eq!(progress.shape(), first);
        assert_ne!(folder_question().shape(), first);
    }
}
