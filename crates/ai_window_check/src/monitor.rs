//! Responsibility: Run the AI focus check: sample the foreground window, ask the judge on
//! schedule, keep strikes and blocks, follow the temporary states, and handle access requests.

use crate::access_review::{
    claude_reviewer_provider, granted_length, purpose_state, AccessRequest, ReviewerProvider,
};
use crate::config::{AiFocusConfig, AiFocusStore, MAX_SECONDS_BEFORE_FIRST_CHECK};
use crate::grants::{GrantDuration, GrantEvent, GrantLogEntry, GrantState, GrantTarget};
use crate::judge::{
    ClaudeJudge, Judge, JudgeError, JudgeRequest, Judgement, OtherVerdict, OtherWindow, Verdict,
};
use crate::passed_up::{PassedUp, PassedWindow};
use crate::platform::{Desktop, Foreground, OpenWindow, Screenshot};
use crate::privacy::{self, PrivacyPass, PrivacyRequest, HIDDEN_TITLE};
use crate::store::JsonStore;
use crate::usage::UsageRecorder;
use ai_client::states::{self, AiCall};
use browser_pages::{search, strip_browser_noise, youtube};
use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use enforcer::{is_never_terminate, normalize_process_name};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use thiserror::Error;
use tracing::{info, warn};

/// How often the open windows are sampled. A window without a verdict is judged at the first
/// sample that finds it open for [`AiFocusConfig::seconds_before_first_check`].
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(3);
/// Going from one new page to the next, each shorter than the wait for a first check, is
/// judged after this many waits (so a feed of short videos does not go unseen).
const HOPPING_WAITS: i32 = 3;
/// Without samples for this long (sleep, a pause, cheat time), windows count as opened anew.
const SAMPLES_TOO_FAR_APART: ChronoDuration = ChronoDuration::minutes(1);
const HISTORY_CAPACITY: usize = 30;
const VERDICT_LOG_CAPACITY: usize = 100;
const MAX_TITLE_CHARS: usize = 120;
/// Most YouTube pages whose channel is remembered (see `MonitorState::channels`).
const CHANNEL_CACHE_CAPACITY: usize = 500;
const SCREENSHOT_MAX_WIDTH: u32 = 1280;
/// How long a verdict is remembered after it was made (it comes due again much earlier):
/// long enough that a recheck knows the verdict it checks.
const VERDICTS_KEPT_FOR: ChronoDuration = ChronoDuration::hours(24);
/// Most other open windows listed in one check (each costs a few tokens).
const MAX_OTHER_WINDOWS: usize = 30;

/// Responsibility: Record one stretch of time a window stayed in front.
#[derive(Debug, Clone, Serialize)]
pub struct ActivityEntry {
    pub process_name: String,
    pub title: String,
    pub since: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
}

/// Responsibility: Record one judgement and what the monitor did about it, for the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerdictLogEntry {
    pub at: DateTime<Utc>,
    pub process_name: String,
    pub title: String,
    pub verdict: Verdict,
    pub reason: String,
    /// What the monitor did about it ("", "strike 1/2", "blocked", "tab closed").
    pub action: String,
}

/// Responsibility: Record why something is blocked.
///
/// Blocks do not expire while the task stays the same: a block that lifted itself after a
/// while would only make the monitor judge (and pay for) the same app or site again. A block
/// ends when the user is granted access (see `request_access`), when an administrator lifts
/// it (`AiFocusConfig::unblocked`), or when the task the check reads changes (a new task, or
/// the current to-do's steps changed; see [`SavedBlocks`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockedEntry {
    /// Unique id, so the Settings tab can name this block in the config file
    /// without writing the agent's blocks file. Empty in files saved before
    /// ids existed; [`FocusMonitor::with_block_store`] fills those in.
    #[serde(default)]
    pub id: String,
    pub reason: String,
    /// Full window title when it was blocked (grants are matched against it).
    #[serde(default)]
    pub title: String,
}

/// Responsibility: Describe the block the monitor made last, for the Focus app to ask the user
/// at once what to do about it (a mistake, access, a to-do, something urgent).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewBlock {
    /// The block's id (`BlockedEntry::id`).
    pub id: String,
    pub at: DateTime<Utc>,
    /// The block-list key (process name, or `process|site` for a tab).
    pub key: String,
    pub process_name: String,
    pub title: String,
    pub is_tab: bool,
    pub reason: String,
    /// The browser window the tab was closed in (to open it again once access is granted).
    #[serde(default)]
    pub window: isize,
}

/// Responsibility: Hold the blocks in force, as saved to disk so that logging
/// out and back in (which restarts the agent) does not lift them.
///
/// Blocks belong to the task they were made for, as the check reads it (`scope`: the
/// task's text, with the current to-do's steps left). When that text changes, the blocks
/// are lifted and windows are judged afresh, so a step that needs an app or site lets it
/// be used at once (the owner: "지금 걸린 차단 리스트는 저장해두지 말자. 그래서 단계만
/// 수정하면 바로 적법한 접근을 허용하게 만들자"); nothing is kept for a task that comes back.
/// `other_scopes` holds the blocks other devices made for their tasks (taken in by sync),
/// which apply here when this device watches the same task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedBlocks {
    pub processes: HashMap<String, BlockedEntry>,
    pub tabs: HashMap<String, BlockedEntry>,
    /// The to-do `processes` and `tabs` belong to. Empty in files saved before blocks had
    /// one, and without a planner.
    pub scope: String,
    pub other_scopes: HashMap<String, BlockSet>,
    /// The scopes are task texts. Files without it (older versions) keyed blocks by to-do
    /// and kept other to-dos' blocks in `other_scopes`; those are dropped when read.
    pub by_task_text: bool,
}

/// Responsibility: Hold the blocks of a task this device does not watch now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlockSet {
    pub processes: HashMap<String, BlockedEntry>,
    pub tabs: HashMap<String, BlockedEntry>,
}

/// Every block by to-do, the current to-do's included.
fn blocks_by_scope(saved: &SavedBlocks) -> HashMap<String, BlockSet> {
    let mut all = saved.other_scopes.clone();
    let current = all.entry(saved.scope.clone()).or_default();
    current.processes.extend(saved.processes.clone());
    current.tabs.extend(saved.tabs.clone());
    all
}

/// Three-way merge of block lists: `memory`'s changes since `last_saved` laid over `on_disk`
/// (which another process changed). The scope stays `memory`'s (it follows this device's
/// current to-do).
fn merge_saved_blocks(
    last_saved: &SavedBlocks,
    memory: &SavedBlocks,
    on_disk: &SavedBlocks,
) -> SavedBlocks {
    fn merge_entries(
        last_saved: Option<&HashMap<String, BlockedEntry>>,
        memory: Option<&HashMap<String, BlockedEntry>>,
        on_disk: Option<&HashMap<String, BlockedEntry>>,
    ) -> HashMap<String, BlockedEntry> {
        let empty = HashMap::new();
        let (last_saved, memory) = (last_saved.unwrap_or(&empty), memory.unwrap_or(&empty));
        let mut merged = on_disk.cloned().unwrap_or_default();
        for key in last_saved.keys().chain(memory.keys()) {
            if last_saved.get(key) == memory.get(key) {
                continue;
            }
            match memory.get(key) {
                Some(entry) => merged.insert(key.clone(), entry.clone()),
                None => merged.remove(key),
            };
        }
        merged
    }
    let (last_saved, memory_all, on_disk) = (
        blocks_by_scope(last_saved),
        blocks_by_scope(memory),
        blocks_by_scope(on_disk),
    );
    let mut scopes: Vec<&String> = on_disk.keys().chain(memory_all.keys()).collect();
    scopes.sort();
    scopes.dedup();
    let mut merged: HashMap<String, BlockSet> = HashMap::new();
    for scope in scopes {
        let set = BlockSet {
            processes: merge_entries(
                last_saved.get(scope).map(|set| &set.processes),
                memory_all.get(scope).map(|set| &set.processes),
                on_disk.get(scope).map(|set| &set.processes),
            ),
            tabs: merge_entries(
                last_saved.get(scope).map(|set| &set.tabs),
                memory_all.get(scope).map(|set| &set.tabs),
                on_disk.get(scope).map(|set| &set.tabs),
            ),
        };
        if !set.processes.is_empty() || !set.tabs.is_empty() {
            merged.insert(scope.clone(), set);
        }
    }
    let current = merged.remove(&memory.scope).unwrap_or_default();
    SavedBlocks {
        processes: current.processes,
        tabs: current.tabs,
        scope: memory.scope.clone(),
        other_scopes: merged,
        by_task_text: true,
    }
}

/// Responsibility: Tell the caller what to do right after a judgement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// Process is now on the blocked list; the enforcer kills it on its next tick.
    BlockProcess(String),
    CloseTab,
}

/// Responsibility: Hold the session's runtime state (history, strikes, blocks, verdicts) and
/// apply the rules to it, without any I/O.
#[derive(Debug, Default)]
pub struct MonitorState {
    pub task: String,
    pub history: VecDeque<ActivityEntry>,
    pub verdicts: VecDeque<VerdictLogEntry>,
    /// Off-task verdicts in a row per app; see
    /// [`Self::apply_judgement`]. Browser tabs are blocked at the first one.
    strikes: HashMap<String, u32>,
    /// The task the blocks below belong to, as the check read it (see [`SavedBlocks`]).
    pub block_scope: String,
    /// Blocks other devices made for their tasks, by task.
    pub other_scopes: HashMap<String, BlockSet>,
    /// Normalized process name -> block.
    pub blocked_processes: HashMap<String, BlockedEntry>,
    /// Browser "process|site" -> block (see [`browser_pages::tab_key`]); on YouTube
    /// "process|youtube channel: …" or "process|youtube page: …" (see `youtube.rs`).
    pub blocked_tabs: HashMap<String, BlockedEntry>,
    /// YouTube page name -> channel, as the judge read it from a screenshot.
    /// The title names only the video, so this is how a video of a blocked
    /// channel is recognized on the next sample without asking the judge again.
    channels: HashMap<String, String>,
    /// Verdict key (see [`Self::verdict_key`]) -> when it was last judged, and the
    /// verdict. A window is judged as soon as it has no verdict for the current task,
    /// and again once its verdict is due ([`Self::needs_judging`]).
    last_verdicts: HashMap<String, (DateTime<Utc>, Verdict)>,
    /// Verdict key -> since when a window of it has been open without a break.
    open_since: HashMap<String, DateTime<Utc>>,
    /// Since when the front has shown only windows without a verdict (one after another), or
    /// ones found off task; `None` while it shows a judged one.
    front_unjudged_since: Option<DateTime<Utc>>,
    last_sample: Option<DateTime<Utc>>,
    /// When the judge was last asked.
    pub last_check: Option<DateTime<Utc>>,
    /// After a failed call (no key, no network, budget spent): no call before this,
    /// so a failure is not retried at every sample.
    retry_at: Option<DateTime<Utc>>,
    random_state: u64,
    pub last_error: Option<String>,
    /// The block made last (cleared when the task changes).
    pub last_block: Option<NewBlock>,
    /// [`states::version`] when the verdicts were made: a state added, ended or expired makes
    /// every window be judged again under it. `None` until the first check.
    states_version: Option<u64>,
    /// Blocked tabs (block keys) to judge once more before they are closed again, because the
    /// temporary states changed since they were blocked: a state may now allow them (the
    /// same purpose on another site). Filled by [`Self::follow_states`].
    rejudge_blocked_tabs: HashSet<String>,
}

impl MonitorState {
    /// Start over for a new task (or a stopped session). Strikes start from zero. Blocks are
    /// not touched here: a new task lifts them ([`Self::switch_block_scope`]), a stopped
    /// session keeps them.
    pub fn reset(&mut self, task: &str) {
        *self = Self {
            states_version: self.states_version,
            task: task.to_string(),
            history: std::mem::take(&mut self.history),
            verdicts: std::mem::take(&mut self.verdicts),
            channels: std::mem::take(&mut self.channels),
            // A window open for long is judged for the new task at once.
            open_since: std::mem::take(&mut self.open_since),
            last_sample: self.last_sample,
            block_scope: std::mem::take(&mut self.block_scope),
            other_scopes: std::mem::take(&mut self.other_scopes),
            blocked_processes: std::mem::take(&mut self.blocked_processes),
            blocked_tabs: std::mem::take(&mut self.blocked_tabs),
            ..Default::default()
        };
    }

    /// Forget every verdict and strike when the temporary states in force changed (`version`):
    /// the windows are judged again under the new states. `true` when they changed.
    pub fn follow_states(&mut self, version: u64) -> bool {
        if self.states_version == Some(version) {
            return false;
        }
        let first = self.states_version.is_none();
        self.states_version = Some(version);
        self.last_verdicts.clear();
        self.strikes.clear();
        // Not at the first check (an agent that just started has nothing new to apply).
        if !first {
            self.rejudge_blocked_tabs = self.blocked_tabs.keys().cloned().collect();
        }
        true
    }

    /// Is the window's tab blocked but to be judged once more ([`Self::rejudge_blocked_tabs`])?
    pub fn rejudging(&self, config: &AiFocusConfig, foreground: &Foreground) -> bool {
        self.blocked_tab_key(config, foreground)
            .is_some_and(|key| self.rejudge_blocked_tabs.contains(&key))
    }

    /// Lift the blocks made for the task before (they are not kept for it) and take up those
    /// another device made for `scope`, the task as the check reads it now.
    pub fn switch_block_scope(&mut self, scope: &str) {
        if self.block_scope == scope {
            return;
        }
        let lifted = self.blocked_processes.len() + self.blocked_tabs.len();
        if lifted > 0 {
            info!("the task changed: {lifted} blocks made for the task before are lifted");
        }
        let coming = self.other_scopes.remove(scope).unwrap_or_default();
        self.blocked_processes = coming.processes;
        self.blocked_tabs = coming.tabs;
        self.block_scope = scope.to_string();
    }

    pub fn record(&mut self, now: DateTime<Utc>, foreground: &Foreground) {
        let title = truncate(&foreground.title, MAX_TITLE_CHARS);
        if let Some(last) = self.history.back_mut() {
            if last.process_name == foreground.process_name && last.title == title {
                last.last_seen = now;
                return;
            }
        }
        if self.history.len() >= HISTORY_CAPACITY {
            self.history.pop_front();
        }
        self.history.push_back(ActivityEntry {
            process_name: foreground.process_name.clone(),
            title,
            since: now,
            last_seen: now,
        });
    }

