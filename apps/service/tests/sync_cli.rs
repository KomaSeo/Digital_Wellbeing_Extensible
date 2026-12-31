//! The sync commands of the real program: a server in a terminal, two devices paired with the
//! codes it prints, a sync over HTTP each way, and an unpaired device refused.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

const PROGRAM: &str = env!("CARGO_BIN_EXE_digital-wellbeing-service");

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Each data folder plays one computer: its name is the computer's id.
fn machine_of(data_folder: &Path) -> String {
    data_folder
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn run(server_folder: &Path, data_folder: &Path, arguments: &[&str]) -> Output {
    Command::new(PROGRAM)
        .args(arguments)
        .env("DW_SYNC_SERVER_DIR", server_folder)
        .env("DW_DATA_DIR", data_folder)
        .env("DW_MACHINE_ID", machine_of(data_folder))
        .output()
        .expect("run the program")
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn pair(server_folder: &Path, data_folder: &Path, name: &str, port: u16) {
    let added = run(server_folder, data_folder, &["sync-add-device", name]);
    assert!(added.status.success(), "{}", text(&added));
    let printed = text(&added);
    // The hint names the port the server runs on, not the default.
    assert!(printed.contains(&format!(":{port} ")), "{printed}");
    let code = printed
        .lines()
        .find(|line| line.contains("sync-join"))
        .and_then(|line| line.split_whitespace().last())
        .expect("a sync-join line with the code")
        .to_string();
    let joined = run(
        server_folder,
        data_folder,
        &["sync-join", &format!("127.0.0.1:{port}"), &code],
    );
    assert!(joined.status.success(), "{}", text(&joined));
}

#[test]
fn two_devices_sync_through_the_real_program() {
    let root: PathBuf = std::env::temp_dir().join(format!("dw_sync_cli_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let server_folder = root.join("server");
    let laptop = root.join("laptop");
    let desktop = root.join("desktop");
    for folder in [&server_folder, &laptop, &desktop] {
        fs::create_dir_all(folder).unwrap();
    }
    let port = free_port();
    let _server = Server(
        Command::new(PROGRAM)
            .args(["sync-serve", "--port", &port.to_string()])
            .env("DW_SYNC_SERVER_DIR", &server_folder)
            .spawn()
            .expect("start the server"),
    );
    // It answers a moment before it writes down its port, which the pairing hint reads.
    let started = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err()
        || !fs::read_to_string(server_folder.join("server.json"))
            .is_ok_and(|saved| saved.contains(&port.to_string()))
    {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the server did not start"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    fs::write(
        laptop.join("planner.json"),
        r#"{ "life_rules": "from the laptop" }"#,
    )
    .unwrap();
    pair(&server_folder, &laptop, "laptop", port);
    let synced = run(&server_folder, &laptop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    assert!(text(&synced).contains("planner.json"), "{}", text(&synced));

    // Logins are made by signing up from a PC, not on the server.
    let refused = run(&server_folder, &laptop, &["sync-add-user", "me"]);
    assert!(!refused.status.success());

    pair(&server_folder, &desktop, "desktop", port);
    let synced = run(&server_folder, &desktop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    let received = fs::read_to_string(desktop.join("planner.json")).unwrap();
    assert!(received.contains("from the laptop"), "{received}");

    let status = text(&run(&server_folder, &desktop, &["sync-status"]));
    assert!(status.contains("device: desktop"), "{status}");
    assert!(!status.contains("last sync: never"), "{status}");
    let devices = text(&run(&server_folder, &desktop, &["sync-devices"]));
    assert!(
        devices.contains("laptop") && devices.contains("desktop"),
        "{devices}"
    );
    // The keys never show in the list.
    let config = fs::read_to_string(desktop.join("sync.json")).unwrap();
    let key: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert!(!devices.contains(key["key"].as_str().unwrap()));

    // An unpaired device can no longer sync.
    let removed = run(&server_folder, &desktop, &["sync-remove-device", "desktop"]);
    assert!(removed.status.success(), "{}", text(&removed));
    let refused = run(&server_folder, &desktop, &["sync-now"]);
    assert!(!refused.status.success());
    assert!(
        text(&refused).contains("unknown device"),
        "{}",
        text(&refused)
    );

    let left = run(&server_folder, &desktop, &["sync-leave"]);
    assert!(left.status.success());
    assert!(!desktop.join("sync.json").exists());
    let _ = fs::remove_dir_all(&root);
}

fn run_with_input(
    server_folder: &Path,
    data_folder: &Path,
    arguments: &[&str],
    input: &str,
) -> Output {
    use std::io::Write;
    let mut child = Command::new(PROGRAM)
        .args(arguments)
        .env("DW_SYNC_SERVER_DIR", server_folder)
        .env("DW_DATA_DIR", data_folder)
        .env("DW_MACHINE_ID", machine_of(data_folder))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run the program");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// A port for a test's server that no other test here takes: below the ports the system hands
/// out by itself. (Asking the system for a free port and letting it go again gave it to
/// another test's connection now and then, and the server could not start.)
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = 20_000 + (std::process::id() % 100) as u16 * 100;
    loop {
        let port = first + NEXT.fetch_add(1, Ordering::SeqCst);
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn start_server(server_folder: &Path, port: u16) -> Server {
    let server = Server(
        Command::new(PROGRAM)
            .args(["sync-serve", "--port", &port.to_string()])
            .env("DW_SYNC_SERVER_DIR", server_folder)
            .spawn()
            .expect("start the server"),
    );
    let started = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the server did not start"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    server
}

#[test]
fn devices_sign_up_and_log_in_and_come_back_after_the_server_is_set_up_again() {
    let root: PathBuf =
        std::env::temp_dir().join(format!("dw_sync_login_cli_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let server_folder = root.join("server");
    let laptop = root.join("laptop");
    let desktop = root.join("desktop");
    for folder in [&server_folder, &laptop, &desktop] {
        fs::create_dir_all(folder).unwrap();
    }
    let port = free_port();
    let address = format!("127.0.0.1:{port}");
    let mut server = start_server(&server_folder, port);

    fs::write(
        laptop.join("planner.json"),
        r#"{ "life_rules": "from the laptop" }"#,
    )
    .unwrap();
    fs::write(
        laptop.join("ai_focus.json"),
        r#"{ "api_key": "sk-ant-test-shared-key" }"#,
    )
    .unwrap();
    let signed_up = run_with_input(
        &server_folder,
        &laptop,
        &[
            "sync-signup",
            &address,
            "me",
            "--device",
            "laptop",
            "--for",
            "work",
        ],
        "long password\nlong password\n",
    );
    assert!(signed_up.status.success(), "{}", text(&signed_up));
    let synced = run(&server_folder, &laptop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    let logins = fs::read_to_string(laptop.join("logins.json")).unwrap();
    assert!(logins.contains("\"work\": \"me\""), "{logins}");

    // A wrong password is refused; the right one joins the desktop.
    let wrong = run_with_input(
        &server_folder,
        &desktop,
        &["sync-login", &address, "me", "--device", "desktop"],
        "wrong password\n",
    );
    assert!(!wrong.status.success());
    assert!(text(&wrong).contains("맞지 않습니다"), "{}", text(&wrong));
    let logged_in = run_with_input(
        &server_folder,
        &desktop,
        &["sync-login", &address, "me", "--device", "desktop"],
        "long password\n",
    );
    assert!(logged_in.status.success(), "{}", text(&logged_in));
    let synced = run(&server_folder, &desktop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    let received = fs::read_to_string(desktop.join("planner.json")).unwrap();
    assert!(received.contains("from the laptop"), "{received}");
    // One API key for every PC: the desktop took the laptop's, through the sealed vault.
    let settings = fs::read_to_string(desktop.join("ai_focus.json")).unwrap();
    assert!(settings.contains("sk-ant-test-shared-key"), "{settings}");
    // The server has neither the key nor the password, in any file.
    let mut server_files = String::new();
    let mut folders = vec![server_folder.clone()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() {
                folders.push(entry.path());
            } else {
                server_files.push_str(&String::from_utf8_lossy(&fs::read(entry.path()).unwrap()));
            }
        }
    }
    assert!(!server_files.contains("sk-ant-test-shared-key"));
    assert!(!server_files.contains("long password"));
    // The password is kept on the device only sealed.
    let config = fs::read_to_string(desktop.join("sync.json")).unwrap();
    assert!(!config.contains("long password"), "{config}");

    // The desktop is installed again and its data deleted: logging in again on the same
    // computer gives it its old device entry back, not a second one.
    let device_of = |folder: &Path| -> String {
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(folder.join("sync.json")).unwrap()).unwrap();
        config["device_id"].as_str().unwrap().to_string()
    };
    let desktop_device = device_of(&desktop);
    for file in ["sync.json", "sync_state.json"] {
        let _ = fs::remove_file(desktop.join(file));
    }
    let again = run_with_input(
        &server_folder,
        &desktop,
        &["sync-login", &address, "me", "--device", "desktop"],
        "long password\n",
    );
    assert!(again.status.success(), "{}", text(&again));
    assert_eq!(device_of(&desktop), desktop_device);
    let devices = text(&run(&server_folder, &desktop, &["sync-devices"]));
    assert_eq!(
        devices
            .lines()
            .filter(|line| line.contains("(desktop)"))
            .count(),
        1,
        "{devices}"
    );
    let synced = run(&server_folder, &desktop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));

    // The Focus app's way: a request file, read and deleted, with the outcome next to it.
    let request = root.join("request.json");
    fs::write(
        &request,
        serde_json::json!({
            "server_url": address, "name": "me", "password": "long password",
            "windows_user": "other"
        })
        .to_string(),
    )
    .unwrap();
    let from_app = run(
        &server_folder,
        &desktop,
        &["sync-login", "--request", request.to_str().unwrap()],
    );
    assert!(from_app.status.success(), "{}", text(&from_app));
    assert!(!request.exists());
    let result = fs::read_to_string(root.join("request.json.result")).unwrap();
    assert!(result.contains("\"ok\":true"), "{result}");
    let logins = fs::read_to_string(desktop.join("logins.json")).unwrap();
    assert!(logins.contains("\"other\": \"me\""), "{logins}");

    // The server is set up again from nothing: the laptop signs up again, and the desktop
    // logs in again by itself at its next sync.
    drop(server);
    fs::remove_dir_all(&server_folder).unwrap();
    fs::create_dir_all(&server_folder).unwrap();
    server = start_server(&server_folder, port);
    let signed_up = run_with_input(
        &server_folder,
        &laptop,
        &["sync-signup", &address, "me", "--device", "laptop"],
        "long password\nlong password\n",
    );
    assert!(signed_up.status.success(), "{}", text(&signed_up));
    let synced = run(&server_folder, &laptop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    let synced = run(&server_folder, &desktop, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    let devices = text(&run(&server_folder, &desktop, &["sync-devices"]));
    assert!(
        devices.contains("laptop") && devices.contains("desktop"),
        "{devices}"
    );

    // Set up again with another password: the desktop's kept key no longer logs in, and it
    // stops trying (so the name is not locked out for everyone).
    drop(server);
    fs::remove_dir_all(&server_folder).unwrap();
    fs::create_dir_all(&server_folder).unwrap();
    server = start_server(&server_folder, port);
    let signed_up = run_with_input(
        &server_folder,
        &laptop,
        &["sync-signup", &address, "me", "--device", "laptop"],
        "other password\nother password\n",
    );
    assert!(signed_up.status.success(), "{}", text(&signed_up));
    let refused = run(&server_folder, &desktop, &["sync-now"]);
    assert!(!refused.status.success());
    let config = fs::read_to_string(desktop.join("sync.json")).unwrap();
    assert!(!config.contains("\"account\""), "{config}");

    // While the settings are protected, the device cannot stop syncing.
    fs::write(
        desktop.join("settings_protection.json"),
        r#"{"protected_since":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    let left = run(&server_folder, &desktop, &["sync-leave"]);
    assert!(!left.status.success());
    assert!(desktop.join("sync.json").exists());
    drop(server);
    let _ = fs::remove_dir_all(&root);
}

/// Sync `data_folder` now and return what the program printed.
fn sync_now(server_folder: &Path, data_folder: &Path) -> String {
    let synced = run(server_folder, data_folder, &["sync-now"]);
    assert!(synced.status.success(), "{}", text(&synced));
    text(&synced)
}

/// An older administrator protection (any computer) is tied to the computers registered
/// then, and taking a computer off the list ends on every computer: both make it stricter,
/// so the server takes them while the strict mode is on.
#[test]
fn the_unlock_list_is_pinned_and_shrinks_on_every_computer() {
    use chrono::Utc;
    use machine::settings::{self, ProtectionChoice, Unlock};

    let root: PathBuf =
        std::env::temp_dir().join(format!("dw_sync_unlock_list_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let server_folder = root.join("server");
    let laptop = root.join("laptop");
    let desktop = root.join("desktop");
    for folder in [&server_folder, &laptop, &desktop] {
        fs::create_dir_all(folder).unwrap();
    }
    let port = free_port();
    let address = format!("127.0.0.1:{port}");
    let _server = start_server(&server_folder, port);
    let signed_up = run_with_input(
        &server_folder,
        &laptop,
        &["sync-signup", &address, "me", "--device", "laptop"],
        "long password\nlong password\n",
    );
    assert!(signed_up.status.success(), "{}", text(&signed_up));
    let logged_in = run_with_input(
        &server_folder,
        &desktop,
        &["sync-login", &address, "me", "--device", "desktop"],
        "long password\n",
    );
    assert!(logged_in.status.success(), "{}", text(&logged_in));
    let laptop_id = settings::this_device_id(&laptop).unwrap();
    let desktop_id = settings::this_device_id(&desktop).unwrap();

    // As an older version left it: any computer's administrator may end it.
    let now = Utc::now();
    settings::protect(
        &laptop,
        now,
        ProtectionChoice::Administrator {
            device: None,
            devices: Vec::new(),
        },
    )
    .unwrap();
    sync_now(&server_folder, &laptop);
    sync_now(&server_folder, &desktop);
    assert!(settings::is_protected(&desktop));
    // Registered from the start: the desktop gets the rule key without a wait.
    sync_now(&server_folder, &laptop);
    sync_now(&server_folder, &desktop);

    // The service pins it to the computers registered now; the other computer gets the list.
    assert!(settings::pin_administrator_devices(
        &desktop,
        &[laptop_id.clone(), desktop_id.clone()]
    ));
    let printed = sync_now(&server_folder, &desktop);
    assert!(!printed.contains("refused"), "{printed}");
    sync_now(&server_folder, &laptop);
    let on_laptop = settings::protection(&laptop)
        .unwrap()
        .mode
        .administrator_devices();
    assert_eq!(on_laptop.len(), 2, "{on_laptop:?}");

    // The desktop is taken off the list there; the laptop gets that too, and the desktop's
    // administrator can no longer end it.
    settings::remove_administrator_device(&laptop, &desktop_id).unwrap();
    let printed = sync_now(&server_folder, &laptop);
    assert!(!printed.contains("refused"), "{printed}");
    sync_now(&server_folder, &desktop);
    let on_desktop = settings::protection(&desktop)
        .unwrap()
        .mode
        .administrator_devices();
    assert_eq!(on_desktop, std::slice::from_ref(&laptop_id));
    assert!(settings::unprotect(
        &desktop,
        now,
        Unlock::Administrator {
            device: Some(desktop_id.clone())
        }
    )
    .is_err());

    // The laptop's administrator ends it everywhere.
    settings::unprotect(
        &laptop,
        now,
        Unlock::Administrator {
            device: Some(laptop_id.clone()),
        },
    )
    .unwrap();
    let printed = sync_now(&server_folder, &laptop);
    assert!(!printed.contains("refused"), "{printed}");
    sync_now(&server_folder, &desktop);
    assert!(!settings::is_protected(&desktop));
    let _ = fs::remove_dir_all(&root);
}

/// The owner asked: "만약 엄격모드의 컴퓨터 목록이 다 없어지면 못 푸나?" When every computer on
/// the list is gone, another synced computer schedules itself onto the list, answers the
/// confirmations, and then its administrator ends the strict mode on every computer.
#[test]
fn a_computer_joins_the_unlock_list_after_the_confirmations_when_the_listed_one_is_gone() {
    use chrono::{Duration as Days, Utc};
    use machine::settings::{self, AnswerOutcome, ProtectionChoice, Unlock};

    let root: PathBuf =
        std::env::temp_dir().join(format!("dw_sync_unlock_recovery_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let server_folder = root.join("server");
    let laptop = root.join("laptop");
    let desktop = root.join("desktop");
    let new_pc = root.join("newpc");
    for folder in [&server_folder, &laptop, &desktop, &new_pc] {
        fs::create_dir_all(folder).unwrap();
    }
    let port = free_port();
    let address = format!("127.0.0.1:{port}");
    let _server = start_server(&server_folder, port);
    let signed_up = run_with_input(
        &server_folder,
        &laptop,
        &["sync-signup", &address, "me", "--device", "laptop"],
        "long password\nlong password\n",
    );
    assert!(signed_up.status.success(), "{}", text(&signed_up));
    for (folder, name) in [(&desktop, "desktop"), (&new_pc, "newpc")] {
        let logged_in = run_with_input(
            &server_folder,
            folder,
            &["sync-login", &address, "me", "--device", name],
            "long password\n",
        );
        assert!(logged_in.status.success(), "{}", text(&logged_in));
    }
    let id_of = |folder: &Path| settings::this_device_id(folder).expect("a device id");
    let (laptop_id, new_pc_id) = (id_of(&laptop), id_of(&new_pc));

    // Only the laptop's administrator may end the strict mode; every computer gets it.
    let now = Utc::now();
    settings::protect(
        &laptop,
        now,
        ProtectionChoice::Administrator {
            device: None,
            devices: vec![laptop_id.clone()],
        },
    )
    .unwrap();
    sync_now(&server_folder, &laptop);
    for folder in [&desktop, &new_pc] {
        sync_now(&server_folder, folder);
        assert!(settings::is_protected(folder));
    }

    // The laptop gives both the rule key (they were registered when it was made).
    sync_now(&server_folder, &laptop);
    for folder in [&desktop, &new_pc] {
        sync_now(&server_folder, folder);
    }

    // The laptop is gone. The new PC's administrator may not end it ...
    let not_listed = settings::unprotect(
        &new_pc,
        now,
        Unlock::Administrator {
            device: Some(new_pc_id.clone()),
        },
    );
    assert!(not_listed.is_err(), "{not_listed:?}");
    assert!(settings::is_protected(&new_pc));

    // ... so it schedules itself onto the list. The reservation travels with sync too.
    let scheduled =
        settings::schedule_administrator_device(&new_pc, now, &new_pc_id, "settings tab").unwrap();
    sync_now(&server_folder, &new_pc);
    sync_now(&server_folder, &desktop);
    let on_desktop = fs::read_to_string(desktop.join("settings_reservations.json")).unwrap();
    assert!(on_desktop.contains(&scheduled.id), "{on_desktop}");

    // No question before its time; then three "yes", two hours apart (the defaults).
    assert!(settings::answer(&new_pc, now, &scheduled.id, true).is_err());
    let mut asked_at = scheduled.first_question_at;
    let mut answers = 0;
    loop {
        answers += 1;
        match settings::answer(&new_pc, asked_at, &scheduled.id, true).unwrap() {
            AnswerOutcome::Approved {
                next_question_at, ..
            } => asked_at = next_question_at,
            AnswerOutcome::Applied => break,
            other => panic!("unexpected answer outcome: {other:?}"),
        }
        assert!(answers < 10, "the update never applied");
    }
    assert_eq!(answers, 3);
    assert!(
        asked_at - now >= Days::hours(6),
        "applied after {}",
        asked_at - now
    );
    let listed = settings::protection(&new_pc)
        .unwrap()
        .mode
        .administrator_devices();
    assert!(
        listed.contains(&laptop_id) && listed.contains(&new_pc_id),
        "{listed:?}"
    );

    // The server takes the longer list, and the desktop gets it.
    let printed = sync_now(&server_folder, &new_pc);
    assert!(!printed.contains("refused"), "{printed}");
    sync_now(&server_folder, &desktop);
    let on_desktop = settings::protection(&desktop)
        .unwrap()
        .mode
        .administrator_devices();
    assert!(on_desktop.contains(&new_pc_id), "{on_desktop:?}");

    // Now the new PC's administrator ends it, and it ends on the desktop too.
    settings::unprotect(
        &new_pc,
        asked_at,
        Unlock::Administrator {
            device: Some(new_pc_id.clone()),
        },
    )
    .unwrap();
    let printed = sync_now(&server_folder, &new_pc);
    assert!(!printed.contains("refused"), "{printed}");
    sync_now(&server_folder, &desktop);
    assert!(!settings::is_protected(&desktop));
    let _ = fs::remove_dir_all(&root);
}
