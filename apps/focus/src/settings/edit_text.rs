//! Responsibility: Say in Korean what an edit of the settings changes, with titles and the
//! texts themselves instead of field names, ids and JSON.
//!
//! The owner, about a scheduled removal shown as `usage_rules: remove u17…`: "프로그램 사용
//! 규칙 제거할 때 변하는 것:코드 로 나와서 뭐인지 확인하기가 어렵네". The line is read before the
//! question "이 업데이트가 정말 맞나요?" is answered, so a text is never cut.

use super::{charge_text, device_label, strict_span_text, weekdays_text};
use crate::todo::{appointment_time_text, deadline_text, minutes_text};
use agent_api::user_api::SyncStatus;
use ai_client::states::StateBook;
use ai_window_check::SavedBlocks;
use machine::setting_edits::{self, Edit};
use machine::settings::SettingsSnapshot;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use task_planner::{Appointment, TodoItem, UsageRule};

/// How the value of a setting is written.
#[derive(Clone, Copy)]
enum Form {
    /// As it is: a model, a time zone.
    Word,
    /// The user's or the program's text, compared line by line.
    Text,
    /// A text that stands for the program's own instruction while it is empty.
    Instruction,
    Switch,
    Number(&'static str),
    Minutes,
    Dollars,
    Secret,
    CheatMode,
    Reminder,
    Weekday,
    /// A list of app names.
    Names,
    /// Computers by their device id.
    Devices,
    /// Entries of `CheatConfig::charges`.
    Charges,
    /// Entries of `StrictHours::times` and `CheatConfig::hours`.
    Hours,
    /// Blocks by id.
    Blocks,
    /// Temporary states by id.
    States,
    /// To-dos by id.
    Todos,
}

/// The name on the screen and the form of the setting at `path`.
fn setting(path: &[&str]) -> Option<(&'static str, Form)> {
    Some(match path {
        ["api_key"] => ("Anthropic API 키", Form::Secret),
        ["model"] => ("강한 모델", Form::Word),
        ["medium_model"] => ("중간 모델", Form::Word),
        ["weak_model"] => ("약한 모델", Form::Word),
        ["check_effort"] => ("창 검사의 노력", Form::Word),
        ["decision_effort"] => ("그 밖의 판단의 노력", Form::Word),
        ["daily_budget_usd"] => ("AI 하루 예산", Form::Dollars),
        ["seconds_before_first_check"] => (
            "새 앱이나 웹사이트를 처음 검사하기까지 켜져 있어야 하는 시간",
            Form::Number("초"),
        ),
        ["recheck_minutes"] => (
            "할 일에 맞는 창을 다시 판정하기까지의 시간",
            Form::Number("분"),
        ),
        ["check_interval_secs"] => ("애매한 창을 다시 판정하기까지의 시간", Form::Number("초")),
        ["strikes_to_block"] => ("앱을 끄기까지의 딴짓 판정 수", Form::Number("번")),
        ["send_screenshot"] => ("검사할 때 화면 캡처를 함께 보내기", Form::Switch),
        ["max_state_minutes"] => ("임시 상태가 이어질 수 있는 최대 길이", Form::Minutes),
        ["max_grant_minutes"] => ("승인된 접근 요청이 이어지는 최대 길이", Form::Minutes),
        ["always_allow"] => ("검사하지 않을 앱", Form::Names),
        ["private_apps"] => ("비공개 앱", Form::Names),
        ["browsers"] => ("브라우저", Form::Names),
        ["updatable_programs"] => ("업데이트할 수 있는 다른 프로그램", Form::Names),
        ["auto_update_programs"] => ("다른 프로그램을 저절로 업데이트하기", Form::Switch),
        ["update_wait_hours"] => (
            "새 버전이 올라온 뒤 설치하기까지 기다리는 시간",
            Form::Number("시간"),
        ),
        ["time_zone"] => ("지킬 시간대", Form::Word),
        ["visible_runs"] => ("창을 보여 주는 설치·지우기의 허락", Form::Names),
        ["unblocked"] => ("차단 풀기", Form::Blocks),
        ["ended_states"] => ("임시 상태 끝내기", Form::States),
        ["mode", "devices"] => ("엄격 모드를 끌 수 있는 컴퓨터", Form::Devices),
        ["enabled"] => ("할 일 플래너", Form::Switch),
        ["life_rules"] => ("생활 규칙", Form::Text),
        ["appointment_rules"] => ("약속 규칙", Form::Text),
        ["privacy_rules"] => ("프라이버시 요청 규칙", Form::Text),
        ["todo_add_rules"] => ("할 일 추가 심사의 규칙", Form::Text),
        ["todo_edit_rules"] => ("할 일 고치기 심사의 규칙", Form::Text),
        ["todo_remove_rules"] => ("할 일 지우기 심사의 규칙", Form::Text),
        ["todo_reviews", "add"] => ("할 일 추가를 AI가 심사하기", Form::Switch),
        ["todo_reviews", "edit"] => ("할 일 고치기를 AI가 심사하기", Form::Switch),
        ["todo_reviews", "remove"] => ("할 일 지우기를 AI가 심사하기", Form::Switch),
        ["todo_reviews", "appointment_add"] => ("약속 추가와 고치기를 AI가 심사하기", Form::Switch),
        ["todo_reviews", "appointment_remove"] => ("약속 지우기를 AI가 심사하기", Form::Switch),
        ["todo_reviews", "todo_done"] => ("할 일을 끝냈다는 보고를 AI가 심사하기", Form::Switch),
        ["todo_reviews", "appointment_done"] => {
            ("약속을 끝냈다는 보고를 AI가 심사하기", Form::Switch)
        }
        ["instructions", "pick"] => ("지금 할 일과 시간 고르기 지시문", Form::Instruction),
        ["instructions", "change_review"] => {
            ("하는 일을 바꾸는 요청 심사 지시문", Form::Instruction)
        }
        ["instructions", "completion_review"] => ("완료 보고 심사 지시문", Form::Instruction),
        ["instructions", "proposal_review"] => ("예전의 할 일 변경 심사 지시문", Form::Instruction),
        ["instructions", "todo_add_review"] => ("할 일 추가 심사 지시문", Form::Instruction),
        ["instructions", "todo_edit_review"] => ("할 일 고치기 심사 지시문", Form::Instruction),
        ["instructions", "todo_remove_review"] => ("할 일 지우기 심사 지시문", Form::Instruction),
        ["instructions", "appointment_review"] => ("약속을 받을지 심사 지시문", Form::Instruction),
        ["instructions", "extension_review"] => ("할 일 연장 요청 심사 지시문", Form::Instruction),
        ["confirmations", "settings_times"] => ("설정 업데이트의 확인 횟수", Form::Number("번")),
        ["confirmations", "settings_interval_hours"] => {
            ("설정 업데이트의 질문 간격", Form::Number("시간"))
        }
        ["confirmations", "todo_change_times"] => {
            ("AI 없이 하는 할 일 변경의 확인 횟수", Form::Number("번"))
        }
        ["confirmations", "todo_change_interval_hours"] => {
            ("AI 없이 하는 할 일 변경의 질문 간격", Form::Number("시간"))
        }
        ["confirmations", "appointment_change_times"] => {
            ("AI 없이 하는 약속 변경의 확인 횟수", Form::Number("번"))
        }
        ["confirmations", "appointment_change_interval_hours"] => {
            ("AI 없이 하는 약속 변경의 질문 간격", Form::Number("시간"))
        }
        ["strict_hours", "limited"] => ("정한 시간에만 엄격 모드로 하기", Form::Switch),
        ["strict_hours", "times"] => ("엄격 시간대", Form::Hours),
        ["reflection_reminder", "interval"] => ("돌아보기 알림의 간격", Form::Reminder),
        ["reflection_reminder", "weekday"] => ("돌아보기 알림의 요일", Form::Weekday),
        ["reflection_reminder", "day_of_month"] => ("돌아보기 알림의 날", Form::Number("일")),
        ["reflection_reminder", "time"] => ("돌아보기 알림의 시각", Form::Word),
        ["reflection_reminder", "anchor"] => ("돌아보기 알림의 2주를 세는 기준일", Form::Word),
        ["cheat", "mode"] => ("비상 사용의 방식", Form::CheatMode),
        ["cheat", "charges"] => ("비상 사용의 충전", Form::Charges),
        ["cheat", "carry_over"] => ("안 쓴 비상 사용 시간 모아 두기", Form::Switch),
        ["cheat", "carry_limit_minutes"] => {
            ("가장 많이 모을 수 있는 비상 사용 시간", Form::Minutes)
        }
        ["cheat", "hours_limited"] => ("비상 사용을 정한 시간에만 쓰기", Form::Switch),
        ["cheat", "hours"] => ("비상 사용을 쓸 수 있는 시간", Form::Hours),
        ["cheat", "use_limited"] => ("한 번에 쓰는 비상 사용 시간을 제한하기", Form::Switch),
        ["cheat", "use_minutes"] => ("한 번에 쓰는 비상 사용 시간", Form::Minutes),
        ["cheat", "rest_minutes"] => ("비상 사용을 다시 시작할 때까지 쉬는 시간", Form::Minutes),
        ["cheat", "times"] => ("비상 사용이 저절로 시작하는 시간대", Form::Hours),
        ["always_allowed"] => ("AI 심사 없이 시작할 수 있는 할 일", Form::Todos),
        ["dismissed"] => ("끝낸 할 일로 표시", Form::Todos),
        _ => return None,
    })
}

/// Responsibility: Hold what gives the ids in an edit their names, besides its own file.
#[derive(Clone, Copy)]
pub(super) struct Names<'a> {
    /// The blocks and the temporary states.
    pub snapshot: &'a SettingsSnapshot,
    /// The computers.
    pub sync: Option<&'a SyncStatus>,
}

