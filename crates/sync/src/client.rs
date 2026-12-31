//! Responsibility: One device's side of sync: which local files are shared, and one sync round
//! that sends this device's changes and takes in the other devices'.
//!
//! Files (all in the device's data folder, written only by the service):
//! - `sync.json`: the server's address, this device's id and key, and the account key when it
//!   logged in ([`ClientConfig`]).
//! - `sync_state.json`: the request counter and the server revision of every document
//!   ([`SyncState`]).
//! - `sync_rule_key.json`: this device's part of the rule key ([`crate::rule_key`]).
//! - `sync_base/<name>.json`: each document as the server last had it, the base of a merge.
//!
//! Which local file is which document:
//! - `ai_focus.json`, `planner.json`, `planner_state.json`,
//!   `settings_protection.json`, `settings_reservations.json`: the same name.
//! - `grants/<user>.json`, `blocks/<user>.json`, `states/<user>.json`: the same name.
//! - `usage/<user>.json` (this device's): `usage/<device>/<user>.json`. Another device's usage
//!   is kept as `usage/<device>~<user>.json`, so everything that adds up `usage\` (statistics,
//!   the daily budget) counts every device. Those copies are never sent back.

use crate::contents::{is_sealed, ContentKey, Unreadable};
use crate::device_local::{shared_part, with_local_part};
use crate::envelope::{self, Envelope};
use crate::merge::merge;
use crate::protocol::{Push, Rejected, SyncRequest, SyncResponse};
use crate::rule_key::{self, LocalRuleKey, Moment, RuleKeyDocument, RULE_KEY_DOCUMENT};
use crate::server::{
    allowed_name, breaks_protection, protected, read_json, unlock_devices, write_json,
    DEVICE_FOLDER, RETIRED_DOCUMENTS, SERVER_DOCUMENTS, SHARED_DOCUMENTS, SHARED_FOLDERS,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "sync.json";
pub const STATE_FILE: &str = "sync_state.json";
pub const BASE_FOLDER: &str = "sync_base";
/// Rounds in one sync (a conflict costs one more round).
const MAX_ROUNDS: usize = 6;
/// The shared document that holds the strict mode.
const PROTECTION_DOCUMENT: &str = "settings_protection.json";
/// What earlier versions kept for the phones that joined with a code (until rc.177).
const RETIRED_FILES: [&str; 3] = ["phone_access.json", "phones.json", "phone_outcomes.json"];
/// Shown when this device has no password for the account (it joined with a code, or the
/// account's password is another one now).
pub const LOGIN_NEEDED: &str = "이 기기는 동기화 서버에 다시 로그인해야 합니다. 설정 탭 맨 위의 \
    \"여러 기기 동기화\"에서 계정의 이름과 비밀번호로 로그인하세요";
/// How long until a server that does not know the rule key yet is asked again.
const RULE_KEY_RETRY_MINUTES: i64 = 60;

/// Responsibility: Say where this device syncs to and with which identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientConfig {
    /// `http://<host>:<port>`.
    pub server_url: String,
    pub device_id: String,
    pub key: String,
    /// The account this device logged in with (none when it was paired with a code): with
    /// it, the device logs in again by itself when the server no longer knows it (the server
    /// was set up again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<crate::account::AccountCredentials>,
}

impl ClientConfig {
    pub fn load(data_directory: &Path) -> Option<Self> {
        read_json(&data_directory.join(CONFIG_FILE))
    }

    pub fn save(&self, data_directory: &Path) -> Result<(), String> {
        write_json(&data_directory.join(CONFIG_FILE), self)
    }
}

