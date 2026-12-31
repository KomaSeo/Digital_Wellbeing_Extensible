//! Responsibility: Hold the documents every device shares and answer sync rounds, so that only
//! paired devices can read or change them, and only within the rules.
//!
//! Rules the server keeps, whatever a request says:
//! - A request must open with the key of a paired device, be recent, and carry a counter
//!   higher than any earlier request of that device (no replays).
//! - Only known document names are stored; a device's usage file (`usage/<device>/…`) is
//!   written only by that device.
//! - A push must start from the server's current revision; otherwise it is refused as a
//!   conflict, and the device merges and tries again.
//! - Once the settings are protected (`settings_protection.json` has `protected_since`), a
//!   push turns the protection off only the way it allows ([`protection_may_end`]).
//!
//! - Logins are OPAQUE ([`crate::account`]): the server never gets a password. A name may
//!   start [`MAX_UNFINISHED_LOGINS`] logins that do not end in [`LOGIN_WINDOW_MINUTES`]
//!   minutes (a wrong password ends none); then it waits, so a password cannot be guessed
//!   over the internet. A sign-up is taken only while the server has no account.
//!
//! - Phones ([`crate::phone`]): `POST /phone/api` takes the requests of the phone app (`android/`).
//!   A phone joins with a one-time code a PC made, and its token reaches nothing else: it reads
//!   the to-do list and leaves to-do changes for a PC to review.
//!
//! Storage: `<folder>/devices.json`, `<folder>/accounts.json` (OPAQUE password files),
//! `<folder>/opaque_setup.json` (the server's OPAQUE keys), `<folder>/phone_tokens.json` and
//! `<folder>/documents/<name with / as ~>.json`.

use crate::envelope::{self, Envelope};
use crate::protocol::{
    version_order, Document, PairingCode, Rejected, SyncRequest, SyncResponse,
    MAX_CLOCK_SKEW_SECONDS,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Documents no device makes any more, still taken from devices not yet updated so their sync
/// goes on: `policy.json` held the always-blocked programs until rc.139.
const RETIRED_DOCUMENTS: [&str; 1] = ["policy.json"];

/// The shared document that holds the strict mode.
const PROTECTION_DOCUMENT: &str = "settings_protection.json";

/// Documents every device shares.
pub const SHARED_DOCUMENTS: [&str; 8] = [
    "ai_focus.json",
    "planner.json",
    "settings_protection.json",
    "settings_reservations.json",
    "planner_state.json",
    // The API key, sealed with a key the server never sees ([`crate::vault`]).
    crate::vault::VAULT_DOCUMENT,
    // The rule key's public half, requests and sealed copies.
    crate::rule_key::RULE_KEY_DOCUMENT,
    // The codes the PCs made for phones, and the phones they took off.
    crate::phone::ACCESS_DOCUMENT,
];
/// Documents only the server writes; devices take them as they are.
pub const SERVER_DOCUMENTS: [&str; 2] =
    [crate::users::USERS_DOCUMENT, crate::phone::PHONES_DOCUMENT];
/// The largest request of the phone app.
const MAX_PHONE_BODY_BYTES: usize = 64 * 1024;
/// Wrong phone codes the server takes in [`LOGIN_WINDOW_MINUTES`] before it waits.
const MAX_PHONE_CODE_FAILURES: usize = 10;

/// Builds the phone's view of the to-do list from `planner.json` and `planner_state.json`
/// (the service gives the server one that knows the planner's rules).
pub type PhoneView = std::sync::Arc<dyn Fn(&Value, &Value) -> Value + Send + Sync>;
/// Folders whose files every device shares (one file per login or Windows user).
pub const SHARED_FOLDERS: [&str; 3] = ["grants", "blocks", "states"];
/// The folder of per-device files (`usage/<device>/<user>.json`), summed for the statistics.
pub const DEVICE_FOLDER: &str = "usage";
/// The largest request the server reads.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
/// The largest request line and headers together.
const MAX_HEAD_BYTES: u64 = 16 * 1024;
/// Requests answered at the same time: one owner with about ten devices, each syncing every
/// 20 seconds in a fraction of a second, needs few; more are refused at once.
const MAX_CONNECTIONS: usize = 16;
/// Logins of one name that may start without ending, in [`LOGIN_WINDOW_MINUTES`].
pub const MAX_UNFINISHED_LOGINS: usize = 5;
pub const LOGIN_WINDOW_MINUTES: i64 = 15;
/// How long a started login waits for its second step.
const LOGIN_STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// Responsibility: Describe one paired device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub key: String,
    pub added_at: DateTime<Utc>,
    #[serde(default)]
    pub last_counter: u64,
    #[serde(default)]
    pub last_seen: Option<DateTime<Utc>>,
    /// The program version the device last synced with.
    #[serde(default)]
    pub version: String,
    /// The hashed id of the computer ([`crate::machine_identity`]): a reinstalled PC that
    /// lost its device id logs in again as this device.
    #[serde(default)]
    pub machine_id: Option<String>,
}

/// A device that has not synced for this long is taken off the list by the server (the owner:
/// "기기 자동 삭제·추가 기능을 서버에 추가하고 유저 manual 삭제는 없애기", 30 days). A computer
/// still in use logs in again by itself and comes back; a computer whose administrator may
/// end the strict mode ([`unlock_devices`]) is never taken off, or the strict mode could
/// never end.
pub const PRUNE_AFTER_DAYS: i64 = 30;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Devices {
    devices: Vec<Device>,
    /// Devices taken out with `sync-remove-device`: they may not log in again by themselves
    /// under the same id.
    #[serde(default)]
    removed: Vec<String>,
}

/// Responsibility: Hold one account's OPAQUE password file (nothing a password can be read
/// from).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Account {
    name: String,
    /// Base64 of the serialized `ServerRegistration`.
    password_file: String,
}

/// Responsibility: Hold a login between its two steps.
struct PendingLogin {
    name: String,
    state: opaque_ke::ServerLogin<crate::account::Suite>,
    started: std::time::Instant,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Accounts {
    accounts: Vec<Account>,
}

/// Responsibility: Keep one stored document with its revision.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    revision: u64,
    written_by: String,
    written_at: DateTime<Utc>,
    content: Value,
}

/// Is the protection on in this `settings_protection.json` content?
pub fn protected(content: &Value) -> bool {
    // A protection set to start later is not in force before its time (and may be cancelled).
    // A value that is not a time still protects.
    match content.get("protected_since") {
        None | Some(Value::Null) => false,
        Some(since) => serde_json::from_value::<DateTime<Utc>>(since.clone())
            .map_or(true, |since| since <= Utc::now()),
    }
}

