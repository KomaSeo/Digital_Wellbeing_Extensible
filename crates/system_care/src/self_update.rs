//! Responsibility: Update this program on the owner's request (Settings tab: "업데이트 확인").
//!
//! - The agent writes a request ([`request`]): check for a newer release, or install it.
//! - The service (SYSTEM) checks GitHub's releases of this repository, downloads the setup
//!   program of the newest one into the data folder and checks it against the SHA-256 GitHub
//!   gives for it ([`newest_release`], [`sha256_hex`]).
//! - Installing stops the service, so the blocks would lapse for a few seconds. The service
//!   therefore hands the install to an **update guard**: a copy of its own program, run from
//!   the data folder, that runs the setup program silently (keeping the owner's data). In
//!   strict mode ([`covers_screen_while_installing`]) it also covers the users' screens until the
//!   new service has started its agents again, so an update is never a way around the rules; no
//!   program is closed (the owner: "그래 화면만 덮도록 고쳐줘"). Outside strict mode it only installs
//!   (the owner: "엄격 모드 아닐 때는 그냥 하고").
//! - The service also updates on its own (the owner: "켤때 + 하루 한 번"): a minute and a half
//!   after it starts (the PC was turned on, so little is open yet) and once a day from 4 o'clock,
//!   it checks and installs a newer release like the "지금 업데이트" button
//!   ([`automatic_due`], [`RequestKind::Automatic`]). Not again within an hour of the last
//!   automatic try, or a failing install (which starts the service again) would cover the
//!   screen every few minutes.
//! - Only a release that has been on GitHub for the settings' number of hours is installed
//!   ([`UpdateWait`]; the owner: "깃허브에 올라온 이후 N시간(이 N은 설정에서 설정 가능)이 지난
//!   업데이트만 받아들이도록"): the owner and a friend write this program, so either could
//!   publish a version that lifts the rules in a weak moment. The hours give them time to take
//!   it back. The button waits like the automatic update.
//! - Builds made on the old sync branch (`sync-windows-latest`) show a build after their
//!   version; they update to the numbered releases like any other.
//!
//! Files in the data folder: `self_update_request.json` (agent -> service),
//! `self_update.json` (written by the service and the guard), `self_update\` (the downloaded
//! setup program and the guard's copy of the service program).
//! Walkthrough (Korean): `docs/multi_account.md` 6.6.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub const REQUEST_FILE: &str = "self_update_request.json";
pub const STATE_FILE: &str = "self_update.json";
pub const WORK_FOLDER: &str = "self_update";
/// Where the releases are published.
pub const RELEASES_API: &str =
    "https://api.github.com/repos/KomaSeo/Digital_Wellbeing_Extensible/releases?per_page=30";

/// The commit this program was built from (the first 7 characters; GitHub Actions sets
/// `GITHUB_SHA` while it builds), or `None` for a build made elsewhere.
pub fn this_build() -> Option<&'static str> {
    option_env!("GITHUB_SHA").and_then(|commit| commit.get(..7))
}

/// This version with its build, as the Settings tab shows it.
pub fn this_version_and_build() -> String {
    match this_build() {
        Some(build) => format!("{} ({build})", this_version()),
        None => this_version().to_string(),
    }
}

/// Responsibility: Say which releases are old enough to install: those on GitHub for `hours`
/// at `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateWait {
    pub hours: u32,
    pub now: DateTime<Utc>,
}

/// The longest wait the settings allow, in hours (a week).
pub const LONGEST_WAIT_HOURS: u32 = 168;

impl UpdateWait {
    pub fn new(hours: u32, now: DateTime<Utc>) -> Self {
        Self {
            hours: hours.min(LONGEST_WAIT_HOURS),
            now,
        }
    }

    /// May this release be installed now? One whose upload time GitHub did not give only
    /// without a wait.
    fn is_over(&self, release: &Release) -> bool {
        self.hours == 0
            || release
                .ready_at(self.hours)
                .is_some_and(|ready| ready <= self.now)
    }
}

