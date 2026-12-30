//! Responsibility: Offer the user's AI assistants (Claude Desktop through the MCP server, and
//! the AI assistant tab of the Focus app) the same tools, each a call to [`crate::user_api`].
//!
//! Every tool does only what the Focus app can do, so an assistant gains no power the user
//! does not already have. The app's own AI decides every proposal and change request.
//! Setup and tool reference (Korean): `docs/claude_desktop.md`, `docs/assistant.md`.

use crate::user_api::Status;
use serde_json::{json, Value};

pub const INSTRUCTIONS: &str = "\
Tools for the user's Digital Wellbeing app on this PC. The app assigns the user's work \
from a to-do list and blocks apps and websites the assigned task does not need. These \
tools can show the list and the current task, propose a to-do, ask to change the \
current task, and schedule an update of the settings. The app's own AI decides every \
proposal and change request against rules the account owner set. When a proposal or \
request is rejected, tell the user the reason; do not retry it in other words. The \
user never chooses what to work on next, not even through you: the app's AI does. When \
they do not want what is offered, send request_change with change \"repick\" and their \
reason, not a task of your or their choosing. When the task's time is up, the app \
accepts only a report (request_change done or not_finished); the next task comes when \
the user asks for it (get_my_task). Appointments (add_appointment; the app's AI accepts \
them by the owner's appointment rules) replace the task at their time. A \
scheduled settings update takes effect only after the user confirms it in the app as often \
and as far apart as the settings say (planner's confirmations; by default three times, two \
days apart); tell the user that, and never press them to confirm.";

/// Responsibility: Reach the agent (the real one in production, a fake in tests).
pub type Agent<'a> = &'a dyn Fn(&str, Value) -> Result<Value, String>;

/// Call an agent method whose answer is the [`Status`].
fn status_from(agent: Agent, method: &str, params: Value) -> Result<Status, String> {
    serde_json::from_value(agent(method, params)?).map_err(|error| error.to_string())
}

