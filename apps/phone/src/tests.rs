use super::*;
use std::time::{Duration, Instant};

fn wait_for(limit: Duration, mut probe: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if probe() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

/// The owner: "핸드폰에서도 할일, 일하기 탭의 모든 기능을 사용할 수 있게 만들 수는 없나" (the phone
/// becomes one more device of the account). One test, since the agent's settings are global.
#[test]
fn a_phone_logs_in_syncs_and_runs_its_own_agent() {
    let root = std::env::temp_dir().join(format!("dw_phone_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let data = root.join("phone");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("DW_DATA_DIR", &data);

    let server = Arc::new(sync::server::SyncServer::new(root.join("server")));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let serving = Arc::clone(&server);
    thread::spawn(move || serving.serve(port));
    thread::sleep(Duration::from_millis(200));

    let phone = Phone::new(&data, "galaxy");
    // Before logging in only the phone's own calls answer.
    let state = phone.call("phone_state", &Value::Null).unwrap();
    assert_eq!(state["logged_in"], false);
    assert_eq!(state["agent_running"], false);
    let early = phone.call("status", &json!({})).unwrap_err();
    assert!(early.contains("로그인"), "{early}");
    let empty = phone
        .call(
            "phone_login",
            &json!({ "server": "", "name": "me", "password": "x" }),
        )
        .unwrap_err();
    assert!(empty.contains("서버 주소"), "{empty}");

    // The first account of an empty server, made from the phone.
    let login = phone
        .call(
            "phone_login",
            &json!({
                "server": format!("127.0.0.1:{port}"),
                "name": "owner",
                "password": "a long enough password",
                "signup": true,
            }),
        )
        .unwrap();
    assert!(login["last_sync"]["error"].is_null(), "{login}");
    let state = phone.call("phone_state", &Value::Null).unwrap();
    assert_eq!(state["logged_in"], true);
    assert_eq!(state["account"], "owner");
    assert_eq!(state["agent_running"], true, "{state}");
    // The phone's files are the login's, as on a PC.
    assert_eq!(machine::login::profile_for(&data, PHONE_USER), "owner");

    // The Focus app's calls work on the phone: the status, and adding a to-do (the setup
    // stage takes it at once).
    let status = phone.call("status", &json!({})).unwrap();
    assert_eq!(status["settings_protected"], false, "{status}");
    let added = phone
        .call(
            "todo_change",
            &json!({ "change": { "kind": "add", "todo": { "title": "Water the plants" } }, "reason": "", "via": "phone" }),
        )
        .unwrap();
    assert_eq!(added["last_todo_change"]["approved"], true, "{added}");
    let planner = std::fs::read_to_string(data.join("planner.json")).unwrap();
    assert!(planner.contains("Water the plants"), "{planner}");

    // The next sync brings it to the server, for the PCs: sealed, so only a device with the
    // account's password can read it.
    phone.sync_now();
    let on_server = root.join("server").join("documents").join("planner.json");
    let vault_key = sync::client::ClientConfig::load(&data)
        .unwrap()
        .account
        .unwrap()
        .vault_key;
    let content_key = sync::contents::ContentKey::from_vault_key(&vault_key);
    let opened = || {
        let stored = std::fs::read_to_string(&on_server).ok()?;
        assert!(!stored.contains("Water the plants"), "{stored}");
        let stored: Value = serde_json::from_str(&stored).ok()?;
        content_key
            .open(
                "planner.json",
                stored["revision"].as_u64()?,
                &stored["content"],
            )
            .ok()
    };
    assert!(
        wait_for(Duration::from_secs(5), || opened().is_some_and(|planner| {
            planner.to_string().contains("Water the plants")
        })),
        "the server did not get the phone's to-do"
    );
    let state = phone.call("phone_sync_now", &Value::Null).unwrap();
    assert!(state["last_sync"]["error"].is_null(), "{state}");
    assert!(state["last_sync"]["at"].is_string());

    // `call` answers like the agent's TCP API, also before `start`.
    let unstarted = call("status", "{}");
    assert!(unstarted.contains("\"error\""), "{unstarted}");
    let _ = std::fs::remove_dir_all(&root);
}
