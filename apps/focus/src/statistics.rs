//! Responsibility: Show what already happened (the Statistics tab), in two parts: the
//! records (the work left by deadline, the timetable of a chosen period (`timetable.rs`), today's
//! summary, finished to-dos, change requests with the AI's answers, recent AI verdicts) and
//! the AI's cost (usage per feature, window-check steps).

use crate::{FocusApp, GREEN, RED};
use agent_api::user_api::{Status, Verdict};
use chrono::{Duration, Local};
use eframe::egui;
use task_planner::PlannerStatus;

impl FocusApp {
    /// The Statistics tab, in two parts (the owner: "1. 시간표 + 앞으로 7일 + 할 일 통계 2.
    /// API 값 관련 통계"): the records, and what the AI costs.
    pub(crate) fn statistics_tab(&mut self, ui: &mut egui::Ui, status: &Status) {
        crate::style::section(ui, "통계");
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.statistics_view,
                StatisticsView::Records,
                "시간표와 할 일",
            );
            ui.selectable_value(&mut self.statistics_view, StatisticsView::AiCost, "AI 비용");
        });
        match self.statistics_view {
            StatisticsView::Records => self.records_ui(ui, status),
            StatisticsView::AiCost => self.ai_cost_ui(ui, status),
        }
    }

    /// What the AI costs: the usage per feature and how often a window check went to a larger
    /// model.
    fn ai_cost_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        ui.label(
            "AI를 부를 때 든 비용(추정)과, 창 검사가 윗단계 모델로 넘어간 횟수를 보여 줍니다.",
        );
        crate::style::section(ui, "AI 사용량");
        if let Some(cost) = status.ai_cost_today_usd {
            ui.label(if status.daily_budget_usd > 0.0 {
                format!(
                    "이 계정의 오늘 AI 비용(추정): ${cost:.2} / 하루 예산 ${:.2}",
                    status.daily_budget_usd
                )
            } else {
                format!("이 계정의 오늘 AI 비용(추정): ${cost:.2}")
            });
        }
        match self.settings.latest_snapshot() {
            Some(snapshot) => {
                crate::settings::usage_ui(ui, &snapshot);
                crate::settings::escalation_ui(ui, &snapshot);
            }
            None => {
                ui.label("agent에 연결하는 중…");
            }
        }
    }

    /// The records: the next seven days, the timetable, the to-dos, the recent verdicts.
    fn records_ui(&mut self, ui: &mut egui::Ui, status: &Status) {
        ui.label(
            "앞으로 7일 동안 일이 얼마나 남았는지와 지난 기록을 보여 줍니다. 설정이나 할 일은 여기서 \
             바꾸지 않습니다.",
        );
        if let Some(planner) = status.planner.clone() {
            self.week_ui(ui, &planner);
        }

        self.timetable.ui(ui, self.session);

        if let Some(planner) = status.planner.clone() {
            crate::style::section(ui, "할 일");
            self.today_ui(ui, status, &planner);
            crate::todo::done_ui(ui, &planner);
            crate::todo::log_ui(ui, &planner);
        }

        crate::style::section(ui, "최근 AI 판정");
        if status.verdicts.is_empty() {
            ui.label("아직 판정이 없습니다.");
        }
        for verdict_record in &status.verdicts {
            let (color, verdict_label) = match verdict_record.verdict {
                Verdict::OnTask => (GREEN, "할 일에 맞음"),
                Verdict::OffTask => (RED, "딴짓"),
                Verdict::Unsure => (egui::Color32::GRAY, "애매함"),
                Verdict::NotRelated => (egui::Color32::from_rgb(120, 150, 120), "관계없음(통과)"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    verdict_record
                        .at
                        .with_timezone(&Local)
                        .format("%m-%d %H:%M")
                        .to_string(),
                );
                ui.colored_label(color, verdict_label);
                ui.label(format!(
                    "{} — {}",
                    verdict_record.process_name, verdict_record.reason
                ));
                if !verdict_record.action.is_empty() {
                    ui.strong(format!("[{}]", action_label(&verdict_record.action)));
                }
                self.flag_button_ui(
                    ui,
                    format!(
                        "v{}{}",
                        verdict_record.at.timestamp(),
                        verdict_record.process_name
                    ),
                    task_planner::reflection::ReflectionKind::WindowCheck,
                    verdict_record.at,
                    format!(
                        "{verdict_label}: {} \"{}\"{}",
                        verdict_record.process_name,
                        verdict_record.title,
                        if verdict_record.action.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", action_label(&verdict_record.action))
                        }
                    ),
                    format!("AI 이유: {}", verdict_record.reason),
                );
            });
            self.flag_form_ui(
                ui,
                &format!(
                    "v{}{}",
                    verdict_record.at.timestamp(),
                    verdict_record.process_name
                ),
            );
        }
    }
}

