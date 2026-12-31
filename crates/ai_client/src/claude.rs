//! Responsibility: Send structured-output requests to the Claude Messages API and parse the
//! replies, for every module that asks Claude something.

use crate::JudgeError;
use base64::Engine;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::time::Duration;
use tracing::warn;

const API_BASE: &str = "https://api.anthropic.com";

/// `https://api.anthropic.com`, or `DW_CLAUDE_API_URL` (the end-to-end test points it at a
/// local fake). On Windows the agent's environment is the SYSTEM service's, which only an
/// administrator can set.
fn api_base() -> String {
    std::env::var("DW_CLAUDE_API_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| API_BASE.to_string())
        .trim_end_matches('/')
        .to_string()
}
const API_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// Room for the answer: thinking counts against `max_tokens`, so more effort needs more.
pub fn max_tokens_for(effort: &str) -> u32 {
    match effort {
        "low" => 4096,
        "medium" => 8192,
        "high" => 16384,
        _ => 32000,
    }
}

/// Responsibility: Name one model the Models API lists.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
}

/// Responsibility: Hold the HTTP agent, API key and model; build request bodies and send them.
pub struct ClaudeClient {
    agent: ureq::Agent,
    api_key: String,
    model: String,
}

impl ClaudeClient {
    pub fn new(api_key: String, model: String) -> Self {
        // A proxy from the environment is used, except for a local stand-in API.
        let base_url = api_base();
        let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
            .iter()
            .any(|prefix| base_url.starts_with(prefix));
        let agent = https_certificate::agent_builder()
            .timeout(Duration::from_secs(300))
            .try_proxy_from_env(!local)
            .build();
        Self {
            agent,
            api_key,
            model,
        }
    }

    /// The models the key can use (the Models API, free), newest first. Changes nothing
    /// about the connection's state.
    pub fn list_models(&self) -> Result<Vec<ModelInfo>, JudgeError> {
        let mut models = Vec::new();
        let mut after: Option<String> = None;
        // A few pages of 100 at most.
        for _ in 0..5 {
            let mut request = self
                .agent
                .get(&format!("{}/v1/models", api_base()))
                .query("limit", "100")
                .set("x-api-key", &self.api_key)
                .set("anthropic-version", API_VERSION);
            if let Some(last_id) = &after {
                request = request.query("after_id", last_id);
            }
            let page: Value = match request.call() {
                Ok(response) => response
                    .into_json()
                    .map_err(|error| JudgeError::BadResponse(error.to_string()))?,
                Err(ureq::Error::Status(status, response)) => {
                    return Err(JudgeError::Api {
                        status,
                        body: response.into_string().unwrap_or_default(),
                    })
                }
                Err(error) => return Err(JudgeError::Transport(error.to_string())),
            };
            models.extend(
                page["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|model| {
                        Some(ModelInfo {
                            id: model["id"].as_str()?.to_string(),
                            display_name: model["display_name"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                        })
                    }),
            );
            match (page["has_more"].as_bool(), page["last_id"].as_str()) {
                (Some(true), Some(last_id)) => after = Some(last_id.to_string()),
                _ => break,
            }
        }
        Ok(models)
    }

    /// Whether the API knows `model` (the Models API, free): `Ok(false)` for 404. Changes
    /// nothing about the connection's state, so a candidate model can be checked before it
    /// is in force.
    pub fn model_exists(&self, model: &str) -> Result<bool, JudgeError> {
        let url = format!("{}/v1/models/{}", api_base(), model);
        match self
            .agent
            .get(&url)
            .set("x-api-key", &self.api_key)
            .set("anthropic-version", API_VERSION)
            .call()
        {
            Ok(_) => Ok(true),
            Err(ureq::Error::Status(404, _)) => Ok(false),
            Err(ureq::Error::Status(status, response)) => Err(JudgeError::Api {
                status,
                body: response.into_string().unwrap_or_default(),
            }),
            Err(error) => Err(JudgeError::Transport(error.to_string())),
        }
    }

