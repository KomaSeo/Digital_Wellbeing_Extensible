//! Responsibility: Decide which devices may change what the others keep in strict mode: the ones
//! that hold the **rule key**, which a new device gets from an old one only after a wait.
//!
//! The owner's design: "서버에 수정에 필요한 공개키가 있고, 로컬에는 공개키와 암호키가 둘 다 있는
//! 거지. 그리고 새로운 디바이스가 들어오면, 기존 디바이스가 그 요청이 들어온 N시간 후에 암호키를
//! 반환해서 다른 디바이스에 전달". Without it, a computer whose administrator turns its clock could
//! join, skip the waiting of strict mode, and have the other computers take its rules.
//!
//! - The shared document `rule_key.json` ([`RuleKeyDocument`]) holds the public key, the requests
//!   of devices that wait, and the key sealed for the ones it was given to. The server only
//!   stores it.
//! - The private key stays in `sync_rule_key.json` ([`LocalRuleKey`]) of each device that has it.
//! - A device with the key signs every shared document it sends ([`sign`]). In strict mode a
//!   device with the key takes no document without a good signature ([`verify`]); it sends its
//!   own version back. A device without the key sends nothing but its request in strict mode;
//!   its changes stay on it and go out once it has the key.
//! - The wait is measured by the clock of the device that gives the key, from when *it* first
//!   saw the request. Out of strict mode nothing waits.
//! - The key a device holds is never given up for another one, except where that device was
//!   away so long that another one was allowed to make a new key ([`TAKEOVER_DAYS`]).

use crate::envelope::{self, Envelope};
use crate::protocol::DeviceSummary;
use crate::server::{read_json, write_json};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The shared document with the public key, the requests and the sealed keys.
pub const RULE_KEY_DOCUMENT: &str = "rule_key.json";
/// This device's own part, never sent.
pub const LOCAL_FILE: &str = "sync_rule_key.json";
/// The field of a shared document that carries its signature (never in a local file).
const SIGNATURE_FIELD: &str = "rule_signature";
/// Once no device with the key synced for this long, a waiting device makes a new key; a device
/// that comes back after longer than this takes the new one instead of its own.
pub const TAKEOVER_DAYS: i64 = 7;
/// The devices that synced when the key was made get it without a wait, once each, this long.
const FOUNDING_DAYS: i64 = 30;
/// The wait unless the settings say otherwise: three confirmations, two hours apart.
pub const DEFAULT_WAIT_HOURS: i64 = 6;

/// Responsibility: Name a key and the devices that synced when it was made; signed with the key
/// itself, so nobody without it can add a device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyRecord {
    /// Base64.
    pub public_key: String,
    pub created_at: DateTime<Utc>,
    pub devices: Vec<String>,
    /// Base64.
    pub signature: String,
}

/// Responsibility: Carry a waiting device's request: the public half of the pair its copy of the
/// key will be sealed for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyRequest {
    /// Base64.
    pub box_public_key: String,
}

/// Responsibility: Carry the private key, sealed for one device's request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyGrant {
    pub box_public_key: String,
    pub sender_public_key: String,
    pub sealed: Envelope,
}

/// Responsibility: Hold what the devices tell each other about the rule key (`rule_key.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleKeyDocument {
    pub key: KeyRecord,
    /// Devices that have the key, and since when. Only for the device list and
    /// [`TAKEOVER_DAYS`]: a device proves the key by signing.
    #[serde(default)]
    pub holders: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    pub requests: BTreeMap<String, KeyRequest>,
    #[serde(default)]
    pub grants: BTreeMap<String, KeyGrant>,
    /// When a waiting device may get the key at the earliest (only for the device list).
    #[serde(default)]
    pub ready_at: BTreeMap<String, DateTime<Utc>>,
}

