//! Responsibility: Run a phone as one more device of the account: log it in to the sync
//! server, keep it in sync, run its own agent (planner, window check, user API), and answer
//! the phone app's calls.
//!
//! The Android app loads this library (`android.rs`, through JNI) and calls [`start`] once,
//! then [`call`] for everything its screens do. The calls are the agent's user API methods
//! (the same ones the PC's Focus app sends, see `agent_api::user_api`) and a few of the
//! phone's own ([`Phone::call`]).

#[cfg(target_os = "android")]
mod android;
pub mod screen;

use agent_api::user_api::AgentApi;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use tracing::{info, warn};

/// The phone's user name for the login files (`logins.json` maps it to the account's login,
/// as it maps a Windows account on a PC).
pub const PHONE_USER: &str = "phone";

/// Responsibility: Hold the result of the phone's last sync round, for its screens.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SyncStatus {
    /// When the last round ended (RFC 3339), if one ran.
    pub at: Option<String>,
    /// Why the last round failed; `None` after a good one.
    pub error: Option<String>,
}

/// Responsibility: Hold one phone's state: its data folder, its name, its agent once it runs,
/// and how its last sync went.
pub struct Phone {
    data_directory: PathBuf,
    phone_name: String,
    agent: Mutex<Option<Arc<AgentApi>>>,
    last_sync: Mutex<SyncStatus>,
    /// One sync round at a time (the loop and "sync now").
    syncing: Mutex<()>,
}

impl Phone {
    /// A phone whose files are in `data_directory` (the app's private folder), named
    /// `phone_name` for the sync server (its device id comes from it).
    pub fn new(data_directory: &Path, phone_name: &str) -> Self {
        Self {
            data_directory: data_directory.to_path_buf(),
            phone_name: phone_name.trim().to_string(),
            agent: Mutex::new(None),
            last_sync: Mutex::new(SyncStatus::default()),
            syncing: Mutex::new(()),
        }
    }

    /// Whether this phone logged in to an account (`sync.json` with an account).
    pub fn logged_in(&self) -> bool {
        sync::client::ClientConfig::load(&self.data_directory)
            .is_some_and(|config| config.account.is_some())
    }

    /// Start the agent once the phone is logged in and its first sync brought the account's
    /// files; nothing happens before that, or when it already runs.
    pub fn start_agent_when_ready(&self) -> Result<(), String> {
        let mut agent = self
            .agent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if agent.is_some() || !self.logged_in() {
            return Ok(());
        }
        let running = agent_runtime::start(agent_runtime::AgentSetup {
            session: 0,
            user: PHONE_USER.to_string(),
            desktop: Box::new(screen::PhoneScreen::shared()),
            // Android lets no app close another; blocking is the screen reader's (phase 2).
            closes_programs: false,
            serves_tcp: false,
            // The login changed (logged out on another device): the app starts the agent again
            // the next time it opens.
            on_login_change: Box::new(|| {
                info!("the login changed; the agent starts again when the app opens next");
                std::process::exit(0);
            }),
            // The phone app is the window itself.
            start_focus_app: Arc::new(|| {}),
        })
        .map_err(|error| format!("{error:#}"))?;
        info!("agent started");
        *agent = Some(running.api);
        Ok(())
    }

    /// One sync round now; then the agent starts if it was waiting for the first sync.
    pub fn sync_now(&self) {
        let _one_at_a_time = self
            .syncing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(result) = agent_runtime::device_sync::sync_round(&self.data_directory, false)
        else {
            return;
        };
        let status = SyncStatus {
            at: Some(chrono::Utc::now().to_rfc3339()),
            error: result.err(),
        };
        if let Some(error) = &status.error {
            let last = self
                .last_sync
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if last.error.as_ref() != Some(error) {
                warn!("sync: {error}");
            }
        }
        let good = status.error.is_none();
        *self
            .last_sync
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = status;
        if good {
            if let Err(error) = self.start_agent_when_ready() {
                warn!("the agent did not start: {error}");
            }
        }
    }

