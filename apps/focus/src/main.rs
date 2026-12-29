//! Responsibility: Show the standard user their daily wellbeing (what to do now, the to-do
//! list, what is blocked), and send their requests (get a task, change it, change the list,
//! ask for access) to the agent of their session.
//!
//! Digital Wellbeing Focus — the app a *standard* (non-admin) user sees.
//!
//! It starts at logon (HKLM Run key written by the installer), runs with the
//! user's own rights, and talks to the agent of the user's session through
//! [`agent_api::user_api`]. Closing it changes nothing: the agent keeps enforcing.
//!
//! Three tabs: **To-do** (`todo.rs`: what to do now, the list, today), **Blocking** (what the
//! AI checks and blocks, asking for access) and **Settings** (`settings.rs`). The app runs all
//! day; the AI checks are called "daily wellbeing", never a "session".
//! - **planner active** (enabled and to-dos are open): the AI assigns the task; changing it
//!   needs a reason the AI approves.
//! - otherwise: the user types what they do and starts or pauses the AI checks freely.
//!
//! The app sits in the tray (`tray.rs`): closing the window hides it, and the tray icon
//! opens it again (or its Settings tab). Starting the app again shows the running one.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod block_prompt;
mod cover;
mod elevate;
mod fonts;
mod help;
mod login;
mod path_picker;
mod reflection;
mod relay_window;
mod reopen;
mod settings;
mod simulation;
mod statistics;
mod style;
mod timetable;
mod todo;
mod tray;
mod week_grid;

use agent_api::user_api::grants::{GrantEvent, GrantLogEntry, GrantTarget};
use agent_api::user_api::{call, Status};
use ai_client::states::StateEvent;
use chrono::{Local, Utc};
use eframe::egui;
use machine::session::current_session_id;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use task_planner::{ChangeRecord, ProposalRecord, TodoChangeRecord};

const POLL: Duration = Duration::from_secs(2);
/// How often the Focus app asks for a new block (a cheap call).
const BLOCK_POLL: Duration = Duration::from_millis(300);
const TITLE: &str = "Digital Wellbeing Focus";
const GREEN: egui::Color32 = egui::Color32::from_rgb(80, 170, 90);
const RED: egui::Color32 = egui::Color32::from_rgb(200, 80, 80);

fn main() -> eframe::Result<()> {
    // One Focus app per session: a second start (Start menu, logon) shows the first.
    if tray::activate_existing(TITLE) {
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([620.0, 780.0])
            .with_title(TITLE),
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|creation_context| {
            fonts::install_system_fonts(&creation_context.egui_ctx);
            style::apply(&creation_context.egui_ctx);
            Ok(Box::new(FocusApp::new(creation_context.egui_ctx.clone())))
        }),
    )
}

/// Responsibility: Hold the latest agent status and request results, shared by the UI thread
/// and the threads that talk to the agent.
#[derive(Default)]
struct Shared {
    status: Option<Result<Status, String>>,
    /// Error of the last request the user sent.
    message: String,
    /// The AI's answer to the last change request.
    decision: Option<ChangeRecord>,
    /// The AI's answer to the last access request.
    access: Option<GrantLogEntry>,
    /// The AI's answer to the last proposed to-do.
    proposal: Option<ProposalRecord>,
    /// The AI's answer to the last to-do change.
    todo_change: Option<TodoChangeRecord>,
    /// The block the agent made last, asked for several times a second (`last_block`), so
    /// the check window opens as soon as an app or tab is closed. `None` until first known.
    newest_block: Option<Option<ai_window_check::NewBlock>>,
}

/// Responsibility: Keep what the user types into the access request form.
struct AccessForm {
    site: bool,
    target: String,
    purpose: String,
}

impl AccessForm {
    /// The app or website as the agent takes it.
    fn target(&self) -> Value {
        if self.site {
            json!({ "kind": "site", "keyword": self.target.trim() })
        } else {
            json!({ "kind": "app", "process": self.target.trim() })
        }
    }

    fn is_filled(&self) -> bool {
        !self.target.trim().is_empty() && self.purpose.trim().chars().count() >= 4
    }

    /// Website or app (with an example of each), its name, and what the request is for.
    fn fields_ui(&mut self, ui: &mut egui::Ui, site: &str, app: &str, purpose_hint: &str) {
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.site, true, "웹사이트");
            ui.radio_value(&mut self.site, false, "앱");
            let hint = if self.site {
                format!("탭 제목에 들어 있는 말, 예: {site}")
            } else {
                format!("프로그램, 예: {app}")
            };
            ui.add(egui::TextEdit::singleline(&mut self.target).hint_text(hint));
        });
        ui.add(
            egui::TextEdit::multiline(&mut self.purpose)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text(purpose_hint),
        );
    }
}