/// What this build updates to: the newest numbered release newer than this one that has
/// waited long enough.
pub fn newest_available(fetched: &Value, wait: UpdateWait) -> Option<Release> {
    newest_release(fetched, this_version(), |release| wait.is_over(release))
}

/// The newest release that still has to wait, when it is newer than what can be installed now.
pub fn newest_waiting(fetched: &Value, wait: UpdateWait) -> Option<Release> {
    let installable = newest_available(fetched, wait);
    newest_release(
        fetched,
        installable
            .as_ref()
            .map_or(this_version(), |release| release.version.as_str()),
        |release| !wait.is_over(release),
    )
}

/// This program's release version (`installer/RELEASE_VERSION`, e.g. `0.1.0-rc.36`).
pub fn this_version() -> &'static str {
    include_str!("../../../installer/RELEASE_VERSION").trim()
}

/// Order of release versions: `0.1.0-rc.9` < `0.1.0-rc.31` < `0.1.0` < `0.2.0-rc.1`. An
/// unreadable version comes first.
pub fn version_order(version: &str) -> (u64, u64, u64, u64) {
    let version = version.trim().trim_start_matches('v');
    let (release, candidate) = match version.split_once("-rc.") {
        Some((release, number)) => (release, number.parse().unwrap_or(0)),
        None => (version, u64::MAX),
    };
    let mut parts = release.split('.').map(|part| part.parse::<u64>().ok());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch))) => {
            (major, minor, patch, candidate)
        }
        _ => (0, 0, 0, 0),
    }
}

/// Responsibility: Name what the owner asked the service to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Check,
    Install,
    /// The service's own: check, and install a newer release when there is one.
    Automatic,
}

/// Responsibility: Carry one request from the agent to the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRequest {
    pub kind: RequestKind,
    pub requested_by: String,
    pub requested_at: DateTime<Utc>,
}

/// Responsibility: Describe one release that can be installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub setup_url: String,
    /// Lower-case hex, as GitHub gives it for the setup program.
    pub sha256: String,
    /// When it came to be on GitHub as it is now: the latest of the release's publication and
    /// the setup program's upload (GitHub's own times: neither can be set, and a setup program
    /// put in place of an older one starts the wait again).
    #[serde(default)]
    pub posted_at: Option<DateTime<Utc>>,
}

impl Release {
    /// When it has been on GitHub for `hours`.
    pub fn ready_at(&self, hours: u32) -> Option<DateTime<Utc>> {
        Some(self.posted_at? + chrono::Duration::hours(i64::from(hours)))
    }
}

/// Responsibility: Record how one install ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRun {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub from: String,
    pub to: String,
    pub succeeded: bool,
    pub message: String,
}

/// Responsibility: Hold what the service and the guard did (`self_update.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateState {
    /// The request being worked on now (a check or an install).
    pub busy: Option<RequestKind>,
    pub last_check: Option<DateTime<Utc>>,
    /// A newer release than this program, as the last check found.
    pub available: Option<Release>,
    /// A still newer release that has not been on GitHub long enough ([`UpdateWait`]).
    pub waiting: Option<Release>,
    /// Why the last check or download failed.
    pub error: String,
    /// The guard is installing (since then).
    pub installing_since: Option<DateTime<Utc>>,
    pub last_install: Option<InstallRun>,
    /// When the service last checked (and installed) on its own.
    pub last_automatic: Option<DateTime<Utc>>,
    /// When the service last updated because the sync server said another PC runs a newer
    /// version ([`behind_due`]). Kept apart from `last_automatic` so that the start and daily
    /// checks (which found nothing newer then) do not hold this update back.
    pub last_behind: Option<DateTime<Utc>>,
}

/// The local hour from which the daily automatic update runs (the program updates' hour).
pub const AUTOMATIC_FROM_HOUR: u32 = crate::AUTO_UPDATE_FROM_HOUR;
/// How long after the service starts it checks on its own (the network comes up meanwhile).
pub const AFTER_START: std::time::Duration = std::time::Duration::from_secs(90);
/// No automatic try within this long of the last one.
const AUTOMATIC_GAP_MINUTES: i64 = 60;
/// No try because another PC runs a newer version within this long of the last such try
/// ([`behind_due`]). Shorter than [`AUTOMATIC_GAP_MINUTES`]: sync waits until this PC updates.
const BEHIND_GAP_MINUTES: i64 = 10;

