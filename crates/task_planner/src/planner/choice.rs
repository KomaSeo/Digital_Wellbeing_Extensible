//! Responsibility: Offer the user what to work on now ("할 일 받기") and start the to-do they
//! pick, or hear what is wrong with the offer. The AI alone decides which to-dos are offered;
//! no time runs until one is picked.

use super::*;
use crate::advisor::Pick;
use crate::choice::{Candidate, Choice, TurnedDown, MAX_CANDIDATES};

/// How long the AI that picks is told of an offer that was turned down.
const TURNED_DOWN_HOURS: i64 = 2;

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
        self.state.update(|planner_state| {
            planner_state.choice = (!choice.without_offer).then(|| choice.clone())
        })?;
        Ok(())
    }

    /// What the user says about the offer instead of starting one of its to-dos (the owner:
    /// "이미 처리했어요, 일이 변경되었어요, 다른 일 받기는 일을 하러 들어가서가 아니라 일을
    /// 추천해줄 때 유저가 할 수 있는 일"):
    ///
    /// * [`ChangeKind::AlreadyDone`] about the candidate `todo_id`: recorded as done, and the
    ///   others stay offered. The AI is asked only `with_review` (strict mode).
    /// * [`ChangeKind::Changed`] about the candidate `todo_id`: the AI edits or removes the
    ///   to-do (the caller applies the record's `list_writes`), and the offer ends.
    /// * [`ChangeKind::Repick`]: the AI sees the reason and offers anew; nobody reviews it.
    /// * [`ChangeKind::SwitchTodo`] ("이 일을 하고 싶어요", and "직접 고르기" when nothing is
    ///   offered yet): the user names an open to-do. The AI decides, unless the to-do is
    ///   always allowed; approved, it starts at once, rejected, the offer stands.
    ///
    /// After an approved report the caller calls [`Self::offer`], which picks anew when no
    /// offer stands.
    pub fn request_about_offer(
        &self,
        now: DateTime<Utc>,
        todo_id: Option<&str>,
        request: ChangeKind,
        reason: &str,
        protected: bool,
    ) -> Result<ChangeRecord, PlannerError> {
        let _busy = self.busy.try_lock().ok_or(PlannerError::Busy)?;
        let state = self.state.get();
        if state.assignment.is_some() {
            return Err(PlannerError::OnlyOnTheOffer);
        }
        let choice = self.standing_choice(&state, now);
        let reason = reason.trim();
        if let ChangeKind::SwitchTodo { todo_id } = &request {
            return self.start_wished(now, choice, todo_id, reason);
        }
        let choice = choice.ok_or(PlannerError::NothingOffered)?;
        let unreviewed = (request == ChangeKind::AlreadyDone)
            .then(|| self.unreviewed_completion(protected, false))
            .flatten();
        if unreviewed.is_none() && reason.chars().count() < MIN_REASON_CHARS {
            return Err(PlannerError::ReasonTooShort);
        }
        if request == ChangeKind::Repick {
            return self.offer_others(now, &choice, reason);
        }
        if !matches!(request, ChangeKind::AlreadyDone | ChangeKind::Changed) {
            return Err(PlannerError::NothingAssigned);
        }
        let candidate = choice
            .candidates
            .iter()
            .find(|candidate| Some(candidate.todo_id.as_str()) == todo_id)
            .ok_or(PlannerError::NothingOffered)?;
        let open = self.open_todos();
        let todo = open
            .iter()
            .find(|todo| todo.id == candidate.todo_id)
            .ok_or_else(|| PlannerError::UnknownTodo(candidate.todo_id.clone()))?;
        let review = if let Some(reply) = unreviewed {
            Review {
                approved: true,
                reply: reply.into(),
                ..Default::default()
            }
        } else {
            self.ask_for_review(now, &request, reason, &open, Some(candidate), None)?
        };
        let record = self.record_decision(
            now,
            request.clone(),
            Some(&todo.title),
            reason,
            &review,
            &open,
            Some(todo),
        )?;
        if !review.approved {
            return Ok(record);
        }
        if request == ChangeKind::AlreadyDone {
            self.record_done(now, todo)?;
            self.state.update(|planner_state| {
                if let Some(standing) = planner_state.choice.as_mut() {
                    // A routine stays on the list, so it is taken off the offer here.
                    standing.candidates.retain(|other| other.todo_id != todo.id);
                    standing.narrowed = true;
                }
            })?;
        } else {
            self.state
                .update(|planner_state| planner_state.choice = None)?;
        }
        Ok(record)
    }

    /// "이 일을 하고 싶어요" and "직접 고르기": ask the AI whether the user may do `todo_id`
    /// now (the owner: "사용자가 할 일을 선택하고 AI가 통과시킬지 검사하는 것도 가능할 거 같긴
    /// 하고", "일하기 처음 시작할 때부터 AI에게 추천받는 것과 내가 할 일 고르는 걸 하게
    /// 해줄래?"), and start it when it agrees. One that is always allowed starts without asking
    /// the AI and without a reason. It joins the offer, so "다시 고르기" works.
    fn start_wished(
        &self,
        now: DateTime<Utc>,
        choice: Option<Choice>,
        todo_id: &str,
        reason: &str,
    ) -> Result<ChangeRecord, PlannerError> {
        let always_allowed = self.config.get().always_allowed.contains(todo_id);
        if !always_allowed && reason.chars().count() < MIN_REASON_CHARS {
            return Err(PlannerError::ReasonTooShort);
        }
        // An appointment whose time it is comes first.
        if let Some(running) = self.running_task(now)? {
            return Err(PlannerError::AlreadyRunning(running.task));
        }
        let mut choice = choice.unwrap_or_else(|| Choice::without_offer(now));
        let open = self.open_todos();
        check_ready(&open, todo_id)?;
        let todo = open
            .iter()
            .find(|todo| todo.id == todo_id)
            .ok_or_else(|| PlannerError::UnknownTodo(todo_id.to_string()))?;
        let request = ChangeKind::SwitchTodo {
            todo_id: todo_id.to_string(),
        };
        let review = if always_allowed {
            Review {
                approved: true,
                reply: "언제나 허용하는 할 일이라서 AI 심사 없이 시작했습니다.".into(),
                ..Default::default()
            }
        } else {
            self.ask_for_review(now, &request, reason, &open, None, Some(&choice))?
        };
        let record =
            self.record_decision(now, request, None, reason, &review, &open, Some(todo))?;
        if review.approved {
            let (task, minutes) = approved_session(todo, &review);
            choice
                .candidates
                .retain(|candidate| candidate.todo_id != todo_id);
            choice.candidates.push(Candidate {
                todo_id: todo_id.to_string(),
                task,
                why: review.reply.clone(),
                minutes,
                open: Vec::new(),
            });
            self.start_candidate(now, choice, Some(todo_id))?;
        }
        Ok(record)
    }

    /// "다른 일 받기": pick anew, knowing what the user turns down and why. The old
    /// offer stands when the AI has nothing else or cannot answer.
    fn offer_others(
        &self,
        now: DateTime<Utc>,
        choice: &Choice,
        reason: &str,
    ) -> Result<ChangeRecord, PlannerError> {
        let open = self.open_todos();
        let offered = choice
            .candidates
            .iter()
            .filter_map(|candidate| open.iter().find(|todo| todo.id == candidate.todo_id))
            .map(|todo| format!("\"{}\"", todo.title))
            .collect::<Vec<_>>()
            .join(", ");
        let turned_down = TurnedDown {
            at: now,
            offered: offered.clone(),
            reason: reason.to_string(),
        };
        let next = self.pick(now, Some(&turned_down))?;
        let review = Review {
            approved: true,
            reply: "적은 이유를 보고 AI가 다시 골랐습니다.".into(),
            ..Default::default()
        };
        let record = self.record_decision(
            now,
            ChangeKind::Repick,
            Some(&offered),
            reason,
            &review,
            &open,
            None,
        )?;
        self.state
            .update(|planner_state| planner_state.choice = Some(next.clone()))?;
        Ok(record)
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
        let offered = choice.candidates.len();
        choice
            .candidates
            .retain(|candidate| check_ready(&open, &candidate.todo_id).is_ok());
        choice.narrowed |= choice.candidates.len() < offered;
        (!choice.candidates.is_empty()).then_some(choice)
    }

    /// Ask the AI for the to-dos that fit now; `turned_down` is the offer the user turns down
    /// when they ask for something else. Changes nothing.
    pub(super) fn pick(
        &self,
        now: DateTime<Utc>,
        turned_down: Option<&TurnedDown>,
    ) -> Result<Choice, PlannerError> {
        let open = self.open_todos();
        let state = self.state.get();
        let turned_down_before: Vec<TurnedDown> = state
            .requests
            .iter()
            .filter(|request| {
                request.request == ChangeKind::Repick
                    && request.approved
                    && now - request.at < Duration::hours(TURNED_DOWN_HOURS)
            })
            .map(|request| TurnedDown {
                at: request.at,
                offered: request.from_task.clone(),
                reason: request.reason.clone(),
            })
            .collect();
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
            turned_down,
            turned_down_before: &turned_down_before,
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
            narrowed: false,
            without_offer: false,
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

/// The sentence the AI meant: now and then it goes on with an empty line and dots, or with a
/// closing bracket that nothing opened.
fn one_sentence(text: &str) -> String {
    let mut sentence = text.trim().lines().next().unwrap_or_default().trim_end();
    while let Some((closing, opening)) = [(')', '('), (']', '['), ('}', '{')]
        .into_iter()
        .find(|(closing, _)| sentence.ends_with(*closing))
    {
        if sentence.matches(opening).count() >= sentence.matches(closing).count() {
            break;
        }
        sentence = sentence[..sentence.len() - 1].trim_end();
    }
    sentence.to_string()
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
    for mut candidate in answer.candidates.iter().rev().cloned() {
        candidate.why = one_sentence(&candidate.why);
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

#[cfg(test)]
mod tests {
    #[test]
    fn what_the_ai_adds_after_the_sentence_is_dropped() {
        for (written, meant) in [
            ("눈을 쉬게 하기 좋습니다.]", "눈을 쉬게 하기 좋습니다."),
            (
                "먼저 끝내기 좋습니다.\n\n...\t...\n",
                "먼저 끝내기 좋습니다.",
            ),
            ("마감이 가깝습니다(1월 8일)", "마감이 가깝습니다(1월 8일)"),
            ("짧습니다.)]", "짧습니다."),
            ("", ""),
        ] {
            assert_eq!(super::one_sentence(written), meant);
        }
    }
}