/// What each of `edits` of one file changes, given that file `in_force` (as the program reads
/// it).
pub(super) fn edit_texts(edits: &[Edit], in_force: &Value, names: Names) -> Vec<String> {
    let mut wanted = in_force.clone();
    setting_edits::apply(&mut wanted, edits);
    edits
        .iter()
        .map(|edit| edit_text(edit, in_force, &wanted, names).unwrap_or_else(|| edit.describe()))
        .collect()
}

/// `None` for an edit no screen makes (a field of a newer or older version).
fn edit_text(edit: &Edit, in_force: &Value, wanted: &Value, names: Names) -> Option<String> {
    let path: Vec<&str> = edit.path().iter().map(String::as_str).collect();
    if let Edit::PutListItem { id, .. } | Edit::MergeListItem { id, .. } = edit {
        return match path.as_slice() {
            ["usage_rules"] => {
                let (before, after) = both_versions(edit.path(), id, in_force, wanted);
                Some(list_change("규칙", before, after, UsageRule::text))
            }
            ["appointments"] => {
                let (before, after) = both_versions(edit.path(), id, in_force, wanted);
                Some(list_change("약속", before, after, appointment_text))
            }
            ["todos"] => {
                let (before, after) = both_versions(edit.path(), id, in_force, wanted);
                Some(todo_change(before, after, in_force, wanted))
            }
            _ => None,
        };
    }
    let (name, form) = setting(&path)?;
    let shown = |value: &Value| value_text(value, form, in_force, wanted, names);
    let listed = |items: &[Value]| items.iter().map(shown).collect::<Vec<_>>().join(", ");
    Some(match edit {
        Edit::AddItems { items, .. } => match form {
            Form::Blocks | Form::States => format!("{name}: {}", listed(items)),
            _ => format!("{name}에 더하기: {}", listed(items)),
        },
        Edit::RemoveItems { items, .. } => match form {
            Form::Blocks => format!("차단 풀기 취소: {}", listed(items)),
            _ => format!("{name}에서 빼기: {}", listed(items)),
        },
        Edit::Set { .. } => {
            let before = setting_edits::lookup(in_force, edit.path());
            let after = setting_edits::lookup(wanted, edit.path());
            match form {
                Form::Secret if after.as_str().unwrap_or_default().is_empty() => {
                    format!("{name}: 지우기")
                }
                Form::Secret => format!("{name}: 새 키로 바꾸기"),
                Form::Text => text_change(name, &before, &after, "모두 지우기"),
                Form::Instruction => text_change(name, &before, &after, "기본 지시문으로 되돌리기"),
                _ if before == after => format!("{name}: {}(지금과 같음)", shown(&after)),
                _ if before.is_null() => format!("{name}: {}", shown(&after)),
                _ => format!("{name}: {} → {}", shown(&before), shown(&after)),
            }
        }
        Edit::PutListItem { .. } | Edit::MergeListItem { .. } => return None,
    })
}

