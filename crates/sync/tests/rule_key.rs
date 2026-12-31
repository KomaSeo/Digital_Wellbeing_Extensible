//! Responsibility: Check the rule key ([`sync::rule_key`]) over whole sync rounds: what a new
//! device changes in strict mode reaches the others only once it was given the key.

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use sync::client::{ClientConfig, SyncClient, SyncReport, SyncState};
use sync::contents::ContentKey;
use sync::envelope::{self, Envelope};
use sync::protocol::{Push, Rejected, SyncRequest, SyncResponse};
use sync::rule_key::{rights, LocalRuleKey, RuleRight, LOCAL_FILE, RULE_KEY_DOCUMENT};
use sync::server::SyncServer;

fn write(folder: &Path, name: &str, value: &Value) {
    fs::write(
        folder.join(name),
        serde_json::to_string_pretty(value).unwrap(),
    )
    .unwrap();
}

fn read(folder: &Path, name: &str) -> Value {
    fs::read_to_string(folder.join(name))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

struct Account {
    root: PathBuf,
    server: SyncServer,
}

struct Computer {
    folder: PathBuf,
    config: ClientConfig,
}

impl Account {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("dw_rule_key_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let server = SyncServer::new(root.join("server"));
        Self { root, server }
    }

    fn computer(&self, name: &str) -> Computer {
        let code = self.server.add_device(name).unwrap();
        let folder = self.root.join(name);
        fs::create_dir_all(&folder).unwrap();
        Computer {
            folder,
            config: ClientConfig {
                server_url: "http://unused".into(),
                device_id: code.device_id,
                key: code.key,
                account: Some(sync::account::AccountCredentials {
                    name: "me".into(),
                    password: String::new(),
                    vault_key: "the vault key".into(),
                }),
            },
        }
    }

    fn sync(&self, computer: &Computer) -> SyncReport {
        SyncClient::new(computer.folder.clone(), computer.config.clone())
            .sync_once(&mut |sealed: &Envelope| self.server.handle(sealed))
            .unwrap()
    }

    /// Send `content` as `name` without the program's own care: a computer whose administrator
    /// changed it.
    fn force(&self, computer: &Computer, name: &str, content: Value) {
        let mut state = SyncState::load(&computer.folder);
        state.counter += 1;
        let revision = state.revisions.get(name).copied().unwrap_or(0);
        let request = SyncRequest {
            sent_at: Utc::now(),
            counter: state.counter,
            pushes: vec![Push {
                name: name.into(),
                base_revision: revision,
                known_revision: revision,
                content: ContentKey::from_vault_key("the vault key")
                    .seal(name, revision + 1, &content)
                    .unwrap(),
            }],
            known: state.revisions.clone(),
            app_version: sync::protocol::app_version().into(),
            machine_id: None,
            forget_devices: Vec::new(),
            keep_devices: Vec::new(),
        };
        let sealed = envelope::seal(
            &computer.config.device_id,
            &computer.config.key,
            &serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        let answer = self.server.handle(&sealed).unwrap();
        let answer: SyncResponse =
            serde_json::from_slice(&envelope::open(&answer, &computer.config.key).unwrap())
                .unwrap();
        assert!(answer.rejected.is_empty(), "{:?}", answer.rejected);
        write(
            &computer.folder,
            "sync_state.json",
            &serde_json::to_value(&state).unwrap(),
        );
    }
}

impl Computer {
    fn has_key(&self) -> bool {
        LocalRuleKey::load(&self.folder).holds_key()
    }

    /// This computer first saw every request this much earlier.
    fn time_passes(&self, passed: Duration) {
        let mut local = LocalRuleKey::load(&self.folder);
        for seen in local.first_seen.values_mut() {
            *seen -= passed;
        }
        local.save(&self.folder).unwrap();
    }

    fn life_rules(&self) -> Value {
        read(&self.folder, "planner.json")["life_rules"].clone()
    }

    fn set_life_rules(&self, text: &str) {
        let mut planner = read(&self.folder, "planner.json");
        planner["life_rules"] = json!(text);
        write(&self.folder, "planner.json", &planner);
    }
}

fn strict() -> Value {
    json!({ "protected_since": "2026-01-01T00:00:00Z", "mode": { "kind": "password", "password": "x" } })
}

/// A computer in strict mode, and one that joined later.
fn old_and_new(name: &str) -> (Account, Computer, Computer) {
    let account = Account::new(name);
    let old = account.computer("old");
    write(
        &old.folder,
        "planner.json",
        &json!({ "life_rules": "sleep at 23", "share": 0.1 }),
    );
    write(&old.folder, "settings_protection.json", &strict());
    account.sync(&old);
    assert!(old.has_key());
    let new = account.computer("new");
    account.sync(&new);
    assert_eq!(new.life_rules(), json!("sleep at 23"));
    (account, old, new)
}

#[test]
fn a_new_computers_changes_wait_on_it_until_it_has_the_key() {
    let (account, old, new) = old_and_new("waits");
    new.set_life_rules("play all night");
    let report = account.sync(&new);
    assert!(!report.pushed.contains(&"planner.json".to_string()));
    account.sync(&old);
    account.time_check(&old, &new);
    assert_eq!(old.life_rules(), json!("sleep at 23"));
    // The old computer's own changes still reach the new one.
    let mut planner = read(&old.folder, "planner.json");
    planner["motto"] = json!("one thing at a time");
    write(&old.folder, "planner.json", &planner);
    account.sync(&old);
    account.sync(&new);
    assert_eq!(
        read(&new.folder, "planner.json"),
        json!({ "life_rules": "play all night", "share": 0.1, "motto": "one thing at a time" })
    );

    old.time_passes(Duration::hours(6));
    account.sync(&old);
    account.sync(&new);
    assert!(new.has_key());
    account.sync(&old);
    assert_eq!(old.life_rules(), json!("play all night"));
    let quiet = account.sync(&old);
    assert!(
        quiet.pushed.is_empty() && quiet.pulled.is_empty(),
        "{quiet:?}"
    );
    assert_eq!(
        rights(&old.folder).values().collect::<Vec<_>>(),
        [&RuleRight::Has, &RuleRight::Has]
    );
}

impl Account {
    /// Both see the new computer waiting, until six hours from now.
    fn time_check(&self, old: &Computer, new: &Computer) {
        self.sync(new);
        for computer in [old, new] {
            let Some(RuleRight::Waits { until: Some(until) }) =
                rights(&computer.folder).get(&new.config.device_id).cloned()
            else {
                panic!("the new computer should wait");
            };
            let left = until - Utc::now();
            assert!(left > Duration::hours(5) && left <= Duration::hours(6));
        }
    }
}

#[test]
fn what_a_new_computer_forces_onto_the_server_is_put_back() {
    let (account, old, new) = old_and_new("forced");
    let signed_before = read(&account.root, "server/documents/planner.json")["content"].clone();
    old.set_life_rules("sleep at 22");
    account.sync(&old);
    account.sync(&new);
    for forged in [
        json!({ "life_rules": "play all night" }),
        // Signed once, for another revision.
        signed_before,
    ] {
        account.force(&new, "planner.json", forged);
        let report = account.sync(&old);
        assert_eq!(report.undone, ["planner.json"]);
        assert_eq!(old.life_rules(), json!("sleep at 22"));
        account.sync(&new);
        assert_eq!(new.life_rules(), json!("sleep at 22"));
    }
    // Ending strict mode: the server cannot tell a password was right, the old computer can.
    account.force(
        &new,
        "settings_protection.json",
        json!({ "protected_since": null, "mode": { "kind": "password", "password": "x" } }),
    );
    account.sync(&old);
    assert_eq!(read(&old.folder, "settings_protection.json"), strict());
    account.sync(&new);
    assert_eq!(read(&new.folder, "settings_protection.json"), strict());
}

/// The owner's new computer ends strict mode the way it allows before it has the key: that
/// holds there, and reaches the others with the key.
#[test]
fn an_end_of_strict_mode_waits_like_every_other_change() {
    let (account, old, new) = old_and_new("ended_here");
    let ended = json!({ "protected_since": null, "mode": { "kind": "password", "password": "x" } });
    write(&new.folder, "settings_protection.json", &ended);
    for computer in [&new, &old, &new] {
        account.sync(computer);
    }
    assert_eq!(read(&old.folder, "settings_protection.json"), strict());
    assert_eq!(read(&new.folder, "settings_protection.json"), ended);
    old.time_passes(Duration::hours(6));
    for computer in [&old, &new, &old] {
        account.sync(computer);
    }
    assert_eq!(read(&old.folder, "settings_protection.json"), ended);
}

#[test]
fn a_key_forced_onto_the_server_does_not_replace_the_old_one() {
    let (account, old, new) = old_and_new("other_key");
    let real = read(&old.folder, RULE_KEY_DOCUMENT)["key"].clone();
    let elsewhere = Account::new("other_key_elsewhere");
    let stranger = elsewhere.computer("stranger");
    write(&stranger.folder, "planner.json", &json!({}));
    elsewhere.sync(&stranger);
    let foreign = read(&stranger.folder, RULE_KEY_DOCUMENT);
    account.force(&new, RULE_KEY_DOCUMENT, foreign);
    fs::copy(
        stranger.folder.join(LOCAL_FILE),
        new.folder.join(LOCAL_FILE),
    )
    .unwrap();
    account.sync(&old);
    assert_eq!(read(&old.folder, RULE_KEY_DOCUMENT)["key"], real);
    new.set_life_rules("play all night");
    account.sync(&new);
    account.sync(&old);
    assert_eq!(old.life_rules(), json!("sleep at 23"));
}

#[test]
fn out_of_strict_mode_a_new_computer_shares_at_once_and_gets_the_key() {
    let account = Account::new("free");
    let old = account.computer("old");
    write(&old.folder, "planner.json", &json!({ "life_rules": "a" }));
    account.sync(&old);
    let new = account.computer("new");
    account.sync(&new);
    new.set_life_rules("b");
    account.sync(&new);
    account.sync(&old);
    assert_eq!(old.life_rules(), json!("b"));
    account.sync(&new);
    assert!(new.has_key());
}

#[test]
fn a_computer_that_signs_in_again_keeps_its_key_and_the_servers_state() {
    let (account, old, new) = old_and_new("again");
    old.set_life_rules("sleep at 22");
    account.sync(&old);
    fs::remove_file(old.folder.join("sync_state.json")).unwrap();
    fs::remove_dir_all(old.folder.join("sync_base")).unwrap();
    let _ = new;
    // The counter starts over with the login; here the entry is the same.
    write(&old.folder, "sync_state.json", &json!({ "counter": 100 }));
    account.sync(&old);
    assert!(old.has_key());
    assert_eq!(old.life_rules(), json!("sleep at 22"));
}

/// A server program from before the rule key refuses its document: the devices go on as before
/// it, and nobody sees that refusal.
#[test]
fn with_an_older_server_everything_goes_on_as_before() {
    let account = Account::new("old_server");
    let old = account.computer("old");
    let new = account.computer("new");
    let sync = |computer: &Computer| {
        let key = &computer.config.key;
        SyncClient::new(computer.folder.clone(), computer.config.clone())
            .sync_once(&mut |sealed: &Envelope| {
                let mut request: SyncRequest =
                    serde_json::from_slice(&envelope::open(sealed, key)?).unwrap();
                let sent = request.pushes.len();
                request.pushes.retain(|push| push.name != RULE_KEY_DOCUMENT);
                let refused = sent != request.pushes.len();
                let id = &computer.config.device_id;
                let request = serde_json::to_vec(&request).unwrap();
                let answer = account.server.handle(&envelope::seal(id, key, &request)?)?;
                let mut answer: SyncResponse =
                    serde_json::from_slice(&envelope::open(&answer, key)?).unwrap();
                answer.takes_sealed_contents = false;
                answer.revisions.clear();
                if refused {
                    answer.rejected.push(Rejected {
                        name: RULE_KEY_DOCUMENT.into(),
                        reason: "not a document this device may write".into(),
                    });
                }
                envelope::seal(id, key, &serde_json::to_vec(&answer).unwrap())
            })
            .unwrap()
    };
    write(&old.folder, "planner.json", &json!({ "life_rules": "a" }));
    write(&old.folder, "settings_protection.json", &strict());
    let report = sync(&old);
    assert!(report.refused.is_empty(), "{report:?}");
    sync(&new);
    new.set_life_rules("b");
    sync(&new);
    let report = sync(&old);
    assert!(report.refused.is_empty() && report.undone.is_empty());
    assert_eq!(old.life_rules(), json!("b"));
    assert!(rights(&old.folder).is_empty() && !old.has_key());
}