/// Is an automatic update due? `checked_since_start`: this run of the service has made its
/// start check already. Due once [`AFTER_START`] after the service starts, and on the first
/// pass of a local day from [`AUTOMATIC_FROM_HOUR`] on; never before [`AFTER_START`] (the
/// network may not be up yet) and never within an hour of the last try.
pub fn automatic_due(
    last_automatic: Option<DateTime<Utc>>,
    since_start: std::time::Duration,
    checked_since_start: bool,
    now: DateTime<chrono::Local>,
) -> bool {
    use chrono::Timelike;
    if since_start < AFTER_START {
        return false;
    }
    if last_automatic.is_some_and(|last| {
        now.with_timezone(&Utc) - last < chrono::Duration::minutes(AUTOMATIC_GAP_MINUTES)
    }) {
        return false;
    }
    let at_start = !checked_since_start;
    let daily = now.hour() >= AUTOMATIC_FROM_HOUR
        && last_automatic
            .is_none_or(|last| last.with_timezone(&chrono::Local).date_naive() < now.date_naive());
    at_start || daily
}

/// Is an update due because the sync server refused this PC for running an older version than
/// another PC (`behind`)? Then the service updates at once instead of waiting for the next day,
/// however recently the start or daily check ran (it ran before the other PC's version
/// existed). Like [`automatic_due`], not before [`AFTER_START`]; and not within
/// [`BEHIND_GAP_MINUTES`] of the last update for this reason (`last_behind`): a version that
/// cannot be installed (not released yet, or the install fails) is tried every ten minutes,
/// not every few seconds (each install covers the screen in strict mode, and GitHub answers
/// only 60 questions an hour without a login).
pub fn behind_due(
    behind: bool,
    last_behind: Option<DateTime<Utc>>,
    since_start: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    behind
        && since_start >= AFTER_START
        && last_behind
            .is_none_or(|last| now - last >= chrono::Duration::minutes(BEHIND_GAP_MINUTES))
}

/// The service asks itself for an automatic update (unless a request waits or an update
/// runs). Returns whether it did.
pub fn request_automatic(data_directory: &Path, now: DateTime<Utc>) -> bool {
    let state = read_state(data_directory);
    if pending_request(data_directory).is_some()
        || state.busy.is_some()
        || state.installing_since.is_some()
    {
        return false;
    }
    write_json(
        &data_directory.join(REQUEST_FILE),
        &UpdateRequest {
            kind: RequestKind::Automatic,
            requested_by: "자동".into(),
            requested_at: now,
        },
    )
    .is_ok()
}

/// Responsibility: Tell the Focus app about updates.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateStatus {
    pub version: String,
    pub pending: Option<RequestKind>,
    pub state: UpdateState,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, path).map_err(|error| error.to_string())
}

pub fn read_state(data_directory: &Path) -> UpdateState {
    read_json(&data_directory.join(STATE_FILE)).unwrap_or_default()
}

/// Change `self_update.json` (the service and the guard; never at the same time, since the
/// service stops while the guard installs).
pub fn change_state(data_directory: &Path, change: impl FnOnce(&mut UpdateState)) {
    let mut state = read_state(data_directory);
    change(&mut state);
    if let Err(error) = write_json(&data_directory.join(STATE_FILE), &state) {
        tracing::warn!("could not save {STATE_FILE}: {error}");
    }
}

pub fn pending_request(data_directory: &Path) -> Option<UpdateRequest> {
    read_json(&data_directory.join(REQUEST_FILE))
}

pub fn status(data_directory: &Path) -> UpdateStatus {
    let mut state = read_state(data_directory);
    // Installed meanwhile (by hand, say): no longer a new version, though the state says so
    // until the next check.
    for release in [&mut state.available, &mut state.waiting] {
        release.take_if(|release| version_order(&release.version) <= version_order(this_version()));
    }
    UpdateStatus {
        version: this_version_and_build(),
        pending: pending_request(data_directory).map(|request| request.kind),
        state,
    }
}