fn value_text(value: &Value, form: Form, in_force: &Value, wanted: &Value, names: Names) -> String {
    let word = value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string);
    let minutes = |zero: &str| match value.as_i64() {
        Some(0) => zero.to_string(),
        Some(minutes) => minutes_text(minutes),
        None => word.clone(),
    };
    match form {
        _ if value.is_null() || word.is_empty() => "없음".to_string(),
        Form::Switch => match value.as_bool() {
            Some(true) => "켬".to_string(),
            Some(false) => "끔".to_string(),
            None => word,
        },
        Form::Number(unit) => format!("{word}{unit}"),
        Form::Minutes => minutes("0분"),
        Form::Dollars => match value.as_f64() {
            Some(amount) if amount <= 0.0 => "제한 없음".to_string(),
            Some(amount) => format!("${amount:.2}"),
            None => word,
        },
        Form::CheatMode => match word.as_str() {
            "off" => "끄기".to_string(),
            "charge" => "충전해서 쓰기".to_string(),
            "times" => "정해진 시간대에 저절로 시작".to_string(),
            _ => word,
        },
        Form::Reminder => match word.as_str() {
            "off" => "끄기".to_string(),
            "daily" => "매일".to_string(),
            "weekly" => "매주".to_string(),
            "biweekly" => "2주마다".to_string(),
            "monthly" => "매달".to_string(),
            _ => word,
        },
        Form::Weekday => match value.as_u64() {
            Some(day @ 0..=6) => format!("{}요일", weekdays_text(&[day as u8])),
            _ => word,
        },
        Form::Charges => charge_text(&word),
        Form::Hours => strict_span_text(&word),
        Form::Blocks => {
            block_text(&word, names.snapshot).unwrap_or_else(|| "이미 풀린 차단".to_string())
        }
        Form::States => {
            state_text(&word, names.snapshot).unwrap_or_else(|| "이미 끝난 상태".to_string())
        }
        Form::Devices => names
            .sync
            .map_or_else(|| word.clone(), |sync| device_label(sync, &word)),
        Form::Todos => todo_title(&word, in_force, wanted),
        Form::Word | Form::Text | Form::Instruction | Form::Secret | Form::Names => word,
    }
}