/// Responsibility: Hold this device's part (`sync_rule_key.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalRuleKey {
    /// The private key (base64 of its 32 bytes), once this device has it.
    pub private_key: Option<String>,
    /// The record of that key, to put it back when another device replaces it.
    pub record: Option<KeyRecord>,
    /// The server was seen to hold this key (a new one may lose to one made at the same time).
    pub confirmed: bool,
    /// The key this one replaced ([`TAKEOVER_DAYS`]): when its devices are back after all, it
    /// counts again.
    pub replaced: Option<String>,
    /// The private half of this device's request.
    pub box_private_key: Option<String>,
    /// When this device first saw each request ("<device> <box public key>") or foreign key.
    pub first_seen: BTreeMap<String, DateTime<Utc>>,
    /// Devices this one gave the key to.
    pub given: BTreeSet<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    /// The server of this account takes sealed contents ([`crate::contents`]): from then on
    /// nothing readable is sent there, whatever it says later.
    pub contents_sealed: bool,
}

impl LocalRuleKey {
    pub fn load(data_directory: &Path) -> Self {
        read_json(&data_directory.join(LOCAL_FILE)).unwrap_or_default()
    }

    pub fn save(&self, data_directory: &Path) -> Result<(), String> {
        write_json(&data_directory.join(LOCAL_FILE), self)
    }

    /// Does this device have the key the devices agreed on?
    pub fn holds_key(&self) -> bool {
        self.confirmed && self.private_key.is_some()
    }

    /// Was this device away so long that another may have made a new key?
    pub fn was_away(&self, now: DateTime<Utc>) -> bool {
        self.last_synced_at
            .is_some_and(|last| now - last >= Duration::days(TAKEOVER_DAYS))
    }

    fn drop_key(&mut self) {
        self.private_key = None;
        self.record = None;
        self.confirmed = false;
        self.replaced = None;
        self.given.clear();
    }

    fn signing_key(&self) -> Option<SigningKey> {
        Some(SigningKey::from_bytes(&bytes_of(
            self.private_key.as_deref()?,
        )?))
    }
}

/// Forget the key: this device leaves its account or joins another one.
pub fn forget(data_directory: &Path) -> std::io::Result<()> {
    for name in [LOCAL_FILE, RULE_KEY_DOCUMENT] {
        let path = data_directory.join(name);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn bytes_of(text: &str) -> Option<[u8; 32]> {
    STANDARD.decode(text).ok()?.try_into().ok()
}

fn random_bytes() -> Result<[u8; 32], String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// `value` as text that does not depend on the order its keys were put in.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let mut names: Vec<&String> = fields.keys().collect();
            names.sort();
            let inside: Vec<String> = names
                .into_iter()
                .map(|name| format!("{}:{}", json!(name), canonical(&fields[name])))
                .collect();
            format!("{{{}}}", inside.join(","))
        }
        Value::Array(items) => {
            let inside: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", inside.join(","))
        }
        other => other.to_string(),
    }
}

fn signature_of(key: &SigningKey, message: &Value) -> String {
    STANDARD.encode(key.sign(canonical(message).as_bytes()).to_bytes())
}

fn signed_by(public_key: &str, message: &Value, signature: &str) -> bool {
    let check = || -> Option<bool> {
        let key = VerifyingKey::from_bytes(&bytes_of(public_key)?).ok()?;
        let signature = Signature::from_slice(&STANDARD.decode(signature).ok()?).ok()?;
        Some(
            key.verify(canonical(message).as_bytes(), &signature)
                .is_ok(),
        )
    };
    check().unwrap_or(false)
}

fn record_message(public_key: &str, created_at: DateTime<Utc>, devices: &[String]) -> Value {
    json!(["rule key", public_key, created_at, devices])
}

/// The server revision is part of what is signed: an old signed version (rules from before
/// strict mode, say) cannot be sent again as a new one.
fn document_message(name: &str, revision: u64, device_id: &str, content: &Value) -> Value {
    json!(["document", name, revision, device_id, content])
}

/// `content` with this device's signature for the server revision it will become; as it is
/// without the key.
pub fn sign(
    local: &LocalRuleKey,
    name: &str,
    revision: u64,
    device_id: &str,
    content: Value,
) -> Value {
    let (true, Some(key)) = (local.holds_key(), local.signing_key()) else {
        return content;
    };
    let signature = signature_of(&key, &document_message(name, revision, device_id, &content));
    let mut signed = content;
    if let Some(fields) = signed.as_object_mut() {
        fields.insert(
            SIGNATURE_FIELD.into(),
            json!({ "device_id": device_id, "signature": signature }),
        );
    }
    signed
}

