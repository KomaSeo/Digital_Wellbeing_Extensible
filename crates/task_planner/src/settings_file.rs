//! Responsibility: Describe `planner.json` to the settings code: its name, how to read it,
//! and which edits make the rules stricter.

use crate::{ChargeTable, PlannerConfig, TodoListWrite, WeekHours};
use serde_json::Value;
use setting_edits::{
    adding_is_stricter, false_is_stricter, larger_is_stricter, removing_is_stricter, round_trip,
    smaller_is_stricter, true_is_stricter, Direction, Edit, SettingsFile, WholeList,
};

/// The task planner's settings file (to-dos, appointments, life rules, instructions).
pub const SETTINGS_FILE: SettingsFile = SettingsFile {
    name: "planner",
    file_name: "planner.json",
    normalize: round_trip::<PlannerConfig>,
    direction,
    items: &[
        // A to-do taken off the list is also remembered as dismissed.
        &[&["todos"], &["dismissed"]],
        &[&["cheat"]],
        &[&["strict_hours"]],
        &[&["confirmations"]],
        &[&["reflection_reminder"]],
        &[&["todo_reviews", "add"], &["todo_add_rules"]],
        &[&["todo_reviews", "edit"], &["todo_edit_rules"]],
        &[&["todo_reviews", "remove"], &["todo_remove_rules"]],
    ],
    whole_lists: &[
        WholeList {
            path: &["cheat", "charges"],
            no_looser: no_larger_charges,
        },
        WholeList {
            path: &["cheat", "hours"],
            no_looser: no_more_hours,
        },
    ],
};

/// No moment of the week gives more minutes than before.
fn no_larger_charges(before: &Value, after: &Value, _in_force: &Value) -> bool {
    let wanted = ChargeTable::of(&strings(after));
    wanted.smaller_of(&ChargeTable::of(&strings(before))) == wanted
}

/// Every hour was allowed before too (all of them are while the hours are not limited).
fn no_more_hours(before: &Value, after: &Value, in_force: &Value) -> bool {
    let wanted = WeekHours::of(&strings(after));
    !cheat_switch(in_force, "hours_limited")
        || wanted.within(&WeekHours::of(&strings(before))) == wanted
}

fn strings(list: &Value) -> Vec<String> {
    serde_json::from_value(list.clone()).unwrap_or_default()
}

/// Is the switch `cheat.<name>` on in the file in force?
fn cheat_switch(in_force: &Value, name: &str) -> bool {
    in_force["cheat"][name].as_bool() == Some(true)
}

fn direction(path: &[&str], edit: &Edit, in_force: &Value) -> Direction {
    match path {
        ["enabled"] => true_is_stricter(edit),
        // Turning a to-do change review on is stricter; turning it off is scheduled.
        ["todo_reviews", _] => true_is_stricter(edit),
        // More answers, and more time between the questions, make a looser edit harder.
        ["confirmations", _] => larger_is_stricter(edit, in_force),
        // Less cheat time is stricter; more, or another way of giving it, is looser. The whole
        // of the cheat settings shares one moment (`SETTINGS_FILE.items`).
        ["cheat", "mode"] => match edit {
            Edit::Set { value, .. } if value.as_str() == Some("off") => Direction::Stricter,
            _ => Direction::Looser,
        },
        ["cheat", "times" | "charges" | "hours"] => removing_is_stricter(edit),
        ["cheat", "carry_over"] => false_is_stricter(edit),
        ["cheat", "carry_limit_minutes"] => smaller_is_stricter(edit, in_force),
        ["cheat", "hours_limited" | "use_limited"] => true_is_stricter(edit),
        // The numbers of a limit that is off change nothing yet, and turning it on is stricter.
        ["cheat", "use_minutes" | "rest_minutes"] if !cheat_switch(in_force, "use_limited") => {
            Direction::Neutral
        }
        ["cheat", "use_minutes"] => smaller_is_stricter(edit, in_force),
        ["cheat", "rest_minutes"] => larger_is_stricter(edit, in_force),
        // Strict all day, or more strict hours, is stricter (at once); limiting them, or
        // fewer, is scheduled.
        ["strict_hours", "limited"] => match edit {
            Edit::Set { value, .. } if value.as_bool() == Some(false) => Direction::Stricter,
            _ => Direction::Looser,
        },
        ["strict_hours", "times"] => adding_is_stricter(edit),
        // Only when the reminder comes: neither stricter nor looser.
        ["reflection_reminder", ..] => Direction::Neutral,
        // A to-do started without the AI is a way around the work the AI would give.
        ["always_allowed"] => removing_is_stricter(edit),
        _ => Direction::Looser,
    }
}

/// The edits of `planner.json` that make `writes` (the to-do list and appointments a change
/// writes), for the settings files or a simulation's copy.
pub fn list_write_edits(writes: &[TodoListWrite]) -> Vec<Edit> {
    writes
        .iter()
        .map(|write| match write {
            TodoListWrite::Put(todo) => Edit::PutListItem {
                path: vec!["todos".into()],
                id: todo.id.clone(),
                item: Some(serde_json::to_value(todo).unwrap_or(serde_json::Value::Null)),
            },
            TodoListWrite::Merge {
                todo_id,
                changed_fields,
                base,
            } => Edit::MergeListItem {
                path: vec!["todos".into()],
                id: todo_id.clone(),
                changed_fields: changed_fields.clone(),
                base: base
                    .as_ref()
                    .map(|todo| serde_json::to_value(todo).unwrap_or(serde_json::Value::Null)),
            },
            TodoListWrite::Remove(todo_id) => Edit::PutListItem {
                path: vec!["todos".into()],
                id: todo_id.clone(),
                item: None,
            },
            TodoListWrite::Dismiss(todo_id) => Edit::AddItems {
                path: vec!["dismissed".into()],
                items: vec![serde_json::Value::String(todo_id.clone())],
            },
            TodoListWrite::PutAppointment(appointment) => Edit::PutListItem {
                path: vec!["appointments".into()],
                id: appointment.id.clone(),
                item: Some(serde_json::to_value(appointment).unwrap_or(serde_json::Value::Null)),
            },
            TodoListWrite::RemoveAppointment(appointment_id) => Edit::PutListItem {
                path: vec!["appointments".into()],
                id: appointment_id.clone(),
                item: None,
            },
        })
        .collect()
}
