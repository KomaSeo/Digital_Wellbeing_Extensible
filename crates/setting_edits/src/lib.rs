//! Responsibility: Describe a change to a settings file as separate edits, apply edits to a
//! file, and let each rule say whether an edit of its file makes the rules stricter or looser.
//!
//! Once the settings are protected, a stricter edit takes effect at once and a looser one is
//! scheduled (see `machine::settings`). The edits of one item of the settings (the cheat time,
//! say: [`SettingsFile::items`]) share one moment: when any of them is looser, all of them are
//! scheduled, so the item is never in force half changed ([`split`]; the owner: "항목별로
//! 적용시기를 통일해줘"). Edits are field by field, so a scheduled edit applies to whatever the
//! file holds when it takes effect, and edits of other items made meanwhile are kept.
//!
//! Each rule describes its own settings file with a [`SettingsFile`] (name, file name, how to
//! read it, and which way each edit goes); `machine::settings` only lists the rules. An edit
//! whose direction a rule cannot tell (an API key, a model, the life rules, the AI's
//! instructions, a browser list) counts as looser: it is never applied at once.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Responsibility: Hold one change to a settings file.
///
/// `path` names object keys from the file's root, e.g. `["instructions", "pick"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Edit {
    /// Put `value` at `path` (`null` removes the key).
    Set { path: Vec<String>, value: Value },
    /// Add these strings to the set at `path` (a JSON array used as a set).
    AddItems {
        path: Vec<String>,
        items: Vec<Value>,
    },
    /// Remove these strings from the set at `path`.
    RemoveItems {
        path: Vec<String>,
        items: Vec<Value>,
    },
    /// In the list of objects at `path`, put `item` in place of the element whose `id` is
    /// `id` (appending it when there is none), or remove that element when `item` is `None`.
    PutListItem {
        path: Vec<String>,
        id: String,
        item: Option<Value>,
    },
    /// In the list of objects at `path`, set `changed_fields` on the element whose `id` is
    /// `id`, keeping its other fields. When there is none, append `base` with the fields set,
    /// or change nothing when there is no `base`.
    MergeListItem {
        path: Vec<String>,
        id: String,
        changed_fields: Map<String, Value>,
        #[serde(default)]
        base: Option<Value>,
    },
}

impl Edit {
    pub fn path(&self) -> &[String] {
        match self {
            Edit::Set { path, .. }
            | Edit::AddItems { path, .. }
            | Edit::RemoveItems { path, .. }
            | Edit::PutListItem { path, .. }
            | Edit::MergeListItem { path, .. } => path,
        }
    }

    /// An edit of a list where `file` now holds a text: the setting was a list when an older
    /// version made the edit. Applying it would throw the text away.
    pub fn is_for_a_former_list(&self, file: &Value) -> bool {
        let place = self
            .path()
            .iter()
            .try_fold(file, |value, key| value.get(key));
        !matches!(self, Edit::Set { .. }) && place.is_some_and(Value::is_string)
    }

