//! Responsibility: Keep this device in sync with the account: log it in to the sync server
//! (OPAQUE), and run one sync round with the API key vault.
//!
//! A PC's service runs [`sync_round`] every [`SYNC_INTERVAL`]; a phone's app runs it in its
//! own process. The server side and the administrator commands stay in the service
//! (`apps/service/src/sync_commands.rs`).

use machine::login::LoginRequestFile;
use std::path::Path;
use std::time::Duration;
use sync::account::{AccountCredentials, Joiner};
use sync::client::{self, ClientConfig, SyncClient, SyncReport};
use tracing::{info, warn};

/// The server's port unless `--port` says otherwise.
pub const DEFAULT_PORT: u16 = 47820;
/// How often a device syncs.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(20);

/// `http://` in front of an address given without it, the default port when none is given,
/// and no `/` at the end: `3.35.0.1` -> `http://3.35.0.1:47820`.
pub fn clean_server_url(server_url: &str) -> String {
    let server_url = server_url.trim().trim_end_matches('/');
    let (scheme, host) = match server_url.split_once("://") {
        Some((scheme, host)) => (scheme, host),
        None => ("http", server_url),
    };
    let has_port = host.rsplit_once(':').is_some_and(|(_, port)| {
        !port.is_empty() && port.chars().all(|character| character.is_ascii_digit())
    });
    if has_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{DEFAULT_PORT}")
    }
}

/// Sign up or log in, sync this device with the account from now on, and log the Windows
/// account in (when given). A device already in this account only checks the password.
pub fn log_in_device(
    data_directory: &Path,
    request: &LoginRequestFile,
    device_name: &str,
) -> Result<String, String> {
    let server_url = clean_server_url(&request.server_url);
    let name = sync::users::clean_name(&request.name)?;
    let current = ClientConfig::load(data_directory);
    // This PC already syncs with this account: the password is checked against the one it
    // keeps, without asking the server (another Windows account of the same PC logging in).
    let already_in = current.as_ref().is_some_and(|config| {
        config.server_url == server_url
            && config.account.as_ref().is_some_and(|account| {
                account.name == name
                    && sync::secret::unprotect(&account.password)
                        .is_ok_and(|kept| same_text(&kept, &request.password))
            })
    });
    let mut message = String::new();
    if !already_in || request.signup {
        let mut transport = sync::account::http_transport(&server_url);
        let mut joiner = Joiner {
            transport: &mut transport,
        };
        let joined = if request.signup {
            joiner.sign_up(&name, &request.password, device_name)?
        } else {
            // The same computer logging in again keeps its id on that server.
            let previous = current
                .as_ref()
                .filter(|config| config.server_url == server_url)
                .map(|config| config.device_id.clone());
            joiner.log_in(&name, &request.password, device_name, previous)?
        };
        // The same address, name and vault key: the same server. What this device knows of the
        // documents' revisions stays, so it notices when the server went back to older ones.
        let same_server = current.as_ref().is_some_and(|config| {
            config.server_url == server_url
                && config.account.as_ref().is_some_and(|account| {
                    account.name == name && account.vault_key == joined.vault_key
                })
        });
        if !same_server {
            forget_sync_state(data_directory).map_err(|error| error.to_string())?;
        }
        let same_account = current.as_ref().is_some_and(|config| {
            config.server_url == server_url
                && config
                    .account
                    .as_ref()
                    .is_some_and(|account| account.name == name)
        });
        if !same_account {
            sync::rule_key::forget(data_directory).map_err(|error| error.to_string())?;
        }
        ClientConfig {
            server_url: server_url.clone(),
            device_id: joined.answer.device_id.clone(),
            key: joined.answer.key,
            account: Some(AccountCredentials {
                name: name.clone(),
                password: sync::secret::protect(&request.password)?,
                vault_key: joined.vault_key,
            }),
        }
        .save(data_directory)?;
        message = format!(
            "this device syncs with {server_url} as '{}' in the account '{name}' (within {} seconds once the service runs). ",
            joined.answer.device_id,
            SYNC_INTERVAL.as_secs()
        );
    }
    if let Some(windows_user) = request
        .windows_user
        .as_deref()
        .filter(|user| !user.is_empty())
    {
        machine::login::assign(data_directory, windows_user, &name)?;
        message.push_str(&format!(
            "The Windows account '{windows_user}' uses the login '{name}'."
        ));
    }
    Ok(message.trim().to_string())
}