/// Responsibility: Remember what this device last had from the server, between rounds and
/// restarts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncState {
    /// The counter of the last request sent (the server refuses any lower one).
    pub counter: u64,
    /// Document name -> the server revision this device's base copy is.
    pub revisions: BTreeMap<String, u64>,
    /// Documents the server has at a lower revision than this device had (it was put back to
    /// an older state) -> that revision: this device sends its own again.
    pub server_behind: BTreeMap<String, u64>,
    /// Documents the server holds sealed ([`crate::contents`]).
    pub sealed: BTreeSet<String>,
    /// Whether the server takes sealed contents; `None`: not asked yet.
    pub server_takes_sealed: Option<bool>,
    pub last_success: Option<DateTime<Utc>>,
    pub last_attempt: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// Pushes the server refused in the last sync (not conflicts), with the reason.
    pub refused: Vec<Rejected>,
    /// Other devices that must be updated before they sync again: (device, its version).
    pub outdated_devices: Vec<(String, String)>,
    /// Every paired device as the server last told: (id, name).
    pub devices: Vec<(String, String)>,
    /// Every paired device with its version and last sync, as the server last told.
    pub device_details: Vec<crate::protocol::DeviceSummary>,
    /// Devices this PC asked to take off the list that the server kept: (id, why).
    pub not_forgotten: Vec<(String, String)>,
    /// When the server last refused the rule key document (an older server program).
    pub rule_key_refused_at: Option<DateTime<Utc>>,
}

impl SyncState {
    pub fn load(data_directory: &Path) -> Self {
        read_json(&data_directory.join(STATE_FILE)).unwrap_or_default()
    }

    fn save(&self, data_directory: &Path) -> Result<(), String> {
        write_json(&data_directory.join(STATE_FILE), self)
    }
}

/// Responsibility: Say what one sync did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyncReport {
    /// Documents this device sent and the server took.
    pub pushed: Vec<String>,
    /// Documents written here from the server (as they were, or merged with this device's).
    pub pulled: Vec<String>,
    /// Documents where both sides had changed, merged.
    pub merged: Vec<String>,
    pub refused: Vec<Rejected>,
    /// Documents another device changed without the rule key: not taken, and sent back as
    /// this device has them.
    pub undone: Vec<String>,
    pub outdated_devices: Vec<(String, String)>,
    pub devices: Vec<(String, String)>,
    pub device_details: Vec<crate::protocol::DeviceSummary>,
    pub not_forgotten: Vec<(String, String)>,
}

/// Top-level values of a document that are never merged inside (one side's whole value wins).
pub fn atomic_keys(document_name: &str) -> &'static [&'static str] {
    match document_name {
        // One device's task with the other's end time would be a task nobody chose.
        // Cheat minutes counted under one device's rules make no sense with the other's.
        "planner_state.json" => &["assignment", "choice", "cheat_wallet"],
        "settings_protection.json" => &["protected_since"],
        // A key and its signature belong together.
        RULE_KEY_DOCUMENT => &["key"],
        _ => &[],
    }
}

/// The local file of `document_name`, or `None` for a name this device does not keep.
pub fn local_path_for(
    data_directory: &Path,
    device_id: &str,
    document_name: &str,
) -> Option<PathBuf> {
    if !allowed_name(document_name, None) {
        return None;
    }
    let parts: Vec<&str> = document_name.split('/').collect();
    match parts.as_slice() {
        [name] => Some(data_directory.join(name)),
        [folder, file] => Some(data_directory.join(folder).join(file)),
        [folder, owner, file] if *folder == DEVICE_FOLDER => {
            let local_name = if *owner == device_id {
                file.to_string()
            } else {
                format!("{owner}~{file}")
            };
            Some(data_directory.join(folder).join(local_name))
        }
        _ => None,
    }
}

/// Is `document_name` another device's file (taken in, never sent)?
fn belongs_to_another_device(device_id: &str, document_name: &str) -> bool {
    let parts: Vec<&str> = document_name.split('/').collect();
    matches!(parts.as_slice(), [folder, owner, _] if *folder == DEVICE_FOLDER && *owner != device_id)
}

/// Is `document_name` taken only with a good signature in strict mode? Not the usage files
/// (each device's own numbers), the ones only the server writes, and the rule key's own.
fn needs_signature(document_name: &str) -> bool {
    document_name != RULE_KEY_DOCUMENT
        && !SERVER_DOCUMENTS.contains(&document_name)
        && !document_name.starts_with(&format!("{DEVICE_FOLDER}/"))
}