    /// e.g. `always_allow: + steam.exe`, for the Settings tab and the logs.
    pub fn describe(&self) -> String {
        let path = self.path().join(".");
        let shown = |items: &[Value]| {
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map_or_else(|| item.to_string(), str::to_string)
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        match self {
            // An API key is never written out: these lines go to logs and screens.
            Edit::Set { .. } if path.ends_with("api_key") => format!("{path} = (새 키)"),
            Edit::Set { value, .. } => format!("{path} = {}", short(value)),
            Edit::AddItems { items, .. } => format!("{path}: + {}", shown(items)),
            Edit::RemoveItems { items, .. } => format!("{path}: − {}", shown(items)),
            Edit::PutListItem { id, item: None, .. } => format!("{path}: remove {id}"),
            Edit::PutListItem {
                id,
                item: Some(item),
                ..
            } => format!("{path}: {id} = {}", short(item)),
            Edit::MergeListItem {
                id, changed_fields, ..
            } => format!(
                "{path}: {id}: {}",
                changed_fields
                    .iter()
                    .map(|(key, value)| format!("{key} = {}", short(value)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

fn short(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.chars().count() > 300 {
        format!("{}…", text.chars().take(300).collect::<String>())
    } else {
        text
    }
}

/// Which way an edit moves the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Blocks more, checks more often or more closely, allows less: applied at once.
    Stricter,
    /// Anything else: scheduled and confirmed.
    Looser,
    /// Changes nothing the rules depend on (a timestamp): applied at once.
    Neutral,
}

/// The edits that turn `before` into `after`. Arrays of strings are compared as sets, arrays
/// of objects with an `id` as keyed lists, everything else value by value.
pub fn diff(before: &Value, after: &Value) -> Vec<Edit> {
    let mut edits = Vec::new();
    diff_at(&mut Vec::new(), before, after, &mut edits);
    edits
}

fn diff_at(path: &mut Vec<String>, before: &Value, after: &Value, edits: &mut Vec<Edit>) {
    if before == after {
        return;
    }
    let no_fields = Map::new();
    let as_object = |value: &Value| match value {
        Value::Object(fields) => Some(fields.clone()),
        Value::Null => Some(no_fields.clone()),
        _ => None,
    };
    if before.is_object() || after.is_object() {
        if let (Some(before_fields), Some(after_fields)) = (as_object(before), as_object(after)) {
            let mut keys: Vec<&String> = before_fields.keys().chain(after_fields.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                path.push(key.clone());
                diff_at(
                    path,
                    before_fields.get(key).unwrap_or(&Value::Null),
                    after_fields.get(key).unwrap_or(&Value::Null),
                    edits,
                );
                path.pop();
            }
            return;
        }
    }
    let empty = Vec::new();
    let as_array = |value: &'_ Value| match value {
        Value::Array(items) => Some(items.clone()),
        Value::Null => Some(empty.clone()),
        _ => None,
    };
    if let (Some(before_items), Some(after_items)) = (as_array(before), as_array(after)) {
        let all: Vec<&Value> = before_items.iter().chain(after_items.iter()).collect();
        if !all.is_empty() && all.iter().all(|item| item.is_string()) {
            let added: Vec<Value> = after_items
                .iter()
                .filter(|item| !before_items.contains(item))
                .cloned()
                .collect();
            let removed: Vec<Value> = before_items
                .iter()
                .filter(|item| !after_items.contains(item))
                .cloned()
                .collect();
            if !added.is_empty() {
                edits.push(Edit::AddItems {
                    path: path.clone(),
                    items: added,
                });
            }
            if !removed.is_empty() {
                edits.push(Edit::RemoveItems {
                    path: path.clone(),
                    items: removed,
                });
            }
            return;
        }
        let id_of = |item: &Value| item.get("id").and_then(Value::as_str).map(str::to_string);
        if !all.is_empty() && all.iter().all(|item| id_of(item).is_some()) {
            for item in &after_items {
                let id = id_of(item).unwrap_or_default();
                let previous = before_items
                    .iter()
                    .find(|before_item| id_of(before_item).as_deref() == Some(id.as_str()));
                if previous != Some(item) {
                    edits.push(Edit::PutListItem {
                        path: path.clone(),
                        id,
                        item: Some(item.clone()),
                    });
                }
            }
            for item in &before_items {
                let id = id_of(item).unwrap_or_default();
                if !after_items
                    .iter()
                    .any(|after_item| id_of(after_item).as_deref() == Some(id.as_str()))
                {
                    edits.push(Edit::PutListItem {
                        path: path.clone(),
                        id,
                        item: None,
                    });
                }
            }
            return;
        }
    }
    edits.push(Edit::Set {
        path: path.clone(),
        value: after.clone(),
    });
}

/// Apply `edits` to `file` (an object; `null` becomes one).
pub fn apply(file: &mut Value, edits: &[Edit]) {
    for edit in edits {
        if !file.is_object() {
            *file = Value::Object(Map::new());
        }
        let path = edit.path();
        let Some((last, parents)) = path.split_last() else {
            continue;
        };
        let mut target = &mut *file;
        for key in parents {
            let fields = target.as_object_mut().expect("objects along the path");
            let child = fields
                .entry(key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if !child.is_object() {
                *child = Value::Object(Map::new());
            }
            target = child;
        }
        let fields = target.as_object_mut().expect("objects along the path");
        match edit {
            Edit::Set { value, .. } => {
                if value.is_null() {
                    fields.remove(last);
                } else {
                    fields.insert(last.clone(), value.clone());
                }
            }
            Edit::AddItems { items, .. } => {
                let list = array_at(fields, last);
                for item in items {
                    if !list.contains(item) {
                        list.push(item.clone());
                    }
                }
            }
            Edit::RemoveItems { items, .. } => {
                array_at(fields, last).retain(|item| !items.contains(item));
            }
            Edit::PutListItem { id, item, .. } => {
                let list = array_at(fields, last);
                let position = list
                    .iter()
                    .position(|element| element.get("id").and_then(Value::as_str) == Some(id));
                match (position, item) {
                    (Some(index), Some(new_item)) => list[index] = new_item.clone(),
                    (None, Some(new_item)) => list.push(new_item.clone()),
                    (Some(index), None) => {
                        list.remove(index);
                    }
                    (None, None) => {}
                }
            }
            Edit::MergeListItem {
                id,
                changed_fields,
                base,
                ..
            } => {
                let list = array_at(fields, last);
                let position = list
                    .iter()
                    .position(|element| element.get("id").and_then(Value::as_str) == Some(id));
                let element = match (position, base) {
                    (Some(index), _) => Some(&mut list[index]),
                    (None, Some(base_item)) => {
                        list.push(base_item.clone());
                        list.last_mut()
                    }
                    (None, None) => None,
                };
                if let Some(Value::Object(element_fields)) = element {
                    for (key, value) in changed_fields {
                        element_fields.insert(key.clone(), value.clone());
                    }
                }
            }
        }
    }
}

fn array_at<'a>(fields: &'a mut Map<String, Value>, key: &str) -> &'a mut Vec<Value> {
    let slot = fields
        .entry(key.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !slot.is_array() {
        *slot = Value::Array(Vec::new());
    }
    slot.as_array_mut().expect("just made an array")
}

/// Responsibility: Describe one rule's settings file to the settings code.
pub struct SettingsFile {
    /// The name edits and scheduled updates use ("ai_focus", "planner").
    pub name: &'static str,
    /// The file in the data folder.
    pub file_name: &'static str,
    /// The file as the rule's program reads it: parsed and written back, so missing fields get
    /// their defaults and unknown ones are dropped; an error when it does not parse.
    pub normalize: fn(&Value) -> Result<Value, String>,
    /// Which way an edit of `path` (object keys from the file's root) goes, given the file in
    /// force. Fields the rule does not name count as [`Direction::Looser`].
    pub direction: fn(path: &[&str], edit: &Edit, in_force: &Value) -> Direction,
    /// The items made of more than one setting, each as the paths of its settings (a path
    /// stands for everything under it). A setting in none of them is an item of its own.
    pub items: &'static [&'static [&'static [&'static str]]],
    /// Lists judged as a whole ([`WholeList`]); empty for most rules.
    pub whole_lists: &'static [WholeList],
}

/// Responsibility: Describe a list in which a change is written as entries removed and added,
/// though it only makes one thing smaller or larger ("60 minutes at 05:00" becoming 30).
///
/// Judged entry by entry, the entry added would count as looser even when the list gives less.
pub struct WholeList {
    /// Object keys from the file's root.
    pub path: &'static [&'static str],
    /// Whether the list `after` is no looser than `before`, given the file in force.
    pub no_looser: fn(before: &Value, after: &Value, in_force: &Value) -> bool,
}

/// [`SettingsFile::normalize`] for a settings type `T`.
pub fn round_trip<T: serde::de::DeserializeOwned + Serialize>(
    content: &Value,
) -> Result<Value, String> {
    let typed: T = serde_json::from_value(content.clone()).map_err(|error| error.to_string())?;
    serde_json::to_value(typed).map_err(|error| error.to_string())
}

/// Which way `edit` of `file` moves the rules, given the file in force. The time stamp a
/// program writes (`updated_at`) moves nothing.
pub fn direction(file: &SettingsFile, edit: &Edit, in_force: &Value) -> Direction {
    let path: Vec<&str> = edit.path().iter().map(String::as_str).collect();
    if path.as_slice() == ["updated_at"] {
        return Direction::Neutral;
    }
    (file.direction)(&path, edit, in_force)
}

/// The item of `file` the setting at `path` belongs to: the paths of the item's settings, or
/// `path` alone when no item names it.
pub fn item_of(file: &SettingsFile, path: &[String]) -> Vec<Vec<String>> {
    let holds = |setting: &&[&str]| {
        path.len() >= setting.len() && path.iter().zip(setting.iter()).all(|(own, key)| own == key)
    };
    file.items
        .iter()
        .find(|item| item.iter().any(holds))
        .map_or_else(
            || vec![path.to_vec()],
            |item| {
                item.iter()
                    .map(|setting| setting.iter().map(|key| key.to_string()).collect())
                    .collect()
            },
        )
}

/// `edits` of `file` in two: those that take effect at once and those that are scheduled. The
/// edits of one item ([`item_of`]) stay together: at once when none of them is looser,
/// otherwise all scheduled.
pub fn split(file: &SettingsFile, edits: Vec<Edit>, in_force: &Value) -> (Vec<Edit>, Vec<Edit>) {
    let looser_items: Vec<Vec<Vec<String>>> = edits
        .iter()
        .filter(|edit| is_looser(file, edit, &edits, in_force))
        .map(|edit| item_of(file, edit.path()))
        .collect();
    edits
        .into_iter()
        .partition(|edit| !looser_items.contains(&item_of(file, edit.path())))
}

/// `edits` of `file`, one group per item ([`item_of`]), in the order the items first appear.
pub fn by_item(file: &SettingsFile, edits: Vec<Edit>) -> Vec<Vec<Edit>> {
    let mut groups: Vec<(Vec<Vec<String>>, Vec<Edit>)> = Vec::new();
    for edit in edits {
        let item = item_of(file, edit.path());
        match groups.iter_mut().find(|(known, _)| *known == item) {
            Some((_, group)) => group.push(edit),
            None => groups.push((item, vec![edit])),
        }
    }
    groups.into_iter().map(|(_, group)| group).collect()
}

/// Whether `edit`, one of `edits`, makes the rules looser; an edit of a [`WholeList`] is judged
/// by what all the edits of that list make of it.
fn is_looser(file: &SettingsFile, edit: &Edit, edits: &[Edit], in_force: &Value) -> bool {
    let list = file
        .whole_lists
        .iter()
        .find(|list| edit.path().iter().eq(list.path.iter()));
    let Some(list) = list else {
        return direction(file, edit, in_force) == Direction::Looser;
    };
    let of_list: Vec<Edit> = edits
        .iter()
        .filter(|other| other.path() == edit.path())
        .cloned()
        .collect();
    let mut wanted = in_force.clone();
    apply(&mut wanted, &of_list);
    !(list.no_looser)(
        &lookup(in_force, edit.path()),
        &lookup(&wanted, edit.path()),
        in_force,
    )
}

/// The number the edit sets, if it sets one.
pub fn new_number(edit: &Edit) -> Option<f64> {
    match edit {
        Edit::Set { value, .. } => value.as_f64(),
        _ => None,
    }
}

/// The number the edited field holds now, if it holds one.
pub fn old_number(edit: &Edit, in_force: &Value) -> Option<f64> {
    lookup(in_force, edit.path()).as_f64()
}

/// A smaller number is stricter (fewer strikes, shorter grants).
pub fn smaller_is_stricter(edit: &Edit, in_force: &Value) -> Direction {
    match (old_number(edit, in_force), new_number(edit)) {
        (Some(old_value), Some(new_value)) if new_value <= old_value => Direction::Stricter,
        _ => Direction::Looser,
    }
}

/// A larger number is stricter (more confirmations, more time between them).
pub fn larger_is_stricter(edit: &Edit, in_force: &Value) -> Direction {
    match (old_number(edit, in_force), new_number(edit)) {
        (Some(old_value), Some(new_value)) if new_value >= old_value => Direction::Stricter,
        _ => Direction::Looser,
    }
}

/// Turning the switch on is stricter.
pub fn true_is_stricter(edit: &Edit) -> Direction {
    match edit {
        Edit::Set { value, .. } if value.as_bool() == Some(true) => Direction::Stricter,
        _ => Direction::Looser,
    }
}

/// Turning the switch off is stricter.
pub fn false_is_stricter(edit: &Edit) -> Direction {
    match edit {
        Edit::Set { value, .. } if value.as_bool() == Some(false) => Direction::Stricter,
        _ => Direction::Looser,
    }
}

/// Taking items out of the list is stricter (an allow list).
pub fn removing_is_stricter(edit: &Edit) -> Direction {
    match edit {
        Edit::RemoveItems { .. } => Direction::Stricter,
        _ => Direction::Looser,
    }
}

/// Putting items into the list is stricter (a block list).
pub fn adding_is_stricter(edit: &Edit) -> Direction {
    match edit {
        Edit::AddItems { .. } => Direction::Stricter,
        _ => Direction::Looser,
    }
}

/// The value at `path` in `file`, or `null`.
pub fn lookup(file: &Value, path: &[String]) -> Value {
    let mut current = file;
    for key in path {
        match current.get(key) {
            Some(child) => current = child,
            None => return Value::Null,
        }
    }
    current.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diff_then_apply_reproduces_the_new_file() {
        let before = json!({
            "always_allow": ["a.exe", "b.exe"],
            "strikes_to_block": 2,
            "todos": [{ "id": "t1", "title": "one" }, { "id": "t2", "title": "two" }],
            "instructions": { "pick": "" },
        });
        let after = json!({
            "always_allow": ["b.exe", "c.exe"],
            "strikes_to_block": 1,
            "todos": [{ "id": "t2", "title": "two!" }, { "id": "t3", "title": "three" }],
            "instructions": { "pick": "mine" },
            "model": "m",
        });
        let edits = diff(&before, &after);
        let mut applied = before.clone();
        apply(&mut applied, &edits);
        // Sets and keyed lists keep their own order; compare as sets.
        assert_eq!(applied["strikes_to_block"], 1);
        assert_eq!(applied["instructions"]["pick"], "mine");
        assert_eq!(applied["model"], "m");
        let mut allow: Vec<_> = applied["always_allow"].as_array().unwrap().clone();
        allow.sort_by_key(|item| item.to_string());
        assert_eq!(allow, [json!("b.exe"), json!("c.exe")]);
        let titles: Vec<_> = applied["todos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|todo| todo["title"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(titles, ["two!", "three"]);
        assert!(diff(&after, &after).is_empty());
    }

    #[test]
    fn a_merge_sets_only_its_fields_and_adds_the_base_when_missing() {
        let mut file = json!({ "todos": [{ "id": "t1", "title": "one", "notes": "kept" }] });
        let mut changed_fields = Map::new();
        changed_fields.insert("title".into(), json!("one!"));
        apply(
            &mut file,
            &[
                Edit::MergeListItem {
                    path: vec!["todos".into()],
                    id: "t1".into(),
                    changed_fields: changed_fields.clone(),
                    base: None,
                },
                Edit::MergeListItem {
                    path: vec!["todos".into()],
                    id: "gone".into(),
                    changed_fields: changed_fields.clone(),
                    base: None,
                },
                Edit::MergeListItem {
                    path: vec!["todos".into()],
                    id: "old".into(),
                    changed_fields,
                    base: Some(json!({ "id": "old", "title": "x", "notes": "n" })),
                },
            ],
        );
        assert_eq!(
            file["todos"],
            json!([
                { "id": "t1", "title": "one!", "notes": "kept" },
                { "id": "old", "title": "one!", "notes": "n" }
            ])
        );
    }
}