/// May this protection (as `settings_protection.json` holds it) end now, ended by the device
/// `by_device` (`None`: not known, as on a device taking in what the server took)? Never a
/// permanent one (nor one saved before there were options); a time one once its time is over;
/// a password one, or an administrator one, when a device ended it (that device's service
/// checked the password or the administrator rights, which neither the server nor another
/// device can) — an administrator one tied to a device only when that device ended it.
pub fn protection_may_end(protection: &Value, now: DateTime<Utc>, by_device: Option<&str>) -> bool {
    match protection.pointer("/mode/kind").and_then(Value::as_str) {
        Some("until") => protection
            .pointer("/mode/until")
            .and_then(|until| serde_json::from_value::<DateTime<Utc>>(until.clone()).ok())
            .is_some_and(|until| now >= until),
        Some("administrator") => {
            let allowed = unlock_devices(protection);
            match by_device {
                Some(device) if !allowed.is_empty() => allowed.iter().any(|id| id == device),
                _ => true,
            }
        }
        Some("password") => true,
        _ => false,
    }
}

/// Is `pushed` the administrator protection `stored` with another list of computers that may
/// end it, and nothing else changed? Taking one off and naming computers where an older
/// protection named none make it stricter. Putting one on is looser: the device asked its
/// confirmations, which the server cannot check, and the owner chose to trust them ("PC의
/// 확인을 믿음"). The list never becomes empty, which would mean any computer again.
pub fn changes_only_unlock_list(stored: &Value, pushed: &Value) -> bool {
    let without_list = |protection: &Value| {
        let mut mode = protection.get("mode").cloned().unwrap_or(Value::Null);
        if let Some(fields) = mode.as_object_mut() {
            fields.remove("device");
            fields.remove("devices");
        }
        mode
    };
    let is_administrator = |protection: &Value| {
        protection.pointer("/mode/kind").and_then(Value::as_str) == Some("administrator")
    };
    is_administrator(stored)
        && is_administrator(pushed)
        && without_list(stored) == without_list(pushed)
        && !unlock_devices(pushed).is_empty()
}

/// The devices whose administrator may end an administrator protection (as
/// `settings_protection.json` holds it): its list, and the one device older versions named.
/// Empty: any administrator (or not such a protection).
pub fn unlock_devices(protection: &Value) -> Vec<String> {
    if protection.pointer("/mode/kind").and_then(Value::as_str) != Some("administrator") {
        return Vec::new();
    }
    let mut devices: Vec<String> = protection
        .pointer("/mode/devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if let Some(device) = protection.pointer("/mode/device").and_then(Value::as_str) {
        if !devices.iter().any(|id| id == device) {
            devices.push(device.to_string());
        }
    }
    devices
}

/// Is `name` a document the server keeps? `usage/<device>/<file>` only for `device_id`.
pub fn allowed_name(name: &str, device_id: Option<&str>) -> bool {
    let safe_part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|character| character.is_alphanumeric() || "-_.@ ".contains(character))
    };
    if SHARED_DOCUMENTS.contains(&name) || RETIRED_DOCUMENTS.contains(&name) {
        return true;
    }
    if SERVER_DOCUMENTS.contains(&name) {
        return device_id.is_none();
    }
    let parts: Vec<&str> = name.split('/').collect();
    if !name.ends_with(".json") || !parts.iter().all(|part| safe_part(part)) {
        return false;
    }
    match parts.as_slice() {
        [folder, _] => SHARED_FOLDERS.contains(folder),
        [folder, owner, _] => {
            *folder == DEVICE_FOLDER && device_id.is_none_or(|device| device == *owner)
        }
        _ => false,
    }
}

fn file_name(name: &str) -> String {
    name.replace('/', "~")
}

/// Responsibility: Own the server's folder and answer sync rounds one at a time.
pub struct SyncServer {
    folder: PathBuf,
    /// One request at a time: rounds are short, and this keeps revisions simple.
    busy: Mutex<()>,
    /// Account name -> when its recent logins started that did not end.
    unfinished_logins: Mutex<std::collections::HashMap<String, Vec<DateTime<Utc>>>>,
    /// Login id -> a login between its two steps.
    pending_logins: Mutex<std::collections::HashMap<String, PendingLogin>>,
    /// Turns the stored planner files into the phone's to-do list.
    phone_view: Option<PhoneView>,
    /// The last time a PC said it can take phone requests (kept in memory only, so
    /// `phones.json` does not change every round).
    phone_ready_at: Mutex<Option<DateTime<Utc>>>,
    /// When recent wrong phone codes came.
    phone_code_failures: Mutex<Vec<DateTime<Utc>>>,
}