/// Ask the service to check or install (agent side). Refused while another request waits or
/// an install runs, and an install when no newer release was found.
pub fn request(
    data_directory: &Path,
    kind: RequestKind,
    requested_by: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let state = read_state(data_directory);
    if pending_request(data_directory).is_some() || state.busy.is_some() {
        return Err("업데이트 요청을 이미 처리하고 있습니다".into());
    }
    if state.installing_since.is_some() {
        return Err("지금 업데이트를 설치하고 있습니다".into());
    }
    if kind == RequestKind::Install && state.available.is_none() {
        return Err("설치할 새 버전이 없습니다. 먼저 업데이트를 확인하세요".into());
    }
    write_json(
        &data_directory.join(REQUEST_FILE),
        &UpdateRequest {
            kind,
            requested_by: requested_by.to_string(),
            requested_at: now,
        },
    )
}

/// The newest release in GitHub's release list (`GET …/releases`) that is newer than
/// `current`, has a setup program with a SHA-256 and is `wanted`; `None` when there is none.
fn newest_release(
    releases: &Value,
    current: &str,
    wanted: impl Fn(&Release) -> bool,
) -> Option<Release> {
    releases
        .as_array()?
        .iter()
        .filter(|release| !release["draft"].as_bool().unwrap_or(false))
        .filter_map(|release| {
            let version = release["tag_name"].as_str()?.strip_prefix('v')?.to_string();
            let setup_name = format!("DigitalWellbeing-Setup-{version}.exe");
            let asset = release["assets"]
                .as_array()?
                .iter()
                .find(|asset| asset["name"].as_str() == Some(setup_name.as_str()))?;
            let sha256 = asset["digest"]
                .as_str()?
                .strip_prefix("sha256:")?
                .to_lowercase();
            if sha256.len() != 64
                || !sha256
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
            {
                return None;
            }
            let times: Option<Vec<DateTime<Utc>>> = [
                &release["published_at"],
                &asset["created_at"],
                &asset["updated_at"],
            ]
            .into_iter()
            .map(|time| time.as_str()?.parse().ok())
            .collect();
            Some(Release {
                posted_at: times.and_then(|times| times.into_iter().max()),
                setup_url: asset["browser_download_url"].as_str()?.to_string(),
                version,
                sha256,
            })
        })
        .filter(|release| version_order(&release.version) > version_order(current))
        .filter(|release| wanted(release))
        .max_by_key(|release| version_order(&release.version))
}