impl Default for AccessForm {
    fn default() -> Self {
        Self {
            site: true,
            target: String::new(),
            purpose: String::new(),
        }
    }
}

/// Responsibility: Remember which kind of change the user picked in the planner's change form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeChoice {
    Done,
    /// The to-do is not finished (it stays on the list).
    NotFinished,
    /// More time for the current task ("연장하기"), reviewed by the AI.
    Extend,
}

/// Responsibility: Name the Focus window's tabs: what to do (the planner's assignment, the
/// to-do list, today), what is blocked (blocks, access requests, the AI's checks), and the
/// settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    /// "일하기": the task the AI picked and asking for a change.
    Work,
    /// "할 일": the to-do list and the appointments.
    Todo,
    Blocking,
    Settings,
    Statistics,
    /// "돌아보기": the reflection box and the AI's rule proposals.
    Reflection,
    Help,
}

/// Responsibility: Draw the Focus window, keep the form inputs, and send requests to the agent
/// without blocking the UI.
struct FocusApp {
    tab: Tab,
    /// Set by the tray thread: switch to the Settings tab on the next frame.
    open_settings: Arc<AtomicBool>,
    settings: settings::SettingsTab,
    /// The reflection's screens and its "this was wrong" forms.
    reflection: reflection::ReflectionState,
    session: u32,
    context: egui::Context,
    shared: Arc<Mutex<Shared>>,
    /// A request is in flight (the AI may take tens of seconds).
    pending: Arc<AtomicBool>,
    // free mode
    // planner mode
    choice: ChangeChoice,
    reason: String,
    /// When the last change request was sent, until its answer (or error) has come.
    change_sent_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Minutes asked for with "연장하기".
    extend_minutes: u32,
    /// The assignment whose time-up was seen last (`None` before the first status): a new
    /// one brings the window up on the Work tab.
    seen_time_up: Option<Option<String>>,
    /// The assignment whose websites were opened last (`None` before the first status).
    opened_for: Option<Option<String>>,
    access: AccessForm,
    /// The privacy request form (`ai_window_check::privacy`).
    privacy: AccessForm,
    login: login::LoginForm,
    timetable: timetable::TimetableView,
    todo_ui: todo::TodoUiState,
    /// Settings questions due at the last status; more than before brings the window up.
    questions_due: usize,
    /// The id of the newest block seen (`None` before the first status): a newer one brings
    /// the window up with [`block_prompt::BlockPrompt`].
    seen_block: Option<Option<String>>,
    block_prompt: Option<block_prompt::BlockPrompt>,
    /// The questions of a relayed install or uninstall, in a window of their own.
    relay_window: relay_window::RelayWindow,
    /// The appointment-extension offer seen last (`None` before the first status): a new one
    /// brings the window up with [`block_prompt::ExtensionPrompt`].
    seen_offer: Option<Option<String>>,
    extension_prompt: Option<block_prompt::ExtensionPrompt>,
    /// Covers every screen while everything is locked.
    cover: cover::Cover,
    /// The part of the Statistics tab shown.
    statistics_view: statistics::StatisticsView,
}

