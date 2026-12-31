//! Responsibility: Describe `ai_focus.json` to the settings code: its name, how to read it,
//! and which edits make the rules stricter.

use crate::AiFocusConfig;
use serde_json::Value;
use setting_edits::{
    adding_is_stricter, larger_is_stricter, lookup, new_number, old_number, removing_is_stricter,
    round_trip, smaller_is_stricter, true_is_stricter, Direction, Edit, SettingsFile,
};

/// The AI focus check's settings file.
pub const SETTINGS_FILE: SettingsFile = SettingsFile {
    name: "ai_focus",
    file_name: "ai_focus.json",
    normalize: round_trip::<AiFocusConfig>,
    direction,
    items: &[
        &[
            &["model"],
            &["medium_model"],
            &["weak_model"],
            &["check_effort"],
            &["decision_effort"],
        ],
        &[
            &["seconds_before_first_check"],
            &["recheck_minutes"],
            &["check_interval_secs"],
            &["strikes_to_block"],
            &["send_screenshot"],
        ],
    ],
    whole_lists: &[],
};

fn direction(path: &[&str], edit: &Edit, in_force: &Value) -> Direction {
    use Direction::{Looser, Neutral, Stricter};
    match path {
        ["strikes_to_block"]
        | ["max_grant_minutes"]
        | ["max_state_minutes"]
        | ["seconds_before_first_check"]
        | ["check_interval_secs"] => smaller_is_stricter(edit, in_force),
        ["recheck_minutes"] => {
            // 0 means "as often as unsure windows" (seconds): the strictest choice.
            let seconds = |minutes: Option<f64>| {
                minutes.map(|minutes| {
                    if minutes == 0.0 {
                        lookup(in_force, &["check_interval_secs".to_string()])
                            .as_f64()
                            .unwrap_or(60.0)
                    } else {
                        minutes * 60.0
                    }
                })
            };
            match (
                seconds(old_number(edit, in_force)),
                seconds(new_number(edit)),
            ) {
                (Some(old_value), Some(new_value)) if new_value <= old_value => Stricter,
                _ => Looser,
            }
        }
        ["send_screenshot"] => true_is_stricter(edit),
        ["daily_budget_usd"] => {
            // 0 means no limit: the strictest, since focus checks never stop.
            let limit = |value: Option<f64>| match value {
                Some(amount) if amount <= 0.0 => f64::INFINITY,
                Some(amount) => amount,
                None => f64::INFINITY,
            };
            let new_value = new_number(edit);
            match new_value {
                Some(_) if limit(new_value) >= limit(old_number(edit, in_force)) => Stricter,
                _ => Looser,
            }
        }
        ["always_allow"] | ["private_apps"] => removing_is_stricter(edit),
        // Takes effect at once both ways (the owner: "프로그램 업데이트 리스트를 추가는 엄격모드에서
        // 금지 하지 않도록 해줄래? 어차피 사용은 AI가 감시하니까"): an installed program is
        // still judged by the window checks.
        ["updatable_programs"] => Neutral,
        // A shorter wait lets a release that lifts the rules in sooner.
        ["update_wait_hours"] => larger_is_stricter(edit, in_force),
        // Takes effect at once (the owner: "API Key도 프로그램 업데이트와 마찬가지로 바로 적용되도록
        // 만들어줘"): an expiring key must not leave the computer locked for days. A key that
        // does not work locks everything anyway (`machine::lockdown`), so a new key frees
        // nothing.
        ["api_key"] => Neutral,
        // Ending a temporary state takes back what it allowed.
        ["ended_states"] => adding_is_stricter(edit),
        // A program shown with administrator rights can open other programs with them (the
        // owner: "나는 장기적으로 엄격모드를 쓸 수 있도록 만들고 싶은데"): allowing one is
        // scheduled; the service takes it out once used.
        ["visible_runs"] => removing_is_stricter(edit),
        // An id no longer blocked is dropped from the list: that lifts nothing.
        ["unblocked"] => removing_is_stricter(edit),
        _ => Looser,
    }
}