/// The app or website of the block `id`, with the reason the AI gave.
fn block_text(id: &str, snapshot: &SettingsSnapshot) -> Option<String> {
    snapshot.blocks.values().find_map(|file| {
        let blocks: SavedBlocks = serde_json::from_value(file.clone()).ok()?;
        let others = blocks
            .other_scopes
            .values()
            .flat_map(|set| set.processes.iter().chain(set.tabs.iter()));
        let found = blocks
            .processes
            .iter()
            .chain(blocks.tabs.iter())
            .chain(others)
            .find(|(_, entry)| entry.id == id)
            .map(|(target, entry)| format!("{target} ({})", entry.reason));
        found
    })
}

fn state_text(id: &str, snapshot: &SettingsSnapshot) -> Option<String> {
    snapshot.states.values().find_map(|file| {
        let book: StateBook = serde_json::from_value(file.clone()).ok()?;
        let state = book.states.iter().find(|state| state.id == id)?;
        Some(format!("\"{}\"", state.description))
    })
}

fn list_item<T: DeserializeOwned>(file: &Value, path: &[String], id: &str) -> Option<T> {
    setting_edits::lookup(file, path)
        .as_array()?
        .iter()
        .find(|item| item["id"] == json!(id))
        .and_then(|item| serde_json::from_value(item.clone()).ok())
}

/// The item `id` of the list at `path`, in force and after the edits.
fn both_versions<T: DeserializeOwned>(
    path: &[String],
    id: &str,
    in_force: &Value,
    wanted: &Value,
) -> (Option<T>, Option<T>) {
    (list_item(in_force, path, id), list_item(wanted, path, id))
}