    /// Check the key and the model name without spending tokens: look the
    /// model up in the Models API (401 = bad key, 404 = unknown model).
    pub fn check(&self) -> Result<(), JudgeError> {
        let url = format!("{}/v1/models/{}", api_base(), self.model);
        match self
            .agent
            .get(&url)
            .set("x-api-key", &self.api_key)
            .set("anthropic-version", API_VERSION)
            .call()
        {
            Ok(_) => {
                crate::connection::report_models_ok();
                Ok(())
            }
            Err(ureq::Error::Status(status, response)) => {
                let error = JudgeError::Api {
                    status,
                    body: response.into_string().unwrap_or_default(),
                };
                crate::connection::report_error(&error);
                Err(error)
            }
            Err(error) => {
                let error = JudgeError::Transport(error.to_string());
                crate::connection::report_error(&error);
                Err(error)
            }
        }
    }

    /// Send the smallest message there is, to learn whether the account can pay for calls
    /// again (the Models API of [`Self::check`] answers even without credit).
    pub fn ping(&self) -> Result<(), JudgeError> {
        let mut body = json!({
            "model": self.model,
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": "ping" }],
        });
        if takes_effort(&self.model) {
            body["output_config"] = json!({ "effort": "low" });
        }
        if supports_server_fallback(&self.model) {
            body["fallbacks"] = json!("default");
        }
        self.send("connection check", &body).map(|_| ())
    }

    /// Request body: one user turn, response constrained to `schema` (structured
    /// outputs), so the reply is always JSON matching it. In debug builds (the tests) a
    /// schema with a keyword the API refuses ([`schema_problems`]) stops here.
    pub fn body(&self, system: &str, content: Vec<Value>, schema: Value, effort: &str) -> Value {
        debug_assert!(
            schema_problems(&schema).is_empty(),
            "the API would refuse this schema: {:?}",
            schema_problems(&schema)
        );
        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens_for(effort),
            "system": system,
            "output_config": {
                "effort": effort,
                "format": { "type": "json_schema", "schema": schema },
            },
            "messages": [{ "role": "user", "content": content }],
        });
        if !takes_effort(&self.model) {
            if let Some(output) = body["output_config"].as_object_mut() {
                output.remove("effort");
            }
        }
        if supports_server_fallback(&self.model) {
            body["fallbacks"] = json!("default");
        }
        body
    }

    /// Send and deserialize the structured reply into `T`. The reply's token usage is
    /// recorded under `purpose` ("focus check", "planner pick", ...; see `usage.rs`).
    pub fn structured<T: DeserializeOwned>(
        &self,
        purpose: &str,
        system: &str,
        content: Vec<Value>,
        schema: Value,
        effort: &str,
    ) -> Result<T, JudgeError> {
        let body = self.body(system, content, schema, effort);
        self.usable_answer(purpose, &body).map(|(answer, _)| answer)
    }

    /// Send `body` and read its answer, asking once more when the answer is broken
    /// ([`ask_again_when_broken`]).
    fn usable_answer<T: DeserializeOwned>(
        &self,
        purpose: &str,
        body: &Value,
    ) -> Result<(T, crate::states::StateChanges), JudgeError> {
        let schema = &body["output_config"]["format"]["schema"];
        ask_again_when_broken(purpose, schema, || self.send(purpose, body))
    }

    /// [`Self::structured`] for one kind of AI call, with the temporary states: the states in
    /// force go into the question (each with what it asks of `call`), the answer may add or
    /// end states, and those changes are made before the answer is returned. Without an
    /// installed state book this is [`Self::structured`].
    pub fn structured_for<T: DeserializeOwned>(
        &self,
        call: crate::states::AiCall,
        purpose: &str,
        system: &str,
        content: Vec<Value>,
        schema: Value,
        effort: &str,
    ) -> Result<T, JudgeError> {
        let (answer, changes) =
            self.structured_with_states(call, purpose, system, content, schema, effort)?;
        if !changes.is_empty() {
            let cap = crate::states::max_minutes();
            crate::states::update(|book| book.apply(&changes, call, cap, chrono::Utc::now()));
        }
        Ok(answer)
    }

    /// [`Self::structured_for`] without making the changes: the answer and the state changes it
    /// asks for, for a caller that decides later whether this answer counts (the window check
    /// asks up to three models and only the deciding answer's changes are made).
    pub fn structured_with_states<T: DeserializeOwned>(
        &self,
        call: crate::states::AiCall,
        purpose: &str,
        system: &str,
        mut content: Vec<Value>,
        schema: Value,
        effort: &str,
    ) -> Result<(T, crate::states::StateChanges), JudgeError> {
        use crate::states;
        if states::installed().is_none() {
            return self
                .structured(purpose, system, content, schema, effort)
                .map(|answer| (answer, states::StateChanges::default()));
        }
        let now = chrono::Utc::now();
        let in_force = states::active(now);
        content.push(text_block(states::section_for(
            call,
            &in_force,
            states::max_minutes(),
        )));
        let system = format!("{system}\n\n{}", states::INSTRUCTIONS);
        let body = self.body(
            &system,
            content,
            states::schema_with_changes(schema),
            effort,
        );
        self.usable_answer(purpose, &body)
    }

    /// The model every request of this client uses.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Send a whole Messages API request `body` and return the response as it came, after
    /// recording its token usage under `purpose`. The caller checks the stop reason.
    pub fn send(&self, purpose: &str, body: &Value) -> Result<Value, JudgeError> {
        let mut call = self
            .agent
            .post(&format!("{}/v1/messages", api_base()))
            .set("x-api-key", &self.api_key)
            .set("anthropic-version", API_VERSION)
            .set("content-type", "application/json");
        if body.get("fallbacks").is_some() {
            call = call.set("anthropic-beta", FALLBACK_BETA);
        }
        let response: Value = match call.send_json(body) {
            Ok(http_response) => http_response
                .into_json()
                .map_err(|error| JudgeError::BadResponse(error.to_string()))?,
            Err(ureq::Error::Status(status, error_response)) => {
                let body = error_response.into_string().unwrap_or_default();
                let error = JudgeError::Api { status, body };
                crate::connection::report_error(&error);
                return Err(error);
            }
            Err(error) => {
                let error = JudgeError::Transport(error.to_string());
                crate::connection::report_error(&error);
                return Err(error);
            }
        };
        crate::connection::report_message_ok();
        // Before parsing: a refused or cut-off reply is billed too.
        crate::usage::record(purpose, &self.model, &response);
        Ok(response)
    }
}