    /// Answer one call of the phone app: the phone's own methods (`phone_…`), else the agent's
    /// user API (once the agent runs).
    pub fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            // Whether the phone is logged in, to which server and account, and its last sync.
            "phone_state" => {
                let config = sync::client::ClientConfig::load(&self.data_directory);
                let last_sync = self
                    .last_sync
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                Ok(json!({
                    "logged_in": self.logged_in(),
                    "server": config.as_ref().map(|config| config.server_url.clone()),
                    "device": config.as_ref().map(|config| config.device_id.clone()),
                    "account": config.as_ref().and_then(|config| config.account.as_ref().map(|account| account.name.clone())),
                    "agent_running": self.agent.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_some(),
                    // Strict mode is on (shared by every device): the phone app protects itself
                    // while it is (device owner: no uninstalling, no safe mode, …).
                    "strict": machine::settings::is_protected(&self.data_directory),
                    // Another device runs a newer version: the server refuses this phone until
                    // its app is updated (it cannot update itself).
                    "behind": last_sync.error.as_deref().is_some_and(sync::protocol::refused_as_outdated),
                    "download": sync::phone::APP_DOWNLOAD,
                    "last_sync": last_sync,
                    // Set while this phone, new to the account, may not yet change what the
                    // other devices keep (strict mode): when it may, once one of them saw it.
                    "rule_right": config.as_ref().and_then(|config| {
                        sync::rule_key::rights(&self.data_directory).remove(&config.device_id)
                    }),
                    "version": env!("CARGO_PKG_VERSION"),
                }))
            }
            // Log in to the account (or make the first account of an empty server), sync, and
            // start the agent.
            "phone_login" => {
                let text = |key: &str| params[key].as_str().unwrap_or_default().to_string();
                let request = machine::login::LoginRequestFile {
                    server_url: text("server"),
                    name: text("name"),
                    password: text("password"),
                    signup: params["signup"].as_bool().unwrap_or(false),
                    windows_user: Some(PHONE_USER.to_string()),
                };
                if request.server_url.trim().is_empty()
                    || request.name.trim().is_empty()
                    || request.password.is_empty()
                {
                    return Err("서버 주소, 이름, 비밀번호를 모두 넣으세요.".into());
                }
                let message = agent_runtime::device_sync::log_in_device(
                    &self.data_directory,
                    &request,
                    &self.phone_name,
                )?;
                info!("logged in: {message}");
                self.sync_now();
                let last_sync = self
                    .last_sync
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                Ok(json!({ "message": message, "last_sync": last_sync }))
            }
            "phone_sync_now" => {
                self.sync_now();
                self.call("phone_state", &Value::Null)
            }
            _ => {
                let agent = self
                    .agent
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
                    .ok_or_else(|| {
                        "아직 준비되지 않았습니다: 로그인하고 첫 동기화가 끝나야 합니다."
                            .to_string()
                    })?;
                // The planner answers one request at a time ("busy" while it checks the
                // assignment, or with another call): ask again for a while, as the Focus app
                // does, instead of showing that to the user.
                let mut answer = agent_api::user_api::dispatch(&agent, method, params);
                for _ in 0..BUSY_RETRIES {
                    match &answer {
                        Err(error) if error.contains(PLANNER_BUSY) => {
                            thread::sleep(BUSY_WAIT);
                            answer = agent_api::user_api::dispatch(&agent, method, params);
                        }
                        _ => break,
                    }
                }
                answer
            }
        }
    }
}

/// The agent's user API, once the agent runs.
fn running_agent() -> Option<Arc<AgentApi>> {
    PHONE.get().and_then(|phone| {
        phone
            .agent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    })
}

/// Whether the phone is locked so that only this app may be in front: the same lock that
/// covers a PC's screen (no task yet, paused, report due, login needed; in strict mode only,
/// and never during cheat time).
pub fn cover_now() -> bool {
    running_agent().is_some_and(|agent| {
        agent_api::user_api::lockdown_now(agent.planner.as_deref())
            .is_some_and(|lockdown| lockdown.covers_screen)
    })
}

