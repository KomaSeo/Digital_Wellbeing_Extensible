//! Responsibility: Offer the user what to work on now ("할 일 받기") and start the to-do they
//! pick. The AI alone decides which to-dos are offered; no time runs until one is picked.

use super::*;
use crate::advisor::Pick;
use crate::choice::{Candidate, Choice, MAX_CANDIDATES};

impl TaskPlanner {
    /// "할 일 받기": the task that runs already (or the appointment whose time it is), or an
    /// offer to pick from (`None`; it is in the status). An offer that still stands is kept,
    /// so asking again does not bring other candidates.
    pub fn offer(&self, now: DateTime<Utc>) -> Result<Option<Assignment>, PlannerError> {
        let _busy = self.busy.lock();
        if let Some(running) = self.running_task(now)? {
            return Ok(Some(running));
        }
        if self.standing_choice(&self.state.get(), now).is_none() {
            let choice = self.pick(now, None)?;
            self.state
                .update(|planner_state| planner_state.choice = Some(choice.clone()))?;
        }
        Ok(None)
    }

    /// Start one of the offered to-dos: the one the user picked, or the AI's first
    /// (`None`, "AI가 하나 골라 주기").
    pub fn choose(
        &self,
        now: DateTime<Utc>,
        todo_id: Option<&str>,
    ) -> Result<Assignment, PlannerError> {
        let _busy = self.busy.lock();
        if let Some(running) = self.running_task(now)? {
            return Ok(running);
        }
        let choice = self
            .standing_choice(&self.state.get(), now)
            .ok_or(PlannerError::NothingOffered)?;
        self.start_candidate(now, choice, todo_id)
    }

    /// "다시 고르기": in the first minutes, stop the picked task (its time stays logged) and
    /// show the same candidates again.
    pub fn choose_again(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        let _busy = self.busy.lock();
        let choice = self
            .state
            .get()
            .assignment
            .and_then(|assignment| assignment.choice)
            .filter(|choice| choice.again_until().is_some_and(|until| now < until))
            .ok_or(PlannerError::TooLateToChooseAgain)?;
        self.end(now)?;
        self.state
            .update(|planner_state| planner_state.choice = Some(choice.clone()))?;
        Ok(())
    }

    /// The offer the user can pick from now: not while a task runs, not an old one, and only
    /// the to-dos that are still open and wait for nothing.
    pub(super) fn standing_choice(
        &self,
        state: &PlannerState,
        now: DateTime<Utc>,
    ) -> Option<Choice> {
        if state.assignment.is_some() {
            return None;
        }
        let mut choice = state.choice.clone().filter(|choice| choice.stands(now))?;
        let open = self.open_todos();
        choice
            .candidates
            .retain(|candidate| check_ready(&open, &candidate.todo_id).is_ok());
        (!choice.candidates.is_empty()).then_some(choice)
    }