pub fn text_block(text: impl Into<String>) -> Value {
    json!({ "type": "text", "text": text.into() })
}

pub fn jpeg_block(jpeg: &[u8]) -> Value {
    json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": "image/jpeg",
            "data": base64::engine::general_purpose::STANDARD.encode(jpeg),
        }
    })
}

/// Does `model` take `output_config.effort`? The Claude 4.5 models but Opus refuse it, and the
/// user may choose any model on the list.
fn takes_effort(model: &str) -> bool {
    !["claude-haiku-4-5", "claude-sonnet-4-5"]
        .iter()
        .any(|without| model.starts_with(without))
}

/// Models that accept `fallbacks: "default"` on the Claude API.
pub fn supports_server_fallback(model: &str) -> bool {
    [
        "claude-fable-5-2",
        "claude-fable-5-1",
        "claude-opus-5-6",
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-sonnet-5-6",
        "claude-sonnet-5-5",
    ]
    .contains(&model)
}

/// Read the answer `send` brings, and call `send` once more when it is broken: cut off, not
/// the JSON asked for, or JSON whose texts are damaged ([`damage`]). The model now and then
/// writes such an answer, and the same question then gets a good one. The second answer
/// counts even when damaged; when there is none, a damaged first one does. A refusal or a
/// failed request is not asked again.
fn ask_again_when_broken<T: DeserializeOwned>(
    purpose: &str,
    schema: &Value,
    mut send: impl FnMut() -> Result<Value, JudgeError>,
) -> Result<(T, crate::states::StateChanges), JudgeError> {
    type Read<T> = (T, crate::states::StateChanges);
    let mut attempt = || -> Result<(Read<T>, Option<String>), JudgeError> {
        let mut answer: Value = parse_structured(&send()?)?;
        let problem = damage(&answer, schema);
        let changes = crate::states::take_changes(&mut answer);
        let answer = serde_json::from_value(answer)
            .map_err(|error| JudgeError::BadResponse(error.to_string()))?;
        Ok(((answer, changes), problem))
    };
    let first = attempt();
    let problem = match &first {
        Ok((_, Some(problem))) => problem.clone(),
        Err(error @ (JudgeError::Truncated | JudgeError::BadResponse(_))) => error.to_string(),
        Ok((_, None)) | Err(_) => return first.map(|(read, _)| read),
    };
    warn!("{purpose}: a broken answer, asking again: {problem}");
    attempt().or(first).map(|(read, _)| read)
}