/// One item of a list added, removed or changed, both versions written out.
fn list_change<T>(
    kind: &str,
    before: Option<T>,
    after: Option<T>,
    text: impl Fn(&T) -> String,
) -> String {
    match (&before, &after) {
        (None, None) => format!("{kind} 지우기: 이미 목록에 없습니다"),
        (Some(removed), None) => format!("{kind} 지우기: {}", text(removed)),
        (None, Some(added)) => format!("{kind} 추가: {}", text(added)),
        (Some(before), Some(after)) => format!(
            "{kind} 고치기\n  전: {}\n  후: {}",
            text(before),
            text(after)
        ),
    }
}

fn appointment_text(appointment: &Appointment) -> String {
    let mut text = format!(
        "\"{}\" {}",
        appointment.title,
        appointment_time_text(appointment.start, appointment.end)
    );
    if appointment.repeats() {
        text.push_str(&format!(
            ", {} 반복",
            weekdays_text(&appointment.repeat_weekdays)
        ));
    }
    if !appointment.notes.is_empty() {
        text.push_str(&format!(" (메모: {})", appointment.notes));
    }
    text
}

fn todo_title(id: &str, in_force: &Value, wanted: &Value) -> String {
    let path = ["todos".to_string()];
    list_item::<TodoItem>(wanted, &path, id)
        .or_else(|| list_item(in_force, &path, id))
        .map_or(
            "이미 목록에 없는 할 일".to_string(),
            |todo: TodoItem| format!("\"{}\"", todo.title),
        )
}

/// What the user can see of a to-do, as (name, value); an empty value is left out when the
/// to-do is new.
fn todo_fields(todo: &TodoItem, in_force: &Value, wanted: &Value) -> Vec<(&'static str, String)> {
    let yes = |value: bool| if value { "예" } else { "" }.to_string();
    let titles = |ids: &[String]| {
        ids.iter()
            .map(|id| todo_title(id, in_force, wanted))
            .collect::<Vec<_>>()
            .join(", ")
    };
    vec![
        ("제목", todo.title.clone()),
        ("메모", todo.notes.clone()),
        ("조건", todo.constraints.clone()),
        ("마감", deadline_text(todo).unwrap_or_default()),
        ("중요도", todo.priority.to_string()),
        (
            "예상 시간",
            todo.estimate_minutes
                .map(|minutes| minutes_text(i64::from(minutes)))
                .unwrap_or_default(),
        ),
        ("반복", yes(todo.repeat)),
        (
            "컴퓨터 밖에서 하는 일",
            yes(todo.away_from_computer == Some(true)),
        ),
        ("묶음", titles(todo.parent.as_slice())),
        ("먼저 끝낼 일", titles(&todo.after)),
    ]
}

fn todo_change(
    before: Option<TodoItem>,
    after: Option<TodoItem>,
    in_force: &Value,
    wanted: &Value,
) -> String {
    let kind = |todo: &TodoItem| if todo.group { "묶음" } else { "할 일" };
    match (&before, &after) {
        (None, None) => "할 일 지우기: 이미 목록에 없습니다".to_string(),
        (Some(removed), None) => format!("{} 지우기: \"{}\"", kind(removed), removed.title),
        (None, Some(added)) => {
            let details: Vec<String> = todo_fields(added, in_force, wanted)
                .into_iter()
                .filter(|(name, value)| *name != "제목" && !value.is_empty())
                .map(|(name, value)| format!("\n  {name}: {value}"))
                .collect();
            format!(
                "{} 추가: \"{}\"{}",
                kind(added),
                added.title,
                details.concat()
            )
        }
        (Some(before), Some(after)) => {
            let shown = |value: String| {
                if value.is_empty() {
                    "없음".to_string()
                } else {
                    value
                }
            };
            let changes: Vec<String> = todo_fields(before, in_force, wanted)
                .into_iter()
                .zip(todo_fields(after, in_force, wanted))
                .filter(|((_, old), (_, new))| old != new)
                .map(|((name, old), (_, new))| {
                    format!("\n  {name}: {} → {}", shown(old), shown(new))
                })
                .collect();
            if changes.is_empty() {
                format!("{} \"{}\"의 순서 바꾸기", kind(after), after.title)
            } else {
                format!(
                    "{} 고치기: \"{}\"{}",
                    kind(after),
                    before.title,
                    changes.concat()
                )
            }
        }
    }
}