impl FocusApp {
    fn new(context: egui::Context) -> Self {
        let session = current_session_id();
        let shared = Arc::new(Mutex::new(Shared::default()));
        // Poll off the UI thread so a missing agent never freezes the window.
        let poll = Arc::clone(&shared);
        let poll_context = context.clone();
        thread::spawn(move || loop {
            let result = call(session, "status", json!({}));
            let covers = matches!(
                &result,
                Ok(current_status) if current_status
                    .lockdown
                    .as_ref()
                    .is_some_and(|lockdown| lockdown.covers_screen)
            );
            poll.lock().status = Some(result);
            if covers {
                // A window hidden in the tray draws no frames, so it would never start covering
                // the screen, while the agent, seeing the Focus app run, closes whatever stays
                // in front instead, one program after another (the owner: "아직도 전체화면 전환될
                // 때 다른 프로그램 다 꺼지던데"). Show it from here.
                tray::show_window(TITLE);
            }
            poll_context.request_repaint();
            thread::sleep(POLL);
        });
        let block_poll = Arc::clone(&shared);
        let block_context = context.clone();
        thread::spawn(move || loop {
            if let Ok(value) = agent_api::user_api::call_value(session, "last_block", json!({})) {
                let newest: Option<ai_window_check::NewBlock> =
                    serde_json::from_value(value).ok().flatten();
                let mut state = block_poll.lock();
                let changed = state.newest_block.as_ref().is_some_and(|known| {
                    known.as_ref().map(|block| &block.id) != newest.as_ref().map(|block| &block.id)
                });
                if changed || state.newest_block.is_none() {
                    state.newest_block = Some(newest);
                    drop(state);
                    if changed {
                        // A hidden window draws no frames: show it from here.
                        tray::show_window(TITLE);
                    }
                    block_context.request_repaint();
                }
            }
            thread::sleep(BLOCK_POLL);
        });
        let open_settings = Arc::new(AtomicBool::new(false));
        let (tray_context, tray_flag) = (context.clone(), Arc::clone(&open_settings));
        tray::start(move |command| {
            if command == tray::TrayCommand::Settings {
                tray_flag.store(true, Ordering::SeqCst);
            }
            // The window may be hidden, and a hidden window draws no frames that
            // could process a viewport command: show it directly, then sync egui.
            tray::show_window(TITLE);
            tray_context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            tray_context.request_repaint();
        });
        Self {
            tab: Tab::Work,
            open_settings,
            settings: settings::SettingsTab::new(session),
            reflection: Default::default(),
            session,
            context,
            shared,
            pending: Arc::new(AtomicBool::new(false)),
            choice: ChangeChoice::Done,
            reason: String::new(),
            change_sent_at: None,
            extend_minutes: 30,
            seen_time_up: None,
            opened_for: None,
            access: AccessForm::default(),
            privacy: AccessForm::default(),
            login: login::LoginForm::default(),
            timetable: timetable::TimetableView::default(),
            todo_ui: todo::TodoUiState::default(),
            questions_due: 0,
            seen_block: None,
            block_prompt: None,
            relay_window: relay_window::RelayWindow::new(session),
            seen_offer: None,
            extension_prompt: None,
            cover: cover::Cover::default(),
            statistics_view: statistics::StatisticsView::default(),
        }
    }

    /// Send a request on a background thread; the reply replaces the status.
    /// Show the 돌아보기 tab next (from the Work tab's reminder).
    pub(crate) fn open_reflection_tab(&mut self) {
        self.tab = Tab::Reflection;
    }

    fn send(&self, method: &'static str, params: Value) {
        if self.pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let (session, shared, pending, context) = (
            self.session,
            Arc::clone(&self.shared),
            Arc::clone(&self.pending),
            self.context.clone(),
        );
        thread::spawn(move || {
            let result = call(session, method, params);
            {
                let mut shared_state = shared.lock();
                match result {
                    Ok(status) => {
                        shared_state.message.clear();
                        if status.last_decision.is_some() {
                            shared_state.decision = status.last_decision.clone();
                        }
                        if status.last_access.is_some() {
                            shared_state.access = status.last_access.clone();
                        }
                        if status.last_proposal.is_some() {
                            shared_state.proposal = status.last_proposal.clone();
                        }
                        if status.last_todo_change.is_some() {
                            shared_state.todo_change = status.last_todo_change.clone();
                        }
                        shared_state.status = Some(Ok(status));
                    }
                    Err(error) => shared_state.message = error,
                }
            }
            pending.store(false, Ordering::SeqCst);
            context.request_repaint();
        });
    }

    /// Fill the access form from a block-list key: `steam.exe`, `chrome.exe|naver`,
    /// an older `chrome.exe|Funny cats - YouTube` (site name = text after the last
    /// " - "), or a YouTube channel/page key `chrome.exe|youtube channel: cat tv`.
    /// Tab titles never name the channel, so a YouTube block is asked for as
    /// "youtube"; the purpose the user gives then limits what the grant covers.
    fn prefill_access(&mut self, key: &str) {
        match key.split_once('|') {
            // A blocked search (`chrome.exe|search: funny cats?|cat videos`): ask for its
            // words, as plain text (the first alternative, without pattern characters).
            Some((_, title)) if title.starts_with("search: ") => {
                self.access.site = true;
                let pattern = &title["search: ".len()..];
                let first = pattern.split('|').next().unwrap_or(pattern);
                self.access.target = first
                    .chars()
                    .filter(|character| !"\\^$.*+?()[]{}".contains(*character))
                    .collect::<String>()
                    .trim()
                    .to_string();
            }
            Some((_, title)) => {
                self.access.site = true;
                // Page names may contain " - " themselves, so look for the
                // YouTube marker before splitting off the site.
                let site = match title
                    .split_once(" channel: ")
                    .or(title.split_once(" page: "))
                {
                    Some((site, _)) => site,
                    None => title.rsplit(" - ").next().unwrap_or(title),
                };
                self.access.target = site.trim().to_string();
            }
            None => {
                self.access.site = false;
                self.access.target = key.to_string();
            }
        }
    }