/// The documents this device has and may send.
pub fn local_documents(data_directory: &Path, device_id: &str) -> Vec<String> {
    let mut names: Vec<String> = SHARED_DOCUMENTS
        .iter()
        .filter(|name| data_directory.join(name).is_file())
        .map(|name| name.to_string())
        .collect();
    let json_files = |folder: &str| -> Vec<String> {
        let Ok(entries) = fs::read_dir(data_directory.join(folder)) else {
            return Vec::new();
        };
        let mut files: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            // `<name>.json` only (a name may hold dots, e.g. `john.doe.json`): temporary
            // (`….tmp`) and corrupt (`….json.corrupt`) files end otherwise; other devices'
            // files (`<device>~<user>.json`) are taken in, never sent.
            .filter(|file| file.ends_with(".json") && !file.contains('~'))
            .collect();
        files.sort();
        files
    };
    for folder in SHARED_FOLDERS {
        names.extend(
            json_files(folder)
                .into_iter()
                .map(|file| format!("{folder}/{file}")),
        );
    }
    names.extend(
        json_files(DEVICE_FOLDER)
            .into_iter()
            .map(|file| format!("{DEVICE_FOLDER}/{device_id}/{file}")),
    );
    names.retain(|name| allowed_name(name, Some(device_id)));
    names
}

fn read_value(path: &Path) -> Option<Value> {
    read_json(path)
}

/// Responsibility: Run sync rounds for one device's data folder.
pub struct SyncClient {
    data_directory: PathBuf,
    config: ClientConfig,
    /// How long a new device waits for the rule key in strict mode.
    rule_key_wait: Duration,
}

/// Held while one sync runs on a data folder (`sync.lock`), so the service's loop and a
/// `sync-now` never run at once. A lock older than [`STALE_LOCK`] is left from a crash.
struct SyncLock(PathBuf);

const STALE_LOCK: std::time::Duration = std::time::Duration::from_secs(300);

impl SyncLock {
    fn take(data_directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(data_directory).map_err(|error| format!("sync lock: {error}"))?;
        let path = data_directory.join("sync.lock");
        for _ in 0..2 {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > STALE_LOCK);
                    if !stale {
                        return Err("another sync of this PC is running".into());
                    }
                    let _ = fs::remove_file(&path);
                }
                Err(error) => return Err(format!("sync lock: {error}")),
            }
        }
        Err("another sync of this PC is running".into())
    }
}

impl Drop for SyncLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl SyncClient {
    pub fn new(data_directory: PathBuf, config: ClientConfig) -> Self {
        Self {
            data_directory,
            config,
            rule_key_wait: Duration::hours(rule_key::DEFAULT_WAIT_HOURS),
        }
    }