/// Take the signature off `content`. The second value is the device that signed it, when the
/// signature is good for the key this device holds.
pub fn verify(
    local: &LocalRuleKey,
    name: &str,
    revision: u64,
    content: &Value,
) -> (Value, Option<String>) {
    let mut plain = content.clone();
    let signature = plain
        .as_object_mut()
        .and_then(|fields| fields.remove(SIGNATURE_FIELD));
    let signer = (|| {
        let signature = signature?;
        let device_id = signature["device_id"].as_str()?;
        let public_key = &local.record.as_ref()?.public_key;
        signed_by(
            public_key,
            &document_message(name, revision, device_id, &plain),
            signature["signature"].as_str()?,
        )
        .then(|| device_id.to_string())
    })();
    (plain, signer)
}

/// The key two devices share for one grant.
fn grant_key(shared: MontgomeryPoint, sender: &str, receiver: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"rule key grant");
    hash.update(shared.as_bytes());
    hash.update(sender);
    hash.update(receiver);
    STANDARD.encode(hash.finalize())
}

fn public_half(private_key: [u8; 32]) -> String {
    STANDARD.encode(MontgomeryPoint::mul_base_clamped(private_key).as_bytes())
}

fn give(private_key: &str, device_id: &str, box_public_key: &str) -> Result<KeyGrant, String> {
    let receiver = MontgomeryPoint(bytes_of(box_public_key).ok_or("a bad request key")?);
    let sender_private = random_bytes()?;
    let sender_public_key = public_half(sender_private);
    let shared = receiver.mul_clamped(sender_private);
    let key = grant_key(shared, &sender_public_key, box_public_key);
    Ok(KeyGrant {
        box_public_key: box_public_key.to_string(),
        sender_public_key,
        sealed: envelope::seal(device_id, &key, private_key.as_bytes())?,
    })
}

/// The private key in `grant`, when it is for `box_private_key` and fits `public_key`.
fn take(grant: &KeyGrant, box_private_key: &str, public_key: &str) -> Option<String> {
    let private_half = bytes_of(box_private_key)?;
    let sender = MontgomeryPoint(bytes_of(&grant.sender_public_key)?);
    let key = grant_key(
        sender.mul_clamped(private_half),
        &grant.sender_public_key,
        &public_half(private_half),
    );
    let private_key = String::from_utf8(envelope::open(&grant.sealed, &key).ok()?).ok()?;
    let fits = SigningKey::from_bytes(&bytes_of(&private_key)?).verifying_key();
    (STANDARD.encode(fits.as_bytes()) == public_key).then_some(private_key)
}

/// Responsibility: Carry what one step needs to know about this moment.
pub struct Moment<'a> {
    pub device_id: &'a str,
    /// Every paired device, as the server told in this round.
    pub devices: &'a [DeviceSummary],
    /// The key in the server's version of the document, if it has one.
    pub server_key: Option<&'a KeyRecord>,
    /// Strict mode is on, on this device.
    pub strict: bool,
    pub wait: Duration,
    pub now: DateTime<Utc>,
}

fn make_key(
    local: &mut LocalRuleKey,
    devices: Vec<String>,
    now: DateTime<Utc>,
) -> Result<KeyRecord, String> {
    let private_key = random_bytes()?;
    let key = SigningKey::from_bytes(&private_key);
    let public_key = STANDARD.encode(key.verifying_key().as_bytes());
    let record = KeyRecord {
        signature: signature_of(&key, &record_message(&public_key, now, &devices)),
        public_key,
        created_at: now,
        devices,
    };
    local.drop_key();
    local.private_key = Some(STANDARD.encode(private_key));
    local.record = Some(record.clone());
    Ok(record)
}