    /// Send the access form as a request; the AI decides how long (within the settings'
    /// limits).
    fn send_access_request(&mut self) {
        let target = self.access.target();
        let duration = json!({ "kind": "ai_decides" });
        self.send(
            "request_access",
            json!({ "target": target, "duration": duration, "purpose": self.access.purpose }),
        );
    }

    fn access_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        crate::style::section(ui, "할 일에 필요한 앱과 웹사이트 요청");
        if !status.session_active {
            ui.label("AI 검사가 멈춰 있으므로 따로 요청할 것이 없습니다.");
            return;
        }
        self.access.fields_ui(
            ui,
            "YouTube",
            "spotify.exe",
            "무엇에 쓸지, 예: Rust async 강의 영상 시청",
        );
        let idle = !self.pending.load(Ordering::SeqCst);
        let ready = idle && self.access.is_filled();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(ready, egui::Button::new("요청하기"))
                .clicked()
            {
                self.send_access_request();
                self.access.purpose.clear();
            }
            if !idle {
                ui.spinner();
            }
        });
        self.access_answer_ui(ui, false);
    }

    /// Asking that an app or website is not looked at during the current to-do, and those that
    /// are not now (the owner: "앱별, 웹사이트별 privacy요청을 해서 할일과 연계된 프로그램혹은
    /// 사이트라고 판단되면 검사를 안하는 방식").
    fn privacy_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        crate::style::section(ui, "할 일에 필요한 앱과 웹사이트 프라이버시 요청");
        if !status.session_active {
            ui.label("AI 검사가 멈춰 있으므로 따로 요청할 것이 없습니다.");
            return;
        }
        // An appointment is the current task too, and is called by its own name.
        let in_appointment = status
            .planner
            .as_ref()
            .and_then(|planner| planner.assignment.as_ref())
            .is_some_and(|assignment| assignment.appointment_id.is_some());
        let (during, subject) = if in_appointment {
            ("이 약속 동안", "약속과")
        } else {
            ("이 할 일을 하는 동안", "할 일과")
        };
        ui.small(format!(
            "허용되면 {during} AI가 그 앱이나 웹사이트를 보지 않습니다. {subject} 분명히 관련 \
             있고 그 안에서 딴짓을 하기 어려운 곳만 허용됩니다.",
        ));
        self.privacy.fields_ui(
            ui,
            "마음상담소",
            "kakaotalk.exe",
            "왜 보여 주기 싫은지, 예: 병원 예약에 진료 내용이 보임",
        );
        let idle = !self.pending.load(Ordering::SeqCst);
        ui.horizontal(|ui| {
            // Its own id: the button above has the same words.
            ui.push_id("privacy", |ui| {
                if ui
                    .add_enabled(
                        idle && self.privacy.is_filled(),
                        egui::Button::new("요청하기"),
                    )
                    .clicked()
                {
                    self.send(
                        "request_privacy",
                        json!({
                            "target": self.privacy.target(),
                            "purpose": self.privacy.purpose,
                        }),
                    );
                    self.privacy.purpose.clear();
                }
            });
            if !idle {
                ui.spinner();
            }
        });
        self.access_answer_ui(ui, true);
        for pass in &status.privacy {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(GREEN, "AI가 보지 않음");
                ui.label(format!(
                    "{} — {}까지, 또는 이 {}이 끝날 때까지",
                    target_name(&pass.target),
                    pass.until.with_timezone(&Local).format("%m-%d %H:%M"),
                    if in_appointment { "약속" } else { "할 일" },
                ));
                if ui.small_button("끝내기").clicked() {
                    self.send("end_privacy", json!({ "id": pass.id }));
                }
            });
        }
    }

    /// The AI's answer to the last request for access, or (`privacy`) for privacy.
    fn access_answer_ui(&mut self, ui: &mut egui::Ui, privacy: bool) {
        let access = self.shared.lock().access.clone();
        if let Some(entry) = access.as_ref().filter(|entry| entry.privacy == privacy) {
            let approved = entry.is_approved();
            let granted = match entry.event {
                GrantEvent::Requested { approved: true, .. } if privacy => "허용됨".into(),
                GrantEvent::Requested {
                    approved: true,
                    granted_minutes: Some(minutes),
                    ..
                } => format!("허용됨({minutes}분)"),
                GrantEvent::Requested { approved: true, .. } => "허용됨".into(),
                _ => "거절됨".to_string(),
            };
            let (color, label) = if approved {
                (GREEN, granted.as_str())
            } else {
                (RED, "거절됨")
            };
            let access_key = format!("g{}", entry.at.timestamp());
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(color, label);
                ui.label(&entry.message);
                self.flag_button_ui(
                    ui,
                    access_key.clone(),
                    task_planner::reflection::ReflectionKind::AccessReview,
                    entry.at,
                    format!("{label}: {} ({})", entry.target.label(), entry.purpose),
                    format!("AI 답: {}", entry.message),
                );
            });
            self.flag_form_ui(ui, &access_key);
        }
    }

    /// The temporary states in force (`ai_client::states`): what each is, which AI made it and
    /// until when, with a button to end it now; and a state an AI ended in the last half hour.
    pub(crate) fn states_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        let now = Utc::now();
        let ended_by_ai = status
            .state_log
            .iter()
            .filter(|entry| now - entry.at < chrono::Duration::minutes(30))
            .find_map(|entry| match &entry.event {
                StateEvent::Ended {
                    by: Some(call),
                    reason,
                } => Some((entry, *call, reason)),
                _ => None,
            });
        if status.states.is_empty() && ended_by_ai.is_none() {
            return;
        }
        crate::style::section(ui, "지금의 임시 상태");
        ui.small(
            "AI가 정한, 잠시만 이어지는 상황입니다(길어야 설정의 최대 길이, 기본 하루). 모든 AI 판단(창 검사, 할 일 고르기, \
             심사)이 이것을 함께 봅니다. 끝내면 그 상황이 허용하던 것도 바로 끝납니다.",
        );
        if let Some((entry, call, reason)) = ended_by_ai {
            ui.colored_label(
                RED,
                format!(
                    "{}에 {}가 임시 상태를 끝냈습니다{} 끝난 상태: {}",
                    entry.at.with_timezone(&Local).format("%H:%M"),
                    call.label(),
                    if reason.is_empty() {
                        ".".to_string()
                    } else {
                        format!(": {reason}")
                    },
                    entry.description,
                ),
            );
        }
        if status.states.is_empty() {
            ui.label("지금 이어지는 임시 상태는 없습니다.");
            return;
        }
        let idle = !self.pending.load(Ordering::SeqCst);
        for state in &status.states {
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(idle, egui::Button::new("끝내기")).clicked() {
                    self.send("end_state", json!({ "id": state.id }));
                }
                ui.label(format!(
                    "{} ({}, {}가 정함)",
                    state.description,
                    state_end_text(state),
                    state.created_by.label()
                ));
            });
        }
    }
}