    /// Let a new device wait this long for the rule key in strict mode.
    pub fn rule_key_wait(mut self, wait: Duration) -> Self {
        self.rule_key_wait = wait;
        self
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    fn base_path(&self, document_name: &str) -> PathBuf {
        self.data_directory
            .join(BASE_FOLDER)
            .join(document_name.replace('/', "~"))
    }

    fn local_path(&self, document_name: &str) -> Option<PathBuf> {
        local_path_for(&self.data_directory, &self.config.device_id, document_name)
    }

    /// Documents to send: the local file differs from the base copy (or has none yet), the
    /// server went back to an older one, or it still holds a readable one.
    fn changed_documents(&self, state: &SyncState, sealing: bool) -> Vec<(String, Value)> {
        local_documents(&self.data_directory, &self.config.device_id)
            .into_iter()
            .filter_map(|name| {
                let local = shared_part(&name, &read_value(&self.local_path(&name)?)?);
                let base = read_value(&self.base_path(&name));
                let sent = base.as_ref() == Some(&local)
                    && !state.server_behind.contains_key(&name)
                    && (!sealing || state.sealed.contains(&name));
                (!sent).then_some((name, local))
            })
            .collect()
    }

    /// Write `content` as the local file of `document_name` unless the file already says the
    /// same. Re-reads just before writing, so a change the agent saved meanwhile is merged in
    /// rather than lost.
    fn write_local(
        &self,
        document_name: &str,
        base: Option<&Value>,
        remote: &Value,
        signer: Option<&str>,
    ) -> Result<bool, String> {
        let Some(path) = self.local_path(document_name) else {
            return Ok(false);
        };
        let current_whole = read_value(&path);
        let current = current_whole
            .as_ref()
            .map(|whole| shared_part(document_name, whole));
        let next_shared = match (&current, base) {
            (Some(local), Some(base)) if local != base => {
                merge(base, local, remote, atomic_keys(document_name))
            }
            _ => remote.clone(),
        };
        // A protected device stays protected unless its protection may end now: its own
        // version is sent back at the next round.
        if document_name == PROTECTION_DOCUMENT
            && current
                .as_ref()
                .is_some_and(|local| breaks_protection(local, &next_shared, Utc::now(), signer))
        {
            return Ok(false);
        }
        // This device's own parts (its API key) stay as they are.
        let next = with_local_part(document_name, &next_shared, current_whole.as_ref());
        if current_whole.as_ref() == Some(&next) {
            return Ok(false);
        }
        write_json(&path, &next)?;
        Ok(true)
    }

    /// One sync: send what changed here, take in what changed elsewhere, merge conflicts and
    /// send again, at most [`MAX_ROUNDS`] rounds. `transport` carries one sealed request to the
    /// server and returns its sealed answer.
    pub fn sync_once(
        &self,
        transport: &mut dyn FnMut(&Envelope) -> Result<Envelope, String>,
    ) -> Result<SyncReport, String> {
        let _lock = SyncLock::take(&self.data_directory)?;
        let mut state = SyncState::load(&self.data_directory);
        state.last_attempt = Some(Utc::now());
        let result = self.rounds(&mut state, transport);
        if result.is_ok() {
            let mut rule_key = LocalRuleKey::load(&self.data_directory);
            rule_key.last_synced_at = Some(Utc::now());
            rule_key.save(&self.data_directory)?;
            for name in RETIRED_FILES {
                let _ = fs::remove_file(self.data_directory.join(name));
            }
        }
        match &result {
            Ok(report) => {
                state.last_success = state.last_attempt;
                state.last_error = None;
                state.refused = report.refused.clone();
                state.outdated_devices = report.outdated_devices.clone();
                state.devices = report.devices.clone();
                state.device_details = report.device_details.clone();
                state.not_forgotten = report.not_forgotten.clone();
            }
            Err(error) => state.last_error = Some(error.clone()),
        }
        state.save(&self.data_directory)?;
        result
    }

    /// Strict mode is on, on this device.
    fn strict(&self) -> bool {
        read_value(&self.data_directory.join(PROTECTION_DOCUMENT))
            .is_some_and(|protection| protected(&protection))
    }

    fn rule_key_document(&self) -> Option<RuleKeyDocument> {
        read_json(&self.data_directory.join(RULE_KEY_DOCUMENT))
    }

    /// The first document with a rule key for a server that has none.
    fn start_rule_key(&self, state: &SyncState) -> Result<(), String> {
        let mut local = LocalRuleKey::load(&self.data_directory);
        let document = rule_key::start(
            &mut local,
            &Moment {
                device_id: &self.config.device_id,
                devices: &state.device_details,
                server_key: None,
                strict: self.strict(),
                wait: self.rule_key_wait,
                now: Utc::now(),
            },
        )?;
        local.save(&self.data_directory)?;
        write_json(&self.data_directory.join(RULE_KEY_DOCUMENT), &document)
    }

    /// After a round: ask for the rule key, take it, or give it to the ones that waited.
    /// `true` when something is to be sent now (the document, or the changes held until then).
    fn step_rule_key(&self, devices: &[crate::protocol::DeviceSummary]) -> Result<bool, String> {
        let Some(before) = self.rule_key_document() else {
            return Ok(false);
        };
        let mut local = LocalRuleKey::load(&self.data_directory);
        let had_key = local.holds_key();
        let local_before = local.clone();
        let mut document = before.clone();
        let on_server = read_json::<RuleKeyDocument>(&self.base_path(RULE_KEY_DOCUMENT));
        rule_key::step(
            &mut local,
            &mut document,
            &Moment {
                device_id: &self.config.device_id,
                devices,
                server_key: on_server.as_ref().map(|document| &document.key),
                strict: self.strict(),
                wait: self.rule_key_wait,
                now: Utc::now(),
            },
        )?;
        if local != local_before {
            local.save(&self.data_directory)?;
        }
        if document != before {
            write_json(&self.data_directory.join(RULE_KEY_DOCUMENT), &document)?;
        }
        Ok(document != before || local.holds_key() != had_key)
    }

    /// Put the strict mode back when this device ended or changed it in a way it does not
    /// allow: the other devices would not take that.
    fn undo_broken_protection(&self) -> Result<Option<Rejected>, String> {
        let path = self.data_directory.join(PROTECTION_DOCUMENT);
        let (Some(base), Some(local)) = (
            read_value(&self.base_path(PROTECTION_DOCUMENT)),
            read_value(&path),
        ) else {
            return Ok(None);
        };
        if !breaks_protection(&base, &local, Utc::now(), Some(&self.config.device_id)) {
            return Ok(None);
        }
        write_json(&path, &base)?;
        Ok(Some(Rejected {
            name: PROTECTION_DOCUMENT.into(),
            reason: if protected(&local) {
                "the protection cannot be changed".into()
            } else {
                "the protection cannot be turned off".into()
            },
        }))
    }

    /// `content` of a document as the server sent it, opened. `None`: not one any device of
    /// this account wrote.
    fn opened(
        &self,
        key: Option<&ContentKey>,
        state: &SyncState,
        name: &str,
        revision: u64,
        content: &Value,
    ) -> Result<Option<Value>, String> {
        if SERVER_DOCUMENTS.contains(&name) {
            return Ok(Some(content.clone()));
        }
        if !is_sealed(content) {
            // Once a document was sealed, no device of this account sends it readable.
            return Ok((!state.sealed.contains(name)).then(|| content.clone()));
        }
        match key.ok_or(LOGIN_NEEDED)?.open(name, revision, content) {
            Ok(plain) => Ok(Some(plain)),
            Err(Unreadable::OtherKey) => Err(LOGIN_NEEDED.into()),
            Err(Unreadable::Changed) => Ok(None),
        }
    }

    fn rounds(
        &self,
        state: &mut SyncState,
        transport: &mut dyn FnMut(&Envelope) -> Result<Envelope, String>,
    ) -> Result<SyncReport, String> {
        let mut report = SyncReport::default();
        // A device that never synced takes the server's state first, and only then sends
        // what the server does not have yet (the first device fills an empty server).
        let mut joining = state.revisions.is_empty();
        for name in RETIRED_DOCUMENTS {
            state.revisions.remove(name);
        }
        let mut refused_names: BTreeSet<String> = BTreeSet::new();
        let content_key = self
            .config
            .account
            .as_ref()
            .map(|account| ContentKey::from_vault_key(&account.vault_key));
        if let Some(refusal) = self.undo_broken_protection()? {
            report.refused.push(refusal);
        }
        for _ in 0..MAX_ROUNDS {
            let strict = self.strict();
            // Also when strict mode was ended only here: the others would not take that.
            let others_strict = strict
                || read_value(&self.base_path(PROTECTION_DOCUMENT))
                    .is_some_and(|protection| protected(&protection));
            let server_has_key = state.revisions.contains_key(RULE_KEY_DOCUMENT);
            let starting = !joining && !server_has_key && may_start_rule_key(state);
            if starting && self.rule_key_document().is_none() {
                self.start_rule_key(state)?;
            }
            let rule_key = LocalRuleKey::load(&self.data_directory);
            // A device that was away long takes the others' state as it is ([`rule_key`]).
            let checks_signatures =
                strict && rule_key.holds_key() && !rule_key.was_away(Utc::now());
            let sealing = rule_key.contents_sealed || state.server_takes_sealed == Some(true);
            // A server not met yet is asked first whether it takes sealed contents.
            let asking = !rule_key.contents_sealed && state.server_takes_sealed.is_none();
            if sealing && content_key.is_none() {
                return Err(LOGIN_NEEDED.into());
            }
            // The rule key goes first and alone. In strict mode a device without it sends
            // nothing else but its own usage.
            let sends = |name: &str| {
                if name == RULE_KEY_DOCUMENT {
                    return starting || server_has_key;
                }
                !starting
                    && (!others_strict
                        || !server_has_key
                        || rule_key.holds_key()
                        || !needs_signature(name))
            };
            let mut pushes: Vec<Push> = Vec::new();
            // What each push says, readable.
            let mut pushed_contents: BTreeMap<String, Value> = BTreeMap::new();
            if !joining && !asking {
                for (name, content) in self.changed_documents(state, sealing) {
                    if refused_names.contains(&name) || !sends(&name) {
                        continue;
                    }
                    let known_revision = state.revisions.get(&name).copied().unwrap_or(0);
                    let base_revision = state
                        .server_behind
                        .get(&name)
                        .copied()
                        .unwrap_or(known_revision);
                    pushed_contents.insert(name.clone(), content.clone());
                    let content = if needs_signature(&name) {
                        rule_key::sign(
                            &rule_key,
                            &name,
                            known_revision + 1,
                            &self.config.device_id,
                            content,
                        )
                    } else {
                        content
                    };
                    let content = match content_key.as_ref().filter(|_| sealing) {
                        Some(key) => key.seal(&name, known_revision + 1, &content)?,
                        None => content,
                    };
                    pushes.push(Push {
                        base_revision,
                        known_revision,
                        name,
                        content,
                    });
                }
            }
            state.counter += 1;
            // Saved before sending, so a crash never sends the same counter twice.
            state.save(&self.data_directory)?;
            let request = SyncRequest {
                sent_at: Utc::now(),
                counter: state.counter,
                pushes: pushes.clone(),
                known: state.revisions.clone(),
                app_version: crate::protocol::app_version().to_string(),
                machine_id: crate::machine_identity::get(),
                // The server keeps the device list itself (the user no longer removes
                // devices by hand).
                forget_devices: Vec::new(),
                keep_devices: read_value(&self.data_directory.join(PROTECTION_DOCUMENT))
                    .filter(protected)
                    .map(|protection| unlock_devices(&protection))
                    .unwrap_or_default(),
            };
            let plaintext = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
            let sealed = envelope::seal(&self.config.device_id, &self.config.key, &plaintext)?;
            let answer = transport(&sealed)?;
            if answer.device_id != self.config.device_id {
                return Err("the server answered for another device".into());
            }
            let response: SyncResponse =
                serde_json::from_slice(&envelope::open(&answer, &self.config.key)?)
                    .map_err(|error| format!("bad answer: {error}"))?;
            // Only the answer to this very request counts: an old answer sent again would
            // bring old documents back.
            if response.request_counter != request.counter
                || (Utc::now() - response.server_time).num_seconds().abs()
                    > crate::protocol::MAX_CLOCK_SKEW_SECONDS
            {
                return Err("the answer does not belong to this request".into());
            }

            state.server_takes_sealed = Some(response.takes_sealed_contents);
            if response.takes_sealed_contents && !rule_key.contents_sealed {
                let mut local = LocalRuleKey::load(&self.data_directory);
                local.contents_sealed = true;
                local.save(&self.data_directory)?;
            }
            if rule_key.contents_sealed && !response.takes_sealed_contents {
                return Err(
                    "동기화 서버가 내용을 암호화하지 않는 옛 버전으로 바뀌어서 동기화하지 않습니다. \
                     서버를 업데이트하세요"
                        .into(),
                );
            }
            report.outdated_devices = response.outdated_devices.clone();
            report.devices = response.devices.clone();
            report.device_details = response.device_details.clone();
            report
                .not_forgotten
                .extend(response.not_forgotten.iter().cloned());
            let mut conflicts = 0;
            for refusal in &response.rejected {
                if refusal.reason == "conflict" {
                    conflicts += 1;
                } else if refusal.name == RULE_KEY_DOCUMENT {
                    // An older server program: everything goes on as before the rule key.
                    state.rule_key_refused_at = Some(Utc::now());
                    let _ = fs::remove_file(self.data_directory.join(RULE_KEY_DOCUMENT));
                } else {
                    refused_names.insert(refusal.name.clone());
                    if !report.refused.contains(refusal) {
                        report.refused.push(refusal.clone());
                    }
                }
            }
            let rejected =
                |name: &str| response.rejected.iter().any(|refusal| refusal.name == name);
            for push in &pushes {
                if !rejected(&push.name) && !report.pushed.contains(&push.name) {
                    report.pushed.push(push.name.clone());
                }
            }
            let mut undone = false;
            // This server tells what it has: a document it has at a lower revision than this
            // device had is an older one put back.
            let tells_revisions = response.takes_sealed_contents && !joining;
            for document in &response.documents {
                let pushed_here = pushes.iter().find(|push| push.name == document.name);
                if pushed_here.is_some_and(|push| push.content == document.content) {
                    // The server took this device's version: it is the new base.
                    write_json(
                        &self.base_path(&document.name),
                        &pushed_contents[&document.name],
                    )?;
                    state.server_behind.remove(&document.name);
                    if sealing {
                        state.sealed.insert(document.name.clone());
                    }
                    state
                        .revisions
                        .insert(document.name.clone(), document.revision);
                    continue;
                }
                let own_document =
                    !belongs_to_another_device(&self.config.device_id, &document.name)
                        && !SERVER_DOCUMENTS.contains(&document.name.as_str());
                let opened = self.opened(
                    content_key.as_ref(),
                    state,
                    &document.name,
                    document.revision,
                    &document.content,
                )?;
                if tells_revisions
                    && own_document
                    && state
                        .revisions
                        .get(&document.name)
                        .is_some_and(|known| document.revision < *known)
                {
                    // An older version put back: not taken (see below).
                    continue;
                }
                let Some(opened) = opened else {
                    tracing::warn!(
                        "sync: {} was not written by a device of this account; not taken",
                        document.name
                    );
                    state
                        .revisions
                        .insert(document.name.clone(), document.revision);
                    if own_document {
                        // Without a base this device's version goes out again.
                        let _ = fs::remove_file(self.base_path(&document.name));
                        report.undone.push(document.name.clone());
                        undone = true;
                    }
                    continue;
                };
                if is_sealed(&document.content) {
                    state.sealed.insert(document.name.clone());
                }
                state.server_behind.remove(&document.name);
                let (content, signer) = if needs_signature(&document.name) {
                    rule_key::verify(&rule_key, &document.name, document.revision, &opened)
                } else {
                    (opened, None)
                };
                if checks_signatures && needs_signature(&document.name) && signer.is_none() {
                    // Changed by a device without the rule key: this device's version stays and
                    // goes back to the server on top of that one.
                    if !refused_names.contains(&document.name) {
                        tracing::warn!(
                            "sync: {} from {} is not signed with the rule key; not taken",
                            document.name,
                            document.written_by
                        );
                        write_json(&self.base_path(&document.name), &content)?;
                        state
                            .revisions
                            .insert(document.name.clone(), document.revision);
                        report.undone.push(document.name.clone());
                        undone = true;
                    }
                    continue;
                }
                // Another device's file, or a push the server refused for a rule: the server's
                // version is taken as it is.
                if belongs_to_another_device(&self.config.device_id, &document.name)
                    || SERVER_DOCUMENTS.contains(&document.name.as_str())
                    || refused_names.contains(&document.name)
                {
                    if self.write_local(&document.name, None, &content, signer.as_deref())? {
                        report.pulled.push(document.name.clone());
                    }
                    state
                        .revisions
                        .insert(document.name.clone(), document.revision);
                    continue;
                }
                let base = if joining {
                    // Joining: the server's version replaces this device's.
                    None
                } else {
                    Some(read_value(&self.base_path(&document.name)).unwrap_or(Value::Null))
                };
                let local_before = self
                    .local_path(&document.name)
                    .and_then(|path| read_value(&path))
                    .map(|whole| shared_part(&document.name, &whole));
                let had_local_changes = match (&local_before, &base) {
                    (Some(local), Some(base)) => local != base && local != &content,
                    _ => false,
                };
                if self.write_local(&document.name, base.as_ref(), &content, signer.as_deref())? {
                    report.pulled.push(document.name.clone());
                }
                if had_local_changes && !report.merged.contains(&document.name) {
                    report.merged.push(document.name.clone());
                }
                write_json(&self.base_path(&document.name), &content)?;
                state
                    .revisions
                    .insert(document.name.clone(), document.revision);
            }
            if tells_revisions {
                for (name, known) in &state.revisions {
                    let on_server = response.revisions.get(name).copied().unwrap_or(0);
                    let mine = !belongs_to_another_device(&self.config.device_id, name)
                        && !SERVER_DOCUMENTS.contains(&name.as_str());
                    if mine
                        && on_server < *known
                        && state.server_behind.insert(name.clone(), on_server) != Some(on_server)
                    {
                        tracing::warn!(
                            "sync: the server went back to revision {on_server} of {name} \
                             (this device had {known}); sending this device's again"
                        );
                        report.undone.push(name.clone());
                        undone = true;
                    }
                }
            }
            let rule_key_moved = state.revisions.contains_key(RULE_KEY_DOCUMENT)
                && self.step_rule_key(&response.device_details)?;
            state.device_details = response.device_details.clone();
            state.save(&self.data_directory)?;
            let was_joining = joining;
            joining = false;
            // The rule key's own round, or a change it made to what may be sent.
            if starting
                || asking
                || undone
                || rule_key_moved
                || (!state.revisions.contains_key(RULE_KEY_DOCUMENT) && may_start_rule_key(state))
            {
                continue;
            }
            // Done once nothing is left to send (a conflict leaves the merged version to send).
            let left = self
                .changed_documents(state, sealing)
                .into_iter()
                .filter(|(name, _)| !refused_names.contains(name) && sends(name))
                .count();
            if left == 0 || (!was_joining && conflicts == 0) {
                break;
            }
        }
        report.pulled.sort();
        report.pulled.dedup();
        Ok(report)
    }
}

/// May the first rule key be made now? Not when the server just showed it does not know it.
fn may_start_rule_key(state: &SyncState) -> bool {
    state
        .rule_key_refused_at
        .is_none_or(|refused| Utc::now() - refused >= Duration::minutes(RULE_KEY_RETRY_MINUTES))
}

/// Send one envelope to `server_url` (`POST /sync`) and return the answer.
pub fn http_transport(server_url: &str) -> impl FnMut(&Envelope) -> Result<Envelope, String> {
    let url = format!("{}/sync", server_url.trim_end_matches('/'));
    let agent = https_certificate::agent_builder()
        .timeout(std::time::Duration::from_secs(60))
        .build();
    move |sealed: &Envelope| match agent.post(&url).send_json(sealed) {
        Ok(response) => response
            .into_json::<Envelope>()
            .map_err(|error| format!("bad answer from the server: {error}")),
        Err(ureq::Error::Status(code, response)) => Err(format!(
            "the server refused ({code}): {}",
            response.into_string().unwrap_or_default()
        )),
        Err(error) => Err(format!("could not reach the server: {error}")),
    }
}
