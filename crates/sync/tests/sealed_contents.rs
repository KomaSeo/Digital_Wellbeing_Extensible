//! Responsibility: Check over whole sync rounds that the server cannot read what the devices
//! store there, and that nothing the server's owner does with its files (an old copy put back,
//! a file made up, a device list deleted) changes a device's own files.

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use sync::account::AccountCredentials;
use sync::client::{ClientConfig, SyncClient, SyncReport, LOGIN_NEEDED};
use sync::envelope::{self, Envelope};
use sync::protocol::SyncResponse;
use sync::server::SyncServer;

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
        let root = std::env::temp_dir().join(format!("dw_sealed_{name}_{}", std::process::id()));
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
                account: Some(AccountCredentials {
                    name: "me".into(),
                    password: String::new(),
                    vault_key: "the vault key".into(),
                }),
            },
        }
    }

    fn try_sync(&self, computer: &Computer) -> Result<SyncReport, String> {
        SyncClient::new(computer.folder.clone(), computer.config.clone())
            .sync_once(&mut |sealed: &Envelope| self.server.handle(sealed))
    }

    fn sync(&self, computer: &Computer) -> SyncReport {
        self.try_sync(computer).unwrap()
    }

    /// A sync with a server program from before rc.178, which needs readable contents.
    fn sync_with_old_server(&self, computer: &Computer) -> Result<SyncReport, String> {
        let key = &computer.config.key;
        SyncClient::new(computer.folder.clone(), computer.config.clone()).sync_once(
            &mut |sealed: &Envelope| {
                let answer = self.server.handle(sealed)?;
                let mut answer: SyncResponse =
                    serde_json::from_slice(&envelope::open(&answer, key)?).unwrap();
                answer.takes_sealed_contents = false;
                answer.revisions.clear();
                envelope::seal(
                    &computer.config.device_id,
                    key,
                    &serde_json::to_vec(&answer).unwrap(),
                )
            },
        )
    }

    fn document(&self, name: &str) -> PathBuf {
        self.root.join("server/documents").join(name)
    }

    fn revision(&self, name: &str) -> u64 {
        read(&self.document(name))["revision"].as_u64().unwrap()
    }
}

impl Computer {
    fn set_used(&self, minutes: u64) {
        fs::write(
            self.folder.join("planner_state.json"),
            json!({ "cheat_minutes_used": minutes }).to_string(),
        )
        .unwrap();
    }

    fn used(&self) -> u64 {
        read(&self.folder.join("planner_state.json"))["cheat_minutes_used"]
            .as_u64()
            .unwrap()
    }
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// Two computers in sync; the first used 10 minutes.
fn two_in_sync(name: &str) -> (Account, Computer, Computer) {
    let account = Account::new(name);
    let first = account.computer("first");
    let second = account.computer("second");
    first.set_used(10);
    // Also the rule key is handed over in these rounds.
    for computer in [&first, &second, &first, &second, &first] {
        account.sync(computer);
    }
    assert_eq!(second.used(), 10);
    (account, first, second)
}

#[test]
fn the_server_has_nothing_readable() {
    let (account, first, second) = two_in_sync("unreadable");
    let stored = fs::read_to_string(account.document("planner_state.json")).unwrap();
    assert!(!stored.contains("cheat_minutes_used"), "{stored}");
    assert!(stored.contains("written_by"));
    // Nothing goes back and forth without a change.
    let revision = account.revision("planner_state.json");
    for computer in [&first, &second, &first] {
        let report = account.sync(computer);
        assert!(
            report.pushed.is_empty() && report.pulled.is_empty(),
            "{report:?}"
        );
    }
    assert_eq!(account.revision("planner_state.json"), revision);
}

#[test]
fn an_old_copy_put_back_on_the_server_is_not_taken_and_the_devices_send_theirs_higher() {
    let (account, first, second) = two_in_sync("rollback");
    let path = account.document("planner_state.json");
    let old_copy = fs::read(&path).unwrap();
    for minutes in [20, 30] {
        first.set_used(minutes);
        account.sync(&first);
        account.sync(&second);
    }
    let newest = account.revision("planner_state.json");

    fs::write(&path, &old_copy).unwrap();
    let report = account.sync(&second);
    assert!(report.undone.contains(&"planner_state.json".to_string()));
    assert_eq!(second.used(), 30);
    assert!(account.revision("planner_state.json") > newest);
    account.sync(&first);
    assert_eq!(first.used(), 30);
    assert!(account.sync(&second).pushed.is_empty());

    // The same with the old copy under a higher revision, and with the file gone.
    let mut raised = serde_json::from_slice::<Value>(&old_copy).unwrap();
    raised["revision"] = json!(1000);
    fs::write(&path, raised.to_string()).unwrap();
    account.sync(&first);
    account.sync(&second);
    assert_eq!((first.used(), second.used()), (30, 30));
    fs::remove_file(&path).unwrap();
    account.sync(&first);
    account.sync(&second);
    assert_eq!((first.used(), second.used()), (30, 30));
    assert!(path.exists());
}

#[test]
fn a_readable_file_put_on_the_server_is_not_taken() {
    let (account, first, second) = two_in_sync("made_up");
    let path = account.document("planner_state.json");
    let mut made_up = read(&path);
    made_up["revision"] = json!(50);
    made_up["content"] = json!({ "cheat_minutes_used": 0 });
    fs::write(&path, made_up.to_string()).unwrap();
    account.sync(&first);
    account.sync(&second);
    assert_eq!((first.used(), second.used()), (10, 10));
    assert!(sync::contents::is_sealed(&read(&path)["content"]));
}

#[test]
fn an_old_server_goes_on_readable_and_is_sealed_after_its_update() {
    let account = Account::new("upgrade");
    let first = account.computer("first");
    let second = account.computer("second");
    first.set_used(10);
    for computer in [&first, &second, &first, &second] {
        account.sync_with_old_server(computer).unwrap();
    }
    let path = account.document("planner_state.json");
    assert_eq!(read(&path)["content"]["cheat_minutes_used"], 10);

    // The server was updated: no change is needed for the contents to be sealed.
    for computer in [&first, &second, &first, &second] {
        account.sync(computer);
    }
    assert!(sync::contents::is_sealed(&read(&path)["content"]));
    assert_eq!((first.used(), second.used()), (10, 10));
    assert!(account.sync(&first).pushed.is_empty());
    // From then on nothing readable is sent, even when the server claims to be old.
    first.set_used(20);
    assert!(account.sync_with_old_server(&first).is_err());
    assert!(sync::contents::is_sealed(&read(&path)["content"]));
}

#[test]
fn a_device_without_the_password_or_with_another_one_must_log_in() {
    let (account, first, mut second) = two_in_sync("login");
    second.config.account = None;
    assert_eq!(account.try_sync(&second).unwrap_err(), LOGIN_NEEDED);
    // A computer that joins under another password reads nothing and changes nothing.
    let mut third = account.computer("third");
    third.config.account.as_mut().unwrap().vault_key = "another".into();
    third.set_used(0);
    assert_eq!(account.try_sync(&third).unwrap_err(), LOGIN_NEEDED);
    account.sync(&first);
    assert_eq!(first.used(), 10);
}