/// One sync; when the server no longer knows this device (it was set up again) and the device
/// logged in with an account, it logs in again by itself.
pub fn sync_device(data_directory: &Path, config: &ClientConfig) -> Result<SyncReport, String> {
    let result = sync_with_vault(data_directory, config);
    let Err(error) = &result else {
        return result;
    };
    if !error.contains("unknown device") {
        return result;
    }
    let Some(credentials) = config.account.as_ref() else {
        return Err(client::LOGIN_NEEDED.into());
    };
    let password = sync::secret::unprotect(&credentials.password)?;
    let logged_in = Joiner {
        transport: &mut sync::account::http_transport(&config.server_url),
    }
    .log_in(
        &credentials.name,
        &password,
        &config.device_id,
        Some(config.device_id.clone()),
    );
    let joined = match logged_in {
        Ok(joined) => joined,
        Err(login_error) => {
            // The password was changed (the server was set up with another one): the kept
            // password is no good, and trying it every 20 seconds would lock the name out.
            if login_error == sync::account::WRONG_LOGIN {
                ClientConfig {
                    account: None,
                    ..config.clone()
                }
                .save(data_directory)?;
                return Err(client::LOGIN_NEEDED.into());
            }
            return Err(format!("{error}; logging in again: {login_error}"));
        }
    };
    info!(
        "sync: the server did not know this device; logged in again as '{}'",
        joined.answer.device_id
    );
    // Another vault key: the server was set up again, and this device takes its state (or
    // fills it). The same one: the server only lost this device, and the revisions this device
    // knows still count.
    if joined.vault_key != credentials.vault_key {
        forget_sync_state(data_directory).map_err(|error| error.to_string())?;
    }
    let renewed = ClientConfig {
        device_id: joined.answer.device_id,
        key: joined.answer.key,
        account: Some(AccountCredentials {
            vault_key: joined.vault_key,
            ..credentials.clone()
        }),
        ..config.clone()
    };
    renewed.save(data_directory)?;
    sync_with_vault(data_directory, &renewed)
}

/// One sync round, with the API key sealed into the vault before (a key changed here goes
/// out) and taken from it after (a key changed elsewhere comes in), when the PC logged in
/// with an account.
fn sync_with_vault(data_directory: &Path, config: &ClientConfig) -> Result<SyncReport, String> {
    let vault_key = config
        .account
        .as_ref()
        .map(|account| account.vault_key.clone());
    if let Some(vault_key) = &vault_key {
        if let Err(error) = sync::vault::reconcile(data_directory, vault_key) {
            warn!("sync: the API key vault: {error}");
        }
    }
    // As long as a looser setting waits: every confirmation, one interval apart.
    let confirmations = machine::settings::confirmations(data_directory);
    let wait = chrono::Duration::seconds(
        confirmations.settings_interval_seconds() * confirmations.settings_times() as i64,
    );
    let report = SyncClient::new(data_directory.to_path_buf(), config.clone())
        .rule_key_wait(wait)
        .sync_once(&mut client::http_transport(&config.server_url))?;
    if let Some(vault_key) = &vault_key {
        match sync::vault::reconcile(data_directory, vault_key) {
            Ok(Some(sync::vault::VaultChange::TookTheVaultKey)) => {
                info!("sync: took the API key the other PCs use")
            }
            Ok(_) => {}
            Err(error) => warn!("sync: the API key vault: {error}"),
        }
    }
    Ok(report)
}

/// The same text, compared in a time that does not depend on where they differ.
fn same_text(first: &str, second: &str) -> bool {
    first.len() == second.len()
        && first
            .bytes()
            .zip(second.bytes())
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

pub fn forget_sync_state(data_directory: &Path) -> anyhow::Result<()> {
    let state = data_directory.join(client::STATE_FILE);
    if state.exists() {
        std::fs::remove_file(&state)?;
    }
    let base = data_directory.join(client::BASE_FOLDER);
    if base.exists() {
        std::fs::remove_dir_all(&base)?;
    }
    Ok(())
}

/// One sync round of this device when it syncs (`sync.json`): `None` when it does not. After a
/// good round, an administrator protection that names no computer is tied to the computers
/// registered now.
pub fn sync_round(data_directory: &Path) -> Option<Result<SyncReport, String>> {
    let config = ClientConfig::load(data_directory)?;
    let result = sync_device(data_directory, &config);
    if let Ok(report) = &result {
        if !report.pulled.is_empty() || !report.merged.is_empty() {
            info!(
                "sync: received {:?}, merged {:?}",
                report.pulled, report.merged
            );
        }
        for refusal in &report.refused {
            warn!(
                "sync: the server refused {} ({})",
                refusal.name, refusal.reason
            );
        }
        let registered: Vec<String> = report.devices.iter().map(|(id, _)| id.clone()).collect();
        if machine::settings::pin_administrator_devices(data_directory, &registered) {
            info!("strict mode: only these computers' administrators may end it: {registered:?}");
        }
    }
    Some(result)
}