/// When a temporary state ends, for the user: "15:30까지" (today), "12월 24일 15:30까지"
/// (another day; a state may last up to a week), and "또는 이 일이 끝날 때까지" when it also ends
/// with the task.
pub(crate) fn state_end_text(state: &ai_client::states::TemporaryState) -> String {
    let until = state.until.with_timezone(&Local);
    let time = if until.date_naive() == Local::now().date_naive() {
        until.format("%H:%M까지").to_string()
    } else {
        until.format("%-m월 %-d일 %H:%M까지").to_string()
    };
    if state.ends_with_task.is_some() {
        format!("{time} 또는 이 일이 끝날 때까지")
    } else {
        time
    }
}

/// An app or website of a request, for the screen.
fn target_name(target: &GrantTarget) -> String {
    match target {
        GrantTarget::App { process } => process.clone(),
        GrantTarget::Site { keyword } => format!("제목에 \"{keyword}\"가 들어 있는 웹사이트"),
    }
}

impl FocusApp {
    /// The Blocking tab: what the AI checks, what is blocked, and asking for access or privacy.
    fn blocking_tab(&mut self, ui: &mut egui::Ui, status: &Status) {
        crate::style::section(ui, "AI 검사");
        if status.session_active {
            match status.last_check {
                Some(at) => ui.label(format!(
                    "마지막 AI 검사 {} (새 앱과 사이트는 바로 검사합니다)",
                    at.with_timezone(&Local).format("%H:%M:%S"),
                )),
                None => ui.label("곧 첫 AI 검사를 합니다…"),
            };
        } else {
            ui.label("AI 검사가 멈춰 있습니다.");
        }
        if let Some(error) = &status.last_error {
            ui.colored_label(RED, format!("AI 검사가 실패했습니다: {error}"));
        }
        crate::style::section(ui, "지금 걸린 차단");
        if status.blocked.is_empty() {
            ui.label("없습니다.");
        }
        for blocked_entry in &status.blocked {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{} — {}", blocked_entry.key, blocked_entry.reason));
                if ui.small_button("접근 요청").clicked() {
                    self.prefill_access(&blocked_entry.key);
                }
            });
        }

        self.access_ui(ui, status);
        self.privacy_ui(ui, status);
        self.states_ui(ui, status);

        ui.separator();
        egui::CollapsingHeader::new(format!(
            "최근에 끈 프로그램 ({})",
            status.recent_kills.len()
        ))
        .id_salt("recent_kills")
        .default_open(false)
        .show(ui, |ui| {
            ui.small(
                "AI 차단과 잠금 때문에 끈 프로그램입니다. 창이 없는 \
                     백그라운드 프로그램도 들어갑니다. 끄지 못한 프로그램은 빨간 글로 나오고, \
                     몇 초마다 다시 시도합니다.",
            );
            if status.recent_kills.is_empty() {
                ui.label("아직 없습니다.");
            }
            for kill in &status.recent_kills {
                let time = kill
                    .at
                    .with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M:%S")
                    .to_string();
                let line = format!("{time} {} — {}", kill.process_name, kill.reason);
                if kill.terminated {
                    ui.label(line);
                } else {
                    ui.colored_label(RED, format!("{line} (끄지 못함)"));
                }
            }
        });

        ui.small("지난 AI 판정과 비용은 통계 탭에 있습니다.");
    }
}

