//! Responsibility: Keep the reflection box and ask the AI which rules it shows need mending (see
//! [`crate::reflection`]): add and remove items, say when the reminder is due, keep the AI's
//! proposals, and empty the box once a reflection is done.

use super::{PlannerError, TaskPlanner};
use crate::reflection::{
    checked_proposals, ReflectionInput, ReflectionItem, ReflectionProposals, RefusedProposal,
    RulesRequest, MAX_REFLECTION_ITEMS,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use tracing::info;

/// The longest period a reflection looks at.
const MAX_PERIOD_DAYS: i64 = 62;

impl TaskPlanner {
    /// Put an item in the box (a decision the user marked wrong or a timetable correction).
    pub fn add_reflection(
        &self,
        now: DateTime<Utc>,
        input: ReflectionInput,
    ) -> Result<ReflectionItem, PlannerError> {
        let clip = |text: &str, length: usize| text.trim().chars().take(length).collect::<String>();
        let kind = input
            .kind
            .ok_or_else(|| PlannerError::Reflection("무엇에 대한 기록인지 빠졌습니다".into()))?;
        if input.note.trim().is_empty() && input.should.trim().is_empty() {
            return Err(PlannerError::Reflection("메모를 적으세요".into()));
        }
        let item = ReflectionItem {
            id: format!("r{}", now.timestamp_millis()),
            added_at: now,
            decided_at: input.decided_at.unwrap_or(now),
            kind,
            decided: clip(&input.decided, 300),
            context: clip(&input.context, 600),
            should: clip(&input.should, 300),
            note: clip(&input.note, 600),
        };
        self.state.update(|planner_state| {
            planner_state.reflections.push(item.clone());
            let extra = planner_state
                .reflections
                .len()
                .saturating_sub(MAX_REFLECTION_ITEMS);
            planner_state.reflections.drain(..extra);
        })?;
        info!("reflection item added: {:?} {}", item.kind, item.decided);
        Ok(item)
    }

    pub fn remove_reflection(&self, id: &str) -> Result<(), PlannerError> {
        self.state.update(|planner_state| {
            planner_state.reflections.retain(|item| item.id != id);
        })?;
        Ok(())
    }

    /// The reminder came since the last reflection and the box has something: since when.
    pub fn reflection_due(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if self.state.get().reflections.is_empty() {
            return None;
        }
        self.reminder_due(now)
    }

    /// The reminder came since the last reflection, whatever there is to look at.
    pub fn reminder_due(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let state = self.state.get();
        let due = self.config.get().reflection_reminder.last_due(now)?;
        state
            .reflection_done_at
            .is_none_or(|done| done < due)
            .then_some(due)
    }

    /// The user put the reminder off ("나중에"): it comes again at its next time.
    pub fn put_off_reflection(&self, now: DateTime<Utc>) -> Result<(), PlannerError> {
        self.state
            .update(|planner_state| planner_state.reflection_done_at = Some(now))?;
        Ok(())
    }

    /// Ask the AI which rules need mending from the box and the timetable from `from` to `to`
    /// (local dates); the answer is kept until applied or asked again.
    pub fn propose_rules(
        &self,
        now: DateTime<Utc>,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<ReflectionProposals, PlannerError> {
        if to < from || (to - from).num_days() >= MAX_PERIOD_DAYS {
            return Err(PlannerError::Reflection(format!(
                "기간은 하루에서 {MAX_PERIOD_DAYS}일 사이로 고르세요"
            )));
        }
        let state = self.state.get();
        if state.reflections.is_empty() {
            return Err(PlannerError::Reflection(
                "돌아보기 함이 비어 있습니다. 판단 옆의 느낌표 아이콘이나 시간표의 칸을 눌러 먼저 담으세요"
                    .into(),
            ));
        }
        let config = self.config.get();
        let start = super::local_midnight_for(from);
        let end = super::local_midnight_for(to + Duration::days(1));
        let timetable = self.timetable(start, end.min(now), now);
        let open = self.open_todos();
        let now_local = super::local_now_text(now);
        let advisor = (self.advisor)(&self.focus.ai_settings())?;
        let request = RulesRequest {
            now_local: &now_local,
            life_rules: &config.life_rules,
            appointment_rules: &config.appointment_rules,
            usage_rules: &config.usage_rules,
            instructions: &config.instructions,
            open: &open,
            from,
            to,
            timetable: &timetable,
            items: &state.reflections,
            refused: &state.reflection_refusals,
        };
        let answer = advisor.propose_rules(&request)?;
        let (proposals, not_ruled) = checked_proposals(answer, &request);
        let kept = ReflectionProposals {
            at: now,
            from,
            to,
            proposals,
            not_ruled,
        };
        self.state.update(|planner_state| {
            planner_state.reflection_proposals = Some(kept.clone());
            planner_state.reflection_result.clear();
        })?;
        info!("reflection: {} rules to mend", kept.proposals.len());
        Ok(kept)
    }

    /// The user will not write the rule the proposal `id` points at: it goes with the items
    /// only it rests on, and the AI is told not to point at it again.
    pub fn refuse_proposal(
        &self,
        now: DateTime<Utc>,
        id: &str,
        reason: &str,
    ) -> Result<(), PlannerError> {
        let mut found = false;
        self.state.update(|planner_state| {
            let Some(answer) = &mut planner_state.reflection_proposals else {
                return;
            };
            let Some(index) = answer
                .proposals
                .iter()
                .position(|proposal| proposal.id == id)
            else {
                return;
            };
            found = true;
            let proposal = answer.proposals.remove(index);
            let still_needed = |item_id: &String| {
                answer
                    .proposals
                    .iter()
                    .any(|other| other.evidence.contains(item_id))
            };
            planner_state
                .reflections
                .retain(|item| !proposal.evidence.contains(&item.id) || still_needed(&item.id));
            if answer.proposals.is_empty() {
                planner_state.reflection_done_at = Some(now);
                planner_state.reflection_proposals = None;
            }
            RefusedProposal {
                id: format!("n{}", now.timestamp_millis()),
                at: now,
                kind: proposal.kind,
                title: proposal.title,
                current: proposal.current,
                which: proposal.which,
                todo_id: proposal.todo_id,
                reason: reason.trim().chars().take(300).collect(),
            }
            .keep_in(&mut planner_state.reflection_refusals);
        })?;
        if found {
            Ok(())
        } else {
            Err(PlannerError::Reflection(
                "그 규칙은 이제 제안에 없습니다".into(),
            ))
        }
    }

    /// The AI may point at the refused rule `id` again.
    pub fn forget_refusal(&self, id: &str) -> Result<(), PlannerError> {
        self.state.update(|planner_state| {
            planner_state
                .reflection_refusals
                .retain(|refusal| refusal.id != id);
        })?;
        Ok(())
    }

    /// The reflection is done: the items behind the rules the user mended (`mended`, proposal
    /// ids) leave the box, and the rest stay to be seen again; the proposals go, and `result`
    /// says what was done with them.
    pub fn finish_reflection(
        &self,
        now: DateTime<Utc>,
        mended: &[String],
        result: Vec<String>,
    ) -> Result<(), PlannerError> {
        self.state.update(|planner_state| {
            if let Some(answer) = planner_state.reflection_proposals.take() {
                let used: Vec<String> = answer
                    .proposals
                    .iter()
                    .filter(|proposal| mended.contains(&proposal.id))
                    .flat_map(|proposal| proposal.evidence.clone())
                    .collect();
                planner_state
                    .reflections
                    .retain(|item| !used.contains(&item.id));
            }
            planner_state.reflection_done_at = Some(now);
            planner_state.reflection_result = result;
        })?;
        Ok(())
    }
}