/// The document of a server that has none: a new key, or this device's own (the server was set
/// up again).
pub fn start(local: &mut LocalRuleKey, moment: &Moment) -> Result<RuleKeyDocument, String> {
    let key = match &local.record {
        Some(record) if local.private_key.is_some() => record.clone(),
        _ => {
            let mut devices: Vec<String> = moment
                .devices
                .iter()
                .map(|device| device.id.clone())
                .collect();
            if !devices.iter().any(|id| id == moment.device_id) {
                devices.push(moment.device_id.to_string());
            }
            make_key(local, devices, moment.now)?
        }
    };
    Ok(RuleKeyDocument {
        key,
        holders: BTreeMap::from([(moment.device_id.to_string(), moment.now)]),
        requests: BTreeMap::new(),
        grants: BTreeMap::new(),
        ready_at: BTreeMap::new(),
    })
}

/// Must the key this device has give way to the server's?
fn gives_way(local: &mut LocalRuleKey, server_key: &KeyRecord, moment: &Moment) -> bool {
    let theirs = &server_key.public_key;
    if !local.confirmed || local.replaced.as_ref() == Some(theirs) || local.was_away(moment.now) {
        return true;
    }
    // Two keys that both hold their ground (the server was set up again and a new computer was
    // first): the older one stays, once it was seen for the wait.
    let first_seen = *local.first_seen.entry(theirs.clone()).or_insert(moment.now);
    local
        .record
        .as_ref()
        .is_some_and(|mine| server_key.created_at < mine.created_at)
        && moment.now - first_seen >= moment.wait
}

/// Bring this device's part and the document up to date after a round: ask for the key, take it,
/// give it to the ones that waited, or make a new one when nobody has it any more.
pub fn step(
    local: &mut LocalRuleKey,
    document: &mut RuleKeyDocument,
    moment: &Moment,
) -> Result<(), String> {
    let device_id = moment.device_id.to_string();
    let listed = |id: &String| {
        moment.devices.is_empty() || moment.devices.iter().any(|device| &device.id == id)
    };
    let mine = local
        .record
        .as_ref()
        .map(|record| record.public_key.clone());
    let on_server = moment.server_key.map(|key| key.public_key.clone());
    if mine.is_some() && on_server == mine {
        local.confirmed = true;
    }
    if let (Some(mine), Some(server_key), Some(record)) =
        (&mine, moment.server_key, local.record.clone())
    {
        if *mine != server_key.public_key {
            if gives_way(local, server_key, moment) {
                local.drop_key();
                document.key = server_key.clone();
            } else {
                document.key = record;
                document.holders.clear();
                document.grants.clear();
            }
        }
    }

    if local.private_key.is_some() {
        hand_out(local, document, moment)?;
    } else {
        ask(local, document, moment)?;
    }
    document
        .holders
        .retain(|id, _| *id == device_id || listed(id));
    document
        .requests
        .retain(|id, _| *id == device_id || listed(id));
    let requests = document.requests.clone();
    document.grants.retain(|id, grant| {
        requests.get(id).map(|request| &request.box_public_key) == Some(&grant.box_public_key)
    });
    document.ready_at.retain(|id, _| requests.contains_key(id));
    Ok(())
}

/// A device with the key: note new requests, and give the key to the ones that waited.
fn hand_out(
    local: &mut LocalRuleKey,
    document: &mut RuleKeyDocument,
    moment: &Moment,
) -> Result<(), String> {
    let Some(private_key) = local.private_key.clone() else {
        return Ok(());
    };
    document
        .holders
        .entry(moment.device_id.to_string())
        .or_insert(moment.now);
    document.requests.remove(moment.device_id);
    let key = document.key.clone();
    let record_is_real = signed_by(
        &key.public_key,
        &record_message(&key.public_key, key.created_at, &key.devices),
        &key.signature,
    );
    let mut seen_now: BTreeSet<String> = BTreeSet::from([key.public_key.clone()]);
    for (id, request) in document.requests.clone() {
        let seen_as = format!("{id} {}", request.box_public_key);
        let first_seen = *local
            .first_seen
            .entry(seen_as.clone())
            .or_insert(moment.now);
        seen_now.insert(seen_as);
        let already_given = document
            .grants
            .get(&id)
            .is_some_and(|grant| grant.box_public_key == request.box_public_key);
        if already_given {
            continue;
        }
        let founding = record_is_real
            && key.devices.contains(&id)
            && !local.given.contains(&id)
            && moment.now - key.created_at < Duration::days(FOUNDING_DAYS);
        let ready_at = first_seen + moment.wait;
        if !moment.strict || founding || moment.now >= ready_at {
            match give(&private_key, &id, &request.box_public_key) {
                Ok(grant) => {
                    document.grants.insert(id.clone(), grant);
                    document.ready_at.remove(&id);
                    local.given.insert(id);
                }
                // A request nobody can answer is that device's to fix.
                Err(error) => tracing::warn!("sync: the rule key for {id}: {error}"),
            }
        } else if document
            .ready_at
            .get(&id)
            .is_none_or(|known| ready_at < *known)
        {
            document.ready_at.insert(id, ready_at);
        }
    }
    // A foreign key's first sight is kept while it is there; a request that is gone starts over.
    if let Some(foreign) = moment.server_key {
        seen_now.insert(foreign.public_key.clone());
    }
    local.first_seen.retain(|seen, _| seen_now.contains(seen));
    Ok(())
}

