//! Responsibility: Seal the contents of shared documents on the device, so that the sync
//! server (and whoever has its files or backups) can store and pass them on but not read them.
//!
//! The owner: "되도록 서버는 검사하지 않도록 만들고 싶어. 유저 프라이버시 문제도 있고." The key comes
//! from the vault key, which only a device that logged in with the password has
//! ([`crate::account`]). The document's name and revision are bound in, so the server can neither
//! pass one document off as another nor an old version off as a new one. What the server still sees: the names, the revisions, the sizes,
//! and which device wrote when.

use crate::envelope::{self, Envelope};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Responsibility: Carry one sealed content (what the server stores in place of it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SealedContent {
    sealed: Envelope,
    /// Which key opens it ([`ContentKey`]); says nothing about the key itself.
    key_id: String,
}

/// Responsibility: Say why a sealed content could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    /// Sealed under another password.
    OtherKey,
    /// Changed on the way, or put in by somebody without the key.
    Changed,
}

/// Responsibility: Hold the key of every document content of the account.
#[derive(Clone)]
pub struct ContentKey {
    key: String,
    id: String,
}

impl ContentKey {
    pub fn from_vault_key(vault_key: &str) -> Self {
        let derive = |purpose: &str, from: &str| {
            let mut hash = Sha256::new();
            hash.update(purpose);
            hash.update(from);
            STANDARD.encode(hash.finalize())
        };
        let key = derive("digital wellbeing document contents:", vault_key);
        let id = derive("digital wellbeing content key id:", &key)
            .chars()
            .take(12)
            .collect();
        Self { key, id }
    }

    /// `revision`: the one the server gives this content when it takes it.
    pub fn seal(
        &self,
        document_name: &str,
        revision: u64,
        content: &Value,
    ) -> Result<Value, String> {
        serde_json::to_value(SealedContent {
            sealed: envelope::seal(
                &label(document_name, revision),
                &self.key,
                content.to_string().as_bytes(),
            )?,
            key_id: self.id.clone(),
        })
        .map_err(|error| error.to_string())
    }

    pub fn open(
        &self,
        document_name: &str,
        revision: u64,
        content: &Value,
    ) -> Result<Value, Unreadable> {
        let SealedContent { mut sealed, key_id } =
            serde_json::from_value(content.clone()).map_err(|_| Unreadable::Changed)?;
        if key_id != self.id {
            return Err(Unreadable::OtherKey);
        }
        // The name and revision it came as, not what is written there.
        sealed.device_id = label(document_name, revision);
        envelope::open(&sealed, &self.key)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or(Unreadable::Changed)
    }
}

/// What a sealed content is bound to.
fn label(document_name: &str, revision: u64) -> String {
    format!("{document_name}@{revision}")
}

/// Is `content` sealed (as opposed to one an older version stored readable)?
pub fn is_sealed(content: &Value) -> bool {
    serde_json::from_value::<SealedContent>(content.clone()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_content_opens_only_as_what_it_was_sealed_and_under_the_same_password() {
        let key = ContentKey::from_vault_key("vault");
        let content = json!({ "life_rules": "sleep at 23" });
        let sealed = key.seal("planner.json", 3, &content).unwrap();
        assert!(is_sealed(&sealed) && !is_sealed(&content));
        assert!(!sealed.to_string().contains("sleep"));
        assert_eq!(key.open("planner.json", 3, &sealed), Ok(content));
        for (name, revision) in [("ai_focus.json", 3), ("planner.json", 4)] {
            assert_eq!(key.open(name, revision, &sealed), Err(Unreadable::Changed));
        }
        assert_eq!(
            ContentKey::from_vault_key("other").open("planner.json", 3, &sealed),
            Err(Unreadable::OtherKey)
        );
    }
}