impl SyncServer {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            busy: Mutex::new(()),
            unfinished_logins: Mutex::new(std::collections::HashMap::new()),
            pending_logins: Mutex::new(std::collections::HashMap::new()),
            phone_view: None,
            phone_ready_at: Mutex::new(None),
            phone_code_failures: Mutex::new(Vec::new()),
        }
    }

    /// Give the phone page its to-do list from the stored planner files.
    pub fn with_phone_view(mut self, view: PhoneView) -> Self {
        self.phone_view = Some(view);
        self
    }

    fn accounts_path(&self) -> PathBuf {
        self.folder.join("accounts.json")
    }

    fn load_accounts(&self) -> Accounts {
        read_json(&self.accounts_path()).unwrap_or_default()
    }

    /// The server's OPAQUE keys (its OPRF seed and key pair), made the first time they are
    /// needed. Setting the server up again (an empty folder) makes new ones, so every
    /// account must sign up again.
    fn opaque_setup(&self) -> Result<opaque_ke::ServerSetup<crate::account::Suite>, String> {
        let path = self.folder.join("opaque_setup.json");
        if let Some(text) =
            read_json::<Value>(&path).and_then(|value| value["setup"].as_str().map(str::to_string))
        {
            return opaque_ke::ServerSetup::deserialize(&crate::account::decode(&text)?)
                .map_err(|error| format!("{}: {error}", path.display()));
        }
        let setup = opaque_ke::ServerSetup::<crate::account::Suite>::new(&mut rand_core::OsRng);
        write_json(
            &path,
            &json!({ "setup": crate::account::encode(&setup.serialize()) }),
        )?;
        Ok(setup)
    }

    fn devices_path(&self) -> PathBuf {
        self.folder.join("devices.json")
    }

    fn documents_folder(&self) -> PathBuf {
        self.folder.join("documents")
    }

    fn load_devices(&self) -> Devices {
        read_json(&self.devices_path()).unwrap_or_default()
    }

    fn save_devices(&self, devices: &Devices) -> Result<(), String> {
        write_json(&self.devices_path(), devices)
    }

    /// Pair a new device: its id comes from `name`, its key is new. Show the code once.
    pub fn add_device(&self, name: &str) -> Result<PairingCode, String> {
        let _busy = self.busy.lock();
        let mut devices = self.load_devices();
        let code = Self::new_device(&mut devices, name)?;
        self.save_devices(&devices)?;
        Ok(code)
    }

    /// Add a device named `name` to `devices` with a new id and key.
    fn new_device(devices: &mut Devices, name: &str) -> Result<PairingCode, String> {
        let base: String = name
            .trim()
            .to_lowercase()
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                }
            })
            .collect();
        let base = if base.trim_matches('-').is_empty() {
            "device".to_string()
        } else {
            base.trim_matches('-').to_string()
        };
        let mut id = base.clone();
        let mut number = 2;
        while devices.devices.iter().any(|device| device.id == id) {
            id = format!("{base}-{number}");
            number += 1;
        }
        let key = envelope::new_key()?;
        devices.devices.push(Device {
            id: id.clone(),
            name: name.trim().to_string(),
            key: key.clone(),
            added_at: Utc::now(),
            last_counter: 0,
            last_seen: None,
            version: String::new(),
            machine_id: None,
        });
        Ok(PairingCode { device_id: id, key })
    }

    /// Join a device to the account: give a new key to the device it already was, found by
    /// `previous_device_id` (the same computer logging in again) or else by `machine_id`
    /// (the same computer installed again, which lost its device id); or else pair a new
    /// device.
    fn join_device(
        &self,
        device_name: &str,
        previous_device_id: Option<&str>,
        machine_id: Option<&str>,
    ) -> Result<PairingCode, String> {
        let mut devices = self.load_devices();
        let known = previous_device_id
            .and_then(|previous| {
                devices
                    .devices
                    .iter()
                    .position(|device| device.id == previous)
            })
            .or_else(|| {
                machine_id.and_then(|machine| {
                    devices
                        .devices
                        .iter()
                        .position(|device| device.machine_id.as_deref() == Some(machine))
                })
            });
        let code = match known {
            Some(index) => {
                let device = &mut devices.devices[index];
                device.key = envelope::new_key()?;
                // The device starts its counter again (it forgets its old sync state).
                device.last_counter = 0;
                PairingCode {
                    device_id: device.id.clone(),
                    key: device.key.clone(),
                }
            }
            None => Self::new_device(&mut devices, device_name)?,
        };
        if let Some(machine) = machine_id {
            if let Some(device) = devices
                .devices
                .iter_mut()
                .find(|device| device.id == code.device_id)
            {
                device.machine_id = Some(machine.to_string());
            }
        }
        self.save_devices(&devices)?;
        Ok(code)
    }

    /// Refused while `name` started too many logins lately that did not end; otherwise this
    /// login is counted until it ends.
    fn count_login_start(&self, name: &str, now: DateTime<Utc>) -> Result<(), String> {
        let mut unfinished = self.unfinished_logins.lock();
        let recent = unfinished.entry(name.to_string()).or_default();
        recent.retain(|time| now - *time < chrono::Duration::minutes(LOGIN_WINDOW_MINUTES));
        if recent.len() >= MAX_UNFINISHED_LOGINS {
            return Err(format!(
                "로그인을 너무 많이 시도했습니다. {LOGIN_WINDOW_MINUTES}분 뒤에 다시 하세요"
            ));
        }
        recent.push(now);
        Ok(())
    }

    /// Answer one step of signing up or logging in (`POST /account`).
    pub fn handle_account(
        &self,
        request: &crate::account::AccountRequest,
    ) -> Result<crate::account::AccountAnswer, String> {
        use crate::account::{self as account, AccountAnswer, AccountRequest};
        use opaque_ke::{ServerLogin, ServerLoginParameters, ServerRegistration};
        let _busy = self.busy.lock();
        match request {
            AccountRequest::SignupStart { name, request } => {
                let name = crate::users::clean_name(name)?;
                if !self.load_accounts().accounts.is_empty() {
                    return Err(
                        "이 서버에는 이미 계정이 있습니다. 회원가입 대신 로그인하세요".into(),
                    );
                }
                let started = ServerRegistration::<account::Suite>::start(
                    &self.opaque_setup()?,
                    account::registration_request(request)?,
                    name.as_bytes(),
                )
                .map_err(|error| format!("sign-up: {error}"))?;
                Ok(AccountAnswer::SignupStarted {
                    response: account::encode(&started.message.serialize()),
                })
            }
            AccountRequest::SignupFinish { name, upload } => {
                let name = crate::users::clean_name(name)?;
                if !self.load_accounts().accounts.is_empty() {
                    return Err(
                        "이 서버에는 이미 계정이 있습니다. 회원가입 대신 로그인하세요".into(),
                    );
                }
                let password_file = ServerRegistration::<account::Suite>::finish(
                    account::registration_upload(upload)?,
                );
                write_json(
                    &self.accounts_path(),
                    &Accounts {
                        accounts: vec![Account {
                            name: name.clone(),
                            password_file: account::encode(&password_file.serialize()),
                        }],
                    },
                )?;
                self.write_users(|users| users.add(&name))?;
                tracing::info!("'{name}' signed up");
                Ok(AccountAnswer::SignedUp)
            }
            AccountRequest::LoginStart { name, request } => {
                let name = crate::users::clean_name(name)?;
                let accounts = self.load_accounts();
                if accounts.accounts.is_empty() {
                    return Err(
                        "이 서버에는 아직 계정이 없습니다. 한 PC에서 먼저 회원가입하세요".into(),
                    );
                }
                self.count_login_start(&name, Utc::now())?;
                // An unknown name gets an answer that looks like any other (OPAQUE's dummy
                // password file), so names cannot be probed.
                let password_file = accounts
                    .accounts
                    .iter()
                    .find(|account| account.name == name)
                    .map(|account| {
                        account::decode(&account.password_file).and_then(|bytes| {
                            ServerRegistration::<account::Suite>::deserialize(&bytes)
                                .map_err(|error| error.to_string())
                        })
                    })
                    .transpose()?;
                let started = ServerLogin::start(
                    &mut rand_core::OsRng,
                    &self.opaque_setup()?,
                    password_file,
                    account::credential_request(request)?,
                    name.as_bytes(),
                    ServerLoginParameters::default(),
                )
                .map_err(|error| format!("login: {error}"))?;
                let mut id_bytes = [0u8; 16];
                getrandom::getrandom(&mut id_bytes).map_err(|error| error.to_string())?;
                let login_id: String = id_bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                let mut pending = self.pending_logins.lock();
                pending.retain(|_, login| login.started.elapsed() < LOGIN_STEP_TIMEOUT);
                pending.insert(
                    login_id.clone(),
                    PendingLogin {
                        name,
                        state: started.state,
                        started: std::time::Instant::now(),
                    },
                );
                Ok(AccountAnswer::LoginStarted {
                    login_id,
                    response: account::encode(&started.message.serialize()),
                })
            }
            AccountRequest::LoginFinish {
                login_id,
                finalization,
                sealed,
            } => {
                let pending = self
                    .pending_logins
                    .lock()
                    .remove(login_id)
                    .filter(|login| login.started.elapsed() < LOGIN_STEP_TIMEOUT)
                    .ok_or("the login took too long; log in again")?;
                let finished = pending
                    .state
                    .finish(
                        account::credential_finalization(finalization)?,
                        ServerLoginParameters::default(),
                    )
                    .map_err(|_| account::WRONG_LOGIN.to_string())?;
                let key = account::session_envelope_key(&finished.session_key);
                let envelope_id = format!("login:{login_id}");
                if sealed.device_id != envelope_id {
                    return Err("bad request".into());
                }
                let request: account::DeviceRequest =
                    serde_json::from_slice(&envelope::open(sealed, &key)?)
                        .map_err(|error| format!("bad request: {error}"))?;
                if let Some(previous) = request.previous_device_id.as_deref() {
                    if self
                        .load_devices()
                        .removed
                        .iter()
                        .any(|removed| removed == previous)
                    {
                        return Err(format!(
                            "이 기기('{previous}')는 서버에서 빠졌습니다. 다시 붙이려면 서버에서 \
                             sync-remove-device로 뺀 기록을 지우거나 새 이름으로 로그인하세요"
                        ));
                    }
                }
                let code = self.join_device(
                    &request.device_name,
                    request.previous_device_id.as_deref(),
                    request.machine_id.as_deref(),
                )?;
                // This login ended: it no longer counts against the name.
                if let Some(recent) = self.unfinished_logins.lock().get_mut(&pending.name) {
                    recent.pop();
                }
                tracing::info!(
                    "'{}' logged in on device '{}'",
                    pending.name,
                    code.device_id
                );
                let answer = account::JoinAnswer {
                    account: pending.name,
                    device_id: code.device_id,
                    key: code.key,
                };
                let bytes = serde_json::to_vec(&answer).map_err(|error| error.to_string())?;
                Ok(AccountAnswer::LoggedIn {
                    sealed: envelope::seal(&envelope_id, &key, &bytes)?,
                })
            }
        }
    }

    pub fn remove_device(&self, id: &str) -> Result<(), String> {
        let _busy = self.busy.lock();
        let keep = self
            .load_document(PROTECTION_DOCUMENT)
            .map(|stored| unlock_devices(&stored.content))
            .unwrap_or_default();
        if keep.iter().any(|kept| kept == id) {
            return Err(format!(
                "'{id}' is a computer whose administrator may end the strict mode; it stays"
            ));
        }
        let mut devices = self.load_devices();
        let before = devices.devices.len();
        devices.devices.retain(|device| device.id != id);
        if devices.devices.len() == before {
            return Err(format!("no device '{id}'"));
        }
        if !devices.removed.iter().any(|removed| removed == id) {
            devices.removed.push(id.to_string());
        }
        self.save_devices(&devices)
    }

    pub fn remove_user(&self, name: &str) -> Result<(), String> {
        let _busy = self.busy.lock();
        let clean = name.trim().to_lowercase();
        let mut accounts = self.load_accounts();
        accounts.accounts.retain(|account| account.name != clean);
        write_json(&self.accounts_path(), &accounts)?;
        // A removed login may be signed up again (the server takes a sign-up when it has no
        // account).
        self.write_users(|users| {
            if users.remove(name) {
                Ok(())
            } else {
                Err(format!("no login '{name}'"))
            }
        })
    }

    pub fn users(&self) -> Vec<String> {
        self.load_document(crate::users::USERS_DOCUMENT)
            .and_then(|stored| serde_json::from_value::<crate::users::Users>(stored.content).ok())
            .unwrap_or_default()
            .names()
    }

    /// Change `users.json` (the caller holds `busy`).
    fn write_users(
        &self,
        change: impl FnOnce(&mut crate::users::Users) -> Result<(), String>,
    ) -> Result<(), String> {
        let name = crate::users::USERS_DOCUMENT;
        let current = self.load_document(name);
        let mut users: crate::users::Users = current
            .as_ref()
            .and_then(|stored| serde_json::from_value(stored.content.clone()).ok())
            .unwrap_or_default();
        change(&mut users)?;
        let stored = Stored {
            revision: current.map_or(0, |stored| stored.revision) + 1,
            written_by: "server".into(),
            written_at: Utc::now(),
            content: serde_json::to_value(&users).map_err(|error| error.to_string())?,
        };
        write_json(&self.documents_folder().join(file_name(name)), &stored)
    }

    /// The paired devices, without their keys.
    pub fn devices(&self) -> Vec<Device> {
        self.load_devices()
            .devices
            .into_iter()
            .map(|device| Device {
                key: String::new(),
                ..device
            })
            .collect()
    }

    fn load_document(&self, name: &str) -> Option<Stored> {
        read_json(&self.documents_folder().join(file_name(name)))
    }

    fn all_documents(&self) -> Vec<(String, Stored)> {
        let Ok(entries) = fs::read_dir(self.documents_folder()) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let file = entry.file_name().to_string_lossy().to_string();
                let name = file.replace('~', "/");
                if !allowed_name(&name, None) {
                    return None;
                }
                Some((name, read_json::<Stored>(&entry.path())?))
            })
            .collect()
    }

    /// Answer one sealed request with a sealed response.
    pub fn handle(&self, envelope: &Envelope) -> Result<Envelope, String> {
        let _busy = self.busy.lock();
        let mut devices = self.load_devices();
        let Some(device) = devices
            .devices
            .iter_mut()
            .find(|device| device.id == envelope.device_id)
        else {
            return Err("unknown device".into());
        };
        let plaintext = envelope::open(envelope, &device.key)?;
        let request: SyncRequest =
            serde_json::from_slice(&plaintext).map_err(|error| format!("bad request: {error}"))?;
        let now = Utc::now();
        if (now - request.sent_at).num_seconds().abs() > MAX_CLOCK_SKEW_SECONDS {
            return Err(
                "the request is too old (or the clocks differ by more than 10 minutes)".into(),
            );
        }
        if request.counter <= device.last_counter {
            return Err("the request was already used".into());
        }
        device.last_counter = request.counter;
        device.last_seen = Some(now);
        device.version = request.app_version.clone();
        if request.machine_id.is_some() {
            device.machine_id = request.machine_id.clone();
        }
        let device_id = device.id.clone();
        let key = device.key.clone();
        // Devices that have not synced for [`PRUNE_AFTER_DAYS`] leave the list, but never this
        // one, nor one whose administrator may end the strict mode. A device's own request to
        // take others off (`forget_devices`, from older versions) is ignored: the user no
        // longer removes devices by hand.
        let keep = self
            .load_document(PROTECTION_DOCUMENT)
            .map(|stored| unlock_devices(&stored.content))
            .unwrap_or_default();
        devices.devices.retain(|device| {
            device.id == device_id
                || keep.contains(&device.id)
                || now - device.last_seen.unwrap_or(device.added_at)
                    < chrono::Duration::days(PRUNE_AFTER_DAYS)
        });
        let not_forgotten: Vec<(String, String)> = Vec::new();
        self.save_devices(&devices)?;

        // Every device runs the newest version any of them runs: an older one would drop
        // the settings it does not know when it writes a file.
        let newest = devices
            .devices
            .iter()
            .map(|device| device.version.as_str())
            .max_by_key(|version| version_order(version))
            .unwrap_or_default()
            .to_string();
        if version_order(&request.app_version) < version_order(&newest) {
            return Err(format!(
                "이 PC의 프로그램(버전 {})이 다른 PC(버전 {newest}){} \
                 이 PC를 {newest}로 업데이트하면 다시 동기화합니다",
                if request.app_version.is_empty() {
                    "알 수 없음"
                } else {
                    &request.app_version
                },
                format_args!("{}.", crate::protocol::OUTDATED_REFUSAL)
            ));
        }
        let outdated_devices: Vec<(String, String)> = devices
            .devices
            .iter()
            .filter(|device| {
                device.last_seen.is_some()
                    && version_order(&device.version) < version_order(&newest)
            })
            .map(|device| (device.id.clone(), device.version.clone()))
            .collect();

        let mut rejected = Vec::new();
        for push in &request.pushes {
            match self.accept(&device_id, push, now) {
                Ok(()) => {}
                Err(reason) => rejected.push(Rejected {
                    name: push.name.clone(),
                    reason,
                }),
            }
        }
        // Phones: the ones taken off leave, this PC's outcomes go in, and a PC whose agent
        // runs gets the requests nobody handles (all before the documents are gathered, so
        // this answer already carries them).
        self.update_phones(&device_id, &request, now)?;
        // Every document newer than the device has, and the current version of every
        // refused one (so the device can merge, or take the server's).
        let documents = self
            .all_documents()
            .into_iter()
            .filter(|(name, stored)| {
                request
                    .known
                    .get(name)
                    .is_none_or(|known| stored.revision > *known)
                    || rejected.iter().any(|refused| &refused.name == name)
            })
            .map(|(name, stored)| Document {
                name,
                revision: stored.revision,
                content: stored.content,
                written_by: stored.written_by,
            })
            .collect();
        let response = SyncResponse {
            request_counter: request.counter,
            server_time: now,
            documents,
            rejected,
            outdated_devices,
            devices: devices
                .devices
                .iter()
                .map(|device| (device.id.clone(), device.name.clone()))
                .collect(),
            device_details: devices
                .devices
                .iter()
                .map(|device| crate::protocol::DeviceSummary {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    version: device.version.clone(),
                    last_seen: device.last_seen,
                })
                .collect(),
            not_forgotten,
        };
        let bytes = serde_json::to_vec(&response).map_err(|error| error.to_string())?;
        envelope::seal(&device_id, &key, &bytes)
    }

    fn phone_tokens_path(&self) -> PathBuf {
        self.folder.join(crate::phone::TOKENS_FILE)
    }

    fn phone_access(&self) -> crate::phone::PhoneAccess {
        self.load_document(crate::phone::ACCESS_DOCUMENT)
            .and_then(|stored| serde_json::from_value(stored.content).ok())
            .unwrap_or_default()
    }

    fn phones(&self) -> crate::phone::Phones {
        self.load_document(crate::phone::PHONES_DOCUMENT)
            .and_then(|stored| serde_json::from_value(stored.content).ok())
            .unwrap_or_default()
    }

    /// Change `phones.json` (the caller holds `busy`); written only when `change` says it
    /// changed something.
    fn write_phones(
        &self,
        change: impl FnOnce(&mut crate::phone::Phones) -> Result<bool, String>,
    ) -> Result<(), String> {
        let name = crate::phone::PHONES_DOCUMENT;
        let current = self.load_document(name);
        let mut phones: crate::phone::Phones = current
            .as_ref()
            .and_then(|stored| serde_json::from_value(stored.content.clone()).ok())
            .unwrap_or_default();
        if !change(&mut phones)? {
            return Ok(());
        }
        crate::phone::trim_requests(&mut phones);
        let stored = Stored {
            revision: current.map_or(0, |stored| stored.revision) + 1,
            written_by: "server".into(),
            written_at: Utc::now(),
            content: serde_json::to_value(&phones).map_err(|error| error.to_string())?,
        };
        write_json(&self.documents_folder().join(file_name(name)), &stored)
    }

    /// The phone part of a sync round (the caller holds `busy`).
    fn update_phones(
        &self,
        device_id: &str,
        request: &SyncRequest,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        if request.phone_ready {
            *self.phone_ready_at.lock() = Some(now);
        }
        let removed = self.phone_access().removed;
        if !removed.is_empty() {
            let mut tokens: crate::phone::Tokens =
                read_json(&self.phone_tokens_path()).unwrap_or_default();
            let before = tokens.phones.len();
            tokens
                .phones
                .retain(|token| !removed.contains(&token.phone_id));
            if tokens.phones.len() != before {
                write_json(&self.phone_tokens_path(), &tokens)?;
            }
        }
        self.write_phones(|phones| {
            let dropped = crate::phone::drop_removed(phones, &removed);
            let recorded =
                crate::phone::record_outcomes(phones, device_id, &request.phone_outcomes, now);
            let assigned = request.phone_ready && crate::phone::assign(phones, device_id, now);
            Ok(dropped || recorded || assigned)
        })
    }

    /// Answer one request of the phone page: `{"action": "pair", "code", "name"}`, `{"action":
    /// "list", "token"}` or `{"action": "request", "token", "change", "reason"}`. A refusal is
    /// `{"error": "…"}`, with `"unpaired": true` when the phone must join again.
    pub fn phone_api(&self, body: &Value) -> Value {
        let _busy = self.busy.lock();
        let now = Utc::now();
        let result = match body["action"].as_str().unwrap_or_default() {
            "pair" => self.phone_pair(
                body["code"].as_str().unwrap_or_default(),
                body["name"].as_str().unwrap_or_default(),
                now,
            ),
            "list" => self
                .phone_for(body["token"].as_str().unwrap_or_default())
                .and_then(|phone| self.phone_list(&phone, now)),
            "request" => self
                .phone_for(body["token"].as_str().unwrap_or_default())
                .and_then(|phone| {
                    self.phone_request(
                        &phone,
                        &body["change"],
                        body["reason"].as_str().unwrap_or_default(),
                        now,
                    )
                }),
            _ => Err(json!({ "error": "unknown action" })),
        };
        result.unwrap_or_else(|refusal| refusal)
    }

    /// A phone joins with a code a PC made: it gets a token for the phone page only.
    fn phone_pair(&self, code: &str, name: &str, now: DateTime<Utc>) -> Result<Value, Value> {
        let window = chrono::Duration::minutes(LOGIN_WINDOW_MINUTES);
        {
            let mut failures = self.phone_code_failures.lock();
            failures.retain(|failure| now - *failure < window);
            if failures.len() >= MAX_PHONE_CODE_FAILURES {
                return Err(json!({
                    "error": "코드가 너무 많이 틀렸습니다. 15분 뒤에 다시 해 보세요."
                }));
            }
        }
        let hashed = crate::phone::hash(&crate::phone::normalize_code(code));
        let mut tokens: crate::phone::Tokens =
            read_json(&self.phone_tokens_path()).unwrap_or_default();
        let Some(found) = self.phone_access().codes.into_iter().find(|made| {
            made.hash == hashed && made.expires_at > now && !tokens.used_codes.contains(&made.id)
        }) else {
            self.phone_code_failures.lock().push(now);
            return Err(json!({
                "error": "코드가 맞지 않거나 시간이 지났습니다. PC의 Focus 앱에서 새 코드를 만드세요. \
                          PC가 만든 코드는 20초쯤 뒤부터 쓸 수 있습니다."
            }));
        };
        let failed = |error: String| json!({ "error": error });
        let phone_id = crate::phone::random_hex(8).map_err(failed)?;
        let token = crate::phone::random_hex(32).map_err(failed)?;
        let name: String = name.trim().chars().take(40).collect();
        let phone = crate::phone::Phone {
            id: phone_id.clone(),
            name: if name.is_empty() {
                "휴대폰".into()
            } else {
                name
            },
            paired_at: now,
        };
        tokens.used_codes.push(found.id);
        let excess = tokens.used_codes.len().saturating_sub(200);
        tokens.used_codes.drain(..excess);
        tokens.phones.push(crate::phone::PhoneToken {
            phone_id: phone_id.clone(),
            hash: crate::phone::hash(&token),
        });
        write_json(&self.phone_tokens_path(), &tokens).map_err(failed)?;
        let shown_name = phone.name.clone();
        self.write_phones(|phones| {
            phones.phones.push(phone);
            Ok(true)
        })
        .map_err(failed)?;
        tracing::info!("a phone joined: {shown_name}");
        Ok(json!({ "token": token, "phone": { "id": phone_id, "name": shown_name } }))
    }

    /// The phone whose token this is, unless it was taken off.
    fn phone_for(&self, token: &str) -> Result<crate::phone::Phone, Value> {
        let unpaired = json!({
            "error": "이 휴대폰은 연결되어 있지 않습니다. PC의 Focus 앱에서 코드를 만들어 다시 연결하세요.",
            "unpaired": true,
        });
        if token.is_empty() {
            return Err(unpaired);
        }
        let hashed = crate::phone::hash(token);
        let tokens: crate::phone::Tokens = read_json(&self.phone_tokens_path()).unwrap_or_default();
        let Some(phone_id) = tokens
            .phones
            .iter()
            .find(|kept| kept.hash == hashed)
            .map(|kept| kept.phone_id.clone())
        else {
            return Err(unpaired);
        };
        if self.phone_access().removed.contains(&phone_id) {
            return Err(unpaired);
        }
        self.phones()
            .phones
            .into_iter()
            .find(|phone| phone.id == phone_id)
            .ok_or(unpaired)
    }

    /// What the phone page shows: the to-do list, whether strict mode is on, whether a PC can
    /// take requests now, and this phone's requests (newest first).
    fn phone_list(&self, phone: &crate::phone::Phone, now: DateTime<Utc>) -> Result<Value, Value> {
        let content = |name: &str| {
            self.load_document(name)
                .map(|stored| stored.content)
                .unwrap_or(Value::Null)
        };
        let list = self
            .phone_view
            .as_ref()
            .map(|view| view(&content("planner.json"), &content("planner_state.json")))
            .unwrap_or(Value::Null);
        let pc_ready = self.phone_ready_at.lock().is_some_and(|ready_at| {
            now - ready_at < chrono::Duration::seconds(crate::phone::READY_SECONDS)
        });
        let requests: Vec<Value> = self
            .phones()
            .requests
            .into_iter()
            .rev()
            .filter(|request| request.phone_id == phone.id)
            .take(30)
            .map(|request| {
                let status = match (&request.outcome, &request.assigned_to) {
                    (Some(_), _) => "done",
                    (None, Some(_)) => "handling",
                    (None, None) => "waiting",
                };
                json!({
                    "id": request.id,
                    "at": request.at,
                    "change": request.change,
                    "reason": request.reason,
                    "status": status,
                    "outcome": request.outcome,
                })
            })
            .collect();
        Ok(json!({
            "phone": phone,
            "strict": protected(&content(PROTECTION_DOCUMENT)),
            "pc_ready": pc_ready,
            "list": list,
            "requests": requests,
        }))
    }

    /// Leave a change for a PC to review and apply.
    fn phone_request(
        &self,
        phone: &crate::phone::Phone,
        change: &Value,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Value> {
        let failed = |error: String| json!({ "error": error });
        crate::phone::check_change(change).map_err(failed)?;
        if reason.chars().count() > crate::phone::MAX_REASON_CHARS {
            return Err(failed("이유가 너무 깁니다".into()));
        }
        let waiting = self
            .phones()
            .requests
            .iter()
            .filter(|request| request.phone_id == phone.id && request.outcome.is_none())
            .count();
        if waiting >= crate::phone::MAX_WAITING_PER_PHONE {
            return Err(failed(
                "처리를 기다리는 요청이 너무 많습니다. PC를 켜서 먼저 처리하세요.".into(),
            ));
        }
        let id = crate::phone::random_hex(8).map_err(failed)?;
        let request = crate::phone::PhoneRequest {
            id: id.clone(),
            phone_id: phone.id.clone(),
            at: now,
            change: change.clone(),
            reason: reason.trim().to_string(),
            assigned_to: None,
            assigned_at: None,
            outcome: None,
        };
        self.write_phones(|phones| {
            phones.requests.push(request);
            Ok(true)
        })
        .map_err(failed)?;
        Ok(json!({ "id": id }))
    }

    fn accept(
        &self,
        device_id: &str,
        push: &crate::protocol::Push,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        if !allowed_name(&push.name, Some(device_id)) {
            return Err("not a document this device may write".into());
        }
        let current = self.load_document(&push.name);
        let revision = current.as_ref().map_or(0, |stored| stored.revision);
        if push.base_revision != revision {
            return Err("conflict".into());
        }
        if push.name == "settings_protection.json" {
            if let Some(stored) = current.as_ref().filter(|stored| protected(&stored.content)) {
                if !protected(&push.content)
                    && !protection_may_end(&stored.content, now, Some(device_id))
                {
                    return Err("the protection cannot be turned off".into());
                }
                // How a protection ends is chosen once, when protecting; only the list of
                // computers that may end an administrator one may change.
                if protected(&push.content)
                    && push.content.get("mode") != stored.content.get("mode")
                    && !changes_only_unlock_list(&stored.content, &push.content)
                {
                    return Err("the protection cannot be changed".into());
                }
            }
        }
        let stored = Stored {
            revision: revision + 1,
            written_by: device_id.to_string(),
            written_at: now,
            // Never kept here, whatever a device sends: each device has its own API key.
            content: crate::device_local::shared_part(&push.name, &push.content),
        };
        write_json(
            &self.documents_folder().join(file_name(&push.name)),
            &stored,
        )
    }

    /// The port this server was set up with (`server.json`), for the pairing hint.
    pub fn port(&self) -> Option<u16> {
        read_json::<Value>(&self.folder.join("server.json"))?
            .get("port")?
            .as_u64()
            .and_then(|port| u16::try_from(port).ok())
    }

    /// Serve HTTP on `port` forever (`POST /sync` with an envelope as JSON). At most
    /// [`MAX_CONNECTIONS`] requests are answered at once; more are closed at once, so a
    /// flood of connections cannot use up the server's memory or threads.
    pub fn serve(self: std::sync::Arc<Self>, port: u16) -> std::io::Result<()> {
        let listener = TcpListener::bind(("0.0.0.0", port))?;
        if let Err(error) = write_json(&self.folder.join("server.json"), &json!({ "port": port })) {
            tracing::warn!("could not note the port: {error}");
        }
        tracing::info!("sync server listening on port {port}");
        let open_connections = std::sync::Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming().flatten() {
            if open_connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                open_connections.fetch_sub(1, Ordering::SeqCst);
                drop(stream);
                continue;
            }
            let server = std::sync::Arc::clone(&self);
            let open_connections = std::sync::Arc::clone(&open_connections);
            std::thread::spawn(move || {
                if let Err(error) = server.answer(stream) {
                    tracing::debug!("sync request: {error}");
                }
                open_connections.fetch_sub(1, Ordering::SeqCst);
            });
        }
        Ok(())
    }

    fn answer(&self, stream: TcpStream) -> Result<(), String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| error.to_string())?;
        stream
            .set_write_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| error.to_string())?;
        let mut reader = BufReader::new(stream);
        // The request line and headers together are read through a limit, so a line without
        // an end cannot grow without bound.
        let mut head = (&mut reader).take(MAX_HEAD_BYTES);
        let mut request_line = String::new();
        head.read_line(&mut request_line)
            .map_err(|error| error.to_string())?;
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            if head
                .read_line(&mut line)
                .map_err(|error| error.to_string())?
                == 0
                || line == "\r\n"
            {
                break;
            }
            if !line.ends_with('\n') {
                return Err("the request head is too long".into());
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let content_type = "application/json";
        let (status, body) = if request_line.starts_with("POST /phone/api ") {
            if length > MAX_PHONE_BODY_BYTES {
                (
                    "413 Payload Too Large",
                    json!({ "error": "too large" }).to_string(),
                )
            } else {
                let mut body = vec![0; length];
                reader
                    .read_exact(&mut body)
                    .map_err(|error| error.to_string())?;
                let answer = match serde_json::from_slice::<Value>(&body) {
                    Ok(request) => self.phone_api(&request),
                    Err(error) => json!({ "error": format!("bad request: {error}") }),
                };
                ("200 OK", answer.to_string())
            }
        } else if request_line.starts_with("POST /account ") && length <= 64 * 1024 {
            let mut body = vec![0; length];
            reader
                .read_exact(&mut body)
                .map_err(|error| error.to_string())?;
            match serde_json::from_slice::<crate::account::AccountRequest>(&body)
                .map_err(|error| format!("bad request: {error}"))
                .and_then(|request| self.handle_account(&request))
                .and_then(|answer| {
                    serde_json::to_string(&answer).map_err(|error| error.to_string())
                }) {
                Ok(json) => ("200 OK", json),
                Err(error) => ("403 Forbidden", error),
            }
        } else if !request_line.starts_with("POST /sync ") {
            ("200 OK", "digital wellbeing sync server".to_string())
        } else if length > MAX_BODY_BYTES {
            ("413 Payload Too Large", "too large".to_string())
        } else {
            let mut body = vec![0; length];
            reader
                .read_exact(&mut body)
                .map_err(|error| error.to_string())?;
            match serde_json::from_slice::<Envelope>(&body)
                .map_err(|error| error.to_string())
                .and_then(|envelope| self.handle(&envelope))
                .and_then(|sealed| {
                    serde_json::to_string(&sealed).map_err(|error| error.to_string())
                }) {
                Ok(json) => ("200 OK", json),
                Err(error) => ("403 Forbidden", error),
            }
        };
        let mut stream = reader.into_inner();
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .map_err(|error| error.to_string())
    }
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// Temp file (unique per process and write) + flush to disk + rename, so a crash or power
/// loss leaves the old file or the new one, never an empty one.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!(
        "json.sync.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    written.map_err(|error| {
        let _ = fs::remove_file(&temporary);
        error.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_documents_and_own_usage_are_allowed() {
        assert!(allowed_name("planner.json", Some("laptop")));
        assert!(allowed_name("blocks/work.json", Some("laptop")));
        assert!(allowed_name("usage/laptop/work.json", Some("laptop")));
        assert!(!allowed_name("usage/desktop/work.json", Some("laptop")));
        assert!(allowed_name("usage/desktop/work.json", None));
        assert!(!allowed_name("machine.json", Some("laptop")));
        assert!(!allowed_name("blocks/../ai_focus.json", Some("laptop")));
        assert!(!allowed_name("grants/a/b/c.json", Some("laptop")));
        // Only the server writes the logins; every device reads them.
        assert!(!allowed_name("users.json", Some("laptop")));
        assert!(allowed_name("users.json", None));
    }

    #[test]
    fn a_reinstalled_computer_gets_its_entry_back_and_quiet_devices_leave_by_themselves() {
        let folder = std::env::temp_dir().join(format!("dw_server_forget_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let server = SyncServer::new(folder.clone());
        let laptop = server
            .join_device("Laptop", None, Some("machine-a"))
            .unwrap();
        // Installed again: no device id, the same computer.
        let again = server
            .join_device("Laptop", None, Some("machine-a"))
            .unwrap();
        assert_eq!(again.device_id, laptop.device_id);
        let old_desktop = server
            .join_device("Desktop", None, Some("machine-b"))
            .unwrap();
        let unlocker = server
            .join_device("Office", None, Some("machine-c"))
            .unwrap();
        let other = server
            .join_device("Desktop", None, Some("machine-d"))
            .unwrap();
        assert_eq!(server.devices().len(), 4);
        // The office computer's administrator may end the strict mode.
        server
            .accept(
                &laptop.device_id,
                &crate::protocol::Push {
                    name: PROTECTION_DOCUMENT.into(),
                    base_revision: 0,
                    content: serde_json::json!({
                        "protected_since": Utc::now(),
                        "mode": { "kind": "administrator", "devices": [unlocker.device_id] },
                    }),
                },
                Utc::now(),
            )
            .unwrap();

        // The old desktop and the office computer have been quiet for 31 days, the other
        // desktop for 29.
        let mut devices = server.load_devices();
        for device in &mut devices.devices {
            if device.id == old_desktop.device_id || device.id == unlocker.device_id {
                device.last_seen = Some(Utc::now() - chrono::Duration::days(31));
            }
            if device.id == other.device_id {
                device.last_seen = Some(Utc::now() - chrono::Duration::days(29));
            }
        }
        server.save_devices(&devices).unwrap();
        // An older version still asks to take a device off by hand: ignored.
        let request = SyncRequest {
            sent_at: Utc::now(),
            counter: 1,
            pushes: vec![],
            known: Default::default(),
            app_version: crate::protocol::app_version().to_string(),
            machine_id: Some("machine-a".into()),
            forget_devices: vec![other.device_id.clone()],
            phone_ready: false,
            phone_outcomes: Vec::new(),
        };
        let sealed = envelope::seal(
            &again.device_id,
            &again.key,
            &serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        let answer = server.handle(&sealed).unwrap();
        let response: SyncResponse =
            serde_json::from_slice(&envelope::open(&answer, &again.key).unwrap()).unwrap();
        let left: Vec<String> = server
            .devices()
            .into_iter()
            .map(|device| device.id)
            .collect();
        assert!(
            !left.contains(&old_desktop.device_id),
            "quiet for 30 days: off"
        );
        assert!(
            left.contains(&unlocker.device_id),
            "may end the strict mode: kept"
        );
        assert!(left.contains(&other.device_id), "asked by hand: kept");
        assert!(left.contains(&again.device_id));
        assert!(response.not_forgotten.is_empty());
        // Taken off is not banned: that computer logs in again by itself.
        assert!(!server
            .load_devices()
            .removed
            .contains(&old_desktop.device_id));
        // Not even the server's own command takes off a computer that may end it.
        assert!(server.remove_device(&unlocker.device_id).is_err());
        // An administrator protection with a list ends only from a listed computer.
        let protection = serde_json::json!({
            "mode": { "kind": "administrator", "devices": ["office"], "device": "home" },
        });
        assert!(protection_may_end(&protection, Utc::now(), Some("office")));
        assert!(protection_may_end(&protection, Utc::now(), Some("home")));
        assert!(!protection_may_end(&protection, Utc::now(), Some("vm")));
        // A protection set to start later is not on before its time, and may be cancelled.
        let later = Utc::now() + chrono::Duration::hours(3);
        assert!(!protected(&json!({ "protected_since": later })));
        assert!(protected(
            &json!({ "protected_since": Utc::now() - chrono::Duration::minutes(1) })
        ));
        assert!(protected(&json!({ "protected_since": "not a time" })));
        assert!(!protected(&json!({ "protected_since": null })));
        // The list may shrink (not to nothing), grow, and an empty one may be named.
        let listed = |devices: serde_json::Value| {
            serde_json::json!({ "protected_since": "2026-11-01T00:00:00Z",
                "mode": { "kind": "administrator", "devices": devices } })
        };
        let any = serde_json::json!({ "protected_since": "2026-11-01T00:00:00Z",
            "mode": { "kind": "administrator", "device": null } });
        assert!(changes_only_unlock_list(
            &listed(json!(["a", "b"])),
            &listed(json!(["a"]))
        ));
        assert!(changes_only_unlock_list(&any, &listed(json!(["a", "b"]))));
        assert!(changes_only_unlock_list(
            &listed(json!(["a"])),
            &listed(json!(["a", "b"]))
        ));
        assert!(changes_only_unlock_list(
            &listed(json!(["a"])),
            &listed(json!(["b"]))
        ));
        assert!(!changes_only_unlock_list(
            &listed(json!(["a"])),
            &listed(json!([]))
        ));
        assert!(!changes_only_unlock_list(
            &listed(json!(["a"])),
            &serde_json::json!({ "mode": { "kind": "password", "devices": ["a"] } })
        ));
        let _ = fs::remove_dir_all(&folder);
    }
}
