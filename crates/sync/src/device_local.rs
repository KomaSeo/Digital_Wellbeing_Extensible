//! Responsibility: Name the parts of shared documents that stay on each device, and take them
//! out of (or put them back into) a document.
//!
//! - `ai_focus.json`: the `api_key` value (the owner wants one Anthropic API key per device),
//!   and `visible_runs` (an install or uninstall shown on this device's screen; its request
//!   and installer copy exist only here, see `system_care::visible`);
//! - `settings_reservations.json`: scheduled updates that change one of those fields (they are
//!   applied on the device that scheduled them).

use serde_json::Value;

/// The fields of `ai_focus.json` that stay on each device.
const DEVICE_FIELDS: [&str; 2] = ["api_key", "visible_runs"];

/// Does `value` hold an edit whose `path` starts with a device field? (Any edit format.)
fn touches_device_field(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.get("path")
                .and_then(Value::as_array)
                .and_then(|path| path.first())
                .and_then(Value::as_str)
                .is_some_and(|field| DEVICE_FIELDS.contains(&field))
                || map.values().any(touches_device_field)
        }
        Value::Array(items) => items.iter().any(touches_device_field),
        _ => false,
    }
}

fn is_device_reservation(reservation: &Value) -> bool {
    reservation.get("name").and_then(Value::as_str) == Some("ai_focus")
        && reservation.get("edits").is_some_and(touches_device_field)
}

/// `document` without this device's own parts (what is sent and stored on the server).
pub fn shared_part(document_name: &str, document: &Value) -> Value {
    let mut shared = document.clone();
    match document_name {
        "ai_focus.json" => {
            if let Some(map) = shared.as_object_mut() {
                for field in DEVICE_FIELDS {
                    map.remove(field);
                }
            }
        }
        "settings_reservations.json" => {
            if let Some(scheduled) = shared.get_mut("scheduled").and_then(Value::as_array_mut) {
                scheduled.retain(|reservation| !is_device_reservation(reservation));
            }
        }
        _ => {}
    }
    shared
}

/// `shared` with this device's own parts taken from `local` (its file as it is now).
pub fn with_local_part(document_name: &str, shared: &Value, local: Option<&Value>) -> Value {
    let mut whole = shared.clone();
    let Some(local) = local else {
        return whole;
    };
    match document_name {
        "ai_focus.json" => {
            if let Some(map) = whole.as_object_mut() {
                for field in DEVICE_FIELDS {
                    if let Some(value) = local.get(field) {
                        map.insert(field.into(), value.clone());
                    }
                }
            }
        }
        "settings_reservations.json" => {
            let own: Vec<Value> = local
                .get("scheduled")
                .and_then(Value::as_array)
                .map(|scheduled| {
                    scheduled
                        .iter()
                        .filter(|reservation| is_device_reservation(reservation))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if !own.is_empty() {
                if let Some(map) = whole.as_object_mut() {
                    let scheduled = map
                        .entry("scheduled")
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Some(scheduled) = scheduled.as_array_mut() {
                        scheduled.extend(own);
                    }
                }
            }
        }
        _ => {}
    }
    whole
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_api_key_and_its_scheduled_changes_stay_on_the_device() {
        let settings = json!({ "api_key": "sk-laptop", "model": "m" });
        assert_eq!(
            shared_part("ai_focus.json", &settings),
            json!({ "model": "m" })
        );
        let from_server = json!({ "model": "other" });
        assert_eq!(
            with_local_part("ai_focus.json", &from_server, Some(&settings)),
            json!({ "model": "other", "api_key": "sk-laptop" })
        );

        let key_change = json!({ "id": "r1", "name": "ai_focus",
            "edits": [{ "set": { "path": ["api_key"], "value": "sk-new" } }] });
        let rules_change = json!({ "id": "r2", "name": "planner",
            "edits": [{ "set": { "path": ["life_rules"], "value": "x" } }] });
        let reservations = json!({ "scheduled": [key_change, rules_change], "history": [] });
        let shared = shared_part("settings_reservations.json", &reservations);
        assert_eq!(shared["scheduled"], json!([rules_change]));
        let back = with_local_part("settings_reservations.json", &shared, Some(&reservations));
        assert_eq!(back["scheduled"], json!([rules_change, key_change]));
        // Other documents are shared whole.
        assert_eq!(shared_part("planner.json", &settings), settings);
    }

    #[test]
    fn visible_runs_and_their_scheduled_permissions_stay_on_the_device() {
        let label = "창을 보여 주고 설치: CSP_504w_setup.exe [v1]";
        let settings = json!({ "model": "m", "visible_runs": [label] });
        assert_eq!(
            shared_part("ai_focus.json", &settings),
            json!({ "model": "m" })
        );
        assert_eq!(
            with_local_part("ai_focus.json", &json!({ "model": "n" }), Some(&settings)),
            json!({ "model": "n", "visible_runs": [label] })
        );
        let permission = json!({ "id": "r3", "name": "ai_focus", "origin": "separate",
            "edits": [{ "op": "add_items", "path": ["visible_runs"], "items": [label] }] });
        let reservations = json!({ "scheduled": [permission], "history": [] });
        let shared = shared_part("settings_reservations.json", &reservations);
        assert_eq!(shared["scheduled"], json!([]));
        let back = with_local_part("settings_reservations.json", &shared, Some(&reservations));
        assert_eq!(back["scheduled"], json!([permission]));
    }
}