/// Responsibility: Name the part of the Statistics tab shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum StatisticsView {
    #[default]
    Records,
    AiCost,
}

impl FocusApp {
    /// The work left by deadline (counted here, no AI). The AI's 7-day plan that was below it
    /// is gone (the owner: "7일 계획 세우는 것도 의미가 없다. 어차피 시뮬레이션으로 계산 할
    /// 거니까").
    fn week_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        crate::style::section(ui, "앞으로 7일");
        let today = Local::now().date_naive();
        let last_day = today + Duration::days(6);
        // Minutes still needed per to-do: its estimate minus the time already spent.
        let mut buckets: [(&str, i64, usize); 5] = [
            ("마감 지남", 0, 0),
            ("오늘 마감", 0, 0),
            ("앞으로 7일 안 마감(내일부터)", 0, 0),
            ("그 뒤 마감", 0, 0),
            ("마감 없음", 0, 0),
        ];
        for todo in &planner.open_todos {
            let index = match todo.deadline {
                Some(deadline) if deadline < today => 0,
                Some(deadline) if deadline == today => 1,
                Some(deadline) if deadline <= last_day => 2,
                Some(_) => 3,
                None => 4,
            };
            match todo.estimate_minutes {
                Some(estimate) => {
                    let spent = planner.minutes_total.get(&todo.id).copied().unwrap_or(0);
                    buckets[index].1 += (i64::from(estimate) - spent).max(0);
                }
                None => buckets[index].2 += 1,
            }
        }
        ui.label("남은 일(할 일의 예상 시간에서 이미 들인 시간을 뺀 것):");
        egui::Grid::new("work_left").num_columns(2).show(ui, |ui| {
            for (label, minutes, without_estimate) in buckets {
                ui.label(label);
                let extra = if without_estimate > 0 {
                    format!(" (예상 시간이 없는 할 일 {without_estimate}개)")
                } else {
                    String::new()
                };
                ui.label(format!("{}{extra}", hours_text(minutes)));
                ui.end_row();
            }
        });
    }
}

/// `150` → `2시간 30분`.
fn hours_text(minutes: i64) -> String {
    let minutes = minutes.max(0);
    match (minutes / 60, minutes % 60) {
        (0, rest) => format!("{rest}분"),
        (hours, 0) => format!("{hours}시간"),
        (hours, rest) => format!("{hours}시간 {rest}분"),
    }
}

/// What the monitor did, in Korean ("tab closed", "blocked", "strike 1/2").
fn action_label(action: &str) -> String {
    if let Some(rest) = action.strip_prefix("access revoked, ") {
        return format!("접근 허용 취소, {}", action_label(rest));
    }
    match action {
        "tab closed" => "탭 닫음".to_string(),
        "tab closed (already blocked)" => "탭 닫음(이미 차단된 탭)".to_string(),
        "blocked" => "차단".to_string(),
        "blocked, window minimized" => "차단, 창 최소화".to_string(),
        other => match other.strip_prefix("strike ") {
            Some(count) => format!("경고 {count}"),
            None => other.to_string(),
        },
    }
}