impl eframe::App for FocusApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        let (status, message) = {
            let shared_state = self.shared.lock();
            (shared_state.status.clone(), shared_state.message.clone())
        };
        // While everything is locked, the window covers every screen (in place of closing
        // every program), with the Work tab and the lock's reason in front.
        let covers = matches!(
            &status,
            Some(Ok(current_status)) if current_status
                .lockdown
                .as_ref()
                .is_some_and(|lockdown| lockdown.covers_screen)
        );
        if self.cover.follow(context, TITLE, covers) {
            self.tab = Tab::Work;
        }
        if context.input(|input| input.viewport().close_requested()) {
            if self.cover.covering() {
                // It cannot be closed or hidden while it covers the screen.
                context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if tray::AVAILABLE {
                // Keep running in the tray; "Quit" in the tray menu ends the app.
                context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                context.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
        if self.open_settings.swap(false, Ordering::SeqCst) {
            self.tab = Tab::Settings;
        }
        // A new "is this update really right?" question: show the window (also from the
        // tray) on the Settings tab, once.
        if let Some(Ok(current_status)) = &status {
            if current_status.settings_questions_due > self.questions_due {
                context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                context.send_viewport_cmd(egui::ViewportCommand::Focus);
                self.tab = Tab::Settings;
            }
            self.questions_due = current_status.settings_questions_due;
            // A new block: bring the window up and ask whether it was right. The quick poll
            // (`newest_block`) sees it first; the status is the fallback.
            let latest_block = self
                .shared
                .lock()
                .newest_block
                .clone()
                .unwrap_or_else(|| current_status.last_block.clone());
            let newest = latest_block.as_ref().map(|block| block.id.clone());
            match &self.seen_block {
                None => self.seen_block = Some(newest),
                Some(seen) if *seen != newest => {
                    if let Some(block) = latest_block.clone() {
                        self.block_prompt = Some(block_prompt::BlockPrompt::new(block));
                        tray::show_window(TITLE);
                        context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        context.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    self.seen_block = Some(newest);
                }
                Some(_) => {}
            }
        }
        // An appointment just ended after its grace time: offer to extend it, once.
        if let Some(Ok(current_status)) = &status {
            let offer = current_status
                .planner
                .as_ref()
                .and_then(|planner| planner.extension_offer.clone());
            let newest = offer
                .as_ref()
                .map(|offer| format!("{}@{}", offer.appointment.id, offer.ended_at));
            match &self.seen_offer {
                None => self.seen_offer = Some(newest),
                Some(seen) if *seen != newest => {
                    if let Some(offer) = offer {
                        self.extension_prompt = Some(block_prompt::ExtensionPrompt::new(offer));
                        tray::show_window(TITLE);
                        context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        context.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    self.seen_offer = Some(newest);
                }
                Some(_) => {}
            }
        }
        // The current task's time is up: bring the window up on the Work tab, where the same
        // "변경 요청" as before takes the report. No window of its own (the owner: "통일해. UI를
        // 불필요하게 늘리니 친구들이 쓰기 힘들어 한다").
        if let Some(Ok(current_status)) = &status {
            let due = current_status
                .planner
                .as_ref()
                .filter(|planner| planner.report_due)
                .and_then(|planner| planner.assignment.clone())
                .filter(|assignment| assignment.appointment_id.is_none());
            let newest = due
                .as_ref()
                .map(|assignment| format!("{}|{:?}", assignment.at, assignment.until));
            match &self.seen_time_up {
                None => self.seen_time_up = Some(newest),
                Some(seen) if *seen != newest => {
                    if due.is_some() {
                        self.tab = Tab::Work;
                        tray::show_window(TITLE);
                        context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        context.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    self.seen_time_up = Some(newest);
                }
                Some(_) => {}
            }
        }
        // A new task: open the websites it clearly needs (once; not again after a restart).
        if let Some(Ok(current_status)) = &status {
            let assignment = current_status
                .planner
                .as_ref()
                .and_then(|planner| planner.assignment.clone());
            let newest = assignment
                .as_ref()
                .map(|assignment| assignment.at.to_rfc3339());
            match &self.opened_for {
                None => self.opened_for = Some(newest),
                Some(opened) if *opened != newest => {
                    for url in assignment.iter().flat_map(|assignment| &assignment.open) {
                        context.open_url(egui::OpenUrl::new_tab(url));
                    }
                    self.opened_for = Some(newest);
                }
                Some(_) => {}
            }
        }
        self.block_prompt_ui(context);
        self.extension_prompt_ui(context);
        self.relay_window.show(context);
        egui::TopBottomPanel::top("tabs").show(context, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Work, "일하기");
                ui.selectable_value(&mut self.tab, Tab::Todo, "할 일");
                ui.selectable_value(&mut self.tab, Tab::Blocking, "차단");
                ui.selectable_value(&mut self.tab, Tab::Settings, "설정");
                ui.selectable_value(&mut self.tab, Tab::Statistics, "통계");
                // The box's count, so a full one is seen.
                let in_box = match &status {
                    Some(Ok(status)) => status
                        .planner
                        .as_ref()
                        .map_or(0, |planner| planner.reflections.len()),
                    _ => 0,
                };
                let label = if in_box > 0 {
                    format!("돌아보기 ({in_box})")
                } else {
                    "돌아보기".to_string()
                };
                ui.selectable_value(&mut self.tab, Tab::Reflection, label);
                ui.selectable_value(&mut self.tab, Tab::Help, "도움말");
            });
        });
        egui::CentralPanel::default().show(context, |ui| {
            // Rows of the to-do list are dragged to move them: a drag that misses a handle
            // must not scroll the page instead (the wheel and the scroll bar still do).
            egui::ScrollArea::vertical().drag_to_scroll(false).show(ui, |ui| {
                let status = match status {
                    Some(Ok(status)) => status,
                    Some(Err(error)) => {
                        ui.colored_label(RED, error);
                        ui.label("차단 규칙은 이와 상관없이 서비스가 계속 지킵니다.");
                        return;
                    }
                    None => {
                        ui.label("agent에 연결하는 중…");
                        return;
                    }
                };
                if let Some(lockdown) = &status.lockdown {
                    style::notice(
                        ui,
                        style::Tone::Error,
                        if lockdown.covers_screen {
                            format!(
                                "모든 앱과 웹사이트가 잠겨 있습니다(이 앱이 화면을 덮고, 다른 앱은 \
                                 닫지 않고 그대로 둡니다). {}",
                                lockdown.reason
                            )
                        } else {
                            format!("모든 앱과 웹사이트가 잠겨 있습니다. {}", lockdown.reason)
                        },
                    );
                    let connection = matches!(
                        lockdown.cause,
                        machine::lockdown::LockdownCause::Connection { .. }
                    );
                    if connection {
                        ui.label(
                            "엄격 모드에서 AI 연결이 끊기면, 연결될 때까지 브라우저의 \
                             Claude·Anthropic 웹사이트 말고는 모든 앱과 웹사이트를 막습니다. 설정 탭의 \
                             AI 연결에서 동작하는 키를 넣고 \"적용\"을 누르면 몇 초 안에 풀립니다. 잠긴 \
                             동안에는 키를 바꾸는 것이 예약되지 않고 바로 적용됩니다.",
                        );
                        help::console_links(ui);
                        if self.tab != Tab::Settings && ui.button("설정 탭 열기").clicked() {
                            self.tab = Tab::Settings;
                        }
                    }
                    if lockdown.cause == machine::lockdown::LockdownCause::Offline {
                        ui.label(
                            "인터넷이 끊기면 AI가 아무것도 검사하지 못하므로, 엄격 모드에서는 몇 분 뒤 \
                             Windows의 프로그램과 이 앱 말고는 모든 앱을 닫습니다. Windows 설정은 \
                             닫지 않으니 아래 단추로 열어 네트워크를 고치세요. 연결되면 몇 초 안에 \
                             풀립니다.",
                        );
                        if network_buttons_ui(ui) {
                            self.cover.step_back(ui.ctx(), TITLE);
                        }
                    }
                    ui.separator();
                }
                // No network, not locked for it yet: say when it will be, so work can be saved
                // first (also under the locks that cover the screen, which it then replaces).
                let locked_for_network = status.lockdown.as_ref().is_some_and(|lockdown| {
                    matches!(
                        lockdown.cause,
                        machine::lockdown::LockdownCause::Offline
                            | machine::lockdown::LockdownCause::Connection { .. }
                    )
                });
                if let Some(since) = status
                    .offline_since
                    .filter(|_| status.settings_protected && !locked_for_network)
                {
                    let left = machine::lockdown::offline_grace() - (chrono::Utc::now() - since);
                    let seconds = left.num_seconds().max(0);
                    style::notice(
                        ui,
                        style::Tone::Warning,
                        format!(
                            "인터넷에 연결되지 않았습니다({}부터). {}분 {}초 안에 다시 연결되지 \
                             않으면 Windows의 프로그램과 이 앱 말고는 모든 앱이 닫힙니다. 지금 하던 \
                             작업을 저장하세요.",
                            since.with_timezone(&chrono::Local).format("%H:%M:%S"),
                            seconds / 60,
                            seconds % 60
                        ),
                    );
                    if network_buttons_ui(ui) {
                        self.cover.step_back(ui.ctx(), TITLE);
                    }
                    if let Some(left) = self.cover.stepped_back_for() {
                        ui.small(format!(
                            "Windows 네트워크 설정을 쓸 수 있도록, 이 화면이 {}분 {}초 동안 맨 앞으로 \
                             나오지 않습니다. 다른 앱을 앞에 두면 몇 초 뒤에 닫힙니다.",
                            left.as_secs() / 60,
                            left.as_secs() % 60
                        ));
                    }
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                    ui.separator();
                }
                if self.login.welcome_ui(ui, status.sync.as_ref()) {
                    return;
                }
                self.login
                    .prompt_ui(ui, &status.login, status.sync.as_ref());
                // A refused or failed request from either tab.
                if !message.is_empty() && self.tab != Tab::Settings {
                    if message.starts_with(task_planner::NOTHING_FITS) {
                        // The AI's answer to "할 일 받기", not a failure.
                        style::notice(ui, style::Tone::Warning, &message);
                    } else {
                        ui.colored_label(RED, &message);
                    }
                }
                match self.tab {
                    Tab::Work => self.work_tab(ui, &status),
                    Tab::Todo => self.todo_tab(ui, &status),
                    Tab::Blocking => self.blocking_tab(ui, &status),
                    Tab::Settings => {
                        self.login.account_ui(
                            ui,
                            self.session,
                            &status.login,
                            status.sync.as_ref(),
                            status.settings_protected,
                        );
                        let cheat_now = status.planner.as_ref().map(|planner| settings::CheatNow {
                            planner,
                            busy: self.pending.load(Ordering::SeqCst),
                            message: &message,
                        });
                        let cheat_request = self.settings.ui(
                            ui,
                            status.settings_protected,
                            status.settings_protection.as_ref(),
                            status.settings_protection_scheduled.as_ref(),
                            status.lockdown.as_ref(),
                            status.sync.as_ref(),
                            cheat_now,
                        );
                        if let Some(method) = cheat_request {
                            self.send(method, json!({}));
                        }
                    }
                    Tab::Statistics => self.statistics_tab(ui, &status),
                    Tab::Reflection => self.reflection_tab(ui, &status),
                    Tab::Help => {
                        if help::help_tab(ui) {
                            self.tab = Tab::Settings;
                        }
                    },
                }
            });
        });
    }
}