/// Whether the app in front must go (the phone app presses Home and shows why): an app the
/// window check blocked (Android lets no app close another, so this stands in for the PC's
/// enforcer), or, in strict mode with the AI out of reach, any app but a browser (the PC closes
/// them then). Never during cheat time.
pub fn front_blocked_now() -> bool {
    let Some(front) = screen::front().filter(|front| !front.ignored) else {
        return false;
    };
    let Some(agent) = running_agent() else {
        return false;
    };
    let config = agent.monitor.store().get();
    if config.cheat_active {
        return false;
    }
    let (process, _) = screen::identity(&front);
    if config.is_browser(&process) {
        // Pages are closed by the window check itself (`close_active_tab`).
        return false;
    }
    let blocked = agent
        .monitor
        .state()
        .blocked_processes
        .contains_key(&enforcer::normalize_process_name(&process));
    blocked
        || agent_api::user_api::lockdown_now(agent.planner.as_deref())
            .is_some_and(|lockdown| lockdown.browsers_allowed)
}

/// The planner's answer while it handles another request.
const PLANNER_BUSY: &str = "다른 요청을 아직 처리하고 있습니다";
/// How long to wait before asking a busy planner again, and how often (half a minute).
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
const BUSY_RETRIES: usize = 60;

/// How often the phone syncs (the PCs' interval).
pub const SYNC_INTERVAL: std::time::Duration = agent_runtime::device_sync::SYNC_INTERVAL;

static PHONE: OnceLock<Arc<Phone>> = OnceLock::new();

/// Start the phone once per process: its data folder, its log, its sync loop and (when it is
/// logged in) its agent. Later calls do nothing.
pub fn start(data_directory: &Path, phone_name: &str) -> Result<(), String> {
    if PHONE.get().is_some() {
        return Ok(());
    }
    std::fs::create_dir_all(data_directory).map_err(|error| error.to_string())?;
    // Every crate finds the files through `machine::data_dir()`. Set before any thread starts.
    std::env::set_var("DW_DATA_DIR", data_directory);
    start_logging(data_directory);
    let phone = Arc::new(Phone::new(data_directory, phone_name));
    if PHONE.set(Arc::clone(&phone)).is_err() {
        return Ok(());
    }
    info!(
        "phone starting (version {}, data in {})",
        env!("CARGO_PKG_VERSION"),
        data_directory.display()
    );
    std::panic::set_hook(Box::new(|panic| tracing::error!("panicked: {panic}")));
    if let Err(error) = phone.start_agent_when_ready() {
        warn!("the agent did not start: {error}");
    }
    thread::spawn(move || loop {
        phone.sync_now();
        thread::sleep(SYNC_INTERVAL);
    });
    Ok(())
}

/// Answer one call of the phone app as JSON text: `{"result": …}` or `{"error": "…"}`, like
/// the agent's TCP API.
pub fn call(method: &str, params_text: &str) -> String {
    let answer = match PHONE.get() {
        None => Err("the phone was not started".to_string()),
        Some(phone) => serde_json::from_str::<Value>(if params_text.trim().is_empty() {
            "{}"
        } else {
            params_text
        })
        .map_err(|error| format!("params: {error}"))
        .and_then(|params| phone.call(method, &params)),
    };
    match answer {
        Ok(result) => json!({ "result": result }).to_string(),
        Err(error) => json!({ "error": error }).to_string(),
    }
}

/// The log in `<data>/logs/phone.log` (made new once it passes 5 MB).
fn start_logging(data_directory: &Path) {
    let folder = data_directory.join("logs");
    let path = folder.join("phone.log");
    let too_big = std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 5 * 1024 * 1024);
    let opened = std::fs::create_dir_all(&folder).and_then(|_| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(!too_big)
            .write(true)
            .truncate(too_big)
            .open(&path)
    });
    if let Ok(file) = opened {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .with_ansi(false)
            .with_writer(Mutex::new(file))
            .try_init();
    }
}

#[cfg(test)]
mod tests;