pub fn tools() -> Value {
    json!([
        {
            "name": "get_status",
            "description": "Whether the AI checks (daily wellbeing) are on, the task assigned now, the open to-dos (id, title, deadline, priority, whether the user added it), recent to-do changes and change requests with the app's answers, and what is blocked.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "propose_todo",
            "description": "Propose a to-do for the user's list. The app's own AI approves or rejects it against the account owner's life rules; only approved to-dos join the list, at once. The to-do is saved as you send it (the app fills nothing in), so give notes, a deadline, a priority and an estimate when the user's words make them clear, and leave them out otherwise. Use the user's own words for the title; do not inflate deadline or priority.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short title, e.g. \"Reply to the advisor's email\"" },
                    "notes": { "type": "string", "description": "What done means, which apps or sites it needs" },
                    "deadline": { "type": "string", "description": "YYYY-MM-DD, or YYYY-MM-DD HH:MM when it is due by a time of day" },
                    "priority": { "type": "integer", "minimum": 1, "maximum": 5, "description": "1 low .. 5 urgent (default 3)" },
                    "estimate_minutes": { "type": "integer", "minimum": 1 },
                    "repeat": { "type": "boolean", "description": "A routine (sleep, getting ready, exercise) that stays on the list when finished" },
                    "reason": { "type": "string", "description": "Why it belongs on the list (optional)" }
                },
                "required": ["title"]
            }
        },
        {
            "name": "change_todo",
            "description": "Ask to edit or remove an open to-do (ids from get_status). In the setup stage (the settings are not protected yet) the change takes effect at once without review. Once they are protected, the app's AI reviews the reason against the owner's life rules; an approved change takes effect at once. For an edit, give only the fields that change. When the AI says no, tell the user its reason; only the user, in the app, can push a rejected change through.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "todo_id": { "type": "string" },
                    "remove": { "type": "boolean", "description": "true to remove it" },
                    "title": { "type": "string" },
                    "notes": { "type": "string" },
                    "deadline": { "type": "string", "description": "YYYY-MM-DD, or YYYY-MM-DD HH:MM when it is due by a time of day" },
                    "priority": { "type": "integer", "minimum": 1, "maximum": 5 },
                    "estimate_minutes": { "type": "integer", "minimum": 1 },
                    "repeat": { "type": "boolean", "description": "Make it a routine (true) or a one-off (false)" },
                    "reason": { "type": "string", "description": "The user's reason, in their words" }
                },
                "required": ["todo_id", "reason"]
            }
        },
        {
            "name": "add_appointment",
            "description": "Ask to add an appointment: something fixed at a clock time (meeting someone, a class, a doctor). From its start to its end it replaces whatever task runs, and nothing else is assigned. The app's AI accepts or rejects it by the owner's appointment rules; work or leisure that could happen any time belongs on the to-do list instead. Times are the user's local time (see now_local in get_status).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "start": { "type": "string", "description": "Local time, YYYY-MM-DD HH:MM" },
                    "end": { "type": "string", "description": "Local time, YYYY-MM-DD HH:MM" },
                    "notes": { "type": "string", "description": "With whom, where" },
                    "repeat_weekdays": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 6 }, "description": "Optional: the weekdays it repeats on every week from the start's day on, at the same time (0 = Monday ... 6 = Sunday). Leave out for an appointment that takes place once." },
                    "reason": { "type": "string", "description": "Optional" }
                },
                "required": ["title", "start", "end"]
            }
        },
        {
            "name": "remove_appointment",
            "description": "Remove an appointment (ids from get_status). Needs no review. The id of one day of a repeating appointment (it ends in @YYYY-MM-DD) skips only that day; the id without the date removes every day.",
            "inputSchema": {
                "type": "object",
                "properties": { "appointment_id": { "type": "string" } },
                "required": ["appointment_id"]
            }
        },
        {
            "name": "get_my_task",
            "description": "The user's \"할 일 받기\": when nothing is assigned the app's AI offers one or a few to-dos that fit now (\"offered\"), and the user starts one of them in the app's Work tab; no time runs until then, and you cannot pick for them. Otherwise it returns the current task. Until the user asks, every app is locked (once the settings are protected). Refused when the current task's time is up and the user has not reported yet.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "request_change",
            "description": "Report on the running task, or on what is offered. While a task runs (until its planned end, \"until\" in get_status, and after it): done (reviewed by the app's AI in strict mode, unless the owner turned that review off), not_finished (stop; the to-do stays on the list, no review), extend (more minutes, reviewed). Once the end has passed (report_due in get_status), no new task comes before one of them is sent; afterwards nothing is assigned until the user asks again (get_my_task). While to-dos are offered and none is started (\"offered\" in get_status): already_done (that offered to-do had been done elsewhere; give its todo_id), changed (that offered to-do itself changed or is no longer needed, as the reason says: the app's AI edits or removes it; give its todo_id), repick (something else than what is offered: the app's AI weighs the reason and offers anew, maybe the same; the user never chooses the next task).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "change": { "type": "string", "enum": ["done", "not_finished", "extend", "already_done", "changed", "repick"] },
                    "todo_id": { "type": "string", "description": "For already_done and changed: the offered to-do's id (offered.candidates in get_status)" },
                    "minutes": { "type": "integer", "minimum": 5, "maximum": 240, "description": "For extend: how many more minutes the user asks for" },
                    "reason": { "type": "string", "description": "The user's reason, in their words" }
                },
                "required": ["change", "reason"]
            }
        },
        {
            "name": "request_access",
            "description": "Ask the app's AI to allow a blocked app or website for a purpose (the same as the Blocking tab of the app). The AI checks the purpose against the current task and the owner's life rules. When approved, the blocks of that app or site are lifted and the purpose becomes a temporary state (at most a day): for that time any app or website used for the purpose is allowed, and the window check ends the state if the user uses it for something else. Only works while daily wellbeing (the AI checks) is on.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["app", "site"] },
                    "target": { "type": "string", "description": "For app: the process name, e.g. \"spotify.exe\". For site: a word in the tab title, e.g. \"youtube\"" },
                    "minutes": { "type": "integer", "minimum": 1, "description": "Leave out: the app's AI decides how long the purpose needs. Give it only when the user named a length" },
                    "purpose": { "type": "string", "description": "What the user will use it for, in their words" }
                },
                "required": ["kind", "target", "purpose"]
            }
        },
        {
            "name": "program_update",
            "description": "Ask the app's service to update a program that needs administrator rights (KakaoTalk, for example). Only programs on the settings' list (updatable_programs, winget ids such as Kakao.KakaoTalk; see get_settings) can be updated; the service runs winget silently (and installs the program for every account when it is not installed), and the user never gets administrator rights. The update starts within seconds and may take minutes; its result shows in the app's Settings tab (시스템). Without an argument, it lists the programs and the recent results.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "The winget id from the list; leave out to only see the list and the recent results" }
                }
            }
        },
        {
            "name": "get_settings",
            "description": "Read the app's settings: whether they are protected, the files in force (policy: block lists; ai_focus: focus checks, without the API key; planner: to-dos, appointments, life_rules, appointment_rules, the owner's rules for adding, editing and removing to-dos (todo_add_rules, todo_edit_rules, todo_remove_rules), and instructions for the planner's AI, where an empty text means the built-in one), the built-in instructions, and the scheduled updates with their confirmations.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "schedule_settings_update",
            "description": "Change or schedule an update of one settings file: send the whole new file (start from get_settings). In the setup stage (the settings are not protected yet) every change takes effect at once, like the Settings tab's Apply. Once the settings are protected, the update takes effect only after the user answers \"is this update really right?\" with yes in the app as many times and as far apart as the planner file's confirmations say (settings_times answers, settings_interval_hours apart; by default three times, 2 hours apart; the first question comes one interval from now); one no rejects it. More answers or longer intervals are stricter; fewer or shorter are looser. Edits that make the rules stricter (blocking more, allowing less, checking more closely) take effect at once; each other item becomes a scheduled update of its own, with its own questions. All changes of one item of the settings (e.g. everything under cheat, or strict_hours, or one list) take effect together: when one of them is looser, the item's stricter ones are scheduled with it. Start from files_with_scheduled_updates in get_settings: leaving out an item's change that is already scheduled withdraws it, and changing that item again replaces its scheduled update and its confirmations start over (the other items' go on); tell the user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "enum": ["ai_focus", "planner"] },
                    "content": { "type": "object", "description": "The whole new file" }
                },
                "required": ["name", "content"]
            }
        }
    ])
}