/// The buttons that open the Windows network settings: the Settings app's network page and
/// the network adapters ("네트워크 연결"). Both stay open while everything else is locked.
/// True when one was pressed: a covering window must then step back to let them in front.
fn network_buttons_ui(ui: &mut egui::Ui) -> bool {
    let mut pressed = false;
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("네트워크 설정 열기")
            .on_hover_text("Windows 설정 → 네트워크 및 인터넷")
            .clicked()
        {
            pressed = true;
            open_network_settings("ms-settings:network");
        }
        if ui
            .button("Wi-Fi 목록 열기")
            .on_hover_text("Windows 설정 → 네트워크 및 인터넷 → Wi-Fi")
            .clicked()
        {
            pressed = true;
            open_network_settings("ms-settings:network-wifi");
        }
        if ui
            .button("네트워크 어댑터 열기")
            .on_hover_text("제어판의 네트워크 연결(ncpa.cpl)")
            .clicked()
        {
            pressed = true;
            open_network_settings("ncpa.cpl");
        }
    });
    pressed
}

/// Open a page of the Windows settings (`ms-settings:…`) or a control panel item (`….cpl`).
#[cfg(windows)]
fn open_network_settings(page: &str) {
    // Nothing to tell the user when it fails: the buttons stay to press again.
    let _ = if page.ends_with(".cpl") {
        std::process::Command::new("control.exe").arg(page).spawn()
    } else {
        std::process::Command::new("explorer.exe").arg(page).spawn()
    };
}

#[cfg(not(windows))]
fn open_network_settings(_page: &str) {}
