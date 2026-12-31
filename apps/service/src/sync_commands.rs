//! Responsibility: The service's part of multi-device sync: the administrator commands that set
//! up a server and log devices in, the server itself, and the loop that syncs this device.
//!
//! | command                              | where                     | what it does                         |
//! |--------------------------------------|---------------------------|--------------------------------------|
//! | `sync-server-setup [--port N]`       | the server, administrator | lock the folder, register and start the server service, open the port |
//! | `sync-serve [--port N]`              | the server                | serve in this terminal (Linux, tests) |
//! | `sync-devices`                       | the server, administrator | list the paired devices              |
//! | `sync-remove-device <id>`            | the server, administrator | unpair a device                      |
//! | `sync-users` / `sync-remove-user <name>` | the server, administrator | list / remove logins          |
//! | `sync-signup <server address> <name>` | a device, administrator  | make the first account of an empty server (asks for a password) and sync this device |
//! | `sync-login <server address> <name>` | a device, administrator   | log this device in to the account (asks for the password) and sync it |
//! | `sync-login --request <file>`        | a device, administrator   | the same for the Focus app (it asks Windows for administrator approval) |
//! | `sync-leave`                         | a device, administrator   | stop syncing this device (not while the settings are protected) |
//! | `sync-status`                        | a device                  | show the last sync                   |
//! | `sync-now`                           | a device, administrator   | sync once now                        |
//!
//! Walkthrough (Korean): `docs/sync.md`.

pub use agent_runtime::device_sync::{
    forget_sync_state, log_in_device, sync_device, DEFAULT_PORT, SYNC_INTERVAL,
};
use anyhow::{bail, Context};
use machine::login::LoginRequestFile;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use sync::client::{self, ClientConfig, SyncState};
use sync::server::SyncServer;
use tracing::warn;

/// The server's folder: `%ProgramData%\DigitalWellbeingSync` (`/var/lib/digital-wellbeing-sync`
/// elsewhere); `DW_SYNC_SERVER_DIR` overrides it (tests).
pub fn server_folder() -> PathBuf {
    if let Some(folder) = std::env::var_os("DW_SYNC_SERVER_DIR").filter(|value| !value.is_empty()) {
        return PathBuf::from(folder);
    }
    if cfg!(windows) {
        std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            .join("DigitalWellbeingSync")
    } else {
        PathBuf::from("/var/lib/digital-wellbeing-sync")
    }
}

fn server() -> SyncServer {
    SyncServer::new(server_folder())
}

fn port_option(arguments: &[String]) -> anyhow::Result<u16> {
    match arguments.iter().position(|argument| argument == "--port") {
        Some(index) => arguments
            .get(index + 1)
            .context("--port needs a number")?
            .parse()
            .context("--port needs a number"),
        None => Ok(DEFAULT_PORT),
    }
}

/// Run one of the `sync-…` commands; `None` when `command` is not one.
pub fn run_command(command: &str, arguments: &[String]) -> Option<anyhow::Result<()>> {
    let result = match command {
        "sync-serve" => serve(arguments),
        #[cfg(windows)]
        "sync-server-setup" => port_option(arguments).and_then(crate::install::install_sync_server),
        #[cfg(windows)]
        "sync-service" => crate::service::run_sync_dispatcher(),
        "sync-add-user" => Err(anyhow::anyhow!(
            "logins are made by signing up from a PC (Focus app or sync-signup): the server never \
             sees a password"
        )),
        "sync-remove-user" => remove_user(arguments),
        "sync-users" => list_users(),
        "sync-devices" => list_devices(),
        "sync-remove-device" => remove_device(arguments),
        "sync-signup" => login_command(&machine::data_dir(), arguments, true),
        "sync-login" => login_command(&machine::data_dir(), arguments, false),
        "sync-leave" => leave(&machine::data_dir()),
        "sync-status" => status(&machine::data_dir()),
        "sync-now" => sync_now(&machine::data_dir()),
        _ => return None,
    };
    Some(result)
}

