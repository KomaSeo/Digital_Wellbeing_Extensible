//! Responsibility: Run one device's agent and keep the device in sync, for the PC service and
//! the phone app alike.
//!
//! - [`agent`]: the rule engine of one session (window check, task planner, user API).
//! - [`device_sync`]: logging this device in to the sync server and one sync round.

pub mod agent;
pub mod device_sync;

pub use agent::{start, AgentSetup, RunningAgent};