/// GitHub's release list of this repository.
/// `DW_GITHUB_TOKEN` (CI only) lifts GitHub's limit for requests without a login, which
/// shared CI machines reach; a PC asks a few times a day at most and needs none.
pub fn fetch_releases() -> Result<Value, String> {
    let agent = https_certificate::agent_builder()
        .timeout(std::time::Duration::from_secs(60))
        .build();
    let mut request = agent
        .get(RELEASES_API)
        .set("User-Agent", "digital-wellbeing-updater")
        .set("Accept", "application/vnd.github+json");
    if let Some(token) = std::env::var("DW_GITHUB_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
    {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    match request.call() {
        Ok(response) => response
            .into_json()
            .map_err(|error| format!("GitHub의 답을 읽지 못했습니다: {error}")),
        // No build published yet (or CI is replacing it this minute): nothing to update to.
        Err(ureq::Error::Status(404, _)) => Ok(serde_json::json!({ "assets": [] })),
        Err(error) => Err(format!("GitHub에 닿지 못했습니다: {error}")),
    }
}

/// Lower-case hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Download `release`'s setup program into the work folder and check its SHA-256.
pub fn download_setup(data_directory: &Path, release: &Release) -> Result<PathBuf, String> {
    if !release
        .setup_url
        .starts_with("https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases/download/")
    {
        return Err("업데이트 주소가 이 프로그램의 릴리스가 아닙니다".into());
    }
    let mut bytes = Vec::new();
    use std::io::Read;
    https_certificate::agent_builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .get(&release.setup_url)
        .set("User-Agent", "digital-wellbeing-updater")
        .call()
        .map_err(|error| format!("설치 파일을 받지 못했습니다: {error}"))?
        .into_reader()
        .take(200 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("설치 파일을 받지 못했습니다: {error}"))?;
    let actual = sha256_hex(&bytes);
    if actual != release.sha256 {
        return Err(format!(
            "받은 설치 파일이 릴리스의 것과 다릅니다 (SHA-256 {actual}, 기대한 값 {})",
            release.sha256
        ));
    }
    let folder = data_directory.join(WORK_FOLDER);
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let file_name = release
        .setup_url
        .rsplit('/')
        .next()
        .filter(|name| name.ends_with(".exe") && !name.contains(['\\', ':']))
        .unwrap_or("DigitalWellbeing-Setup.exe");
    let path = folder.join(file_name);
    fs::write(&path, &bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Whether the update guard covers the screens while it installs: only in strict
/// mode, where the few seconds without the service must not be a way around the rules. Outside
/// strict mode the settings can be changed at once anyway, so the update just installs.
pub fn covers_screen_while_installing(data_directory: &Path) -> bool {
    machine::settings::is_protected(data_directory)
}

/// The service's side of a request: check, or download and hand over to `start_guard` (which
/// starts the update guard with the setup program's path). Runs every few seconds.
pub fn handle_request(
    data_directory: &Path,
    wait: UpdateWait,
    fetch: &dyn Fn() -> Result<Value, String>,
    download: &dyn Fn(&Release) -> Result<PathBuf, String>,
    start_guard: &dyn Fn(&Path) -> Result<(), String>,
) {
    let Some(request) = pending_request(data_directory) else {
        return;
    };
    // Taken first, so a failing request is not tried again every few seconds.
    let _ = fs::remove_file(data_directory.join(REQUEST_FILE));
    change_state(data_directory, |state| {
        state.busy = Some(request.kind);
        if request.kind == RequestKind::Automatic {
            state.last_automatic = Some(Utc::now());
        }
    });
    tracing::info!(
        "self-update {:?} requested by {}",
        request.kind,
        request.requested_by
    );
    let checked = fetch().map(|releases| {
        let waiting = newest_waiting(&releases, wait);
        change_state(data_directory, |state| state.waiting = waiting.clone());
        (newest_available(&releases, wait), waiting)
    });
    let outcome = match (request.kind, checked) {
        (_, Err(error)) => Err(error),
        (RequestKind::Check | RequestKind::Automatic, Ok((available @ None, _)))
        | (RequestKind::Check, Ok((available, _))) => {
            change_state(data_directory, |state| {
                state.available = available;
                state.last_check = Some(Utc::now());
            });
            Ok(())
        }
        (RequestKind::Install, Ok((None, waiting))) => {
            change_state(data_directory, |state| {
                state.available = None;
                state.last_check = Some(Utc::now());
            });
            Err(match waiting {
                Some(release) => format!(
                    "새 버전 {}은 GitHub에 올라온 지 {}시간이 지나야 설치할 수 있습니다",
                    release.version, wait.hours
                ),
                None => "설치할 새 버전이 없습니다".into(),
            })
        }
        (RequestKind::Install | RequestKind::Automatic, Ok((Some(release), _))) => {
            install(data_directory, &release, download, start_guard)
        }
    };
    change_state(data_directory, |state| {
        state.busy = None;
        state.error = outcome.err().unwrap_or_default();
    });
}

/// Download `release` and hand it to the update guard.
fn install(
    data_directory: &Path,
    release: &Release,
    download: &dyn Fn(&Release) -> Result<PathBuf, String>,
    start_guard: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    download(release).and_then(|setup| {
        change_state(data_directory, |state| {
            state.installing_since = Some(Utc::now());
        });
        tracing::info!("installing {} with the update guard", release.version);
        start_guard(&setup).inspect_err(|_| {
            change_state(data_directory, |state| state.installing_since = None);
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, draft: bool) -> Value {
        let version = tag.trim_start_matches('v');
        json!({
            "tag_name": tag,
            "draft": draft,
            "assets": [
                { "name": format!("DigitalWellbeing-{version}-windows-x64.zip"),
                  "digest": format!("sha256:{}", "a".repeat(64)),
                  "browser_download_url": "https://example/zip" },
                { "name": format!("DigitalWellbeing-Setup-{version}.exe"),
                  "digest": format!("sha256:{}", "B".repeat(64)),
                  "browser_download_url": format!("https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases/download/{tag}/DigitalWellbeing-Setup-{version}.exe") }
            ]
        })
    }

    #[test]
    fn the_newest_newer_release_with_a_setup_program_is_picked() {
        let releases = json!([
            release("v0.1.0-rc.9", false),
            release("v0.1.0-rc.40", false),
            release("v0.1.0-rc.41", true),
            { "tag_name": "sync-latest", "assets": [] },
            release("v0.1.0-rc.38", false),
        ]);
        let newest = newest_release(&releases, "0.1.0-rc.36", |_| true).unwrap();
        assert_eq!(newest.version, "0.1.0-rc.40");
        assert_eq!(newest.sha256, "b".repeat(64));
        assert!(newest.setup_url.ends_with("Setup-0.1.0-rc.40.exe"));
        // Nothing newer: up to date.
        assert_eq!(newest_release(&releases, "0.1.0-rc.40", |_| true), None);
        assert_eq!(newest_release(&releases, "0.1.0", |_| true), None);
    }

    /// The owner: "깃허브에 올라온 이후 N시간(이 N은 설정에서 설정 가능)이 지난 업데이트만
    /// 받아들이도록".
    #[test]
    fn a_release_is_installed_only_after_it_has_been_on_github_for_the_hours_set() {
        let now: DateTime<Utc> = "2026-12-28T12:00:00Z".parse().unwrap();
        let posted = |tag: &str, published: &str, uploaded: &str| {
            let mut listed = release(tag, false);
            listed["published_at"] = json!(published);
            listed["assets"][1]["created_at"] = json!(uploaded);
            listed["assets"][1]["updated_at"] = json!(uploaded);
            listed
        };
        let (older, newer) = (
            format!("{}8", this_version()),
            format!("{}9", this_version()),
        );
        let version = |release: Option<Release>| release.map(|release| release.version);
        let yesterday = "2026-12-27T11:00:00Z";
        let releases = json!([
            posted(
                &format!("v{newer}"),
                "2026-12-28T10:00:00Z",
                "2026-12-28T10:00:00Z"
            ),
            posted(&format!("v{older}"), yesterday, yesterday),
        ]);
        // No wait: the newest. A day: the one posted 25 hours ago; the newest still waits.
        let none = UpdateWait::new(0, now);
        let day = UpdateWait::new(24, now);
        assert_eq!(
            version(newest_available(&releases, none)),
            Some(newer.clone())
        );
        assert_eq!(newest_waiting(&releases, none), None);
        assert_eq!(
            version(newest_available(&releases, day)),
            Some(older.clone())
        );
        let waiting = newest_waiting(&releases, day).unwrap();
        assert_eq!(waiting.version, newer);
        assert_eq!(
            waiting.ready_at(24),
            Some("2026-12-29T10:00:00Z".parse().unwrap())
        );
        // The setup program of the older release was replaced two hours ago, or its times are
        // missing: it waits too.
        let replaced = json!([posted(
            &format!("v{older}"),
            yesterday,
            "2026-12-28T10:00:00Z"
        )]);
        assert_eq!(newest_available(&replaced, day), None);
        assert_eq!(
            newest_available(&json!([release(&format!("v{older}"), false)]), day),
            None
        );
        // Asked to install all the same: refused, with the reason.
        let folder =
            std::env::temp_dir().join(format!("dw_self_update_wait_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        change_state(&folder, |state| {
            state.available = newest_available(&replaced, none)
        });
        let never = |_: &Path| -> Result<(), String> { panic!("nothing may be installed") };
        let download = |_: &Release| Ok(folder.join("setup.exe"));
        request(&folder, RequestKind::Install, "work", now).unwrap();
        handle_request(&folder, day, &|| Ok(replaced.clone()), &download, &never);
        let state = read_state(&folder);
        assert!(state.error.contains("24시간"), "{}", state.error);
        assert_eq!(version(state.waiting), Some(older.clone()));
        assert_eq!(version(status(&folder).state.waiting), Some(older));
        // The version that is running is not announced as a new one.
        change_state(&folder, |state| {
            let release = state.waiting.as_mut().unwrap();
            release.version = this_version().into();
            state.available = state.waiting.clone();
        });
        let shown = status(&folder).state;
        assert_eq!((shown.available, shown.waiting), (None, None));
        // The automatic update just waits.
        assert!(request_automatic(&folder, now));
        handle_request(&folder, day, &|| Ok(replaced.clone()), &download, &never);
        assert_eq!(read_state(&folder).error, "");
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn versions_are_ordered_like_releases() {
        assert!(version_order("0.1.0-rc.9") < version_order("0.1.0-rc.31"));
        assert!(version_order("0.1.0-rc.99") < version_order("0.1.0-rc.100"));
        assert!(version_order("v0.1.0-rc.31") < version_order("0.1.0"));
        assert!(version_order("0.1.0") < version_order("0.2.0-rc.1"));
        assert!(!this_version().is_empty());
    }

    #[test]
    fn a_check_records_what_it_found_and_an_install_hands_over_to_the_guard() {
        let folder = std::env::temp_dir().join(format!("dw_self_update_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let newer = format!("{}9", this_version());
        let releases = json!([release(&format!("v{newer}"), false)]);
        let fetch = || Ok(releases.clone());
        let download = |release: &Release| Ok(PathBuf::from(format!("setup-{}", release.version)));
        let started = std::cell::RefCell::new(Vec::new());
        let start_guard = |setup: &Path| {
            started.borrow_mut().push(setup.to_path_buf());
            Ok(())
        };

        // An install before any check is refused.
        assert!(request(&folder, RequestKind::Install, "work", Utc::now()).is_err());
        request(&folder, RequestKind::Check, "work", Utc::now()).unwrap();
        assert!(request(&folder, RequestKind::Check, "work", Utc::now()).is_err());
        handle_request(
            &folder,
            UpdateWait::new(0, Utc::now()),
            &fetch,
            &download,
            &start_guard,
        );
        let state = read_state(&folder);
        assert_eq!(state.busy, None);
        assert_eq!(state.error, "");
        assert_eq!(
            state
                .available
                .as_ref()
                .map(|release| release.version.clone()),
            Some(newer.clone())
        );
        assert!(started.borrow().is_empty());

        request(&folder, RequestKind::Install, "work", Utc::now()).unwrap();
        handle_request(
            &folder,
            UpdateWait::new(0, Utc::now()),
            &fetch,
            &download,
            &start_guard,
        );
        assert_eq!(started.borrow().len(), 1);
        assert!(read_state(&folder).installing_since.is_some());
        // While it installs, nothing else is taken.
        assert!(request(&folder, RequestKind::Check, "work", Utc::now()).is_err());

        // A failing check is reported.
        change_state(&folder, |state| state.installing_since = None);
        request(&folder, RequestKind::Check, "work", Utc::now()).unwrap();
        handle_request(
            &folder,
            UpdateWait::new(0, Utc::now()),
            &|| Err("offline".into()),
            &download,
            &start_guard,
        );
        assert_eq!(read_state(&folder).error, "offline");
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_pc_behind_another_updates_at_once_and_tries_again_after_ten_minutes() {
        // The owner: "다른 PC 보다 버전이 낮으면 그냥 자동으로 업데이트를 하게 만들면 되잖아"
        let now = Utc::now();
        let running = AFTER_START * 10;
        assert!(behind_due(true, None, running, now));
        assert!(behind_due(
            true,
            Some(now - chrono::Duration::minutes(11)),
            running,
            now
        ));
        // The start or daily check a few minutes ago does not hold it back: `behind_due` only
        // looks at the last update made because this PC was behind (rc.118).
        let state = UpdateState {
            last_automatic: Some(now - chrono::Duration::minutes(5)),
            ..UpdateState::default()
        };
        assert!(behind_due(true, state.last_behind, running, now));
        // Not when nothing is newer, not right after the service starts, not twice in ten
        // minutes (rc.119; an hour before).
        assert!(!behind_due(false, None, running, now));
        assert!(!behind_due(
            true,
            None,
            std::time::Duration::from_secs(10),
            now
        ));
        assert!(!behind_due(
            true,
            Some(now - chrono::Duration::minutes(5)),
            running,
            now
        ));
    }

    #[test]
    fn the_service_updates_on_its_own_after_it_starts_and_once_a_day() {
        use chrono::TimeZone;
        let local = |day: u32, hour: u32| {
            chrono::Local
                .with_ymd_and_hms(2026, 11, day, hour, 0, 0)
                .unwrap()
        };
        let utc = |day: u32, hour: u32| local(day, hour).with_timezone(&Utc);
        let soon = std::time::Duration::from_secs(10);
        // A minute and a half after the service starts, once.
        assert!(!automatic_due(Some(utc(11, 1)), soon, false, local(11, 9)));
        // Never tried, or the first pass of the day: also only once the network is up.
        assert!(!automatic_due(None, soon, false, local(11, 9)));
        assert!(automatic_due(None, AFTER_START, true, local(11, 9)));
        assert!(automatic_due(
            Some(utc(11, 1)),
            AFTER_START,
            false,
            local(11, 9)
        ));
        assert!(!automatic_due(
            Some(utc(11, 1)),
            AFTER_START,
            true,
            local(11, 9)
        ));
        // Never within an hour of the last try (a failed install starts the service again).
        assert!(!automatic_due(
            Some(utc(11, 9) - chrono::Duration::minutes(5)),
            AFTER_START,
            false,
            local(11, 9)
        ));
        // Once a day from 4 o'clock, also while the service has been running for days.
        let running = AFTER_START * 100;
        assert!(!automatic_due(
            Some(utc(10, 22)),
            running,
            true,
            local(11, 3)
        ));
        assert!(automatic_due(
            Some(utc(10, 22)),
            running,
            true,
            local(11, 4)
        ));
        assert!(!automatic_due(
            Some(utc(11, 4)),
            running,
            true,
            local(11, 15)
        ));
    }

    #[test]
    fn an_automatic_request_installs_only_a_newer_release() {
        let folder =
            std::env::temp_dir().join(format!("dw_self_update_auto_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let started = std::cell::RefCell::new(0);
        let download = |_: &Release| Ok(folder.join("setup.exe"));
        let start_guard = |_: &Path| {
            *started.borrow_mut() += 1;
            Ok(())
        };
        // Nothing newer: recorded as checked, no error, nothing installed.
        assert!(request_automatic(&folder, Utc::now()));
        handle_request(
            &folder,
            UpdateWait::new(0, Utc::now()),
            &|| Ok(json!([])),
            &download,
            &start_guard,
        );
        let state = read_state(&folder);
        assert!(state.last_automatic.is_some() && state.last_check.is_some());
        assert_eq!((state.error.as_str(), *started.borrow()), ("", 0));
        // A newer release: installed like the button.
        let newer = format!("{}9", this_version());
        let releases = json!([release(&format!("v{newer}"), false)]);
        assert!(request_automatic(&folder, Utc::now()));
        handle_request(
            &folder,
            UpdateWait::new(0, Utc::now()),
            &|| Ok(releases.clone()),
            &download,
            &start_guard,
        );
        assert_eq!(*started.borrow(), 1);
        // While it installs, the service does not ask again.
        assert!(!request_automatic(&folder, Utc::now()));
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn an_update_closes_every_app_only_in_strict_mode() {
        // The owner: "엄격 모드일 때만 앱과 웹사이트를 다 끄고 하도록 해. 엄격 모드 아닐 때는 그냥 하고"
        let folder =
            std::env::temp_dir().join(format!("dw_self_update_strict_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        assert!(!covers_screen_while_installing(&folder));
        machine::settings::protect(
            &folder,
            Utc::now(),
            machine::settings::ProtectionChoice::Password {
                password: "self update test".into(),
            },
        )
        .unwrap();
        assert!(covers_screen_while_installing(&folder));
        let _ = fs::remove_dir_all(&folder);
    }
}
