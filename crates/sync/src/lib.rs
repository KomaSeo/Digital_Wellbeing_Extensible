//! Responsibility: Keep the state of every device of one owner the same through a sync server:
//! settings, to-dos, the current task, scheduled updates, protection, blocks and grants; and
//! gather each device's AI usage so the statistics add up.
//!
//! - [`envelope`]: every request and answer is encrypted and signed with the device's key, so
//!   only the paired service of a device (which runs as SYSTEM and keeps its key in the locked
//!   data folder) can read or change what the server holds.
//! - [`merge`]: when two devices change the same file between syncs, a three-way merge keeps
//!   both changes where it can; where both changed the same value, the server's wins.
//! - [`device_local`]: what stays on each device (its Anthropic API key).
//! - [`server`]: the server's document store and request handling.
//! - [`users`]: the logins (one per person), made on the server.
//! - [`account`]: joining a device with a login name and password (OPAQUE sign-up and login).
//! - [`vault`]: the owner's API key, sealed with a key the server never sees.
//! - [`rule_key`]: which devices may change what the others keep in strict mode.
//! - [`secret`]: the password kept on a PC, sealed for that PC.
//! - [`client`]: one device's side: which files sync, and one sync round.
//! - [`phone`]: a phone's to-do page: joining with a code, and the changes it leaves for a PC.
//!
//! Walkthrough (Korean): `docs/sync.md`.

pub mod account;
pub mod client;
pub mod device_local;
pub mod envelope;
pub mod machine_identity;
pub mod merge;
pub mod phone;
pub mod protocol;
pub mod rule_key;
pub mod secret;
pub mod server;
pub mod users;
pub mod vault;
