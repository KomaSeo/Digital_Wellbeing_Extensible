//! Responsibility: Expose the task planner's public API.
//!
//! Task planner: the AI picks what to work on from an admin-maintained to-do
//! list, and changing that task needs a reason the AI approves.
//!
//! - `planner.json` ([`PlannerConfig`]): the list; edited by the admin only.
//! - `planner_state.json` ([`PlannerState`]): current assignment (with the time the AI gave
//!   it; when that is up the AI picks again, unless the user got "notify only" approved), finished
//!   to-dos, change-request log, to-dos the user proposed and the AI approved;
//!   written by the agent.
//!
//! When the planner is active, the agent refuses free-text tasks and plain
//! "stop" from the Focus app; everything goes through [`TaskPlanner`].
//! Walkthrough (Korean): `docs/task_planner.md`.

mod advisor;
pub mod choice;
mod deadline;
mod focus_link;
mod model;
pub mod outline;
mod phone_list;
mod planner;
pub mod reflection;
mod settings_file;
pub mod time;
mod week_hours;

pub use advisor::{
    change_summary, claude_advisor_provider, claude_advisor_provider_labeled, Advisor,
    AdvisorProvider, AppointmentRequest, AppointmentReview, ClaudeAdvisor, ListChange, Pick,
    PickRequest, Review, ReviewRequest, ReviewedTodo, TodoChangeRequest, TodoReview,
    APPOINTMENT_PROMPT, COMPLETION_PROMPT, EXTENSION_PROMPT, PICK_PROMPT, REVIEW_PROMPT,
    TODO_ADD_PROMPT, TODO_EDIT_PROMPT, TODO_REMOVE_PROMPT,
};
pub use deadline::{parse_clock, parse_deadline, parse_deadline_at, parse_deadline_value};
pub use focus_link::{FocusLink, WatchedTask};
pub use json_store::JsonStore;
pub use model::{
    occurrence_day, series_id, weekdays_korean, Appointment, AppointmentHindrance,
    AppointmentInput, Assignment, AssignmentSource, AssignmentSpan, ChangeKind, ChangeRecord,
    ChargeRules, CheatConfig, CheatMode, CheatSession, CheatSpan, CheatView, CheatWallet,
    Confirmations, DoneRecord, EstimateMiss, ExtensionOffer, GraphPlace, IdleSpan,
    ListedAppointment, MissCause, OffStrictHours, PlannerConfig, PlannerInstructions, PlannerState,
    PlannerStatus, ProposalInput, ProposalRecord, SplitPart, StrictHours, StrictHoursView,
    TaskNotes, TaskStep, TimetableEntry, TimetableKind, TodoChange, TodoChangeRecord, TodoItem,
    TodoListWrite, TodoReviewKind, TodoReviews, UsageRule, WaitingItem, WhenTimeIsUp,
    APPOINTMENT_GRACE_MINUTES,
};
pub use phone_list::phone_list;
pub use planner::cheat_wallet::{parse_charge, week_outlook, ChargeTable, DayOutlook};
pub use planner::simulation::{
    LogEntry, LogKind, RuleSet, SandboxView, Simulation, SimulationAction, SimulationEvent,
    SimulationSetup, SimulationView, Variability, MAX_AUTO_DAYS, MAX_AUTO_STEPS,
};
pub use planner::strict_hours::parse_strict_span;
pub use planner::{
    minutes_without_the_ai, needs_no_review, parse_time_of_day, PlannerError, TaskPlanner,
    NOTHING_FITS,
};

#[cfg(test)]
mod outline_tests;
#[cfg(test)]
mod tests;

pub use settings_file::{list_write_edits, SETTINGS_FILE};
pub use week_hours::{WeekHours, MINUTES_PER_DAY};