/// A text changed: the lines taken out and the lines put in, in the order they stand.
fn text_change(name: &str, before: &Value, after: &Value, emptied: &str) -> String {
    let (before, after) = (
        before.as_str().unwrap_or_default().trim(),
        after.as_str().unwrap_or_default().trim(),
    );
    if after.is_empty() {
        return format!("{name}: {emptied}\n  지우는 글: {before}");
    }
    if before.is_empty() {
        return format!("{name}: 새로 쓰기\n  {}", after.replace('\n', "\n  "));
    }
    let missing_in = |lines: &str, others: &str| -> Vec<String> {
        let mut others: Vec<&str> = others.lines().map(str::trim).collect();
        lines
            .lines()
            .map(str::trim)
            .filter(|line| match others.iter().position(|other| other == line) {
                Some(position) => {
                    others.remove(position);
                    false
                }
                None => !line.is_empty(),
            })
            .map(str::to_string)
            .collect()
    };
    let removed = missing_in(before, after);
    let added = missing_in(after, before);
    if removed.is_empty() && added.is_empty() {
        return format!("{name}: 줄의 순서나 빈 줄만 바꾸기");
    }
    let removed = removed.iter().map(|line| format!("\n  빼는 줄: {line}"));
    let added = added.iter().map(|line| format!("\n  넣는 줄: {line}"));
    format!("{name} 고치기{}", removed.chain(added).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, Utc};

    fn texts(edits: &[Edit], in_force: &Value) -> Vec<String> {
        let snapshot = SettingsSnapshot::default();
        edit_texts(
            edits,
            in_force,
            Names {
                snapshot: &snapshot,
                sync: None,
            },
        )
    }

    fn changed(before: Value, after: Value) -> Vec<String> {
        texts(&setting_edits::diff(&before, &after), &before)
    }

    #[test]
    fn a_removed_usage_rule_is_shown_by_what_it_says() {
        let rule = |text: &str| json!({ "id": "u1735", "when": "취미 생활일 경우", "rule": text });
        let listed = json!({ "usage_rules": [rule("노래 듣는 걸 허용")] });
        assert_eq!(
            changed(listed.clone(), json!({ "usage_rules": [] })),
            ["규칙 지우기: 취미 생활일 경우 → 노래 듣는 걸 허용"]
        );
        assert_eq!(
            changed(listed, json!({ "usage_rules": [rule("영상은 금지")] })),
            ["규칙 고치기\n  전: 취미 생활일 경우 → 노래 듣는 걸 허용\n  후: 취미 생활일 경우 → 영상은 금지"]
        );
    }

    #[test]
    fn a_text_shows_only_the_lines_that_change() {
        assert_eq!(
            changed(
                json!({ "life_rules": "23시에 잔다.\n아침을 먹는다." }),
                json!({ "life_rules": "24시에 잔다.\n아침을 먹는다." }),
            ),
            ["생활 규칙 고치기\n  빼는 줄: 23시에 잔다.\n  넣는 줄: 24시에 잔다."]
        );
    }

    #[test]
    fn numbers_switches_and_lists_have_names_and_units() {
        assert_eq!(
            changed(
                json!({ "strikes_to_block": 2, "send_screenshot": true, "always_allow": ["a.exe"] }),
                json!({ "strikes_to_block": 3, "send_screenshot": false, "always_allow": ["b.exe"] }),
            ),
            [
                "검사하지 않을 앱에 더하기: b.exe",
                "검사하지 않을 앱에서 빼기: a.exe",
                "검사할 때 화면 캡처를 함께 보내기: 켬 → 끔",
                "앱을 끄기까지의 딴짓 판정 수: 2번 → 3번",
            ]
        );
    }

    #[test]
    fn a_to_do_is_shown_by_its_title_and_what_changes() {
        let todos = |estimate: u32, after: Value| {
            json!({ "todos": [
                { "id": "t1", "title": "씻기", "estimate_minutes": estimate, "after": after },
                { "id": "t2", "title": "빨래" },
            ] })
        };
        assert_eq!(
            changed(todos(20, json!([])), todos(90, json!(["t2"]))),
            ["할 일 고치기: \"씻기\"\n  예상 시간: 20분 → 1시간 30분\n  먼저 끝낼 일: 없음 → \"빨래\""]
        );
        assert_eq!(
            changed(
                json!({ "todos": [{ "id": "t2", "title": "빨래" }] }),
                json!({ "todos": [] })
            ),
            ["할 일 지우기: \"빨래\""]
        );
    }

    #[test]
    fn an_always_allowed_to_do_is_shown_by_its_title() {
        let planner = json!({ "todos": [{ "id": "t1", "title": "씻기" }] });
        let edit = Edit::AddItems {
            path: vec!["always_allowed".into()],
            items: vec![json!("t1")],
        };
        assert_eq!(
            texts(&[edit], &planner),
            ["AI 심사 없이 시작할 수 있는 할 일에 더하기: \"씻기\""]
        );
    }

    #[test]
    fn a_scheduled_appointment_is_shown_in_words() {
        let start = Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .and_then(|noon| noon.and_local_timezone(Local).earliest())
            .unwrap()
            .with_timezone(&Utc);
        let list = |minutes: i64, repeat_weekdays: Vec<u8>| {
            json!({ "appointments": [{
                "id": "a1", "title": "수업", "start": start,
                "end": start + chrono::Duration::minutes(minutes),
                "repeat_weekdays": repeat_weekdays,
            }] })
        };
        let none = json!({ "appointments": [] });
        let added = changed(none.clone(), list(60, vec![0, 2])).remove(0);
        assert!(added.starts_with("약속 추가: \"수업\" "), "{added}");
        assert!(added.ends_with(" 12:00–13:00, 월·수 반복"), "{added}");
        let moved = changed(list(60, vec![]), list(90, vec![])).remove(0);
        assert!(moved.contains("12:00–13:00\n  후: "), "{moved}");
        assert!(moved.ends_with("12:00–13:30"), "{moved}");
        let removed = changed(list(60, vec![]), none).remove(0);
        assert!(removed.starts_with("약속 지우기: \"수업\""), "{removed}");
    }

    #[test]
    fn a_new_key_is_never_written_out() {
        let shown = changed(
            json!({ "api_key": "sk-old" }),
            json!({ "api_key": "sk-new" }),
        );
        assert_eq!(shown, ["Anthropic API 키: 새 키로 바꾸기"]);
    }

    #[test]
    fn emergency_use_is_shown_in_the_users_words() {
        assert_eq!(
            changed(
                json!({ "cheat": { "charges": [], "carry_over": false } }),
                json!({ "cheat": {
                    "charges": ["0123456 18:00 15", "56 10:00 90"], "carry_over": true,
                } }),
            ),
            [
                "안 쓴 비상 사용 시간 모아 두기: 끔 → 켬",
                "비상 사용의 충전에 더하기: 매일 18:00에 15분, 주말 10:00에 1시간 30분",
            ]
        );
    }

    /// Every setting a group of the Settings tab edits has a name here: none is shown as code.
    #[test]
    fn every_setting_of_the_tab_has_words() {
        let [ai_focus, planner] = super::super::default_values();
        let mut unnamed = Vec::new();
        for block in super::super::BLOCKS {
            let file = if block.file == "planner" {
                &planner
            } else {
                &ai_focus
            };
            for keys in block.paths {
                let path: Vec<String> = keys.iter().map(|key| key.to_string()).collect();
                // The fields under a group of settings each have their own name.
                let fields: Vec<Vec<&str>> = match setting_edits::lookup(file, &path) {
                    Value::Object(fields) => fields
                        .keys()
                        .map(|field| {
                            let field: &str = Box::leak(field.clone().into_boxed_str());
                            keys.iter().copied().chain([field]).collect()
                        })
                        .collect(),
                    _ => vec![keys.to_vec()],
                };
                unnamed.extend(
                    fields
                        .into_iter()
                        .filter(|path| path != &["usage_rules"] && setting(path).is_none()),
                );
            }
        }
        assert!(unnamed.is_empty(), "{unnamed:?}");
    }
}