    pub fn history_text(&self) -> String {
        self.history
            .iter()
            .map(|entry| {
                let seconds = (entry.last_seen - entry.since).num_seconds().max(0);
                format!(
                    "[{}] {} — \"{}\" ({}m {}s)",
                    entry.since.with_timezone(&Local).format("%H:%M:%S"),
                    entry.process_name,
                    entry.title,
                    seconds / 60,
                    seconds % 60
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// May the judge be asked now? Not right after a failed call.
    pub fn call_allowed(&self, now: DateTime<Utc>) -> bool {
        self.retry_at.is_none_or(|at| now >= at)
    }

    /// Record the outcome of a call: a failure holds back the next one for the check
    /// interval.
    fn note_call(&mut self, now: DateTime<Utc>, config: &AiFocusConfig, ok: bool) {
        self.retry_at = (!ok)
            .then(|| now + ChronoDuration::seconds(clamp_interval(config.check_interval_secs)));
    }

    /// Apply the judgement of a window that is open but not in front. Tabs are blocked at
    /// the first off_task (the tab is closed when it comes to the front); apps collect
    /// strikes like a front app. Returns true when the window should be minimized (a
    /// blocked tab still shown in a visible background window).
    pub fn apply_background(
        &mut self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        window: &OpenWindow,
        verdict: &OtherVerdict,
    ) -> bool {
        let foreground = window.as_foreground();
        let is_browser = config.is_browser(&foreground.process_name);
        let target = self.target_key(config, &foreground);
        self.remember_verdict(now, config, &foreground, verdict.verdict);
        let mut minimize = false;
        let mut action = String::new();
        if verdict.verdict == Verdict::OffTask {
            let id = self.new_block_id(now);
            let entry = BlockedEntry {
                id,
                reason: verdict.reason.clone(),
                title: foreground.title.clone(),
            };
            if is_browser {
                self.note_block(now, &target, &foreground, true, &entry);
                self.blocked_tabs.insert(target, entry);
                minimize = !window.minimized;
                action = if minimize {
                    "blocked, window minimized".into()
                } else {
                    "blocked".into()
                };
            } else {
                let needed = config.strikes_to_block.max(1);
                let strikes = self.strikes.entry(target.clone()).or_insert(0);
                *strikes += 1;
                if *strikes >= needed {
                    self.strikes.remove(&target);
                    self.note_block(now, &target, &foreground, false, &entry);
                    self.blocked_processes.insert(target, entry);
                    action = "blocked".into();
                } else {
                    action = format!("strike {strikes}/{needed}");
                }
            }
        } else if verdict.verdict.passes() && !is_browser {
            self.strikes.remove(&target);
        }
        if self.verdicts.len() >= VERDICT_LOG_CAPACITY {
            self.verdicts.pop_front();
        }
        self.verdicts.push_back(VerdictLogEntry {
            at: now,
            process_name: foreground.process_name.clone(),
            title: truncate(
                &format!("(background) {}", foreground.title),
                MAX_TITLE_CHARS,
            ),
            verdict: verdict.verdict,
            reason: verdict.reason.clone(),
            action,
        });
        minimize
    }

    /// xorshift64; seeded from the clock on first use. Not for security, only
    /// so check times are not guessable.
    fn next_random(&mut self) -> u64 {
        if self.random_state == 0 {
            self.random_state = Utc::now().timestamp_nanos_opt().unwrap_or(1) as u64 | 1;
        }
        let mut random = self.random_state;
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        self.random_state = random;
        random
    }

    /// What a block of this window would be keyed by, and so what "the same
    /// window" means for early checks: the process for an app, the site for a
    /// browser tab, and on YouTube the channel (or, unknown, the page).
    pub fn target_key(&self, config: &AiFocusConfig, foreground: &Foreground) -> String {
        if !config.is_browser(&foreground.process_name) {
            return normalize_process_name(&foreground.process_name);
        }
        if !youtube::is_youtube(&foreground.title) {
            // A search is blocked by its terms, not the whole site (see `search.rs`).
            if let Some(query) = search::query_of(&foreground.title) {
                return search::key(&foreground.process_name, &query);
            }
            return browser_pages::tab_key(&foreground.process_name, &foreground.title);
        }
        match self.channels.get(&youtube::page_name(&foreground.title)) {
            Some(channel) => youtube::channel_key(&foreground.process_name, channel),
            None => youtube::page_key(&foreground.process_name, &foreground.title),
        }
    }

    /// What an on_task verdict vouches for: the app for an app (its titles
    /// change with every file), the page for a browser tab (one good page
    /// says nothing about the rest of the site), and on YouTube the channel
    /// or page (see [`Self::target_key`]).
    pub fn verdict_key(&self, config: &AiFocusConfig, foreground: &Foreground) -> String {
        if config.is_browser(&foreground.process_name) && !youtube::is_youtube(&foreground.title) {
            format!(
                "{}|{}",
                normalize_process_name(&foreground.process_name),
                strip_browser_noise(&foreground.title).to_lowercase()
            )
        } else {
            self.target_key(config, foreground)
        }
    }

    /// Does this window need a verdict? Yes when it has none for the current task (a new
    /// app, a new page), and when its last verdict is due again: an on_task verdict after
    /// `recheck_minutes`; unsure, or off_task on an app still collecting strikes, after
    /// `check_interval_secs`. (Blocked tabs and apps are not judged: they are closed.)
    pub fn needs_judging(
        &self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        foreground: &Foreground,
    ) -> bool {
        match self
            .last_verdicts
            .get(&self.verdict_key(config, foreground))
        {
            None => true,
            Some((at, verdict)) => now - *at >= recheck_after(config, *verdict),
        }
    }

    /// Note which windows are open now, for [`Self::open_long_enough`].
    fn note_open_windows(
        &mut self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        front: &Foreground,
        front_is_exempt: bool,
        open: &[OpenWindow],
    ) {
        if self
            .last_sample
            .is_none_or(|last| now - last > SAMPLES_TOO_FAR_APART)
        {
            self.open_since.clear();
            self.front_unjudged_since = None;
        }
        self.last_sample = Some(now);
        let front_key = self.verdict_key(config, front);
        let open_since = open
            .iter()
            .map(|window| self.verdict_key(config, &window.as_foreground()))
            .chain([front_key.clone()])
            .map(|key| {
                let since = self.open_since.get(&key).copied().unwrap_or(now);
                (key, since)
            })
            .collect();
        self.open_since = open_since;
        let judged = self.last_verdicts.get(&front_key);
        if front_is_exempt || judged.is_some_and(|(_, verdict)| *verdict != Verdict::OffTask) {
            self.front_unjudged_since = None;
        } else {
            self.front_unjudged_since.get_or_insert(now);
        }
    }

    /// May this window be judged now? One judged before may; a new one only after it stayed
    /// open for `seconds_before_first_check` (the owner: a pop-up that passes by must not be
    /// judged), or, in front, after [`HOPPING_WAITS`] times that among new windows only.
    fn open_long_enough(
        &self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        window: &Foreground,
        in_front: bool,
    ) -> bool {
        let key = self.verdict_key(config, window);
        if self.last_verdicts.contains_key(&key) {
            return true;
        }
        let wait = ChronoDuration::seconds(
            config
                .seconds_before_first_check
                .min(MAX_SECONDS_BEFORE_FIRST_CHECK) as i64,
        );
        let open_for = self
            .open_since
            .get(&key)
            .map_or(ChronoDuration::zero(), |since| now - *since);
        let hopping = in_front
            && self
                .front_unjudged_since
                .is_some_and(|since| now - since >= wait * HOPPING_WAITS);
        open_for >= wait || hopping
    }

    fn remember_verdict(
        &mut self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        foreground: &Foreground,
        verdict: Verdict,
    ) {
        let key = self.verdict_key(config, foreground);
        // Kept past their due time, so a recheck knows the verdict it checks again.
        self.last_verdicts
            .retain(|_, (at, _)| now - *at < VERDICTS_KEPT_FOR);
        self.last_verdicts.insert(key, (now, verdict));
    }

    /// A fresh block id (unique enough: time plus a random suffix).
    fn new_block_id(&mut self, now: DateTime<Utc>) -> String {
        format!(
            "b{}-{:04}",
            now.timestamp_millis(),
            self.next_random() % 10_000
        )
    }

    /// Drop the blocks an administrator lifted; true if any were dropped.
    pub fn apply_admin_unblocks(&mut self, config: &AiFocusConfig) -> bool {
        if config.unblocked.is_empty() {
            return false;
        }
        let before = self.blocked_processes.len() + self.blocked_tabs.len();
        let lifted = |key: &String, block: &mut BlockedEntry| {
            let keep = !config.unblocked.contains(&block.id);
            if !keep {
                info!("block on {key} lifted by an administrator");
            }
            keep
        };
        self.blocked_processes.retain(lifted);
        self.blocked_tabs.retain(lifted);
        let mut lifted_elsewhere = false;
        for set in self.other_scopes.values_mut() {
            let count = set.processes.len() + set.tabs.len();
            set.processes
                .retain(|_, block| !config.unblocked.contains(&block.id));
            set.tabs
                .retain(|_, block| !config.unblocked.contains(&block.id));
            lifted_elsewhere |= count != set.processes.len() + set.tabs.len();
        }
        self.other_scopes
            .retain(|_, set| !set.processes.is_empty() || !set.tabs.is_empty());
        lifted_elsewhere || before != self.blocked_processes.len() + self.blocked_tabs.len()
    }

    /// Remember which channel a YouTube page belongs to.
    /// Remember a block just made, for the Focus app's prompt.
    fn note_block(
        &mut self,
        now: DateTime<Utc>,
        key: &str,
        foreground: &Foreground,
        is_tab: bool,
        entry: &BlockedEntry,
    ) {
        self.last_block = Some(NewBlock {
            id: entry.id.clone(),
            at: now,
            key: key.to_string(),
            process_name: foreground.process_name.clone(),
            title: foreground.title.clone(),
            is_tab,
            reason: entry.reason.clone(),
            window: foreground.window,
        });
    }

    fn learn_channel(&mut self, foreground: &Foreground, channel: &str) {
        if !youtube::is_youtube(&foreground.title) {
            return;
        }
        let Some(channel) = youtube::normalize_channel(channel) else {
            return;
        };
        if self.channels.len() >= CHANNEL_CACHE_CAPACITY {
            self.channels.clear();
        }
        self.channels
            .insert(youtube::page_name(&foreground.title), channel);
    }

    /// Is this browser tab blocked?
    pub fn tab_blocked(&self, config: &AiFocusConfig, foreground: &Foreground) -> bool {
        self.blocked_tab_key(config, foreground).is_some()
    }

    /// The key of the block the window's tab falls under, if any.
    fn blocked_tab_key(&self, config: &AiFocusConfig, foreground: &Foreground) -> Option<String> {
        if config.is_browser(&foreground.process_name) && !youtube::is_youtube(&foreground.title) {
            if let Some(query) = search::query_of(&foreground.title) {
                let prefix = search::key_prefix(&foreground.process_name);
                return self
                    .blocked_tabs
                    .keys()
                    .find(|key| {
                        key.strip_prefix(&prefix)
                            .is_some_and(|pattern| search::blocks(pattern, &query))
                    })
                    .cloned();
            }
        }
        let key = self.target_key(config, foreground);
        self.blocked_tabs.contains_key(&key).then_some(key)
    }

    /// Blocked process names with their reasons.
    pub fn process_blocks(&self) -> Vec<(String, String)> {
        self.blocked_processes
            .iter()
            .map(|(name, block)| (name.clone(), block.reason.clone()))
            .collect()
    }

    pub fn apply_judgement(
        &mut self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        foreground: &Foreground,
        judgement: Judgement,
    ) -> Action {
        let is_browser = config.is_browser(&foreground.process_name);
        if is_browser {
            self.learn_channel(foreground, &judgement.channel);
        }
        let target = self.target_key(config, foreground);
        self.remember_verdict(now, config, foreground, judgement.verdict);
        if judgement.verdict != Verdict::OffTask {
            self.front_unjudged_since = None;
        }

        let mut action = Action::None;
        let mut action_label = String::new();
        let blocked_key = is_browser
            .then(|| self.blocked_tab_key(config, foreground))
            .flatten();
        let rejudged = blocked_key
            .as_ref()
            .is_some_and(|key| self.rejudge_blocked_tabs.remove(key));
        if let (Some(key), true) = (&blocked_key, rejudged && judgement.verdict.passes()) {
            // Judged once more after the temporary states changed, and a state now allows it
            // (the same purpose on another site): the block is lifted.
            self.blocked_tabs.remove(key);
            action_label = "block lifted (temporary state)".into();
        } else if blocked_key.is_some() {
            // Only now known to be a blocked channel (its first screenshot), or judged once
            // more and still off task.
            action = Action::CloseTab;
            action_label = "tab closed (already blocked)".into();
        } else if is_browser {
            // A tab is blocked at the first off-task verdict: a wrong one costs
            // a closed tab (and an access request), while waiting for more
            // verdicts leaves the user a whole check interval of distraction.
            if judgement.verdict == Verdict::OffTask {
                let id = self.new_block_id(now);
                let entry = BlockedEntry {
                    id,
                    reason: judgement.reason.clone(),
                    title: foreground.title.clone(),
                };
                // A search: the judge's pattern for the topic (or the query itself).
                let target = match search::query_of(&foreground.title)
                    .filter(|_| !youtube::is_youtube(&foreground.title))
                {
                    Some(query) => search::key(
                        &foreground.process_name,
                        &search::pattern_for(&query, &judgement.search_pattern),
                    ),
                    None => target,
                };
                self.note_block(now, &target, foreground, true, &entry);
                self.blocked_tabs.insert(target, entry);
                action = Action::CloseTab;
                action_label = "tab closed".into();
            }
        } else {
            // Closing an app can lose unsaved work, so an app needs
            // `strikes_to_block` off-task verdicts in a row.
            let key = target.clone();
            match judgement.verdict {
                Verdict::OnTask | Verdict::NotRelated => {
                    self.strikes.remove(&key);
                }
                Verdict::Unsure => {}
                Verdict::OffTask => {
                    let needed = config.strikes_to_block.max(1);
                    let strikes = self.strikes.entry(key.clone()).or_insert(0);
                    *strikes += 1;
                    if *strikes >= needed {
                        self.strikes.remove(&key);
                        let id = self.new_block_id(now);
                        let entry = BlockedEntry {
                            id,
                            reason: judgement.reason.clone(),
                            title: foreground.title.clone(),
                        };
                        self.note_block(now, &target, foreground, false, &entry);
                        self.blocked_processes.insert(target.clone(), entry);
                        action = Action::BlockProcess(target);
                        action_label = "blocked".into();
                    } else {
                        action_label = format!("strike {strikes}/{needed}");
                    }
                }
            }
        }
        if self.verdicts.len() >= VERDICT_LOG_CAPACITY {
            self.verdicts.pop_front();
        }
        self.verdicts.push_back(VerdictLogEntry {
            at: now,
            process_name: foreground.process_name.clone(),
            title: truncate(&foreground.title, MAX_TITLE_CHARS),
            verdict: judgement.verdict,
            reason: judgement.reason,
            action: action_label,
        });
        action
    }

    /// Lift every block and strike an approved access request covers.
    pub fn unblock_matching(&mut self, target: &GrantTarget) {
        let covered = |key: &str, entry: &BlockedEntry| {
            target.matches_block_key(key) || target.matches_block_key(&format!("x|{}", entry.title))
        };
        self.blocked_processes
            .retain(|key, block| !covered(key, block));
        self.blocked_tabs.retain(|key, block| !covered(key, block));
        self.strikes.retain(|key, _| !target.matches_block_key(key));
    }
}

/// How long a verdict stands before the window is judged again.
fn recheck_after(config: &AiFocusConfig, verdict: Verdict) -> ChronoDuration {
    if verdict.passes() && config.recheck_minutes > 0 {
        ChronoDuration::minutes(clamp_recheck_minutes(config.recheck_minutes))
    } else {
        ChronoDuration::seconds(clamp_interval(config.check_interval_secs))
    }
}

/// Admin-entered values are used in date arithmetic; keep them sane so an
/// absurd number cannot overflow (and panic) the monitor thread.
fn clamp_recheck_minutes(minutes: u64) -> i64 {
    minutes.min(24 * 60) as i64
}

fn clamp_interval(seconds: u64) -> i64 {
    seconds.clamp(10, 24 * 3600) as i64
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).chain(['…']).collect()
    }
}

/// Shortest accepted purpose, so "ok" or "pls" never reaches the AI.
const MIN_PURPOSE_CHARS: usize = 4;

/// Responsibility: Report why an access request was refused before or during the AI review.
#[derive(Debug, Error)]
pub enum AccessError {
    #[error("먼저 데일리 웰빙(AI 검사)을 시작하세요")]
    NoSession,
    #[error("앱이나 사이트의 이름을 적으세요")]
    EmptyTarget,
    #[error("브라우저 전체는 비공개로 할 수 없습니다. 웹사이트를 골라 탭 제목에 들어 있는 말을 적으세요")]
    WholeBrowser,
    #[error("탭 제목에 들어 있는 말을 두 글자 이상 적으세요")]
    KeywordTooShort,
    #[error("무엇에 쓸지 적으세요({MIN_PURPOSE_CHARS}글자 이상)")]
    PurposeTooShort,
    #[error("설정에서 취소할 때까지 가는 허용을 막아 두었습니다")]
    PermanentNotAllowed,
    #[error("다른 요청을 아직 처리하고 있습니다")]
    Busy,
    #[error("AI: {0}")]
    Ai(#[from] JudgeError),
    #[error("저장하지 못했습니다: {0}")]
    Io(#[from] std::io::Error),
}

pub type JudgeProvider =
    Arc<dyn Fn(&AiFocusConfig) -> Result<Arc<dyn Judge>, JudgeError> + Send + Sync>;

/// Claude judge for the current config. The judge (and its HTTP connection)
/// is reused until the key or the model changes.
pub fn claude_judge_provider() -> JudgeProvider {
    // One judge per (key, model): the main model and the recheck model alternate.
    let cache: Mutex<HashMap<(String, String, String), Arc<dyn Judge>>> =
        Mutex::new(HashMap::new());
    Arc::new(move |config: &AiFocusConfig| {
        let key = config.resolve_api_key().ok_or(JudgeError::NoApiKey)?;
        let id = (key, config.model.clone(), config.check_effort().to_string());
        let mut cache = cache.lock();
        if let Some(judge) = cache.get(&id) {
            return Ok(Arc::clone(judge));
        }
        // A changed key or model leaves old entries behind; there are never many.
        if cache.len() >= 4 {
            cache.clear();
        }
        let judge: Arc<dyn Judge> =
            Arc::new(ClaudeJudge::new(id.0.clone(), id.1.clone(), id.2.clone()));
        cache.insert(id, Arc::clone(&judge));
        Ok(judge)
    })
}

/// Responsibility: Drive the check loop and access requests by combining MonitorState with the
/// desktop, the judge, the reviewer and the access-request log.
///
/// Background worker: samples the foreground window, asks the judge on schedule,
/// and keeps the block lists the [`crate::AiWindowCheck`] reports to the enforcer.
pub struct FocusMonitor {
    store: AiFocusStore,
    desktop: Box<dyn Desktop>,
    judge: JudgeProvider,
    state: Mutex<MonitorState>,
    /// The access requests and the AI's decisions (`grants.json`); see `grants.rs`.
    access_log: JsonStore<GrantState>,
    /// The windows Haiku passed on to a larger model (in memory unless
    /// [`Self::with_passed_up`]).
    passed_up: JsonStore<PassedUp>,
    reviewer: ReviewerProvider,
    /// Held for a whole access request, so two clicks cannot race.
    access_busy: Mutex<()>,
    /// Where blocks are saved (in memory unless [`Self::with_block_store`]).
    blocks: JsonStore<SavedBlocks>,
    /// Token usage of this process's Claude calls (see `usage.rs`); with a daily
    /// budget, focus checks stop once it is spent.
    usage: Option<Arc<UsageRecorder>>,
    /// Every app is locked (a broken AI connection while the settings are protected): browser
    /// tabs other than Claude and Anthropic pages are closed. See `machine::lockdown`.
    lockdown: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    running: AtomicBool,
}

impl FocusMonitor {
    /// The access-request log starts in memory; use [`Self::with_access_log`] to keep it in a
    /// file.
    pub fn new(store: AiFocusStore, desktop: Box<dyn Desktop>, judge: JudgeProvider) -> Self {
        Self {
            store,
            desktop,
            judge,
            state: Mutex::new(MonitorState::default()),
            access_log: JsonStore::in_memory(GrantState::default()),
            passed_up: JsonStore::in_memory(PassedUp::default()),
            reviewer: claude_reviewer_provider(),
            access_busy: Mutex::new(()),
            blocks: JsonStore::in_memory(SavedBlocks::default()),
            usage: None,
            lockdown: None,
            running: AtomicBool::new(false),
        }
    }

    /// Keep blocks in `store` and resume the ones saved there.
    pub fn with_block_store(mut self, store: JsonStore<SavedBlocks>) -> Self {
        let saved = store.get();
        {
            let state = self.state.get_mut();
            state.blocked_processes = saved.processes;
            state.blocked_tabs = saved.tabs;
            state.block_scope = saved.scope;
            // An older file kept every to-do's blocks: they are not kept any more.
            state.other_scopes = if saved.by_task_text {
                saved.other_scopes
            } else {
                HashMap::new()
            };
            let now = Utc::now();
            let mut missing: Vec<&mut BlockedEntry> = state
                .blocked_processes
                .values_mut()
                .chain(state.blocked_tabs.values_mut())
                .chain(
                    state
                        .other_scopes
                        .values_mut()
                        .flat_map(|set| set.processes.values_mut().chain(set.tabs.values_mut())),
                )
                .filter(|block| block.id.is_empty())
                .collect();
            let ids: Vec<String> = (0..missing.len())
                .map(|index| format!("b{}-{index:04}", now.timestamp_millis()))
                .collect();
            for (block, id) in missing.iter_mut().zip(ids) {
                block.id = id;
            }
        }
        self.blocks = store;
        self
    }

    /// Seconds since the user last used the keyboard or mouse (`None`: unknown).
    /// The window in front now (for the lock that covers the screen, `machine::lockdown`).
    pub fn foreground_window(&self) -> Option<Foreground> {
        self.desktop.foreground()
    }

    /// Lift every block (the settings protection was turned off: without it a block means
    /// nothing) and save that.
    pub fn lift_all_blocks(&self) {
        {
            let mut state = self.state.lock();
            state.blocked_processes.clear();
            state.blocked_tabs.clear();
            state.other_scopes.clear();
        }
        self.save_blocks();
    }

    /// Save the blocks if they changed since the last save. Blocks another process wrote to
    /// the file meanwhile (another device's, through sync) are taken in first.
    fn save_blocks(&self) {
        let mut current = {
            let state = self.state.lock();
            SavedBlocks {
                processes: state.blocked_processes.clone(),
                tabs: state.blocked_tabs.clone(),
                scope: state.block_scope.clone(),
                other_scopes: state.other_scopes.clone(),
                by_task_text: true,
            }
        };
        if self.blocks.changed_on_disk() {
            let last_saved = self.blocks.get();
            match self.blocks.reload() {
                Ok(()) => {
                    let on_disk = self.blocks.get();
                    current = merge_saved_blocks(&last_saved, &current, &on_disk);
                    let mut state = self.state.lock();
                    state.blocked_processes = current.processes.clone();
                    state.blocked_tabs = current.tabs.clone();
                    state.other_scopes = current.other_scopes.clone();
                }
                Err(error) => warn!("could not read the changed blocks file: {error}"),
            }
        }
        if current != self.blocks.get() {
            if let Err(error) = self.blocks.update(|saved| *saved = current) {
                warn!("could not save blocks: {error}");
            }
        }
    }

    pub fn with_access_log(mut self, access_log: JsonStore<GrantState>) -> Self {
        self.access_log = access_log;
        self
    }

    /// Keep the windows passed on to a larger model in `store`.
    pub fn with_passed_up(mut self, store: JsonStore<PassedUp>) -> Self {
        self.passed_up = store;
        self
    }

    /// The windows passed on to a larger model that the user has not settled yet.
    pub fn passed_up(&self, now: DateTime<Utc>) -> Vec<PassedWindow> {
        self.passed_up.get().open(now)
    }

    /// The user wrote a rule for the windows `ids`, or needs none.
    pub fn settle_passed_up(&self, ids: &[String]) -> std::io::Result<()> {
        self.passed_up.update(|passed| {
            for window in &mut passed.windows {
                window.settled |= ids.contains(&window.id);
            }
        })
    }

    /// Note the windows of one check that a larger model was asked about: `asked` holds for
    /// each (`None`: the front window, else its id in `others`) how often per larger model.
    fn note_passed_up(
        &self,
        config: &AiFocusConfig,
        foreground: &Foreground,
        others: &[OtherWindow],
        asked: &HashMap<Option<usize>, [u32; 2]>,
        judgement: &Judgement,
    ) {
        if asked.is_empty() {
            return;
        }
        let now = Utc::now();
        let task = config
            .task
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        let saved = self.passed_up.update(|passed| {
            for (window, [to_sonnet, to_opus]) in asked {
                let seen = match window {
                    None => Some((
                        foreground.process_name.clone(),
                        foreground.title.clone(),
                        judgement.verdict,
                        judgement.reason.clone(),
                    )),
                    Some(id) => others
                        .iter()
                        .find(|other| other.id == *id)
                        .zip(judgement.others.iter().find(|other| other.id == *id))
                        .map(|(other, verdict)| {
                            (
                                other.process_name.clone(),
                                other.title.clone(),
                                verdict.verdict,
                                verdict.reason.clone(),
                            )
                        }),
                };
                let Some((process_name, title, verdict, reason)) = seen else {
                    continue;
                };
                passed.note(PassedWindow {
                    id: format!("e{}", now.timestamp_millis()),
                    process_name,
                    title: truncate(&title, MAX_TITLE_CHARS),
                    task: truncate(task, MAX_TITLE_CHARS),
                    to_sonnet: *to_sonnet,
                    to_opus: *to_opus,
                    last_at: now,
                    verdict,
                    reason,
                    settled: false,
                });
            }
        });
        if let Err(error) = saved {
            warn!("could not note the windows passed to a larger model: {error}");
        }
    }

    /// Count token usage in `usage` and honour the daily budget. The same recorder
    /// is usually also `usage::install`ed, so that every Claude call reaches it.
    pub fn with_usage(mut self, usage: Arc<UsageRecorder>) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Close browser tabs other than Claude and Anthropic pages while `locked` says so.
    pub fn with_lockdown(mut self, locked: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.lockdown = Some(locked);
        self
    }

    pub fn usage(&self) -> Option<&Arc<UsageRecorder>> {
        self.usage.as_ref()
    }

    pub fn with_reviewer(mut self, reviewer: ReviewerProvider) -> Self {
        self.reviewer = reviewer;
        self
    }

    pub fn access_log(&self) -> &JsonStore<GrantState> {
        &self.access_log
    }

    pub fn store(&self) -> &AiFocusStore {
        &self.store
    }

    pub fn state(&self) -> parking_lot::MutexGuard<'_, MonitorState> {
        self.state.lock()
    }

    pub fn start_background(self: &Arc<Self>) -> JoinHandle<()> {
        let this = Arc::clone(self);
        this.running.store(true, Ordering::SeqCst);
        thread::spawn(move || {
            info!("ai focus monitor started");
            while this.running.load(Ordering::SeqCst) {
                // One bad sample must not end observation for the whole session.
                let step = std::panic::AssertUnwindSafe(|| {
                    this.step(Utc::now());
                    this.save_blocks();
                });
                if std::panic::catch_unwind(step).is_err() {
                    warn!("focus check panicked; continuing");
                }
                thread::sleep(SAMPLE_INTERVAL);
            }
            info!("ai focus monitor stopped");
        })
    }

    /// One sample; asks the judge too when a check is due.
    pub fn step(&self, now: DateTime<Utc>) {
        let config = self.store.get();
        // During a lockdown, every website but Claude's: closed whether or not daily wellbeing
        // is on, without the AI. (The always-blocked websites were removed in rc.140, the
        // owner: "항상 막을 프로그램/웹사이트 기능은 삭제하자".)
        if self.close_lockdown_pages(now, &config) {
            return;
        }
        // Cheat time: no window checks, and the AI's blocked tabs stay open.
        if config.cheat_active {
            return;
        }
        let mut scope_switched = false;
        {
            let mut state = self.state.lock();
            // Before the session check: blocks apply without a session too.
            state.apply_admin_unblocks(&config);
            let task = if config.session_active {
                config.task.trim()
            } else {
                ""
            };
            // A new task, or other steps of the to-do, lifts the blocks made before; without
            // a session the last ones stay.
            if !task.is_empty() && state.block_scope != task {
                state.switch_block_scope(task);
                scope_switched = true;
            }
            if state.task != task {
                state.reset(task);
            }
            if task.is_empty() {
                return;
            }
        }
        if scope_switched {
            self.save_blocks();
        }

        let states_version = self.tidy_states(now, &config);

        let Some(mut foreground) = self.desktop.foreground() else {
            return;
        };
        // Apps and websites the user was allowed to keep private during this to-do: not
        // judged, and nothing of them reaches the AI (`privacy.rs`).
        let private = self.privacy_in_force(&config, now);
        let is_private = |process_name: &str, title: &str| {
            private
                .iter()
                .any(|pass| pass.covers(&config, process_name, title))
        };
        let front_is_private = is_private(&foreground.process_name, &foreground.title);
        if front_is_private {
            foreground.title = HIDDEN_TITLE.to_string();
        }
        let exempt = front_is_private || self.exempt(&config, &foreground);
        let mut open = self.desktop.open_windows();
        open.retain(|window| !is_private(&window.process_name, &window.title));

        let (due, judge_front, others) = {
            let mut state = self.state.lock();
            // A block another device made for this to-do does not hold either.
            for pass in &private {
                state.unblock_matching(&pass.target);
            }
            state.record(now, &foreground);
            if !exempt
                && config.is_browser(&foreground.process_name)
                && state.tab_blocked(&config, &foreground)
                && !state.rejudging(&config, &foreground)
            {
                drop(state);
                if self.close_tab_if_unchanged(&foreground) {
                    info!("closed blocked tab \"{}\"", foreground.title);
                }
                return;
            }
            let hide: Vec<isize> = open
                .iter()
                .filter(|open_window| {
                    open_window.window != foreground.window && !open_window.minimized
                })
                .filter(|open_window| config.is_browser(&open_window.process_name))
                .filter(|open_window| state.tab_blocked(&config, &open_window.as_foreground()))
                .map(|open_window| open_window.window)
                .collect();
            state.note_open_windows(now, &config, &foreground, exempt, &open);
            let others = self.others_to_judge(now, &config, &state, &foreground, &open);
            let judge_front = !exempt
                && state.needs_judging(now, &config, &foreground)
                && state.open_long_enough(now, &config, &foreground, true);
            let due = (judge_front || !others.is_empty()) && state.call_allowed(now);
            drop(state);
            // A blocked tab shown in a background window (say, a video on a second
            // monitor) is hidden; it is closed once it comes to the front.
            for window in hide {
                self.desktop.minimize(window);
            }
            (due, judge_front, others)
        };
        if !due {
            return;
        }

        self.state.lock().last_check = Some(now);
        let listed: Vec<OtherWindow> = others
            .iter()
            .enumerate()
            .map(|(id, other)| OtherWindow {
                id,
                is_browser: config.is_browser(&other.process_name),
                process_name: other.process_name.clone(),
                title: truncate(&other.title, MAX_TITLE_CHARS),
            })
            .collect();
        let mut result = self.run_judge(&config, &foreground, &listed, judge_front, &private);
        // The judge call can take a while; a verdict made under states that changed meanwhile
        // (elsewhere: the judges' own changes are not made yet) is judged again under the new
        // ones.
        if result.is_ok() && states::version(Utc::now()) != states_version {
            info!(
                "judging {} again: the temporary states changed during the check",
                foreground.process_name
            );
            self.state.lock().note_call(now, &config, true);
            return;
        }
        // Only the deciding answer's state changes are made: a cheaper model's end of a state
        // does not stand when a larger model found the window on task (the owner: "이거 삭제를
        // 왜 Haiku만 보는 거지?").
        if let Ok(judgement) = &mut result {
            let changes = std::mem::take(&mut judgement.state_changes);
            if !changes.is_empty() {
                let cap = states::max_minutes();
                states::update(|book| book.apply(&changes, AiCall::WindowCheck, cap, now));
            }
        }
        let mut state = self.state.lock();
        state.note_call(now, &config, result.is_ok());
        match result {
            Ok(mut judgement) => {
                state.last_error = None;
                let mut minimize = Vec::new();
                for verdict in std::mem::take(&mut judgement.others) {
                    if let Some(window) = others.get(verdict.id) {
                        if state.apply_background(now, &config, window, &verdict) {
                            minimize.push(window.window);
                        }
                    }
                }
                if !judge_front {
                    drop(state);
                    for window in minimize {
                        self.desktop.minimize(window);
                    }
                    return;
                }
                info!(
                    "{} \"{}\": {:?} ({})",
                    foreground.process_name, foreground.title, judgement.verdict, judgement.reason
                );
                let action = state.apply_judgement(now, &config, &foreground, judgement);
                drop(state);
                for window in minimize {
                    self.desktop.minimize(window);
                }
                if action == Action::CloseTab && !self.close_tab_if_unchanged(&foreground) {
                    warn!(
                        "did not close tab of {}: window or tab changed",
                        foreground.process_name
                    );
                }
            }
            Err(error) => {
                warn!("focus check failed: {error}");
                state.last_error = Some(error.to_string());
            }
        }
    }

    /// During a lockdown, close the front tab when it is not a Claude page, and hide other
    /// browser windows that show one (they are closed once they come to the front). Returns
    /// whether a tab was closed.
    fn close_lockdown_pages(&self, now: DateTime<Utc>, config: &AiFocusConfig) -> bool {
        let locked = self.lockdown.as_ref().is_some_and(|locked| locked());
        if !locked {
            return false;
        }
        let blocked_reason = |process_name: &str, title: &str| -> Option<String> {
            if !config.is_browser(process_name) {
                return None;
            }
            (!browser_pages::lockdown_allows_page(title))
                .then(|| "AI 연결이 끊겨 Claude와 Anthropic 사이트만 열 수 있습니다".to_string())
        };
        let foreground = self.desktop.foreground();
        let shows_blocked =
            |process_name: &str, title: &str| blocked_reason(process_name, title).is_some();
        for open_window in self.desktop.open_windows() {
            let in_front = foreground
                .as_ref()
                .is_some_and(|front| front.window == open_window.window);
            if !in_front
                && !open_window.minimized
                && shows_blocked(&open_window.process_name, &open_window.title)
            {
                self.desktop.minimize(open_window.window);
            }
        }
        let Some(foreground) = foreground else {
            return false;
        };
        let Some(reason) = blocked_reason(&foreground.process_name, &foreground.title) else {
            return false;
        };
        let closed = self.desktop.close_active_tab(&foreground);
        info!(
            "{reason}: {} tab \"{}\"",
            if closed { "closed" } else { "could not close" },
            foreground.title
        );
        if closed {
            let mut state = self.state.lock();
            if state.verdicts.len() >= VERDICT_LOG_CAPACITY {
                state.verdicts.pop_front();
            }
            state.verdicts.push_back(VerdictLogEntry {
                at: now,
                process_name: foreground.process_name.clone(),
                title: truncate(&foreground.title, MAX_TITLE_CHARS),
                verdict: Verdict::OffTask,
                reason,
                action: "tab closed".to_string(),
            });
        }
        closed
    }

    /// Never judged: this program, Windows essentials, the admin's always-allow list.
    fn exempt(&self, config: &AiFocusConfig, window: &Foreground) -> bool {
        window.pid == std::process::id()
            || is_never_terminate(&window.process_name)
            || app_identity::is_own_program(&normalize_process_name(&window.process_name))
            || config.is_always_allowed(&window.process_name)
    }

    /// Open windows other than `foreground` that need a verdict: not exempt, not
    /// already blocked, without a verdict that still stands; one per verdict key
    /// (the same app's other windows, the same page in two windows), at most
    /// [`MAX_OTHER_WINDOWS`].
    fn others_to_judge(
        &self,
        now: DateTime<Utc>,
        config: &AiFocusConfig,
        state: &MonitorState,
        foreground: &Foreground,
        open: &[OpenWindow],
    ) -> Vec<OpenWindow> {
        let front_key = state.verdict_key(config, foreground);
        let mut seen = std::collections::HashSet::from([front_key]);
        open.iter()
            .filter(|window| window.window != foreground.window)
            .filter(|window| {
                let window_as_foreground = window.as_foreground();
                let blocked = if config.is_browser(&window.process_name) {
                    state.tab_blocked(config, &window_as_foreground)
                } else {
                    state
                        .blocked_processes
                        .contains_key(&normalize_process_name(&window.process_name))
                };
                !self.exempt(config, &window_as_foreground)
                    && !blocked
                    && state.needs_judging(now, config, &window_as_foreground)
                    && state.open_long_enough(now, config, &window_as_foreground, false)
                    && seen.insert(state.verdict_key(config, &window_as_foreground))
            })
            .take(MAX_OTHER_WINDOWS)
            .cloned()
            .collect()
    }

    /// Ctrl+W hits whatever tab is active *now*. The judge call can take seconds,
    /// so only close when the same window still shows the same title; otherwise
    /// the user switched tabs and we would close the wrong one. The block stays
    /// recorded, so the tab is closed the next time it comes to the front.
    fn close_tab_if_unchanged(&self, judged: &Foreground) -> bool {
        let still_same = self.desktop.foreground().is_some_and(|current| {
            current.window == judged.window && current.title == judged.title
        });
        still_same && self.desktop.close_active_tab(judged)
    }

    /// The user asks for an app or site. The AI decides; an approved request
    /// is stored and lifts matching blocks right away. Observation continues
    /// (the judge then weighs use against `purpose`).
    pub fn request_access(
        &self,
        now: DateTime<Utc>,
        target: GrantTarget,
        duration: GrantDuration,
        purpose: &str,
    ) -> Result<GrantLogEntry, AccessError> {
        let _busy = self.access_busy.try_lock().ok_or(AccessError::Busy)?;
        let config = self.store.get();
        if !config.session_active || config.task.trim().is_empty() {
            return Err(AccessError::NoSession);
        }
        let target = target.normalized();
        if target.is_empty() {
            return Err(AccessError::EmptyTarget);
        }
        let purpose = purpose.trim();
        if purpose.chars().count() < MIN_PURPOSE_CHARS {
            return Err(AccessError::PurposeTooShort);
        }
        let recent = self.recent_requests(false);
        let history = self.state.lock().history_text();
        let reviewer = (self.reviewer)(&config)?;
        let decision = reviewer.review(&AccessRequest {
            task: &config.task,
            target: &target,
            duration,
            purpose,
            history: &history,
            recent: &recent,
            max_minutes: config.max_grant_minutes.clamp(1, states::max_minutes()),
        })?;

        let length = granted_length(duration, &decision, &config);
        // The purpose becomes a temporary state for the minutes granted: every window check
        // reads it, so the purpose is allowed on any app or site (the owner: "허용을 State로
        // 대체").
        // Asked again for the same app or site and purpose while its state holds: that state
        // is changed (longer, the new wording) instead of a second one (the owner: "State 수정
        // 기능을 넣어").
        let in_force: Vec<states::TemporaryState> = states::active(now);
        let earlier = recent.iter().find_map(|earlier_entry| {
            let same = earlier_entry.target == target && earlier_entry.purpose.trim() == purpose;
            in_force
                .iter()
                .find(|state| same && state.id == earlier_entry.state_id)
                .cloned()
        });
        let state = length.and_then(|minutes| {
            let new = purpose_state(&target, purpose, &decision, minutes);
            match &earlier {
                Some(existing) => {
                    let left = (existing.until - now).num_minutes().max(0);
                    let change = states::ChangeState {
                        id: existing.id.clone(),
                        minutes: minutes.max(u32::try_from(left).unwrap_or(minutes)),
                        description: new.description,
                        prompts: new.prompts,
                        reason: "같은 목적의 접근 요청이 다시 승인되었습니다.".to_string(),
                    };
                    // Never shorter than what was left.
                    let cap = change.minutes.max(1);
                    states::update(|book| {
                        book.change(&change, None, cap, now);
                    })
                    .map(|()| existing.clone())
                }
                None => states::update(|book| book.add(&new, AiCall::AccessReview, minutes, now))
                    .flatten(),
            }
        });
        let entry = GrantLogEntry {
            at: now,
            target: target.clone(),
            purpose: purpose.to_string(),
            event: GrantEvent::Requested {
                duration,
                approved: length.is_some(),
                granted_minutes: length,
            },
            message: decision.reply.clone(),
            state_id: state
                .as_ref()
                .map(|made| made.id.clone())
                .unwrap_or_default(),
            privacy: false,
        };
        self.access_log
            .update(|access_log| access_log.push_log(entry.clone()))?;
        if length.is_some() {
            info!("access granted: {} ({purpose})", target.label());
            let mut monitor_state = self.state.lock();
            monitor_state.unblock_matching(&target);
            monitor_state.follow_states(states::version(now));
        }
        Ok(entry)
    }

    /// Earlier requests of one kind (for access, or for privacy), newest first.
    fn recent_requests(&self, privacy: bool) -> Vec<GrantLogEntry> {
        let log = self.access_log.get().log;
        log.into_iter()
            .rev()
            .filter(|entry| entry.privacy == privacy)
            .collect()
    }

    /// The apps and websites that are not looked at now (`privacy.rs`).
    pub fn privacy_in_force(&self, config: &AiFocusConfig, now: DateTime<Utc>) -> Vec<PrivacyPass> {
        let mut passes = self.access_log.get().privacy;
        passes.retain(|pass| pass.is_in_force(config, now));
        passes
    }

    /// The user asks that an app or website is not looked at during the current to-do. The AI
    /// decides from its name and the reason; `rules` are the owner's rules for these requests.
    /// An approval also lifts its blocks and takes its titles out of the activity record.
    pub fn request_privacy(
        &self,
        now: DateTime<Utc>,
        target: GrantTarget,
        purpose: &str,
        rules: &str,
    ) -> Result<GrantLogEntry, AccessError> {
        let _busy = self.access_busy.try_lock().ok_or(AccessError::Busy)?;
        let config = self.store.get();
        if !config.session_active || config.task.trim().is_empty() {
            return Err(AccessError::NoSession);
        }
        let target = target.normalized();
        match &target {
            _ if target.is_empty() => return Err(AccessError::EmptyTarget),
            GrantTarget::App { process } if config.is_browser(process) => {
                return Err(AccessError::WholeBrowser)
            }
            GrantTarget::Site { keyword } if keyword.chars().count() < 2 => {
                return Err(AccessError::KeywordTooShort)
            }
            _ => {}
        }
        let purpose = purpose.trim();
        if purpose.chars().count() < MIN_PURPOSE_CHARS {
            return Err(AccessError::PurposeTooShort);
        }
        let decision = (self.reviewer)(&config)?.review_privacy(&PrivacyRequest {
            task: &config.task,
            target: &target,
            purpose,
            rules,
            recent: &self.recent_requests(true),
        })?;
        let minutes = states::max_minutes().min(privacy::LONGEST_MINUTES);
        let entry = GrantLogEntry {
            at: now,
            target: target.clone(),
            purpose: purpose.to_string(),
            event: GrantEvent::Requested {
                duration: GrantDuration::AiDecides,
                approved: decision.approved,
                granted_minutes: decision.approved.then_some(minutes),
            },
            message: decision.reply,
            state_id: String::new(),
            privacy: true,
        };
        // The to-do it was asked for, even if another one started while the AI thought.
        let pass = decision.approved.then(|| PrivacyPass {
            id: format!("p{}", now.timestamp_millis()),
            target,
            purpose: purpose.to_string(),
            scope: privacy::task_scope(&config).to_string(),
            at: now,
            until: now + ChronoDuration::minutes(i64::from(minutes)),
        });
        self.access_log.update(|access_log| {
            access_log.push_log(entry.clone());
            if let Some(pass) = &pass {
                access_log.privacy.retain(|earlier| {
                    now < earlier.until
                        && (&earlier.scope, &earlier.target) != (&pass.scope, &pass.target)
                });
                access_log.privacy.push(pass.clone());
            }
        })?;
        if let Some(pass) = &pass {
            // What the user keeps private is not kept for the reflection either.
            self.passed_up.update(|passed| {
                passed
                    .windows
                    .retain(|window| !pass.covers(&config, &window.process_name, &window.title));
            })?;
            info!("not looked at during this to-do: {}", pass.target.label());
            let mut state = self.state.lock();
            state.unblock_matching(&pass.target);
            for seen in &mut state.history {
                if pass.covers(&config, &seen.process_name, &seen.title) {
                    seen.title = HIDDEN_TITLE.to_string();
                }
            }
        }
        Ok(entry)
    }

    /// The user lets an app or website be looked at again; `false` when it already was.
    pub fn end_privacy(&self, id: &str) -> std::io::Result<bool> {
        let mut ended = false;
        self.access_log.update(|access_log| {
            let before = access_log.privacy.len();
            access_log.privacy.retain(|pass| pass.id != id);
            ended = access_log.privacy.len() < before;
        })?;
        Ok(ended)
    }

    /// Keep the temporary states in step: read them again when another device changed them,
    /// move the expired ones to the log, end those ended in the Settings tab, and forget the
    /// verdicts when the set in force changed. Returns the version in force.
    fn tidy_states(&self, now: DateTime<Utc>, config: &AiFocusConfig) -> u64 {
        states::reload_if_changed();
        let in_book = states::installed().map(|book| book.get());
        if let Some(book) = in_book {
            let expired = book.states.iter().any(|state| !state.is_active(now));
            let ended = book
                .active(now)
                .any(|state| config.ended_states.contains(&state.id));
            if expired || ended {
                states::update(|book| {
                    for id in &config.ended_states {
                        book.end(id, None, "", now);
                    }
                    book.tidy(now);
                });
            }
        }
        let version = states::version(now);
        if self.state.lock().follow_states(version) {
            info!("the temporary states changed: windows are judged again");
        }
        version
    }

    /// Ask the judge about the front window (when `judge_front`) and `others`, the models of
    /// [`CHECK_TIERS`] in turn, cheapest first, with the same screenshot. Only the windows a
    /// model finds off task go to the next model, whose verdict counts for them (the owner:
    /// Haiku, then Sonnet, then Opus, "하위 단계에서 허락 안해주면 다음 단계에서 허락 확인";
    /// then "방해일 떄만 다음 단계로로 하자"). Every other verdict stands; an unsure window is
    /// judged again after the check interval. A failed call, other than a broken key or an
    /// unknown model, passes the question on too.
    fn run_judge(
        &self,
        config: &AiFocusConfig,
        foreground: &Foreground,
        others: &[OtherWindow],
        judge_front: bool,
        private: &[PrivacyPass],
    ) -> Result<Judgement, JudgeError> {
        if let Some((spent, limit)) = self
            .usage
            .as_ref()
            .and_then(|usage| usage.over_budget(config.daily_budget_usd))
        {
            return Err(JudgeError::BudgetReached { spent, limit });
        }
        // Asked again after the screenshot: a private window may have come up meanwhile.
        let private_on_screen = || {
            let mut on_screen = self.desktop.visible_processes();
            on_screen.push(foreground.process_name.clone());
            on_screen.extend(self.desktop.foreground().map(|front| front.process_name));
            on_screen.iter().any(|name| {
                config.is_private(name) || private.iter().any(|pass| pass.may_show_in(config, name))
            })
        };
        let screenshot = (config.send_screenshot && !private_on_screen())
            .then(|| self.desktop.screenshot(foreground))
            .flatten()
            .filter(|_| !private_on_screen())
            .and_then(encode_jpeg);
        let history = self.state.lock().history_text();
        let search_query = search::query_of(&foreground.title).filter(|_| {
            config.is_browser(&foreground.process_name) && !youtube::is_youtube(&foreground.title)
        });
        let mut request = JudgeRequest {
            task: &config.task,
            history: &history,
            process_name: &foreground.process_name,
            title: &foreground.title,
            youtube: config.is_browser(&foreground.process_name)
                && youtube::is_youtube(&foreground.title),
            search_query: search_query.as_deref(),
            screenshot: screenshot.as_deref(),
            others,
            escalated: false,
        };
        let mut decided: Option<Judgement> = None;
        let mut last_error = None;
        // Which windows each larger model was asked about, because the ones before found them
        // off task.
        let mut asked: HashMap<Option<usize>, [u32; 2]> = HashMap::new();
        for (tier, model) in CHECK_TIERS.iter().enumerate() {
            let tier_config = AiFocusConfig {
                model: model.to_string(),
                ..config.clone()
            };
            request.escalated = tier > 0;
            let judgement = match (self.judge)(&tier_config).and_then(|judge| judge.judge(&request))
            {
                Ok(judgement) => judgement,
                // A broken key or an unknown model is the user's to fix: it shows (and locks,
                // once protected) like any broken connection.
                Err(error) if crate::connection::problem_of(&error).is_some() => return Err(error),
                Err(error) => {
                    warn!("window check by {model} failed ({error}); the next model checks");
                    last_error = Some(error);
                    continue;
                }
            };
            let merged = match decided.take() {
                Some(earlier) => {
                    let mut count = |window: Option<usize>| {
                        asked.entry(window).or_default()[tier.clamp(1, 2) - 1] += 1;
                    };
                    if judge_front && goes_up(earlier.verdict) {
                        count(None);
                    }
                    earlier
                        .others
                        .iter()
                        .filter(|other| goes_up(other.verdict))
                        .for_each(|other| count(Some(other.id)));
                    settle(earlier, judgement)
                }
                None => judgement,
            };
            // A listed window the answer left out is not settled either.
            let settled = (!judge_front || !goes_up(merged.verdict))
                && others.iter().all(|listed| {
                    merged
                        .others
                        .iter()
                        .any(|other| other.id == listed.id && !goes_up(other.verdict))
                });
            if !settled && tier + 1 < CHECK_TIERS.len() {
                info!(
                    "{model} did not find {} on task ({:?}); the next model checks",
                    foreground.process_name, merged.verdict
                );
            }
            decided = Some(merged);
            if settled {
                break;
            }
        }
        match (decided, last_error) {
            (Some(judgement), _) => {
                self.note_passed_up(config, foreground, others, &asked, &judgement);
                Ok(judgement)
            }
            (None, Some(error)) => Err(error),
            (None, None) => Err(JudgeError::BadResponse("no model answered".into())),
        }
    }
}

/// A verdict the next model of [`CHECK_TIERS`] is asked about: only "off task" (the owner:
/// "방해일 떄만 다음 단계로로 하자"). On task, not related and unsure stand.
fn goes_up(verdict: Verdict) -> bool {
    verdict == Verdict::OffTask
}

/// The models a window check asks in turn, cheapest first ([`FocusMonitor::run_judge`]).
///
/// From rc.94 to rc.97 Haiku alone checked, with the steps left in the task (the owner:
/// "단계를 넣고 Haiku로만 돌려보자"); it made too many mistakes, so the three are back (the
/// owner: "Haiku만으로 판단하게 했더니 오류가 너무 많다. 롤백하자"). The steps stay.
pub const CHECK_TIERS: [&str; 3] = ["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"];

/// `earlier`'s verdicts where it found a window on task, `later`'s for the rest.
fn settle(mut earlier: Judgement, later: Judgement) -> Judgement {
    let mut others = later.others;
    for earlier_other in std::mem::take(&mut earlier.others) {
        match others.iter_mut().find(|other| other.id == earlier_other.id) {
            Some(other) if !goes_up(earlier_other.verdict) => *other = earlier_other,
            Some(_) => {}
            None => others.push(earlier_other),
        }
    }
    let front = if !goes_up(earlier.verdict) {
        earlier
    } else {
        Judgement {
            others: Vec::new(),
            ..later
        }
    };
    Judgement { others, ..front }
}

/// Downscale to at most [`SCREENSHOT_MAX_WIDTH`] wide and encode as JPEG.
fn encode_jpeg(screenshot: Screenshot) -> Option<Vec<u8>> {
    use image::codecs::jpeg::JpegEncoder;
    use image::{imageops::FilterType, DynamicImage, RgbaImage};

    // Takes the pixels by value: a 4K capture is ~33 MB, not worth copying.
    let rgba = RgbaImage::from_raw(screenshot.width, screenshot.height, screenshot.rgba)?;
    let mut dynamic_image = DynamicImage::ImageRgba8(rgba);
    if dynamic_image.width() > SCREENSHOT_MAX_WIDTH {
        let height = dynamic_image.height() * SCREENSHOT_MAX_WIDTH / dynamic_image.width();
        dynamic_image = dynamic_image.resize(SCREENSHOT_MAX_WIDTH, height, FilterType::Triangle);
    }
    let mut jpeg_bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg_bytes, 70)
        .encode_image(&dynamic_image.to_rgb8())
        .ok()?;
    Some(jpeg_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Responsibility: Test double for Desktop: a settable foreground window, a gray
    /// screenshot, counted tab closes.
    struct FakeDesktop {
        foreground: Arc<Mutex<Option<Foreground>>>,
        tabs_closed: Arc<AtomicUsize>,
        visible: Arc<Mutex<Vec<String>>>,
        open: Arc<Mutex<Vec<OpenWindow>>>,
        minimized: Arc<Mutex<Vec<isize>>>,
    }

    impl Desktop for FakeDesktop {
        fn foreground(&self) -> Option<Foreground> {
            self.foreground.lock().clone()
        }
        fn screenshot(&self, _foreground: &Foreground) -> Option<Screenshot> {
            Some(Screenshot {
                width: 2560,
                height: 1440,
                rgba: vec![128; 2560 * 1440 * 4],
            })
        }
        fn visible_processes(&self) -> Vec<String> {
            self.visible.lock().clone()
        }
        fn close_active_tab(&self, _foreground: &Foreground) -> bool {
            self.tabs_closed.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn open_windows(&self) -> Vec<OpenWindow> {
            self.open.lock().clone()
        }
        fn minimize(&self, window: isize) -> bool {
            self.minimized.lock().push(window);
            true
        }
    }

    /// Responsibility: Test double for Judge: return a settable verdict and record what it was
    /// asked.
    type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

    struct FixedJudge {
        verdict: Arc<Mutex<Verdict>>,
        /// Channel the judge "reads" from the screenshot.
        channel: Arc<Mutex<String>>,
        /// The search pattern the judge proposes for an off-task search.
        search_pattern: Arc<Mutex<String>>,
        /// Verdict for every listed other window, and the last list it saw.
        others_verdict: Arc<Mutex<Verdict>>,
        saw_others: Arc<Mutex<Vec<OtherWindow>>>,
        /// Runs once inside the next judge call (simulates something happening meanwhile).
        during_call: Hook,
        saw_states: Arc<Mutex<Vec<String>>>,
        /// Foreground of the fake desktop, and what to switch it to mid-call.
        foreground: Arc<Mutex<Option<Foreground>>>,
        switch_to: Arc<Mutex<Option<Foreground>>>,
        /// Checks asked (the first model of each; the larger models it passes a window on to
        /// answer the same and are not counted).
        calls: Arc<AtomicUsize>,
        saw_screenshot: Arc<AtomicBool>,
    }

    impl Judge for FixedJudge {
        fn judge(&self, request: &JudgeRequest) -> Result<Judgement, JudgeError> {
            if request.escalated {
                return Ok(self.answer(request));
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(hook) = self.during_call.lock().take() {
                hook();
            }
            if let Some(next) = self.switch_to.lock().take() {
                *self.foreground.lock() = Some(next);
            }
            self.saw_screenshot
                .store(request.screenshot.is_some(), Ordering::SeqCst);
            // The states reach the real judge through `structured_for`; this records what it
            // would get.
            *self.saw_states.lock() = ai_client::states::active(Utc::now())
                .into_iter()
                .map(|state| state.description)
                .collect();
            *self.saw_others.lock() = request.others.to_vec();
            Ok(self.answer(request))
        }
    }

    impl FixedJudge {
        /// The fixed verdicts, for `request`'s windows.
        fn answer(&self, request: &JudgeRequest) -> Judgement {
            let other_verdict = *self.others_verdict.lock();
            Judgement {
                verdict: *self.verdict.lock(),
                reason: "test".into(),
                channel: self.channel.lock().clone(),
                search_pattern: self.search_pattern.lock().clone(),
                others: request
                    .others
                    .iter()
                    .map(|other_window| OtherVerdict {
                        id: other_window.id,
                        verdict: other_verdict,
                        reason: "bg".into(),
                    })
                    .collect(),
                state_changes: Default::default(),
            }
        }
    }

    /// Responsibility: Bundle a monitor under test with handles to its fakes.
    struct Harness {
        monitor: FocusMonitor,
        calls: Arc<AtomicUsize>,
        tabs_closed: Arc<AtomicUsize>,
        saw_screenshot: Arc<AtomicBool>,
        switch_to: Arc<Mutex<Option<Foreground>>>,
        verdict: Arc<Mutex<Verdict>>,
        channel: Arc<Mutex<String>>,
        search_pattern: Arc<Mutex<String>>,
        others_verdict: Arc<Mutex<Verdict>>,
        saw_others: Arc<Mutex<Vec<OtherWindow>>>,
        open: Arc<Mutex<Vec<OpenWindow>>>,
        minimized: Arc<Mutex<Vec<isize>>>,
        saw_states: Arc<Mutex<Vec<String>>>,
        current: Arc<Mutex<Option<Foreground>>>,
        during_call: Hook,
        visible: Arc<Mutex<Vec<String>>>,
    }

    fn foreground(process: &str, title: &str) -> Foreground {
        Foreground {
            window: 1,
            pid: 4242,
            process_name: process.into(),
            title: title.into(),
        }
    }

    fn harness(verdict: Verdict, current: Foreground, config: AiFocusConfig) -> Harness {
        let calls = Arc::new(AtomicUsize::new(0));
        let tabs_closed = Arc::new(AtomicUsize::new(0));
        let saw_screenshot = Arc::new(AtomicBool::new(false));
        let current = Arc::new(Mutex::new(Some(current)));
        let switch_to = Arc::new(Mutex::new(None));
        let verdict = Arc::new(Mutex::new(verdict));
        let channel = Arc::new(Mutex::new(String::new()));
        let search_pattern = Arc::new(Mutex::new(String::new()));
        let others_verdict = Arc::new(Mutex::new(Verdict::OnTask));
        let saw_others = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(Mutex::new(Vec::new()));
        let minimized = Arc::new(Mutex::new(Vec::new()));
        let saw_states = Arc::new(Mutex::new(Vec::new()));
        // Each test keeps its own temporary states.
        ai_client::states::install_for_this_thread(JsonStore::in_memory(
            ai_client::states::StateBook::default(),
        ));
        let during_call: Hook = Arc::new(Mutex::new(None));
        let visible = Arc::new(Mutex::new(Vec::new()));
        let judge: Arc<dyn Judge> = Arc::new(FixedJudge {
            during_call: Arc::clone(&during_call),
            verdict: Arc::clone(&verdict),
            channel: Arc::clone(&channel),
            search_pattern: Arc::clone(&search_pattern),
            others_verdict: Arc::clone(&others_verdict),
            saw_others: Arc::clone(&saw_others),
            saw_states: Arc::clone(&saw_states),
            foreground: Arc::clone(&current),
            switch_to: Arc::clone(&switch_to),
            calls: Arc::clone(&calls),
            saw_screenshot: Arc::clone(&saw_screenshot),
        });
        let monitor = FocusMonitor::new(
            AiFocusStore::in_memory(config),
            Box::new(FakeDesktop {
                foreground: Arc::clone(&current),
                tabs_closed: Arc::clone(&tabs_closed),
                visible: Arc::clone(&visible),
                open: Arc::clone(&open),
                minimized: Arc::clone(&minimized),
            }),
            Arc::new(move |_| Ok(Arc::clone(&judge))),
        );
        Harness {
            monitor,
            calls,
            tabs_closed,
            saw_screenshot,
            switch_to,
            verdict,
            channel,
            search_pattern,
            others_verdict,
            saw_others,
            open,
            minimized,
            saw_states,
            current,
            during_call,
            visible,
        }
    }

    fn session(task: &str) -> AiFocusConfig {
        AiFocusConfig {
            session_active: true,
            task: task.into(),
            // Judged at first sight; the wait has its own tests.
            seconds_before_first_check: 0,
            check_interval_secs: 60,
            strikes_to_block: 2,
            ..Default::default()
        }
    }

    #[test]
    fn a_window_that_passes_by_is_not_judged_until_it_stays_open() {
        let start_time = Utc::now();
        let page = |title: &str| foreground("chrome.exe", &format!("{title} - Google Chrome"));
        let mut config = session("write the report");
        config.seconds_before_first_check = 10;
        let fixture = harness(Verdict::OnTask, page("Report"), config);
        let step = |title: &str, second: i64| {
            *fixture.current.lock() = Some(page(title));
            fixture
                .monitor
                .step(start_time + ChronoDuration::seconds(second));
            fixture.calls.load(Ordering::SeqCst)
        };
        // Judged once it has been open for ten seconds.
        assert_eq!(step("Report", 0), 0);
        assert_eq!(step("Report", 9), 0);
        assert_eq!(step("Report", 12), 1);
        // A pop-up closed in time is never judged, and starts over when it comes back.
        assert_eq!(step("Site is down", 15), 1);
        assert_eq!(step("Site is down", 21), 1);
        assert_eq!(step("Report", 24), 1);
        assert_eq!(step("Site is down", 27), 1);
        assert_eq!(step("Site is down", 33), 1);
        assert_eq!(step("Report", 36), 1);
        // From one new page to the next: judged after three times the wait.
        for (index, title) in ["A", "B", "C", "D", "E"].iter().enumerate() {
            assert_eq!(step(title, 39 + 7 * index as i64), 1, "{title}");
        }
        assert_eq!(step("F", 74), 2);
        // A gap without samples starts the wait over.
        assert_eq!(step("Late", 77), 2);
        assert_eq!(step("Late", 200), 2);
        assert_eq!(step("Late", 211), 3);
    }

    #[test]
    fn a_window_open_for_long_is_judged_for_a_new_task_at_once() {
        let start_time = Utc::now();
        let mut config = session("write the report");
        config.seconds_before_first_check = 10;
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "Report - Google Chrome"),
            config.clone(),
        );
        for (second, task, calls) in [
            (0, "write the report", 0),
            (12, "write the report", 1),
            (15, "read a paper", 2),
        ] {
            config.task = task.into();
            fixture
                .monitor
                .store
                .update(|stored| *stored = config.clone())
                .unwrap();
            fixture
                .monitor
                .step(start_time + ChronoDuration::seconds(second));
            assert_eq!(fixture.calls.load(Ordering::SeqCst), calls, "{second}");
        }
    }

    #[test]
    fn a_background_window_waits_for_its_first_check_too() {
        let start_time = Utc::now();
        let mut config = session("write the report");
        config.seconds_before_first_check = 10;
        config.always_allow.insert("word.exe".into());
        let fixture = harness(Verdict::OnTask, foreground("word.exe", "Report"), config);
        *fixture.open.lock() = vec![open_window(2, "game.exe", "Game", false)];
        for (second, calls) in [(0, 0), (6, 0), (12, 1)] {
            fixture
                .monitor
                .step(start_time + ChronoDuration::seconds(second));
            assert_eq!(fixture.calls.load(Ordering::SeqCst), calls, "{second}");
        }
    }

    #[test]
    fn during_a_lockdown_only_claude_pages_stay_open_without_the_ai() {
        // Daily wellbeing is off (no session).
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "Funny cats - YouTube - Google Chrome"),
            AiFocusConfig::default(),
        );
        fixture.open.lock().push(OpenWindow {
            window: 7,
            pid: 99,
            process_name: "msedge.exe".into(),
            title: "Home / X - Microsoft Edge".into(),
            minimized: false,
        });
        // No lockdown: no website is closed without the AI (there is no list of always
        // blocked websites any more).
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 0);
        let monitor = fixture.monitor.with_lockdown(Arc::new(|| true));
        monitor.step(Utc::now());
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.calls.load(Ordering::SeqCst),
            0,
            "the AI is not asked"
        );
        assert_eq!(
            *fixture.minimized.lock(),
            [7],
            "a background window is hidden"
        );
        assert!(monitor
            .state()
            .verdicts
            .back()
            .is_some_and(|entry| entry.action == "tab closed"));
        // Claude's own pages stay open; a program that is not a browser is not a website.
        *fixture.current.lock() = Some(foreground("chrome.exe", "Claude - Google Chrome"));
        monitor.step(Utc::now());
        *fixture.current.lock() = Some(foreground("code.exe", "youtube.rs - Visual Studio Code"));
        monitor.step(Utc::now());
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn blocks_app_after_strikes() {
        let fixture = harness(
            Verdict::OffTask,
            foreground("steam.exe", "Steam"),
            session("write thesis"),
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert!(fixture.monitor.state().blocked_processes.is_empty());
        // Not due yet: sampled, but not judged again.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(61));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        let blocks = fixture.monitor.state().process_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, "steam.exe");
        // Blocks do not expire: a day later steam is still blocked.
        *fixture.current.lock() = Some(foreground("code.exe", "main.rs"));
        fixture.monitor.step(start_time + ChronoDuration::days(1));
        assert_eq!(fixture.monitor.state().process_blocks().len(), 1);
    }

    #[test]
    fn on_task_never_blocks_and_screenshot_is_sent() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("coding"),
        );
        let mut config = fixture.monitor.store().get();
        config.recheck_minutes = 0; // judge at every check
        fixture
            .monitor
            .store()
            .update(|stored_config| *stored_config = config)
            .unwrap();
        let start_time = Utc::now();
        for check_index in 0..5 {
            fixture
                .monitor
                .step(start_time + ChronoDuration::seconds(61 * check_index));
        }
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 5);
        assert!(fixture.saw_screenshot.load(Ordering::SeqCst));
        assert!(fixture.monitor.state().process_blocks().is_empty());
    }

    #[test]
    fn an_on_task_app_is_not_rechecked_for_recheck_minutes() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("coding"), // recheck_minutes = 15 (default)
        );
        let start_time = Utc::now();
        for check_index in 0..5 {
            fixture
                .monitor
                .step(start_time + ChronoDuration::seconds(61 * check_index));
        }
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        // Another file of the same app is vouched for too.
        *fixture.current.lock() = Some(foreground("code.exe", "lib.rs"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::minutes(10));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        fixture
            .monitor
            .step(start_time + ChronoDuration::minutes(16));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        // A new task forgets the verdict: judged at once.
        fixture
            .monitor
            .store()
            .update(|stored_config| stored_config.task = "write docs".into())
            .unwrap();
        fixture
            .monitor
            .step(start_time + ChronoDuration::minutes(17));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn an_on_task_page_does_not_vouch_for_the_rest_of_its_site() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "Rust 강의 - NAVER"),
            session("learn Rust"),
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(61));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        *fixture.current.lock() = Some(foreground("chrome.exe", "웹툰 - NAVER"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(66));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_search_is_blocked_by_its_terms_not_the_whole_search_site() {
        let mut config = session("write thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "funny cats - Google 검색 - Google Chrome"),
            config.clone(),
        );
        *fixture.search_pattern.lock() = "funny cats?|cat videos".into();
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        assert!(fixture
            .monitor
            .state()
            .blocked_tabs
            .contains_key("chrome.exe|search: funny cats?|cat videos"));
        // A search on the same topic: closed without asking the judge.
        *fixture.current.lock() = Some(foreground(
            "chrome.exe",
            "best cat videos - Google 검색 - Google Chrome",
        ));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(3));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        // A search for the work: Google stays open; the judge decides.
        *fixture.verdict.lock() = Verdict::OnTask;
        *fixture.current.lock() = Some(foreground(
            "chrome.exe",
            "thesis citation style - Google 검색 - Google Chrome",
        ));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(6));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn browser_tab_is_closed_and_stays_closed() {
        let mut config = session("write thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Funny cats - YouTube"),
            config,
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        assert!(fixture.monitor.state().blocked_processes.is_empty());
        // The Focus app is told, to ask the user what to do about it.
        let last_block = fixture.monitor.state().last_block.clone().unwrap();
        assert!(last_block.is_tab);
        assert_eq!(last_block.title, "Funny cats - YouTube");
        // Reopened: closed on the next sample without asking the judge.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn tab_is_not_closed_if_user_switched_tabs_meanwhile() {
        let mut config = session("write thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Funny cats - YouTube"),
            config,
        );
        // While the judge is "thinking", the user switches to another tab
        // in the same browser window.
        *fixture.switch_to.lock() = Some(foreground("chrome.exe", "Overleaf - thesis.tex"));
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 0);
        // The block is still recorded for the next time that tab is in front.
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);
    }

    #[test]
    fn idle_without_session_and_skips_exempt_apps() {
        let fixture = harness(
            Verdict::OffTask,
            foreground("steam.exe", "Steam"),
            AiFocusConfig::default(),
        );
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);

        let mut config = session("x");
        config.always_allow.insert("steam.exe".into());
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.monitor.state().history.len(), 1);
    }

    #[test]
    fn private_apps_are_not_screenshotted() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("KeePass.exe", "db"),
            session("x"),
        );
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        assert!(!fixture.saw_screenshot.load(Ordering::SeqCst));
    }

    #[test]
    fn changing_task_rechecks_at_once_and_lifts_blocks() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.monitor.state().blocked_processes.len(), 1);
        fixture
            .monitor
            .store()
            .update(|stored_config| stored_config.task = "play games".into())
            .unwrap();
        *fixture.verdict.lock() = Verdict::OnTask;
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(1));
        // Reset, the block made for the old task lifted, and judged again under the new one.
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.monitor.state().task, "play games");
        assert!(fixture.monitor.state().blocked_processes.is_empty());
    }

    #[test]
    fn new_steps_lift_the_blocks_and_nothing_is_kept_for_a_task_that_comes_back() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        config.task_scope = "thesis-todo".into();
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.monitor.state().blocked_processes.len(), 1);
        // The same to-do with a step that needs the app: the block goes, and the app is
        // judged against the new steps.
        fixture
            .monitor
            .store()
            .update(|stored_config| {
                stored_config.task = "thesis\n(남은 단계: Steam 게임 리뷰 자료 모으기)".into();
            })
            .unwrap();
        *fixture.verdict.lock() = Verdict::OnTask;
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(1));
        assert!(fixture.monitor.state().blocked_processes.is_empty());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        // Back to the old text: the old block does not come back.
        fixture
            .monitor
            .store()
            .update(|stored_config| stored_config.task = "thesis".into())
            .unwrap();
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(2));
        assert!(fixture.monitor.state().blocked_processes.is_empty());
        let saved = fixture.monitor.blocks.get();
        assert_eq!(saved.scope, "thesis");
        assert!(saved.processes.is_empty() && saved.other_scopes.is_empty());
        assert!(saved.by_task_text);
    }

    #[test]
    fn history_merges_consecutive_samples() {
        let mut state = MonitorState::default();
        let start_time = Utc::now();
        state.record(start_time, &foreground("code.exe", "a"));
        state.record(
            start_time + ChronoDuration::seconds(90),
            &foreground("code.exe", "a"),
        );
        state.record(
            start_time + ChronoDuration::seconds(95),
            &foreground("chrome.exe", "b"),
        );
        assert_eq!(state.history.len(), 2);
        assert!(state.history_text().contains("(1m 30s)"));
    }

    #[test]
    fn screenshot_is_downscaled_jpeg() {
        let screenshot = Screenshot {
            width: 2560,
            height: 1440,
            rgba: vec![200; 2560 * 1440 * 4],
        };
        let jpeg = encode_jpeg(screenshot).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.width(), 1280);
        assert_eq!(decoded.height(), 720);
    }

    // --- access grants ---------------------------------------------------------

    use crate::access_review::{AccessDecision, AccessReviewer};
    use crate::privacy::PrivacyDecision;

    /// Responsibility: Test double for AccessReviewer: approve or reject everything, counting
    /// calls.
    struct FixedReviewer {
        approve: bool,
        minutes: u32,
        calls: Arc<AtomicUsize>,
    }

    impl AccessReviewer for FixedReviewer {
        fn review_privacy(&self, _request: &PrivacyRequest) -> Result<PrivacyDecision, JudgeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(PrivacyDecision {
                approved: self.approve,
                reply: if self.approve { "ok" } else { "no" }.into(),
            })
        }

        fn review(&self, _request: &AccessRequest) -> Result<AccessDecision, JudgeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(AccessDecision {
                approved: self.approve,
                minutes: self.minutes,
                reply: if self.approve { "ok" } else { "no" }.into(),
                window_check_rule: String::new(),
                state_description: String::new(),
            })
        }
    }

    fn with_reviewer(fixture: Harness, approve: bool, minutes: u32) -> (Harness, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let reviewer: Arc<dyn AccessReviewer> = Arc::new(FixedReviewer {
            approve,
            minutes,
            calls: Arc::clone(&calls),
        });
        let Harness {
            monitor,
            calls: judge_calls,
            tabs_closed,
            saw_screenshot,
            switch_to,
            verdict,
            channel,
            search_pattern,
            others_verdict,
            saw_others,
            open,
            minimized,
            saw_states,
            current,
            during_call,
            visible,
        } = fixture;
        let monitor = monitor.with_reviewer(Arc::new(move |_| Ok(Arc::clone(&reviewer))));
        (
            Harness {
                monitor,
                calls: judge_calls,
                tabs_closed,
                saw_screenshot,
                switch_to,
                verdict,
                channel,
                search_pattern,
                others_verdict,
                saw_others,
                open,
                minimized,
                saw_states,
                current,
                during_call,
                visible,
            },
            calls,
        )
    }

    fn site(keyword: &str) -> GrantTarget {
        GrantTarget::Site {
            keyword: keyword.into(),
        }
    }

    fn minutes(minutes: u32) -> GrantDuration {
        GrantDuration::Minutes { minutes }
    }

    #[test]
    fn access_needs_a_session_and_a_real_purpose() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "x"),
            AiFocusConfig::default(),
        );
        let (fixture, calls) = with_reviewer(fixture, true, 0);
        let result =
            fixture
                .monitor
                .request_access(Utc::now(), site("youtube"), minutes(30), "강의 시청");
        assert!(matches!(result, Err(AccessError::NoSession)));

        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "x"),
            session("thesis"),
        );
        let (fixture, second_calls) = with_reviewer(fixture, true, 0);
        let result = fixture
            .monitor
            .request_access(Utc::now(), site("youtube"), minutes(30), "응");
        assert!(matches!(result, Err(AccessError::PurposeTooShort)));
        let result =
            fixture
                .monitor
                .request_access(Utc::now(), site(" "), minutes(30), "강의 시청");
        assert!(matches!(result, Err(AccessError::EmptyTarget)));
        assert_eq!(
            calls.load(Ordering::SeqCst) + second_calls.load(Ordering::SeqCst),
            0
        );
    }

    /// The owner: "앱별, 웹사이트별 privacy요청을 해서 할일과 연계된 프로그램혹은 사이트라고
    /// 판단되면 검사를 안하는 방식".
    #[test]
    fn a_private_website_is_not_looked_at_during_its_to_do() {
        let clinic = foreground("chrome.exe", "예약 - 마음상담소");
        let mut config = session("상담 예약하기");
        config.task_scope = "t1".into();
        let fixture = harness(Verdict::OffTask, clinic.clone(), config);
        let (fixture, reviews) = with_reviewer(fixture, true, 0);
        let start_time = Utc::now();
        let later = |seconds: i64| start_time + ChronoDuration::seconds(seconds);
        // Before the request: judged, seen and closed.
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        assert!(fixture.saw_screenshot.load(Ordering::SeqCst));
        assert!(fixture
            .monitor
            .state()
            .history_text()
            .contains("마음상담소"));

        let entry = fixture
            .monitor
            .request_privacy(later(1), site("마음상담소"), "진료 내용이 보임", "")
            .unwrap();
        assert!(entry.is_approved() && entry.privacy);
        assert_eq!(reviews.load(Ordering::SeqCst), 1);
        assert!(fixture.monitor.state().blocked_tabs.is_empty());

        // In front: no check, and its title is nowhere in what the next checks read.
        let checks = fixture.calls.load(Ordering::SeqCst);
        fixture.monitor.step(later(3));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), checks);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        assert!(!fixture
            .monitor
            .state()
            .history_text()
            .contains("마음상담소"));

        // Behind another program: that one is judged, the private page is not listed, and no
        // screenshot is sent while a browser window is on the screen.
        *fixture.current.lock() = Some(foreground("notepad.exe", "메모"));
        fixture.open.lock().push(OpenWindow {
            window: 7,
            pid: 99,
            process_name: clinic.process_name.clone(),
            title: clinic.title.clone(),
            minimized: false,
        });
        fixture.visible.lock().push("chrome.exe".into());
        fixture.monitor.step(later(6));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), checks + 1);
        assert!(fixture.saw_others.lock().is_empty());
        assert!(!fixture.saw_screenshot.load(Ordering::SeqCst));

        // Another to-do: it is judged again, and again while the first one is back.
        let set_scope = |scope: &str| {
            fixture
                .monitor
                .store()
                .update(|config| {
                    config.task_scope = scope.into();
                    config.task = format!("일 {scope}");
                })
                .unwrap()
        };
        set_scope("t2");
        fixture.monitor.step(later(9));
        assert_eq!(fixture.saw_others.lock().len(), 1);
        set_scope("t1");
        fixture.monitor.step(later(12));
        assert!(fixture.saw_others.lock().is_empty());

        // The user ends it: looked at again.
        let id = fixture.monitor.access_log().get().privacy[0].id.clone();
        assert!(fixture.monitor.end_privacy(&id).unwrap());
        assert!(!fixture.monitor.end_privacy(&id).unwrap());
        fixture.monitor.step(later(15));
        assert_eq!(fixture.saw_others.lock().len(), 1);
    }

    #[test]
    fn a_private_app_stays_unseen_and_a_rejected_one_does_not() {
        for approve in [true, false] {
            let fixture = harness(
                Verdict::OnTask,
                foreground("KakaoTalk.exe", "담당 선생님"),
                session("병원 연락"),
            );
            let (fixture, _) = with_reviewer(fixture, approve, 0);
            let app = GrantTarget::App {
                process: "KakaoTalk".into(),
            };
            fixture
                .monitor
                .request_privacy(Utc::now(), app, "환자 정보가 보임", "")
                .unwrap();
            fixture.monitor.step(Utc::now());
            assert_eq!(fixture.calls.load(Ordering::SeqCst), usize::from(!approve));
            let history = fixture.monitor.state().history_text();
            assert_eq!(history.contains("담당 선생님"), !approve);
        }
    }

    #[test]
    fn a_whole_browser_or_a_single_letter_cannot_be_private() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "x"),
            session("thesis"),
        );
        let (fixture, reviews) = with_reviewer(fixture, true, 0);
        let request = |target| {
            fixture
                .monitor
                .request_privacy(Utc::now(), target, "개인 정보가 보임", "")
        };
        let browser = GrantTarget::App {
            process: "chrome".into(),
        };
        assert!(matches!(request(browser), Err(AccessError::WholeBrowser)));
        assert!(matches!(
            request(site("a")),
            Err(AccessError::KeywordTooShort)
        ));
        assert!(matches!(request(site(" ")), Err(AccessError::EmptyTarget)));
        assert_eq!(reviews.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rejected_request_is_logged_and_lifts_nothing() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Cats - YouTube"),
            config,
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);

        let (fixture, _) = with_reviewer(fixture, false, 0);
        let entry = fixture
            .monitor
            .request_access(start_time, site("youtube"), minutes(30), "그냥 보고 싶어서")
            .unwrap();
        assert!(matches!(
            entry.event,
            GrantEvent::Requested {
                approved: false,
                ..
            }
        ));
        assert!(ai_client::states::active(start_time).is_empty());
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);
    }

    #[test]
    fn approved_request_lifts_the_block_and_is_judged_by_purpose() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Rust async - YouTube"),
            config,
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);

        let (fixture, _) = with_reviewer(fixture, true, 0);
        fixture
            .monitor
            .request_access(
                start_time,
                site("youtube"),
                minutes(30),
                "Rust async 강의 시청",
            )
            .unwrap();
        assert!(fixture.monitor.state().blocked_tabs.is_empty());

        // Still observed: the next check sees the purpose as a temporary state.
        *fixture.verdict.lock() = Verdict::OnTask;
        let closed_before = fixture.tabs_closed.load(Ordering::SeqCst);
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(61));
        assert_eq!(
            *fixture.saw_states.lock(),
            vec!["\"youtube\" 사이트 허용(목적: 'Rust async 강의 시청')".to_string()]
        );
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), closed_before);
        let log = fixture.monitor.access_log().get().log;
        assert!(log.back().is_some_and(|entry| !entry.state_id.is_empty()));
    }

    #[test]
    fn the_same_purpose_on_another_site_is_judged_with_the_state() {
        // The owner's question: "만약 용도가 똑같지만 다른 웹사이트에 접속하면 어떻게 되지?"
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "Rust async - YouTube"),
            session("thesis"),
        );
        let (fixture, _) = with_reviewer(fixture, true, 0);
        let start_time = Utc::now();
        fixture
            .monitor
            .request_access(
                start_time,
                site("youtube"),
                minutes(60),
                "Rust async 강의 시청",
            )
            .unwrap();
        *fixture.current.lock() = Some(foreground("chrome.exe", "Rust async - Inflearn"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(1));
        assert_eq!(fixture.saw_states.lock().len(), 1);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_approved_app_is_not_closed_as_another_programs_helper_while_its_state_holds() {
        use enforcer::BlockRule;
        // The owner: "허용받은 앱이 다른 차단된 앱과 같은 폴더에 있으면, 그 앱의 도우미로 꺼질 수
        // 있습니다. --> 이 문제는 고쳐줘".
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("thesis"),
        );
        let (fixture, _) = with_reviewer(fixture, true, 0);
        let monitor = Arc::new(fixture.monitor);
        let rule = crate::rule::AiWindowCheck::new(Arc::clone(&monitor));
        let excel = enforcer::ProcessSnapshot {
            pid: 7,
            name: "EXCEL.EXE".into(),
            exe: Some(r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE".into()),
        };
        assert!(!rule.keeps(&excel));
        let start_time = Utc::now();
        let entry = monitor
            .request_access(
                start_time,
                GrantTarget::App {
                    process: "excel".into(),
                },
                minutes(30),
                "보고서 표 정리",
            )
            .unwrap();
        assert!(rule.keeps(&excel));
        let other = enforcer::ProcessSnapshot {
            name: "POWERPNT.EXE".into(),
            ..excel.clone()
        };
        assert!(!rule.keeps(&other));
        ai_client::states::update(|book| book.end(&entry.state_id, None, "", Utc::now()));
        assert!(!rule.keeps(&excel));
    }

    #[test]
    fn asking_again_for_the_same_purpose_extends_its_state() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("thesis"),
        );
        let (fixture, _) = with_reviewer(fixture, true, 0);
        let start_time = Utc::now();
        let first = fixture
            .monitor
            .request_access(
                start_time,
                site("youtube"),
                minutes(20),
                "Rust async 강의 시청",
            )
            .unwrap();
        let later = start_time + ChronoDuration::minutes(15);
        let second = fixture
            .monitor
            .request_access(later, site("youtube"), minutes(30), "Rust async 강의 시청")
            .unwrap();
        let in_force = ai_client::states::active(later);
        assert_eq!(in_force.len(), 1, "one state, extended");
        assert_eq!(second.state_id, first.state_id);
        assert_eq!(in_force[0].until, later + ChronoDuration::minutes(30));
        // Another purpose for the same site is a state of its own.
        fixture
            .monitor
            .request_access(
                later,
                site("youtube"),
                minutes(10),
                "팀 워크숍 공지 영상 확인",
            )
            .unwrap();
        assert_eq!(ai_client::states::active(later).len(), 2);
    }

    #[test]
    fn a_tab_blocked_before_a_new_state_is_judged_once_more() {
        // The owner: "5 번은 너가 제안한대로" (judge blocked windows once again when the
        // temporary states change).
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Rust async - Inflearn"),
            config,
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        // Without a state change, a blocked tab is closed again without asking the AI.
        let calls_before = fixture.calls.load(Ordering::SeqCst);
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(3));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), calls_before);
        // YouTube is approved for the lecture: the Inflearn tab is judged once more, found on
        // task under the new state, and its block is lifted.
        let (fixture, _) = with_reviewer(fixture, true, 0);
        fixture
            .monitor
            .request_access(
                start_time + ChronoDuration::seconds(4),
                site("youtube"),
                minutes(30),
                "Rust async 강의 시청",
            )
            .unwrap();
        *fixture.verdict.lock() = Verdict::OnTask;
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(6));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), calls_before + 1);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        assert!(fixture.monitor.state().blocked_tabs.is_empty());
    }

    #[test]
    fn a_tab_still_off_task_after_a_state_change_is_closed_again() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Funny cats - Inflearn"),
            config,
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        let (fixture, _) = with_reviewer(fixture, true, 0);
        fixture
            .monitor
            .request_access(
                start_time,
                site("youtube"),
                minutes(30),
                "Rust async 강의 시청",
            )
            .unwrap();
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(3));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);
        // Judged once only: the next time it is closed without asking.
        let calls = fixture.calls.load(Ordering::SeqCst);
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(6));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), calls);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_change_of_states_has_every_window_judged_again() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("thesis"),
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        let calls_before = fixture.calls.load(Ordering::SeqCst);
        // An on-task verdict normally stands for `recheck_minutes`.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(61));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), calls_before);
        ai_client::states::update(|book| {
            book.add(
                &ai_client::states::NewState {
                    description: "오늘 오후는 이사 준비".into(),
                    minutes: 120,
                    prompts: vec![],
                    until_task_ends: false,
                },
                AiCall::TaskChangeReview,
                ai_client::states::DEFAULT_MAX_STATE_MINUTES,
                start_time,
            )
        });
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(122));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), calls_before + 1);
    }

    #[test]
    fn states_expire_and_the_settings_can_end_them() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("thesis"),
        );
        let (fixture, _) = with_reviewer(fixture, true, 0);
        let start_time = Utc::now();
        let app = GrantTarget::App {
            process: "Spotify".into(),
        };
        fixture
            .monitor
            .request_access(start_time, app.clone(), minutes(10), "집중용 음악 재생")
            .unwrap();
        assert_eq!(ai_client::states::active(start_time).len(), 1);
        fixture
            .monitor
            .step(start_time + ChronoDuration::minutes(11));
        let book = ai_client::states::installed().unwrap().get();
        assert!(book.states.is_empty());
        assert_eq!(
            book.log.last().map(|entry| entry.event.clone()),
            Some(ai_client::states::StateEvent::Expired)
        );

        // An old "until revoked" request is decided like one left to the AI.
        let later = start_time + ChronoDuration::minutes(12);
        let entry = fixture
            .monitor
            .request_access(later, app, GrantDuration::Permanent, "업무용 음악 재생")
            .unwrap();
        let state = ai_client::states::active(later).pop().unwrap();
        assert_eq!(entry.state_id, state.id);
        assert_eq!(state.until, later + ChronoDuration::minutes(120));
        fixture
            .monitor
            .store()
            .update(|stored_config| {
                stored_config.ended_states.insert(state.id.clone());
            })
            .unwrap();
        fixture.monitor.step(later + ChronoDuration::minutes(1));
        let book = ai_client::states::installed().unwrap().get();
        assert!(book.states.is_empty());
        assert!(matches!(
            book.log.last().map(|entry| entry.event.clone()),
            Some(ai_client::states::StateEvent::Ended { by: None, .. })
        ));
    }

    // --- review fixes ----------------------------------------------------------

    #[test]
    fn a_channel_is_blocked_at_the_first_off_task_verdict() {
        // `strikes_to_block` (2 here) applies to apps only.
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Video 1 - YouTube"),
            session("thesis"),
        );
        *fixture.channel.lock() = "Cat TV".into();
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        let blocked: Vec<String> = fixture
            .monitor
            .state()
            .blocked_tabs
            .keys()
            .cloned()
            .collect();
        assert_eq!(blocked, ["chrome.exe|youtube channel: cat tv"]);
        // Video 1 again: its channel is known, so it is closed without a check.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn youtube_blocks_one_channel_not_the_whole_site() {
        let mut config = session("learn Rust");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "Funny cats - YouTube"),
            config,
        );
        *fixture.channel.lock() = "Cat TV".into();
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);

        // Another channel stays open: judged at once, on task, and not again soon.
        *fixture.verdict.lock() = Verdict::OnTask;
        *fixture.channel.lock() = "Rust Lang".into();
        *fixture.current.lock() = Some(foreground("chrome.exe", "Async in depth - YouTube"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(20));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(30));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);

        // A new video of the blocked channel: unknown until judged (at once), then
        // closed even though this verdict alone would have let it stay.
        *fixture.channel.lock() = "cat  tv".into();
        *fixture.current.lock() = Some(foreground("chrome.exe", "More cats - YouTube"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(40));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 3);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 2);
        assert_eq!(
            fixture.monitor.state().verdicts.back().unwrap().action,
            "tab closed (already blocked)"
        );
    }

    #[test]
    fn youtube_pages_without_a_channel_are_blocked_alone() {
        let mut config = session("learn Rust");
        config.strikes_to_block = 1;
        let fixture = harness(
            Verdict::OffTask,
            foreground("chrome.exe", "YouTube - Google Chrome"),
            config,
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        let keys: Vec<String> = fixture
            .monitor
            .state()
            .blocked_tabs
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["chrome.exe|youtube page: youtube"]);
        // A video is not covered by the home page's block (it is judged itself).
        *fixture.verdict.lock() = Verdict::OnTask;
        *fixture.current.lock() = Some(foreground("chrome.exe", "Async in depth - YouTube"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn blocks_survive_a_stopped_session_and_go_on_with_the_same_task() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        *fixture.current.lock() = None;
        fixture
            .monitor
            .store()
            .update(|stored_config| stored_config.session_active = false)
            .unwrap();
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(1));
        assert_eq!(fixture.monitor.state().process_blocks().len(), 1);
        fixture
            .monitor
            .store()
            .update(|stored_config| stored_config.session_active = true)
            .unwrap();
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(2));
        assert_eq!(fixture.monitor.state().process_blocks().len(), 1);
        // Saved with its task (the background loop saves after every step), so an agent
        // restart (logging out and in) keeps it.
        fixture.monitor.save_blocks();
        let saved = fixture.monitor.blocks.get();
        assert_eq!((saved.scope.as_str(), saved.processes.len()), ("thesis", 1));
    }

    #[test]
    fn blocks_of_other_to_dos_from_an_older_file_are_dropped() {
        let mut old = SavedBlocks {
            scope: "thesis-todo".into(),
            ..Default::default()
        };
        old.other_scopes.insert(
            "rest-todo".into(),
            BlockSet {
                processes: HashMap::from([(
                    "steam.exe".to_string(),
                    BlockedEntry {
                        id: "b1".into(),
                        reason: "game".into(),
                        title: "Steam".into(),
                    },
                )]),
                tabs: HashMap::new(),
            },
        );
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("thesis"),
        );
        let monitor = fixture.monitor.with_block_store(JsonStore::in_memory(old));
        assert!(monitor.state().other_scopes.is_empty());
    }

    #[test]
    fn grant_lifts_a_long_title_block_and_its_tab_stays_open() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let long = format!("(3) {} - YouTube - Google Chrome", "x".repeat(150));
        let fixture = harness(Verdict::OffTask, foreground("chrome.exe", &long), config);
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        let (fixture, _) = with_reviewer(fixture, true, 0);
        fixture
            .monitor
            .request_access(start_time, site("youtube"), minutes(30), "강의 영상 시청")
            .unwrap();
        assert!(fixture.monitor.state().blocked_tabs.is_empty());
        *fixture.verdict.lock() = Verdict::OnTask;
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn verdict_is_discarded_when_access_is_granted_during_the_check() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let (fixture, _) = with_reviewer(fixture, true, 0);
        let monitor = Arc::new(fixture.monitor);
        let monitor_for_hook = Arc::clone(&monitor);
        let start_time = Utc::now();
        *fixture.during_call.lock() = Some(Box::new(move || {
            monitor_for_hook
                .request_access(
                    start_time,
                    GrantTarget::App {
                        process: "steam".into(),
                    },
                    minutes(30),
                    "팀 회의용 화면 공유",
                )
                .unwrap();
        }));
        monitor.step(start_time);
        assert!(monitor.state().blocked_processes.is_empty());
        assert_eq!(ai_client::states::active(start_time).len(), 1);
    }

    #[test]
    fn absurd_check_interval_does_not_panic() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        config.check_interval_secs = u64::MAX;
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.monitor.state().blocked_processes.len(), 1);
    }

    #[test]
    fn a_window_without_a_verdict_is_judged_at_once() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("thesis"),
        );
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        // The verdict stands: no call on the next samples.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(3));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        // A game shows up: judged at the first sample that sees it, no dwell.
        *fixture.current.lock() = Some(foreground("game.exe", "Game"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(6));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        // Back to the editor, whose verdict still stands: no call.
        *fixture.current.lock() = Some(foreground("code.exe", "main.rs"));
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(9));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    }

    /// Responsibility: Answer as the model the judge was made for says: one verdict per
    /// model name, and a log of (model, escalated) for every call.
    struct ModelJudges {
        verdicts: Mutex<HashMap<String, Verdict>>,
        calls: Mutex<Vec<(String, bool)>>,
        /// The temporary states each model's answer asks to change (none when missing).
        state_changes: Mutex<HashMap<String, ai_client::states::StateChanges>>,
    }

    struct ModelJudge {
        model: String,
        shared: Arc<ModelJudges>,
    }

    impl Judge for ModelJudge {
        fn judge(&self, request: &JudgeRequest) -> Result<Judgement, JudgeError> {
            self.shared
                .calls
                .lock()
                .push((self.model.clone(), request.escalated));
            Ok(Judgement {
                verdict: self.shared.verdicts.lock()[&self.model],
                reason: "test".into(),
                channel: String::new(),
                search_pattern: String::new(),
                others: Vec::new(),
                state_changes: self
                    .shared
                    .state_changes
                    .lock()
                    .get(&self.model)
                    .cloned()
                    .unwrap_or_default(),
            })
        }
    }

    #[test]
    fn only_the_deciding_models_state_changes_are_made() {
        // The owner: "이거 삭제를 왜 Haiku만 보는 거지?" A cheaper model's end of a state must
        // not stand when a larger model finds the window on task.
        ai_client::states::install_for_this_thread(JsonStore::in_memory(
            ai_client::states::StateBook::default(),
        ));
        let start_time = Utc::now();
        let allowance = ai_client::states::update(|book| {
            book.add(
                &ai_client::states::NewState {
                    description: "\"youtube\" 사이트 허용(목적: Rust 강의)".into(),
                    minutes: 60,
                    prompts: vec![],
                    until_task_ends: false,
                },
                AiCall::AccessReview,
                60,
                start_time,
            )
        })
        .flatten()
        .unwrap();
        let [haiku, sonnet, opus] = CHECK_TIERS.map(str::to_string);
        let end_allowance = ai_client::states::StateChanges {
            add: vec![],
            end: vec![ai_client::states::EndState {
                id: allowance.id.clone(),
                reason: "강의가 아닌 영상".into(),
            }],
            change: vec![],
        };
        let shared = Arc::new(ModelJudges {
            verdicts: Mutex::new(HashMap::from([
                (haiku.clone(), Verdict::OffTask),
                (sonnet.clone(), Verdict::OnTask),
                (opus.clone(), Verdict::OnTask),
            ])),
            calls: Mutex::new(Vec::new()),
            state_changes: Mutex::new(HashMap::from([(haiku.clone(), end_allowance.clone())])),
        });
        let provided = Arc::clone(&shared);
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let current = Arc::new(Mutex::new(Some(foreground(
            "chrome.exe",
            "Rust async lecture - YouTube",
        ))));
        let tabs_closed = Arc::new(AtomicUsize::new(0));
        let monitor = FocusMonitor::new(
            AiFocusStore::in_memory(config),
            Box::new(FakeDesktop {
                foreground: Arc::clone(&current),
                tabs_closed: Arc::clone(&tabs_closed),
                visible: Arc::new(Mutex::new(Vec::new())),
                open: Arc::new(Mutex::new(Vec::new())),
                minimized: Arc::new(Mutex::new(Vec::new())),
            }),
            Arc::new(move |config: &AiFocusConfig| {
                Ok(Arc::new(ModelJudge {
                    model: config.model.clone(),
                    shared: Arc::clone(&provided),
                }) as Arc<dyn Judge>)
            }),
        );
        // Haiku: off task, end the allowance. Sonnet: on task. Sonnet decides; the allowance
        // stays and the tab stays open.
        monitor.step(start_time);
        assert_eq!(ai_client::states::active(start_time).len(), 1);
        assert_eq!(tabs_closed.load(Ordering::SeqCst), 0);
        // The larger models agree it is off task: the deciding answer (Opus's) ends it.
        shared.verdicts.lock().extend([
            (sonnet.clone(), Verdict::OffTask),
            (opus.clone(), Verdict::OffTask),
        ]);
        shared
            .state_changes
            .lock()
            .insert(opus.clone(), end_allowance);
        *current.lock() = Some(foreground("chrome.exe", "Funny cats - YouTube"));
        monitor.step(start_time + ChronoDuration::seconds(3));
        assert!(ai_client::states::active(start_time).is_empty());
        assert_eq!(tabs_closed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_window_goes_to_a_larger_model_only_while_each_finds_it_off_task() {
        let [haiku, sonnet, opus] = CHECK_TIERS.map(str::to_string);
        let shared = Arc::new(ModelJudges {
            verdicts: Mutex::new(HashMap::from([
                (haiku.clone(), Verdict::OnTask),
                (sonnet.clone(), Verdict::OnTask),
                (opus.clone(), Verdict::OnTask),
            ])),
            calls: Mutex::new(Vec::new()),
            state_changes: Mutex::new(HashMap::new()),
        });
        let provided = Arc::clone(&shared);
        let mut config = session("thesis");
        // The settings' model and recheck model do not choose the window check's models.
        config.model = "main".into();
        config.recheck_model = "cheap".into();
        config.strikes_to_block = 1;
        config.recheck_minutes = 15;
        let current = Arc::new(Mutex::new(Some(foreground("code.exe", "main.rs"))));
        let monitor = FocusMonitor::new(
            AiFocusStore::in_memory(config),
            Box::new(FakeDesktop {
                foreground: Arc::clone(&current),
                tabs_closed: Arc::new(AtomicUsize::new(0)),
                visible: Arc::new(Mutex::new(Vec::new())),
                open: Arc::new(Mutex::new(Vec::new())),
                minimized: Arc::new(Mutex::new(Vec::new())),
            }),
            Arc::new(move |config: &AiFocusConfig| {
                Ok(Arc::new(ModelJudge {
                    model: config.model.clone(),
                    shared: Arc::clone(&provided),
                }) as Arc<dyn Judge>)
            }),
        );
        let calls = || std::mem::take(&mut *shared.calls.lock());
        let set = |model: &str, verdict: Verdict| {
            shared.verdicts.lock().insert(model.to_string(), verdict);
        };
        let start_time = Utc::now();
        // Haiku finds it on task: settled, no larger model asked.
        monitor.step(start_time);
        assert_eq!(calls(), [(haiku.clone(), false)]);
        // Due again; Haiku says off task, Sonnet on task: Sonnet's word stands, no block.
        set(&haiku, Verdict::OffTask);
        let second = start_time + ChronoDuration::minutes(16);
        monitor.step(second);
        assert_eq!(calls(), [(haiku.clone(), false), (sonnet.clone(), true)]);
        assert!(monitor.state().process_blocks().is_empty());
        // Kept for the user, who may write a rule for it.
        let passed = monitor.passed_up(Utc::now());
        assert_eq!(passed.len(), 1);
        assert_eq!(
            (passed[0].to_sonnet, passed[0].to_opus, passed[0].verdict),
            (1, 0, Verdict::OnTask)
        );
        assert_eq!(passed[0].task, "thesis");
        // Haiku unsure: no larger model is asked, nothing is blocked, and the window is
        // judged again (by Haiku first) after the check interval.
        set(&haiku, Verdict::Unsure);
        set(&sonnet, Verdict::OffTask);
        let unsure = second + ChronoDuration::minutes(16);
        monitor.step(unsure);
        assert_eq!(calls(), [(haiku.clone(), false)]);
        assert!(monitor.state().process_blocks().is_empty());
        monitor.step(unsure + ChronoDuration::seconds(30));
        assert!(calls().is_empty(), "judged again before the check interval");
        monitor.step(unsure + ChronoDuration::seconds(61));
        assert_eq!(calls(), [(haiku.clone(), false)]);
        // Haiku off task, Sonnet unsure: Sonnet's "unsure" stands too; Opus is not asked,
        // nothing is blocked.
        set(&haiku, Verdict::OffTask);
        set(&sonnet, Verdict::Unsure);
        let sonnet_unsure = unsure + ChronoDuration::minutes(16);
        monitor.step(sonnet_unsure);
        assert_eq!(calls(), [(haiku.clone(), false), (sonnet.clone(), true)]);
        assert!(monitor.state().process_blocks().is_empty());
        // Haiku and Sonnet off task, Opus on task: Opus decides; no block.
        set(&sonnet, Verdict::OffTask);
        let third = sonnet_unsure + ChronoDuration::minutes(16);
        monitor.step(third);
        assert_eq!(
            calls(),
            [
                (haiku.clone(), false),
                (sonnet.clone(), true),
                (opus.clone(), true)
            ]
        );
        assert!(monitor.state().process_blocks().is_empty());
        // All three find it off task: blocked, on Opus's word.
        set(&opus, Verdict::OffTask);
        let fourth = third + ChronoDuration::minutes(16);
        monitor.step(fourth);
        assert_eq!(calls().len(), 3);
        assert_eq!(monitor.state().process_blocks().len(), 1);
        // A window Haiku finds not related (a sync tool) passes like one on task: no larger
        // model is asked, nothing is blocked, and it is due again only after the on-task
        // recheck time.
        set(&haiku, Verdict::NotRelated);
        *current.lock() = Some(foreground("OneDrive.exe", "OneDrive - 동기화 완료"));
        let fifth = fourth + ChronoDuration::minutes(1);
        monitor.step(fifth);
        assert_eq!(calls(), [(haiku.clone(), false)]);
        monitor.step(fifth + ChronoDuration::minutes(5));
        assert!(calls().is_empty());
        assert_eq!(monitor.state().process_blocks().len(), 1);
    }

    #[test]
    fn a_later_model_decides_only_the_windows_the_earlier_found_off_task() {
        let other = |id: usize, verdict: Verdict| OtherVerdict {
            id,
            verdict,
            reason: format!("earlier {id}"),
        };
        let earlier = Judgement {
            verdict: Verdict::OnTask,
            reason: "earlier front".into(),
            channel: String::new(),
            search_pattern: String::new(),
            state_changes: Default::default(),
            others: vec![
                other(0, Verdict::OnTask),
                other(1, Verdict::OffTask),
                other(2, Verdict::Unsure),
            ],
        };
        let later = Judgement {
            verdict: Verdict::OffTask,
            reason: "later front".into(),
            channel: String::new(),
            search_pattern: String::new(),
            state_changes: Default::default(),
            others: vec![
                OtherVerdict {
                    id: 0,
                    verdict: Verdict::OffTask,
                    reason: "later 0".into(),
                },
                OtherVerdict {
                    id: 1,
                    verdict: Verdict::OnTask,
                    reason: "later 1".into(),
                },
                OtherVerdict {
                    id: 2,
                    verdict: Verdict::OffTask,
                    reason: "later 2".into(),
                },
            ],
        };
        let settled = settle(earlier, later);
        assert_eq!(settled.verdict, Verdict::OnTask);
        assert_eq!(settled.reason, "earlier front");
        let by_id = |id: usize| {
            settled
                .others
                .iter()
                .find(|other| other.id == id)
                .map(|other| (other.verdict, other.reason.clone()))
                .unwrap()
        };
        assert_eq!(by_id(0), (Verdict::OnTask, "earlier 0".to_string()));
        assert_eq!(by_id(1), (Verdict::OnTask, "later 1".to_string()));
        // An earlier "unsure" stands like "on task": only "off task" goes up.
        assert_eq!(by_id(2), (Verdict::Unsure, "earlier 2".to_string()));
    }

    #[test]
    fn verdicts_come_due_again() {
        let mut config = session("thesis");
        config.check_interval_secs = 60;
        config.recheck_minutes = 15;
        let mut state = MonitorState::default();
        let start_time = Utc::now();
        let app = foreground("code.exe", "main.rs");
        assert!(state.needs_judging(start_time, &config, &app));
        state.remember_verdict(start_time, &config, &app, Verdict::OnTask);
        assert!(!state.needs_judging(start_time + ChronoDuration::minutes(14), &config, &app));
        assert!(state.needs_judging(start_time + ChronoDuration::minutes(15), &config, &app));
        // Unsure (and off_task on an app still collecting strikes): after the interval.
        state.remember_verdict(start_time, &config, &app, Verdict::Unsure);
        assert!(!state.needs_judging(start_time + ChronoDuration::seconds(59), &config, &app));
        assert!(state.needs_judging(start_time + ChronoDuration::seconds(60), &config, &app));
        // A new task forgets every verdict.
        state.remember_verdict(start_time, &config, &app, Verdict::OnTask);
        state.reset("write docs");
        assert!(state.needs_judging(start_time, &config, &app));
    }

    #[test]
    fn no_screenshot_while_a_private_app_is_visible_behind() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("chrome.exe", "Docs"),
            session("thesis"),
        );
        *fixture.visible.lock() = vec!["chrome.exe".into(), "KeePass.exe".into()];
        fixture.monitor.step(Utc::now());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        assert!(!fixture.saw_screenshot.load(Ordering::SeqCst));
    }

    #[test]
    fn focus_checks_stop_when_the_daily_budget_is_spent() {
        use crate::usage::{TokenUsage, UsageLog, UsageRecorder};
        let mut config = session("thesis");
        config.daily_budget_usd = 1.0;
        let usage = Arc::new(UsageRecorder::new(
            JsonStore::in_memory(UsageLog::default()),
            None,
        ));
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let monitor = fixture.monitor.with_usage(Arc::clone(&usage));
        // $4 of input on Opus 5.5: over the $1 budget.
        let spent = TokenUsage {
            input: 1_000_000,
            ..Default::default()
        };
        usage.record("focus check", "claude-opus-5-5", &spent);
        monitor.step(Utc::now());
        assert_eq!(
            fixture.calls.load(Ordering::SeqCst),
            0,
            "the judge is not asked"
        );
        assert!(monitor.state().process_blocks().is_empty());
        assert!(monitor
            .state()
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("예산")));
        // A failed call is not retried at every sample, only after the interval.
        let first = monitor.state().last_check;
        monitor.step(Utc::now() + ChronoDuration::seconds(3));
        assert_eq!(monitor.state().last_check, first);
    }

    fn open_window(window: isize, process: &str, title: &str, minimized: bool) -> OpenWindow {
        OpenWindow {
            window,
            pid: 5000 + window as u32,
            process_name: process.into(),
            title: title.into(),
            minimized,
        }
    }

    #[test]
    fn other_open_windows_are_listed_by_title_only() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("coding"),
        );
        *fixture.open.lock() = vec![
            open_window(1, "code.exe", "main.rs", false), // the front window itself
            open_window(2, "chrome.exe", "Rust docs - Google Chrome", true),
            open_window(3, "explorer.exe", "Downloads", false), // Windows essential
            open_window(4, "spotify.exe", "Spotify", false),
            open_window(5, "spotify.exe", "Spotify mini player", false), // same app again
        ];
        fixture.monitor.step(Utc::now());
        let listed = fixture.saw_others.lock().clone();
        let titles: Vec<&str> = listed.iter().map(|window| window.title.as_str()).collect();
        assert_eq!(titles, ["Rust docs - Google Chrome", "Spotify"]);
        assert!(listed[0].is_browser && !listed[1].is_browser);
    }

    #[test]
    fn an_off_task_background_tab_is_blocked_hidden_and_closed_in_front() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("coding"),
        );
        *fixture.others_verdict.lock() = Verdict::OffTask;
        *fixture.open.lock() = vec![open_window(2, "chrome.exe", "Funny cats - YouTube", false)];
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert_eq!(
            *fixture.minimized.lock(),
            [2],
            "shown on a second monitor: hidden"
        );
        assert_eq!(fixture.monitor.state().blocked_tabs.len(), 1);
        assert!(fixture
            .monitor
            .state()
            .verdicts
            .iter()
            .any(
                |verdict_entry| verdict_entry.title == "(background) Funny cats - YouTube"
                    && verdict_entry.action.contains("minimized")
            ));
        // Brought to the front: closed without asking the judge again.
        *fixture.current.lock() = Some(Foreground {
            window: 2,
            ..foreground("chrome.exe", "Funny cats - YouTube")
        });
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert_eq!(fixture.tabs_closed.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn background_apps_collect_strikes_even_while_the_front_is_trusted() {
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "main.rs"),
            session("coding"),
        );
        *fixture.others_verdict.lock() = Verdict::OffTask;
        *fixture.open.lock() = vec![open_window(2, "steam.exe", "Steam", false)];
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        assert!(
            fixture.monitor.state().process_blocks().is_empty(),
            "strike 1/2"
        );
        // code.exe is trusted for 15 minutes, but the schedule still runs a check
        // for the background window.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(61));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.monitor.state().process_blocks()[0].0, "steam.exe");
        // Nothing left to judge and the front is trusted: no more calls.
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(122));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_administrator_can_lift_a_block() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let start_time = Utc::now();
        fixture.monitor.step(start_time);
        let id = fixture.monitor.state().blocked_processes["steam.exe"]
            .id
            .clone();
        assert!(!id.is_empty());
        // The Settings tab names the block in the config; the agent drops it,
        // even without a running session.
        fixture
            .monitor
            .store()
            .update(|stored_config| {
                stored_config.session_active = false;
                stored_config.unblocked.insert(id);
            })
            .unwrap();
        fixture
            .monitor
            .step(start_time + ChronoDuration::seconds(5));
        assert!(fixture.monitor.state().process_blocks().is_empty());
    }

    #[test]
    fn blocks_another_device_wrote_are_merged_with_this_ones() {
        let entry = |reason: &str| -> BlockedEntry {
            serde_json::from_value(serde_json::json!({ "reason": reason, "until": null })).unwrap()
        };
        let mut last_saved = SavedBlocks {
            scope: "thesis".into(),
            ..Default::default()
        };
        last_saved
            .processes
            .insert("steam.exe".into(), entry("games"));
        last_saved
            .processes
            .insert("discord.exe".into(), entry("chat"));
        // Here: discord was unblocked, lol blocked.
        let mut memory = last_saved.clone();
        memory.processes.remove("discord.exe");
        memory.processes.insert("lol.exe".into(), entry("games"));
        // The other device: a tab blocked, and a block for another to-do.
        let mut on_disk = last_saved.clone();
        on_disk
            .tabs
            .insert("chrome.exe|youtube.com".into(), entry("video"));
        on_disk
            .other_scopes
            .entry("rest".into())
            .or_default()
            .processes
            .insert("code.exe".into(), entry("work"));
        let merged = merge_saved_blocks(&last_saved, &memory, &on_disk);
        let mut processes: Vec<&String> = merged.processes.keys().collect();
        processes.sort();
        assert_eq!(processes, ["lol.exe", "steam.exe"]);
        assert!(merged.tabs.contains_key("chrome.exe|youtube.com"));
        assert!(merged.other_scopes["rest"]
            .processes
            .contains_key("code.exe"));
        assert_eq!(merged.scope, "thesis");
    }

    #[test]
    fn lifting_every_block_empties_memory_and_the_file() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let saved = JsonStore::in_memory(SavedBlocks::default());
        let fixture = harness(Verdict::OffTask, foreground("steam.exe", "Steam"), config);
        let monitor = fixture.monitor.with_block_store(saved.clone());
        monitor.step(Utc::now());
        monitor.save_blocks();
        assert_eq!(saved.get().processes.len(), 1);
        monitor.lift_all_blocks();
        assert!(monitor.state().process_blocks().is_empty());
        assert!(saved.get().processes.is_empty());
    }

    #[test]
    fn blocks_saved_without_an_id_get_one() {
        let mut old = SavedBlocks::default();
        old.processes.insert(
            "steam.exe".into(),
            serde_json::from_str(r#"{"reason":"games","until":null}"#).unwrap(),
        );
        let fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "x"),
            session("thesis"),
        );
        let monitor = fixture.monitor.with_block_store(JsonStore::in_memory(old));
        assert!(!monitor.state().blocked_processes["steam.exe"].id.is_empty());
    }

    #[test]
    fn saved_blocks_are_resumed_after_a_restart() {
        let mut config = session("thesis");
        config.strikes_to_block = 1;
        let saved = JsonStore::in_memory(SavedBlocks::default());
        let fixture = harness(
            Verdict::OffTask,
            foreground("steam.exe", "Steam"),
            config.clone(),
        );
        let monitor = fixture.monitor.with_block_store(saved.clone());
        monitor.step(Utc::now());
        monitor.save_blocks();
        assert_eq!(saved.get().processes.len(), 1);

        // A new agent (e.g. after logging out and in) starts with the block.
        let restarted_fixture = harness(
            Verdict::OnTask,
            foreground("code.exe", "x"),
            AiFocusConfig::default(),
        );
        let restarted_monitor = restarted_fixture.monitor.with_block_store(saved);
        let blocks = restarted_monitor.state().process_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, "steam.exe");
    }
}