fn serve(arguments: &[String]) -> anyhow::Result<()> {
    let port = port_option(arguments)?;
    // To standard error, so a Linux service manager (systemd's journal) keeps the log.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .try_init();
    println!(
        "sync server: {} on port {port} (Ctrl+C stops it)",
        server_folder().display()
    );
    Arc::new(server()).serve(port)?;
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Serve on `port` until the process ends (the Windows service calls this).
pub fn serve_forever(port: u16) {
    loop {
        if let Err(error) = Arc::new(server()).serve(port) {
            warn!("sync server stopped: {error}; starting again in 10 s");
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// A password typed without showing it; from standard input when there is no terminal
/// (tests pipe it in).
fn read_password(prompt: &str) -> anyhow::Result<String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return Ok(rpassword::prompt_password(prompt)?);
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn remove_user(arguments: &[String]) -> anyhow::Result<()> {
    let name = arguments
        .first()
        .context("usage: sync-remove-user <login name>")?;
    server().remove_user(name).map_err(anyhow::Error::msg)?;
    println!("login '{name}' removed; accounts that used it must log in again");
    Ok(())
}

fn list_users() -> anyhow::Result<()> {
    let users = server().users();
    if users.is_empty() {
        println!("no logins (a PC signs up to make one)");
    }
    for user in users {
        println!("{user}");
    }
    Ok(())
}

fn list_devices() -> anyhow::Result<()> {
    let devices = server().devices();
    if devices.is_empty() {
        println!("no paired devices");
    }
    for device in devices {
        println!(
            "{}  ({})  version {}  paired {}  last sync {}",
            device.id,
            device.name,
            if device.version.is_empty() {
                "?"
            } else {
                &device.version
            },
            device.added_at.format("%Y-%m-%d"),
            device
                .last_seen
                .map(|seen| seen.to_rfc3339())
                .unwrap_or_else(|| "never".into())
        );
    }
    Ok(())
}

fn remove_device(arguments: &[String]) -> anyhow::Result<()> {
    let id = arguments
        .first()
        .context("usage: sync-remove-device <device id>")?;
    server().remove_device(id).map_err(anyhow::Error::msg)?;
    println!("'{id}' can no longer sync");
    Ok(())
}

/// This computer's name (a new device's id comes from it).
fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "computer".into())
}

/// The value after `option` in `arguments`, and the arguments without the two.
fn take_option(arguments: &[String], option: &str) -> (Option<String>, Vec<String>) {
    match arguments.iter().position(|argument| argument == option) {
        Some(index) => {
            let value = arguments.get(index + 1).cloned();
            let rest = arguments
                .iter()
                .enumerate()
                .filter(|(position, _)| *position != index && *position != index + 1)
                .map(|(_, argument)| argument.clone())
                .collect();
            (value, rest)
        }
        None => (None, arguments.to_vec()),
    }
}

/// `sync-signup` / `sync-login`: from a terminal (the password is asked for), or from the
/// Focus app (`--request <file>`: the file is read and deleted at once, and the outcome is
/// written next to it as `<file>.result`).
fn login_command(data_directory: &Path, arguments: &[String], signup: bool) -> anyhow::Result<()> {
    let (request_path, arguments) = take_option(arguments, "--request");
    if let Some(request_path) = request_path {
        let request_path = PathBuf::from(request_path);
        let outcome = (|| -> anyhow::Result<String> {
            let text = std::fs::read_to_string(&request_path)
                .with_context(|| format!("read {}", request_path.display()))?;
            let _ = std::fs::remove_file(&request_path);
            let request: LoginRequestFile = serde_json::from_str(&text)?;
            log_in_device(data_directory, &request, &computer_name()).map_err(anyhow::Error::msg)
        })();
        let result = match &outcome {
            Ok(message) => serde_json::json!({ "ok": true, "message": message }),
            Err(error) => serde_json::json!({ "ok": false, "message": format!("{error:#}") }),
        };
        let mut result_path = request_path.into_os_string();
        result_path.push(".result");
        std::fs::write(&result_path, result.to_string())?;
        return outcome.map(|message| println!("{message}"));
    }
    let (device_name, arguments) = take_option(&arguments, "--device");
    let (windows_user, arguments) = take_option(&arguments, "--for");
    let [server_url, name] = arguments.as_slice() else {
        bail!(
            "usage: sync-{} <server address, e.g. 3.35.0.1:{DEFAULT_PORT}> <login name> [--for <Windows account>] [--device <name>]",
            if signup { "signup" } else { "login" }
        );
    };
    let password = read_password("password: ")?;
    if signup && read_password("the same password again: ")? != password {
        bail!("the two passwords differ");
    }
    let request = LoginRequestFile {
        server_url: server_url.clone(),
        name: name.clone(),
        password,
        signup,
        windows_user,
    };
    let message = log_in_device(
        data_directory,
        &request,
        &device_name.unwrap_or_else(computer_name),
    )
    .map_err(anyhow::Error::msg)?;
    println!("{message}");
    Ok(())
}

pub fn leave(data_directory: &Path) -> anyhow::Result<()> {
    let config = data_directory.join(client::CONFIG_FILE);
    if !config.exists() {
        println!("this device does not sync");
        return Ok(());
    }
    // Otherwise leaving would be a way out of the shared blocks and the shared protection.
    if machine::settings::is_protected(data_directory) {
        bail!(
            "the settings are protected: this device cannot stop syncing until the protection ends"
        );
    }
    std::fs::remove_file(config)?;
    forget_sync_state(data_directory)?;
    sync::rule_key::forget(data_directory)?;
    println!("this device no longer syncs (its files stay as they are)");
    Ok(())
}

fn status(data_directory: &Path) -> anyhow::Result<()> {
    let Some(config) = ClientConfig::load(data_directory) else {
        println!("this device does not sync");
        return Ok(());
    };
    let state = SyncState::load(data_directory);
    println!(
        "server: {}  device: {}",
        config.server_url, config.device_id
    );
    println!(
        "last sync: {}",
        state
            .last_success
            .map(|time| time.to_rfc3339())
            .unwrap_or_else(|| "never".into())
    );
    if let Some(error) = state.last_error {
        println!("last error: {error}");
    }
    for refusal in state.refused {
        println!("refused: {} ({})", refusal.name, refusal.reason);
    }
    for (device, version) in state.outdated_devices {
        println!("needs an update before it syncs again: {device} ({version})");
    }
    Ok(())
}

fn sync_now(data_directory: &Path) -> anyhow::Result<()> {
    let config = ClientConfig::load(data_directory).context("this device does not sync")?;
    let report = sync_device(data_directory, &config).map_err(anyhow::Error::msg)?;
    println!(
        "sent {:?}, received {:?}, merged {:?}",
        report.pushed, report.pulled, report.merged
    );
    for refusal in report.refused {
        println!("refused: {} ({})", refusal.name, refusal.reason);
    }
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Sync this device every [`SYNC_INTERVAL`] while `sync.json` exists (the service runs this).
pub fn sync_loop(data_directory: PathBuf) {
    let mut last_error: Option<String> = None;
    loop {
        match agent_runtime::device_sync::sync_round(&data_directory) {
            Some(Ok(_)) => {
                last_error = None;
            }
            Some(Err(error)) => {
                // Logged once per kind of failure, not every 20 seconds.
                if last_error.as_ref() != Some(&error) {
                    warn!("sync: {error}");
                }
                last_error = Some(error);
            }
            None => {}
        }
        std::thread::sleep(SYNC_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use agent_runtime::device_sync::clean_server_url;

    #[test]
    fn an_address_gets_its_scheme_and_port() {
        assert_eq!(
            clean_server_url("192.168.0.10:47820/"),
            "http://192.168.0.10:47820"
        );
        assert_eq!(clean_server_url("3.35.0.1"), "http://3.35.0.1:47820");
        assert_eq!(
            clean_server_url("http://sync.example.com/"),
            "http://sync.example.com:47820"
        );
        assert_eq!(clean_server_url("3.35.0.1:50000"), "http://3.35.0.1:50000");
    }
}
