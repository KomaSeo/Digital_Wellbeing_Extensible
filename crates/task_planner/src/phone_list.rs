//! Responsibility: Make the to-do list a phone shows (the sync server's phone page) from the
//! planner's two files alone, with the planner's own rules for which to-dos are still open and
//! which appointments are still to come.

use crate::focus_link::{FocusLink, WatchedTask};
use crate::model::{PlannerConfig, PlannerState};
use crate::planner::TaskPlanner;
use ai_client::{AiSettings, JudgeError};
use chrono::{DateTime, Utc};
use json_store::JsonStore;
use serde_json::{json, Value};
use std::sync::Arc;

/// Responsibility: Stand in for the focus check where none runs (the server).
struct NoFocus;

impl FocusLink for NoFocus {
    fn ai_settings(&self) -> AiSettings {
        AiSettings::default()
    }

    fn recent_activity(&self) -> String {
        String::new()
    }

    fn watched(&self) -> Option<WatchedTask> {
        None
    }

    fn watch(&self, _task: Option<WatchedTask>) -> Result<(), String> {
        Ok(())
    }

    fn rest(&self, _resting: bool) -> Result<(), String> {
        Ok(())
    }

    fn resting(&self) -> bool {
        false
    }
}

/// The open to-dos and groups, and the appointments still to come, from `planner.json` and
/// `planner_state.json` as JSON: `{ "todos": […], "appointments": […] }`. Only what the phone
/// page shows goes in.
pub fn phone_list(config: &Value, state: &Value, now: DateTime<Utc>) -> Value {
    let config: PlannerConfig = serde_json::from_value(config.clone()).unwrap_or_default();
    let state: PlannerState = serde_json::from_value(state.clone()).unwrap_or_default();
    let planner = TaskPlanner::new(
        JsonStore::in_memory(config),
        JsonStore::in_memory(state),
        Arc::new(NoFocus),
        Arc::new(|_settings: &AiSettings| Err(JudgeError::NoApiKey)),
    );
    let open = planner.open_todos();
    let open_ids: Vec<&str> = open.iter().map(|todo| todo.id.as_str()).collect();
    let todos: Vec<Value> = open
        .iter()
        .map(|todo| {
            // What it still waits for: finished to-dos count as done and are left out.
            let after: Vec<&str> = todo
                .after
                .iter()
                .map(String::as_str)
                .filter(|waited| open_ids.contains(waited))
                .collect();
            json!({
                "id": todo.id,
                "title": todo.title,
                "notes": todo.notes,
                "constraints": todo.constraints,
                "after": after,
                "deadline": todo.deadline,
                "deadline_time": todo.deadline_time.map(|time| time.format("%H:%M").to_string()),
                "priority": todo.priority,
                "estimate_minutes": todo.estimate_minutes,
                "repeat": todo.repeat,
                "group": todo.group,
                "parent": todo.parent,
                "rank": todo.rank,
            })
        })
        .collect();
    let appointments: Vec<Value> = planner
        .appointments(now)
        .into_iter()
        .map(|appointment| {
            json!({
                "id": appointment.id,
                "title": appointment.title,
                "start": appointment.start,
                "end": appointment.end,
            })
        })
        .collect();
    json!({ "todos": todos, "appointments": appointments })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_sees_open_to_dos_only_and_appointments_to_come() {
        let now = Utc::now();
        let config = json!({
            "todos": [
                { "id": "milk", "title": "Buy milk", "priority": 2,
                  "constraints": "after work, at the market", "repeat": true,
                  "after": ["done", "bag"] },
                { "id": "done", "title": "Already done", "priority": 3 },
                { "id": "bag", "title": "Find the shopping bag", "priority": 3 },
            ],
            "appointments": [
                { "id": "past", "title": "Yesterday", "start": now - chrono::Duration::days(1),
                  "end": now - chrono::Duration::days(1) + chrono::Duration::hours(1) },
                { "id": "dentist", "title": "Dentist", "start": now + chrono::Duration::hours(3),
                  "end": now + chrono::Duration::hours(4) },
            ],
        });
        let state = json!({ "done": [{ "todo_id": "done", "title": "Already done", "at": now }] });
        let list = phone_list(&config, &state, now);
        let titles: Vec<&str> = list["todos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|todo| todo["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Buy milk", "Find the shopping bag"]);
        assert_eq!(list["todos"][0]["priority"], 2);
        // The phone sees the conditions, the repeat and what it still waits for (the owner:
        // "휴대폰에도 조건, 반복, 먼저 끝낼 일 넣어줘"); a finished to-do is no longer waited for.
        assert_eq!(list["todos"][0]["constraints"], "after work, at the market");
        assert_eq!(list["todos"][0]["repeat"], true);
        assert_eq!(list["todos"][0]["after"], json!(["bag"]));
        let appointments: Vec<&str> = list["appointments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|appointment| appointment["title"].as_str().unwrap())
            .collect();
        assert_eq!(appointments, ["Dentist"]);
    }
}