/// The AI's decision on a to-do change, for the assistant.
fn todo_change_answer(status: &Status) -> Result<String, String> {
    let record = status
        .last_todo_change
        .as_ref()
        .ok_or("the agent did not answer")?;
    Ok(pretty(&json!({
        "approved": record.approved,
        "reply": record.reply,
        "ai_could_not_review": record.ai_failed,
        "todo": record.after.as_ref().or(record.before.as_ref()),
    })))
}

/// The AI's decision on an appointment, for the assistant.
fn appointment_answer(status: &Status) -> Result<String, String> {
    let record = status
        .last_todo_change
        .as_ref()
        .ok_or("the agent did not answer")?;
    Ok(pretty(&json!({
        "approved": record.approved,
        "reply": record.reply,
        "ai_could_not_review": record.ai_failed,
        "appointment": record.appointment,
        "overlaps_appointments_waiting_for_confirmation": record.overlaps_scheduled,
    })))
}

/// `2026-11-05 14:00` in local time (or an RFC 3339 time) as UTC.
fn local_time(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    let text = text.trim();
    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(time.with_timezone(&chrono::Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M"))
        .ok()?;
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|time| time.with_timezone(&chrono::Utc))
}

/// A scheduled update's edits as lines, leaving out any edit of the API key.
fn changes_without_key(edits: &Value) -> Vec<String> {
    let edits: Vec<machine::setting_edits::Edit> =
        serde_json::from_value(edits.clone()).unwrap_or_default();
    edits
        .iter()
        .filter(|edit| edit.path().first().map(String::as_str) != Some("api_key"))
        .map(machine::setting_edits::Edit::describe)
        .collect()
}

/// Run one tool; `Err` carries a message for the assistant (a tool error, not a protocol one).
/// `via` names the assistant in the logs ("claude desktop", "assistant").
pub fn call_tool(name: &str, arguments: &Value, agent: Agent, via: &str) -> Result<String, String> {
    match name {
        "get_status" => {
            status_from(agent, "status", json!({})).map(|status| pretty(&summary(&status)))
        }
        "propose_todo" => {
            let mut todo = json!({ "title": arguments["title"].as_str().unwrap_or_default() });
            for key in [
                "notes",
                "deadline",
                "priority",
                "estimate_minutes",
                "repeat",
            ] {
                if let Some(value) = arguments.get(key).filter(|value| !value.is_null()) {
                    put_field(&mut todo, key, value);
                }
            }
            let status = status_from(
                agent,
                "todo_change",
                json!({
                    "change": { "kind": "add", "todo": todo },
                    "reason": arguments["reason"].as_str().unwrap_or_default(),
                    "via": via,
                }),
            )?;
            todo_change_answer(&status)
        }
        "change_todo" => {
            let todo_id = arguments["todo_id"].as_str().ok_or("todo_id is required")?;
            let change = if arguments["remove"].as_bool() == Some(true) {
                json!({ "kind": "remove", "todo_id": todo_id })
            } else {
                let mut todo = json!({});
                for key in [
                    "title",
                    "notes",
                    "deadline",
                    "priority",
                    "estimate_minutes",
                    "repeat",
                ] {
                    if let Some(value) = arguments.get(key).filter(|value| !value.is_null()) {
                        put_field(&mut todo, key, value);
                    }
                }
                json!({ "kind": "edit", "todo_id": todo_id, "todo": todo })
            };
            let status = status_from(
                agent,
                "todo_change",
                json!({
                    "change": change,
                    "reason": arguments["reason"].as_str().unwrap_or_default(),
                    "via": via,
                }),
            )?;
            todo_change_answer(&status)
        }
        "add_appointment" => {
            let time = |key: &str| {
                local_time(arguments[key].as_str().unwrap_or_default())
                    .ok_or_else(|| format!("{key}: write the local time as YYYY-MM-DD HH:MM"))
            };
            let status = status_from(
                agent,
                "todo_change",
                json!({
                    "change": {
                        "kind": "add_appointment",
                        "appointment": {
                            "title": arguments["title"].as_str().unwrap_or_default(),
                            "notes": arguments["notes"].as_str().unwrap_or_default(),
                            "start": time("start")?,
                            "end": time("end")?,
                            "repeat_weekdays": arguments["repeat_weekdays"].as_array().cloned().unwrap_or_default(),
                        },
                    },
                    "reason": arguments["reason"].as_str().unwrap_or_default(),
                    "via": via,
                }),
            )?;
            appointment_answer(&status)
        }
        "remove_appointment" => {
            let appointment_id = arguments["appointment_id"]
                .as_str()
                .ok_or("appointment_id is required")?;
            let status = status_from(
                agent,
                "todo_change",
                json!({
                    "change": { "kind": "remove_appointment", "appointment_id": appointment_id },
                    "reason": "",
                    "via": via,
                }),
            )?;
            appointment_answer(&status)
        }
        "get_my_task" => status_from(agent, "assign", json!({})).map(|status| {
            let all = summary(&status);
            pretty(&json!({ "assignment": all["assignment"], "offered": all["offered"] }))
        }),
        "request_change" => {
            let request = match arguments["change"].as_str().unwrap_or_default() {
                "done" => json!({ "kind": "done" }),
                "already_done" => json!({ "kind": "already_done" }),
                "changed" => json!({ "kind": "changed" }),
                "not_finished" => json!({ "kind": "not_finished" }),
                "extend" => json!({
                    "kind": "extend",
                    "minutes": arguments["minutes"].as_u64().unwrap_or(30),
                }),
                "repick" => json!({ "kind": "repick" }),
                other => return Err(format!("unknown change '{other}'")),
            };
            let reason = arguments["reason"].as_str().unwrap_or_default();
            let status = status_from(
                agent,
                "request_change",
                json!({
                    "request": request,
                    "reason": reason,
                    "todo_id": arguments["todo_id"],
                }),
            )?;
            let decision = status
                .last_decision
                .clone()
                .ok_or("the agent did not answer")?;
            Ok(pretty(&json!({
                "approved": decision.approved,
                "reply": decision.reply,
                "assignment": summary(&status)["assignment"],
                "offered": summary(&status)["offered"],
            })))
        }
        "request_access" => {
            let target_text = arguments["target"].as_str().unwrap_or_default();
            let target = match arguments["kind"].as_str().unwrap_or_default() {
                "app" => json!({ "kind": "app", "process": target_text }),
                "site" => json!({ "kind": "site", "keyword": target_text }),
                other => return Err(format!("unknown kind '{other}'")),
            };
            let duration = match arguments["minutes"].as_u64() {
                Some(minutes) => json!({ "kind": "minutes", "minutes": minutes }),
                None => json!({ "kind": "ai_decides" }),
            };
            let status = status_from(
                agent,
                "request_access",
                json!({
                    "target": target,
                    "duration": duration,
                    "purpose": arguments["purpose"].as_str().unwrap_or_default(),
                }),
            )?;
            let entry = status.last_access.ok_or("the agent did not answer")?;
            let (approved, granted_minutes) = match &entry.event {
                ai_window_check::grants::GrantEvent::Requested {
                    approved,
                    granted_minutes,
                    ..
                } => (*approved, *granted_minutes),
                _ => (false, None),
            };
            Ok(pretty(&json!({
                "approved": approved,
                "reply": entry.message,
                "granted_minutes": granted_minutes,
                "target": entry.target,
            })))
        }
        "program_update" => {
            let care = match arguments["program"]
                .as_str()
                .filter(|program| !program.is_empty())
            {
                Some(program) => agent("program_update", json!({ "program": program }))?,
                None => agent("system_care_status", json!({}))?,
            };
            let recent: Vec<Value> = care["state"]["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .take(5)
                .map(|run| {
                    json!({
                        "program": run["program"],
                        "automatic": run["automatic"],
                        "finished_at": run["finished_at"],
                        "outcome": run["outcome"],
                        "message": run["message"],
                    })
                })
                .collect();
            Ok(pretty(&json!({
                "requested": arguments["program"],
                "programs": care["programs"],
                "waiting": care["pending"],
                "running": care["state"]["running"],
                "recent_results": recent,
            })))
        }
        "get_settings" => {
            let mut settings = agent("settings_get", json!({}))?;
            // The key stays with the app; schedule_settings_update keeps it.
            if let Some(ai_focus) = settings["files"]["ai_focus"].as_object_mut() {
                ai_focus.remove("api_key");
            }
            let scheduled: Vec<Value> = settings["reservations"]["scheduled"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|reservation| {
                    json!({
                        "id": reservation["id"],
                        "name": reservation["name"],
                        "via": reservation["via"],
                        "origin": reservation["origin"],
                        "scheduled_at": reservation["scheduled_at"],
                        "confirmations": reservation["approvals"].as_array().map_or(0, Vec::len),
                        "changes": changes_without_key(&reservation["edits"]),
                    })
                })
                .collect();
            // What the Settings tab shows: the files in force with their scheduled settings
            // updates applied. Scheduling a file is a change from this.
            let mut with_scheduled = settings["files"].clone();
            for reservation in settings["reservations"]["scheduled"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if reservation["origin"] != "settings" {
                    continue;
                }
                let Some(name) = reservation["name"].as_str() else {
                    continue;
                };
                let edits: Vec<machine::setting_edits::Edit> =
                    serde_json::from_value(reservation["edits"].clone()).unwrap_or_default();
                machine::setting_edits::apply(&mut with_scheduled[name], &edits);
            }
            if let Some(ai_focus) = with_scheduled["ai_focus"].as_object_mut() {
                ai_focus.remove("api_key");
            }
            Ok(pretty(&json!({
                "protected": settings["protected"],
                "files": settings["files"],
                "files_with_scheduled_updates": with_scheduled,
                "built_in_instructions": {
                    "pick": task_planner::PICK_PROMPT,
                    "change_review": task_planner::REVIEW_PROMPT,
                    "completion_review": task_planner::COMPLETION_PROMPT,
                    "todo_add_review": task_planner::TODO_ADD_PROMPT,
                    "todo_edit_review": task_planner::TODO_EDIT_PROMPT,
                    "todo_remove_review": task_planner::TODO_REMOVE_PROMPT,
                    "appointment_review": task_planner::APPOINTMENT_PROMPT,
                    "extension_review": task_planner::EXTENSION_PROMPT,
                },
                "scheduled_updates": scheduled,
                "recent_outcomes": settings["reservations"]["history"],
            })))
        }
        "schedule_settings_update" => {
            let name = arguments["name"].as_str().ok_or("name is required")?;
            let mut content = arguments["content"].clone();
            if !content.is_object() {
                return Err("content must be the whole settings file (an object)".into());
            }
            let current = agent("settings_get", json!({}))?;
            // In the setup stage the change takes effect at once, as the Settings tab's Apply
            // does: anyone may change anything then, so an assistant may as well.
            let protected = current["protected"] == json!(true);
            if name == ai_window_check::SETTINGS_FILE.name && content.get("api_key").is_none() {
                content["api_key"] = current["files"]["ai_focus"]["api_key"].clone();
            }
            let outcome = agent(
                "settings_put",
                json!({ "name": name, "content": content, "via": via }),
            )?;
            let numbers: task_planner::Confirmations =
                serde_json::from_value(current["files"]["planner"]["confirmations"].clone())
                    .unwrap_or_default();
            Ok(pretty(&json!({
                "scheduled": outcome,
                "note": if protected {
                    format!(
                        "Stricter edits are in force now; the others take effect only after the user confirms them in the app {} times, {} hours apart.",
                        numbers.settings_times(),
                        numbers.settings_interval_seconds() / 3600
                    )
                } else {
                    "Setup stage (the settings are not protected yet): every edit is in force now.".to_string()
                },
            })))
        }
        other => Err(format!("unknown tool '{other}'")),
    }
}

/// What the assistant needs from a status, without the verdict log and other noise.
pub fn summary(status: &Status) -> Value {
    let planner = status.planner.as_ref();
    json!({
        "now_local": chrono::Local::now().format("%Y-%m-%d %A %H:%M").to_string(),
        "daily_wellbeing_on": status.session_active,
        "focus_task": status.task,
        "planner_on": planner.is_some_and(|planner| planner.active),
        "assignment": planner.and_then(|planner| planner.assignment.as_ref()).map(|assignment| json!({
            "task": assignment.task,
            "why": assignment.why,
            "todo_id": assignment.todo_id,
            "since": assignment.at,
            "until": assignment.until,
            "appointment": assignment.appointment_id.is_some(),
        })),
        // Only the user picks one, in the app.
        "offered": planner.and_then(|planner| planner.choice.as_ref()).map(|choice| json!({
            "why": choice.why,
            "candidates": choice.candidates.iter().map(|candidate| json!({
                "todo_id": candidate.todo_id,
                "task": candidate.task,
                "why": candidate.why,
                "minutes": candidate.minutes,
            })).collect::<Vec<_>>(),
            "next": "The user picks one in the app (Work tab). You cannot pick for them.",
        })),
        "appointments": planner.map(|planner| planner.appointments.iter().map(|appointment| json!({
            "id": appointment.id,
            "title": appointment.title,
            "notes": appointment.notes,
            "start_local": appointment.start.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
            "end_local": appointment.end.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
            "repeat_weekdays": appointment.repeat_weekdays,
        })).collect::<Vec<_>>()),
        "report_due": planner.is_some_and(|planner| planner.report_due),
        "paused": planner.is_some_and(|planner| planner
            .assignment
            .as_ref()
            .is_some_and(|assignment| assignment.paused_since.is_some())),
        "all_apps_locked": status.lockdown.as_ref().map(|lockdown| &lockdown.reason),
        "open_todos": planner.map(|planner| {
            let outline = task_planner::outline::Outline::new(&planner.open_todos);
            planner.open_todos.iter().map(|todo| json!({
            "id": todo.id,
            "title": todo.title,
            // A group holds to-dos and is never assigned; "in" is the groups it sits in.
            "is_group": todo.group,
            "in": outline.path_text(&todo.id),
            "waits_for": outline
                .blockers(&todo.id)
                .iter()
                .map(|blocker| blocker.title.clone())
                .collect::<Vec<_>>(),
            "notes": todo.notes,
            "deadline": todo.deadline.map(|date| match todo.deadline_time {
                Some(time) => format!("{date} {}", time.format("%H:%M")),
                None => date.to_string(),
            }),
            "priority": todo.priority,
            "estimate_minutes": todo.estimate_minutes,
            "minutes_spent": planner.minutes_this_round.get(&todo.id),
            "routine": todo.repeat,
            "proposed_by_user": todo.proposed,
        })).collect::<Vec<_>>()
        }),
        "recent_todo_changes": planner.map(|planner| planner.recent_todo_changes.iter().map(|record| json!({
            "change": task_planner::change_summary(&record.change, record.before.as_ref()),
            "approved": record.approved,
            "ai_could_not_review": record.ai_failed,
            "reply": record.reply,
            "at": record.at,
        })).collect::<Vec<_>>()),
        "recent_change_requests": planner.map(|planner| planner.recent_requests.iter().map(|change_request| json!({
            "request": change_request.request,
            "reason": change_request.reason,
            "approved": change_request.approved,
            "reply": change_request.reply,
            "at": change_request.at,
        })).collect::<Vec<_>>()),
        "blocked": status.blocked.iter().map(|blocked_entry| json!({ "what": blocked_entry.key, "reason": blocked_entry.reason })).collect::<Vec<_>>(),
    })
}

pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// Put an argument of `propose_todo` or `change_todo` into the to-do sent to the agent: a
/// deadline "YYYY-MM-DD HH:MM" goes in as the date and its time of day.
fn put_field(todo: &mut Value, key: &str, value: &Value) {
    if key == "deadline" {
        if let Some((date, time)) = value.as_str().and_then(task_planner::parse_deadline_value) {
            todo["deadline"] = json!(date);
            todo["deadline_time"] = json!(time);
            return;
        }
    }
    todo[key] = value.clone();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// In the setup stage a settings change goes through (and is in force at once); once the
    /// settings are protected it still goes to the agent, which schedules what is looser.
    #[test]
    fn settings_can_be_changed_in_the_setup_stage_too() {
        for protected in [false, true] {
            let put = RefCell::new(Vec::new());
            let agent = |method: &str, params: Value| -> Result<Value, String> {
                match method {
                    "settings_get" => Ok(
                        json!({ "protected": protected, "files": { "ai_focus": { "api_key": "kept" } } }),
                    ),
                    "settings_put" => {
                        put.borrow_mut().push(params);
                        Ok(json!({ "applied": [], "scheduled": [] }))
                    }
                    other => Err(format!("unexpected {other}")),
                }
            };
            let reply = call_tool(
                "schedule_settings_update",
                &json!({ "name": "planner", "content": { "life_rules": "Rest on Sundays." } }),
                &agent,
                "test",
            )
            .unwrap();
            assert_eq!(put.borrow().len(), 1, "{reply}");
            assert_eq!(put.borrow()[0]["content"]["life_rules"], "Rest on Sundays.");
            assert_eq!(reply.contains("Setup stage"), !protected, "{reply}");
        }
    }
}
