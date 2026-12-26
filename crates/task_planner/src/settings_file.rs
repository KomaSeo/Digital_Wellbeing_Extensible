//! Responsibility: Describe `planner.json` to the settings code: its name, how to read it,
//! and which edits make the rules stricter.

use crate::{ChargeTable, PlannerConfig, TodoListWrite, WeekHours};
use serde_json::Value;
use setting_edits::{
    adding_is_stricter, false_is_stricter, larger_is_stricter, removing_is_stricter, round_trip,
    smaller_is_stricter, true_is_stricter, Direction, Edit, SettingsFile, SplitList,
};

/// The task planner's settings file (to-dos, appointments, life rules, instructions).
pub const SETTINGS_FILE: SettingsFile = SettingsFile {
    name: "planner",
    file_name: "planner.json",
    normalize: round_trip::<PlannerConfig>,
    direction,
    split_lists: &[
        SplitList {
            path: &["cheat", "charges"],
            no_looser: smaller_charges,
        },
        SplitList {
            path: &["cheat", "hours"],
            no_looser: fewer_hours,
        },
    ],
};

/// At every moment the smaller of the charges in force and the ones wanted.
fn smaller_charges(before: &Value, after: &Value, _in_force: &Value) -> Value {
    let wanted = ChargeTable::of(&strings(after));
    let smaller = wanted.smaller_of(&ChargeTable::of(&strings(before)));
    if smaller == wanted {
        after.clone()
    } else {
        Value::from(smaller.entries())
    }
}

/// The hours wanted that were allowed before too (all of them while the hours are not limited).
fn fewer_hours(before: &Value, after: &Value, in_force: &Value) -> Value {
    if !cheat_switch(in_force, "hours_limited") {
        return after.clone();
    }
    let wanted = WeekHours::of(&strings(after));
    let kept = wanted.within(&WeekHours::of(&strings(before)));
    if kept == wanted {
        after.clone()
    } else {
        Value::from(kept.entries())
    }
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
        // Less cheat time is stricter (applied at once); more, or another way of giving it,
        // is scheduled.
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