/// A device without the key: take it if it was given, make a new one if nobody has it, or ask.
fn ask(
    local: &mut LocalRuleKey,
    document: &mut RuleKeyDocument,
    moment: &Moment,
) -> Result<(), String> {
    let device_id = moment.device_id;
    let given = document.grants.get(device_id).and_then(|grant| {
        take(
            grant,
            local.box_private_key.as_deref()?,
            &document.key.public_key,
        )
    });
    if let Some(private_key) = given {
        local.private_key = Some(private_key);
        local.record = Some(document.key.clone());
        local.confirmed = true;
        local.box_private_key = None;
        local.first_seen.clear();
        document.holders.insert(device_id.to_string(), moment.now);
        document.requests.remove(device_id);
        return Ok(());
    }
    let somebody_has_it = document
        .holders
        .keys()
        .filter(|id| *id != device_id)
        .any(|id| {
            moment.devices.iter().any(|device| {
                &device.id == id
                    && device
                        .last_seen
                        .is_some_and(|seen| moment.now - seen < Duration::days(TAKEOVER_DAYS))
            })
        });
    if !moment.devices.is_empty() && !somebody_has_it {
        let replaced = document.key.public_key.clone();
        document.key = make_key(local, vec![device_id.to_string()], moment.now)?;
        local.replaced = Some(replaced);
        document.holders = BTreeMap::from([(device_id.to_string(), moment.now)]);
        document.grants.clear();
        document.requests.remove(device_id);
        return Ok(());
    }
    let box_private_key = match local.box_private_key.as_deref().and_then(bytes_of) {
        Some(known) => known,
        None => {
            let new = random_bytes()?;
            local.box_private_key = Some(STANDARD.encode(new));
            new
        }
    };
    document.holders.remove(device_id);
    document.requests.insert(
        device_id.to_string(),
        KeyRequest {
            box_public_key: public_half(box_private_key),
        },
    );
    Ok(())
}

/// Responsibility: Say whether a device may change what the others keep in strict mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RuleRight {
    /// It has the key.
    Has,
    /// It asked; when it may get the key, once a device with the key saw the request.
    Waits { until: Option<DateTime<Utc>> },
}