/// Answer fields that always say something.
const NEVER_EMPTY: &[&str] = &["reply", "task"];

/// What is wrong with the texts of an answer that is valid JSON; `None` when nothing is.
/// Seen from the real API: a field's name in place of its text, the rest of the JSON written
/// into a text, one sentence over and over, an empty reply.
fn damage(answer: &Value, schema: &Value) -> Option<String> {
    let mut names = std::collections::BTreeSet::new();
    let mut choices = std::collections::BTreeSet::new();
    collect_names(schema, &mut names, &mut choices);
    // A word the answer may choose is no sign of damage.
    names.retain(|name| !choices.contains(name));
    damaged_text("", answer, &names)
}

fn collect_names<'schema>(
    schema: &'schema Value,
    names: &mut std::collections::BTreeSet<&'schema str>,
    choices: &mut std::collections::BTreeSet<&'schema str>,
) {
    if let Some(properties) = schema["properties"].as_object() {
        for (name, property) in properties {
            names.insert(name);
            collect_names(property, names, choices);
        }
    }
    if let Some(values) = schema["enum"].as_array() {
        choices.extend(values.iter().filter_map(Value::as_str));
    }
    if schema["items"].is_object() {
        collect_names(&schema["items"], names, choices);
    }
}

fn damaged_text(
    field: &str,
    value: &Value,
    names: &std::collections::BTreeSet<&str>,
) -> Option<String> {
    const TAIL_CHARS: usize = 20;
    match value {
        Value::Object(fields) => fields
            .iter()
            .find_map(|(name, inner)| damaged_text(name, inner, names)),
        Value::Array(items) => items
            .iter()
            .find_map(|inner| damaged_text(field, inner, names)),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return NEVER_EMPTY
                    .contains(&field)
                    .then(|| format!("`{field}` is empty"));
            }
            if names.contains(text) {
                return Some(format!("`{field}` holds the field name `{text}`"));
            }
            if names
                .iter()
                .any(|name| text.contains(&format!("\"{name}\":")))
            {
                return Some(format!("`{field}` holds JSON"));
            }
            let length = text.chars().count();
            let tail: String = text
                .chars()
                .skip(length.saturating_sub(TAIL_CHARS))
                .collect();
            (length >= 3 * TAIL_CHARS && text.matches(&tail).count() >= 3)
                .then(|| format!("`{field}` repeats itself"))
        }
        _ => None,
    }
}