    /// Ask the AI for the to-dos that fit now; `repick_reason` is set when the user asked for
    /// something else. Changes nothing.
    pub(super) fn pick(
        &self,
        now: DateTime<Utc>,
        repick_reason: Option<&str>,
    ) -> Result<Choice, PlannerError> {
        let open = self.open_todos();
        let state = self.state.get();
        let recently_done: Vec<DoneRecord> = state.done.iter().rev().take(10).cloned().collect();
        let history = self.focus.recent_activity();
        let now_local = local_now_text(now);
        let advisor = (self.advisor)(&self.focus.ai_settings())?;
        let config = self.config.get();
        let status = self.status();
        let time = crate::time::TimeFacts {
            spent: status.minutes_this_round,
            notes: status.task_notes,
            last_week: status.minutes_last_week,
            today: Some(now.with_timezone(&Local).date_naive()),
            accuracy: status.estimate_accuracy,
            group_accuracy: status.group_accuracy,
            misses: state.estimate_misses.iter().cloned().collect(),
        };
        let request = PickRequest {
            now,
            instructions: config.instructions.pick_or_default(),
            now_local: &now_local,
            life_rules: &config.life_rules,
            open: &open,
            recently_done: &recently_done,
            previous: state.assignment.as_ref(),
            history: &history,
            repick_reason,
            appointments: &self.appointments(now),
            situation: &state.situation,
            time: &time,
        };
        // Now and then no to-do it names can be started (an empty id): it is asked once more.
        // Offering none and saying why is an answer (every to-do needs another place or day).
        let mut answer = advisor.pick(&request)?;
        let mut candidates = match usable_candidates(&open, &answer) {
            Err(problem) if !matches!(problem, PlannerError::NothingFits(_)) => {
                warn!("asking for a pick again: {problem}");
                answer = advisor.pick(&request)?;
                usable_candidates(&open, &answer)?
            }
            first => first?,
        };
        candidates.truncate(MAX_CANDIDATES);
        info!(
            "offered: {}",
            candidates
                .iter()
                .map(|candidate| candidate.task.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        );
        Ok(Choice {
            at: now,
            why: answer.why,
            candidates,
            first_picked: None,
            by_user: false,
        })
    }

    /// Start the candidate `todo_id` of `choice` (its first without one).
    pub(super) fn start_candidate(
        &self,
        now: DateTime<Utc>,
        mut choice: Choice,
        todo_id: Option<&str>,
    ) -> Result<Assignment, PlannerError> {
        let candidate = match todo_id {
            Some(todo_id) => choice
                .candidates
                .iter()
                .find(|candidate| candidate.todo_id == todo_id),
            None => choice.candidates.first(),
        }
        .cloned()
        .ok_or(PlannerError::NothingOffered)?;
        choice.first_picked.get_or_insert(now);
        choice.by_user = todo_id.is_some();
        let assignment = Assignment {
            // Nothing is done "away from the computer" any more (the owner: "그래 할 일에서도
            // 없애자"): no lock; the window checks judge what has to do with the task.
            away_from_computer: false,
            todo_id: Some(candidate.todo_id),
            task: candidate.task,
            why: candidate.why,
            source: AssignmentSource::Planner,
            at: now,
            until: Some(self.cut_at_next_appointment(now, end_after(now, candidate.minutes))),
            when_time_is_up: WhenTimeIsUp::Reassign,
            appointment_id: None,
            // Websites only, and only a few: the Focus app opens them in the browser.
            open: candidate
                .open
                .iter()
                .map(|url| url.trim().to_string())
                .filter(|url| url.starts_with("https://") && url.len() <= 300 && !url.contains(' '))
                .take(5)
                .collect(),
            paused_since: None,
            idle: Vec::new(),
            usage_rules: None,
            choice: Some(choice),
        };
        info!(
            "assigned for {} min: {}",
            candidate
                .minutes
                .clamp(MIN_ASSIGNMENT_MINUTES, MAX_ASSIGNMENT_MINUTES),
            assignment.task
        );
        self.apply(assignment.clone())?;
        Ok(assignment)
    }
}

/// The candidates that can be started: one that is not on the list, or waits for another, is
/// left out. When that leaves nothing, the first one's problem; when none was offered, the
/// AI's reason.
fn usable_candidates(open: &[TodoItem], answer: &Pick) -> Result<Vec<Candidate>, PlannerError> {
    if answer.candidates.is_empty() && !answer.why.trim().is_empty() {
        return Err(PlannerError::NothingFits(answer.why.trim().to_string()));
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut problem = PlannerError::BadPick(String::new());
    for candidate in answer.candidates.iter().rev().cloned() {
        if !open.iter().any(|todo| todo.id == candidate.todo_id) {
            problem = PlannerError::BadPick(candidate.todo_id);
        } else if let Err(error) = check_ready(open, &candidate.todo_id) {
            problem = error;
        } else {
            candidates.retain(|other| other.todo_id != candidate.todo_id);
            candidates.insert(0, candidate);
        }
    }
    if candidates.is_empty() {
        Err(problem)
    } else {
        Ok(candidates)
    }
}