/// Each device's right, for the device list. Empty while the server knows no rule key.
pub fn rights(data_directory: &Path) -> BTreeMap<String, RuleRight> {
    let Some(document) = read_json::<RuleKeyDocument>(&data_directory.join(RULE_KEY_DOCUMENT))
    else {
        return BTreeMap::new();
    };
    let mut rights: BTreeMap<String, RuleRight> = document
        .holders
        .keys()
        .map(|id| (id.clone(), RuleRight::Has))
        .collect();
    for id in document.requests.keys() {
        rights.insert(
            id.clone(),
            RuleRight::Waits {
                until: document.ready_at.get(id).copied(),
            },
        );
    }
    rights
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holder(now: DateTime<Utc>) -> (LocalRuleKey, RuleKeyDocument) {
        let mut local = LocalRuleKey::default();
        let document = start(&mut local, &moment("home", &[], now)).unwrap();
        local.confirmed = true;
        (local, document)
    }

    fn moment<'a>(
        device_id: &'a str,
        devices: &'a [DeviceSummary],
        now: DateTime<Utc>,
    ) -> Moment<'a> {
        Moment {
            device_id,
            devices,
            server_key: None,
            strict: true,
            wait: Duration::hours(6),
            now,
        }
    }

    fn seen(id: &str, last_seen: DateTime<Utc>) -> DeviceSummary {
        DeviceSummary {
            id: id.into(),
            name: id.into(),
            version: String::new(),
            last_seen: Some(last_seen),
        }
    }

    #[test]
    fn a_signature_fits_one_document_at_one_revision() {
        let (local, _) = holder(Utc::now());
        let content = json!({ "life_rules": "x", "share": 0.1 });
        let signed = sign(&local, "planner.json", 5, "home", content.clone());
        // As it comes back through text.
        let signed: Value = serde_json::from_str(&signed.to_string()).unwrap();
        assert_eq!(
            verify(&local, "planner.json", 5, &signed),
            (content.clone(), Some("home".to_string()))
        );
        assert_eq!(verify(&local, "planner.json", 6, &signed).1, None);
        assert_eq!(verify(&local, "ai_focus.json", 5, &signed).1, None);
        let mut changed = signed.clone();
        changed["life_rules"] = json!("y");
        assert_eq!(verify(&local, "planner.json", 5, &changed).1, None);
        assert_eq!(verify(&local, "planner.json", 5, &content).1, None);
        let (other, _) = holder(Utc::now());
        assert_eq!(verify(&other, "planner.json", 5, &signed).1, None);
    }

    #[test]
    fn a_new_device_gets_the_key_after_the_wait_from_the_first_sight() {
        let now = Utc::now();
        let (mut home, mut document) = holder(now);
        let mut new_pc = LocalRuleKey::default();
        let hours = |count: i64| now + Duration::hours(count);
        let devices = |at| [seen("home", at), seen("new", at)];
        step(
            &mut new_pc,
            &mut document,
            &moment("new", &devices(now), now),
        )
        .unwrap();
        // The other device was off for ten hours: the wait starts when it sees the request.
        step(
            &mut home,
            &mut document,
            &moment("home", &devices(hours(10)), hours(10)),
        )
        .unwrap();
        assert_eq!(document.ready_at["new"], hours(16));
        step(
            &mut home,
            &mut document,
            &moment("home", &devices(hours(15)), hours(15)),
        )
        .unwrap();
        step(
            &mut new_pc,
            &mut document,
            &moment("new", &devices(hours(15)), hours(15)),
        )
        .unwrap();
        assert!(!new_pc.holds_key());
        step(
            &mut home,
            &mut document,
            &moment("home", &devices(hours(16)), hours(16)),
        )
        .unwrap();
        step(
            &mut new_pc,
            &mut document,
            &moment("new", &devices(hours(16)), hours(16)),
        )
        .unwrap();
        assert!(new_pc.holds_key());
        assert_eq!(new_pc.private_key, home.private_key);
        assert!(document.requests.is_empty() && document.holders.contains_key("new"));
    }

    #[test]
    fn another_request_key_for_the_same_device_waits_anew() {
        let now = Utc::now();
        let (mut home, mut document) = holder(now);
        let devices = [seen("home", now), seen("new", now)];
        let mut new_pc = LocalRuleKey::default();
        step(&mut new_pc, &mut document, &moment("new", &devices, now)).unwrap();
        step(&mut home, &mut document, &moment("home", &devices, now)).unwrap();
        let later = now + Duration::hours(7);
        let mut other = LocalRuleKey::default();
        step(&mut other, &mut document, &moment("new", &devices, later)).unwrap();
        step(&mut home, &mut document, &moment("home", &devices, later)).unwrap();
        assert!(document.grants.is_empty());
    }

    #[test]
    fn nothing_waits_out_of_strict_mode() {
        let now = Utc::now();
        let (mut home, mut document) = holder(now);
        let devices = [seen("home", now), seen("new", now)];
        let mut new_pc = LocalRuleKey::default();
        step(&mut new_pc, &mut document, &moment("new", &devices, now)).unwrap();
        let free = Moment {
            strict: false,
            ..moment("home", &devices, now)
        };
        step(&mut home, &mut document, &free).unwrap();
        step(&mut new_pc, &mut document, &moment("new", &devices, now)).unwrap();
        assert!(new_pc.holds_key());
    }

    #[test]
    fn devices_there_from_the_start_get_the_key_at_once_but_only_once() {
        let now = Utc::now();
        let devices = [seen("home", now), seen("laptop", now)];
        let mut home = LocalRuleKey::default();
        let mut document = start(&mut home, &moment("home", &devices, now)).unwrap();
        home.confirmed = true;
        for expected in [true, false] {
            // The second time: another computer that took the laptop's id.
            let mut laptop = LocalRuleKey::default();
            for (local, id) in [(&mut laptop, "laptop"), (&mut home, "home")] {
                step(local, &mut document, &moment(id, &devices, now)).unwrap();
            }
            step(&mut laptop, &mut document, &moment("laptop", &devices, now)).unwrap();
            assert_eq!(laptop.holds_key(), expected);
        }
        // A device added to the list by hand does not count.
        document.key.devices.push("new".into());
        let devices = [seen("home", now), seen("new", now)];
        let mut new_pc = LocalRuleKey::default();
        step(&mut new_pc, &mut document, &moment("new", &devices, now)).unwrap();
        step(&mut home, &mut document, &moment("home", &devices, now)).unwrap();
        assert!(!document.grants.contains_key("new"));
    }

    #[test]
    fn a_key_put_in_by_another_device_is_put_back() {
        let now = Utc::now();
        let (mut home, document) = holder(now);
        home.last_synced_at = Some(now);
        let (_, forged) = holder(now - Duration::days(100));
        let mut taken = forged.clone();
        let with_forged = Moment {
            server_key: Some(&forged.key),
            ..moment("home", &[], now)
        };
        step(&mut home, &mut taken, &with_forged).unwrap();
        assert_eq!(taken.key, document.key);
        assert!(home.holds_key());
    }

    #[test]
    fn a_waiting_device_makes_a_new_key_once_nobody_with_it_came_for_a_week() {
        let now = Utc::now();
        let (mut home, mut document) = holder(now);
        home.last_synced_at = Some(now);
        let old_key = document.key.public_key.clone();
        let mut new_pc = LocalRuleKey::default();
        let six_days = now + Duration::days(6);
        let devices = [seen("home", now), seen("new", six_days)];
        step(
            &mut new_pc,
            &mut document,
            &moment("new", &devices, six_days),
        )
        .unwrap();
        assert_eq!(document.key.public_key, old_key);
        let week = now + Duration::days(TAKEOVER_DAYS);
        let devices = [seen("home", now), seen("new", week)];
        step(&mut new_pc, &mut document, &moment("new", &devices, week)).unwrap();
        let new_key = document.key.clone();
        assert_ne!(new_key.public_key, old_key);
        let on_server = Moment {
            server_key: Some(&new_key),
            ..moment("new", &devices, week)
        };
        step(&mut new_pc, &mut document, &on_server).unwrap();
        assert!(new_pc.holds_key());

        // The old computer comes back after the week: it takes the new key's side and waits.
        let mut back = home.clone();
        let mut seen_back = document.clone();
        let returning = Moment {
            server_key: Some(&new_key),
            ..moment("home", &devices, week)
        };
        step(&mut back, &mut seen_back, &returning).unwrap();
        assert!(!back.holds_key() && seen_back.requests.contains_key("home"));
        assert_eq!(seen_back.key, new_key);

        // Had it been there all along (the server or a clock lied), its key counts again.
        home.last_synced_at = Some(week);
        step(&mut home, &mut document, &returning).unwrap();
        assert_eq!(document.key.public_key, old_key);
        let devices = [seen("home", week), seen("new", week)];
        let restored = Moment {
            server_key: home.record.as_ref(),
            ..moment("new", &devices, week)
        };
        step(&mut new_pc, &mut document, &restored).unwrap();
        assert!(!new_pc.holds_key() && document.key.public_key == old_key);
    }
}