/// Check the stop reason, then parse the answer as `T`.
///
/// The answer is the last `text` block after the last `fallback` block: with
/// server-side fallbacks, a declined first attempt can leave partial text
/// before the fallback model's answer. (The first block is usually an empty
/// `thinking` block, so `content[0]` is never the answer.)
pub fn parse_structured<T: DeserializeOwned>(response: &Value) -> Result<T, JudgeError> {
    match response["stop_reason"].as_str() {
        Some("refusal") => return Err(JudgeError::Refused),
        Some("max_tokens") => return Err(JudgeError::Truncated),
        _ => {}
    }
    let blocks = response["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let after_fallback = blocks
        .iter()
        .rposition(|block| block["type"] == "fallback")
        .map_or(0, |fallback_index| fallback_index + 1);
    let text = blocks[after_fallback..]
        .iter()
        .rev()
        .find(|block| block["type"] == "text")
        .and_then(|block| block["text"].as_str())
        .ok_or_else(|| JudgeError::BadResponse(format!("no text block: {response}")))?;
    serde_json::from_str(text).map_err(|error| JudgeError::BadResponse(format!("{error}: {text}")))
}

/// Keywords structured outputs refuse with a 400 ("For 'array' type, property 'maxItems' is
/// not supported"): number and text limits and array limits other than `minItems` 0 or 1.
/// The API's SDKs for other languages remove them before sending; this program sends the
/// schema as written, so it must not use them.
const UNSUPPORTED_SCHEMA_KEYWORDS: &[&str] = &[
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "maxItems",
    "uniqueItems",
    "contains",
    "minContains",
    "maxContains",
    "minProperties",
    "maxProperties",
    "patternProperties",
];

/// What in `schema` the API would refuse as a structured-output schema, as "path: problem"
/// lines (empty when it is fine). Every object must also say `additionalProperties: false`.
pub fn schema_problems(schema: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    collect_schema_problems(schema, "$", &mut problems);
    problems
}

fn collect_schema_problems(schema: &Value, path: &str, problems: &mut Vec<String>) {
    let Some(fields) = schema.as_object() else {
        return;
    };
    for keyword in UNSUPPORTED_SCHEMA_KEYWORDS {
        if fields.contains_key(*keyword) {
            problems.push(format!("{path}: `{keyword}` is not supported"));
        }
    }
    if fields
        .get("minItems")
        .is_some_and(|minimum| minimum.as_u64().is_none_or(|count| count > 1))
    {
        problems.push(format!("{path}: `minItems` may only be 0 or 1"));
    }
    if fields.get("type").and_then(Value::as_str) == Some("object")
        && fields.get("additionalProperties") != Some(&Value::Bool(false))
    {
        problems.push(format!(
            "{path}: an object needs `additionalProperties: false`"
        ));
    }
    if let Some(properties) = fields.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            collect_schema_problems(property, &format!("{path}.{name}"), problems);
        }
    }
    if let Some(items) = fields.get("items") {
        collect_schema_problems(items, &format!("{path}[]"), problems);
    }
    for list in ["anyOf", "allOf"] {
        for (index, choice) in fields
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            collect_schema_problems(choice, &format!("{path}.{list}[{index}]"), problems);
        }
    }
    for definitions in ["$defs", "definitions"] {
        for (name, definition) in fields
            .get(definitions)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            collect_schema_problems(
                definition,
                &format!("{path}.{definitions}.{name}"),
                problems,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_problems_finds_the_keywords_the_api_refuses() {
        // rc.114 sent `maxItems: 0` and every to-do review failed with a 400.
        let refused = json!({
            "type": "object",
            "properties": {
                "usage_rules": { "type": "array", "items": { "type": "string" }, "maxItems": 0 },
                "priority": { "type": "integer", "minimum": 1 },
                "maxItems": { "type": "string" },
                "list": { "type": "array", "items": { "type": "object", "properties": {} } }
            },
            "required": ["usage_rules"],
            "additionalProperties": false
        });
        assert_eq!(
            schema_problems(&refused),
            vec![
                "$.list[]: an object needs `additionalProperties: false`".to_string(),
                "$.priority: `minimum` is not supported".to_string(),
                "$.usage_rules: `maxItems` is not supported".to_string(),
            ]
        );
        // A property that is merely named like a keyword is fine, and so is `minItems: 1`.
        let fine = json!({
            "type": "object",
            "properties": {
                "maxItems": { "type": "array", "items": { "type": "string" }, "minItems": 1 }
            },
            "required": ["maxItems"],
            "additionalProperties": false
        });
        assert!(schema_problems(&fine).is_empty());
    }

    #[test]
    fn more_effort_leaves_more_room_for_the_answer() {
        let client = ClaudeClient::new("k".into(), "claude-opus-5-5".into());
        let low = client.body("s", vec![], json!({}), "low");
        let max = client.body("s", vec![], json!({}), "max");
        assert_eq!(low["output_config"]["effort"], "low");
        assert_eq!(max["output_config"]["effort"], "max");
        assert!(max["max_tokens"].as_u64() > low["max_tokens"].as_u64());
        // A model that refuses effort is not sent it.
        let old = ClaudeClient::new("k".into(), "claude-haiku-4-5".into());
        let body = old.body("s", vec![], json!({}), "low");
        assert!(body["output_config"].get("effort").is_none());
        assert!(body["output_config"].get("format").is_some());
    }
    use serde_json::json;

    #[derive(Debug, serde::Deserialize, PartialEq)]
    struct Answer {
        ok: bool,
    }

    #[test]
    fn answer_after_a_fallback_wins() {
        let response = json!({
            "stop_reason": "end_turn",
            "content": [
                { "type": "text", "text": "{\"ok\": fa" },
                { "type": "fallback", "from": {}, "to": {} },
                { "type": "thinking", "thinking": "" },
                { "type": "text", "text": "{\"ok\": true}" }
            ]
        });
        assert_eq!(
            parse_structured::<Answer>(&response).unwrap(),
            Answer { ok: true }
        );
    }

    /// The answers of the real API that broke the end-to-end test.
    #[test]
    fn a_broken_answer_is_asked_for_once_more() {
        let schema = json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["task", "rest"] },
                "task": { "type": "string" },
                "todo_id": { "type": "string" },
                "why": { "type": "string" },
            },
        });
        let answered = |answer: &Value| {
            json!({ "stop_reason": "end_turn", "content": [
            { "type": "text", "text": answer.to_string() }
        ] })
        };
        let good = json!({ "kind": "task", "task": "Write", "todo_id": "", "why": "Due today." });
        let with = |field: &str, text: &str| {
            let mut answer = good.clone();
            answer[field] = json!(text);
            answered(&answer)
        };
        let cut_off = json!({ "stop_reason": "max_tokens", "content": [] });
        let ask = |answers: Vec<Result<Value, JudgeError>>| {
            let mut answers = answers.into_iter();
            let mut sent = 0;
            let answer = ask_again_when_broken::<Value>("test", &schema, || {
                sent += 1;
                answers.next().expect("asked too often")
            });
            (answer.map(|(answer, _)| answer), sent)
        };

        let (answer, sent) = ask(vec![Ok(answered(&good))]);
        assert_eq!((answer.unwrap(), sent), (good.clone(), 1));
        for broken in [
            cut_off.clone(),
            with("task", "todo_id"),
            with("task", ""),
            with("why", "It is due.\"}],\"why\":\"The report is"),
            with("why", &"It is your only open to-do, due soon.".repeat(4)),
        ] {
            let (answer, sent) = ask(vec![Ok(broken), Ok(answered(&good))]);
            assert_eq!((answer.unwrap(), sent), (good.clone(), 2));
        }
        // Twice broken: what can be read counts, else the error.
        let (answer, _) = ask(vec![Ok(with("task", "todo_id")), Ok(cut_off.clone())]);
        assert_eq!(answer.unwrap()["task"], "todo_id");
        let (answer, sent) = ask(vec![Ok(cut_off.clone()), Ok(cut_off)]);
        assert!(matches!(answer, Err(JudgeError::Truncated)));
        assert_eq!(sent, 2);
        // A refusal or a lost connection is not a broken answer.
        for error in [JudgeError::Refused, JudgeError::Transport("lost".into())] {
            assert_eq!(ask(vec![Err(error)]).1, 1);
        }
    }

    #[test]
    fn truncated_answer_is_its_own_error() {
        let response = json!({ "stop_reason": "max_tokens", "content": [] });
        assert!(matches!(
            parse_structured::<Answer>(&response),
            Err(JudgeError::Truncated)
        ));
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    /// Needs network access: `cargo test -p ai_window_check -- --ignored`.
    #[test]
    #[ignore]
    fn a_bogus_key_is_rejected_by_the_api() {
        let error = ClaudeClient::new("sk-ant-bogus".into(), "claude-opus-5-5".into())
            .check()
            .unwrap_err();
        assert!(
            matches!(error, JudgeError::Api { status: 401, .. }),
            "{error}"
        );
    }
}
