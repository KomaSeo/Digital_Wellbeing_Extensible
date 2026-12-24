//! Responsibility: Show the appointments as a calendar of seven days and let the user make and
//! change them with the mouse (the owner: "이왕이면 나 약속 정하는 것도 그렇게 바꾸었으면
//! 좋겠어", after the strict hours moved to a week grid): dragging over an empty place opens
//! the appointment form for that time, dragging an appointment's edge or middle changes its
//! times (sent like the form's "고치기", so the AI reviews it when the owner set it so), and
//! clicking it opens what can be done with it (edit, skip this once, remove).

use super::{AppointmentForm, FocusApp};
use crate::week_grid::{clock_text, GridAction, GridBlock, GridColumn, MINUTES_PER_DAY};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone, Timelike, Utc};
use eframe::egui;
use serde_json::json;
use std::sync::atomic::Ordering;
use task_planner::{Appointment, AppointmentInput, PlannerStatus};

const DAYS_SHOWN: i64 = 7;
/// How far ahead the planner lists every occurrence itself (its `OCCURRENCE_DAYS_AHEAD`);
/// later days are worked out here from the repeating appointments.
const LISTED_DAYS_AHEAD: i64 = 7;
const BLUE: egui::Color32 = egui::Color32::from_rgb(70, 110, 190);
const RUNNING: egui::Color32 = egui::Color32::from_rgb(60, 150, 90);

/// `day` at `minutes` after its midnight, local time, as UTC.
fn moment(day: NaiveDate, minutes: u32) -> Option<DateTime<Utc>> {
    let midnight = Local
        .from_local_datetime(&day.and_hms_opt(0, 0, 0)?)
        .earliest()?;
    Some((midnight + Duration::minutes(i64::from(minutes))).with_timezone(&Utc))
}

fn minutes_of(time: DateTime<Utc>) -> u32 {
    let local = time.with_timezone(&Local);
    local.hour() * 60 + local.minute()
}

/// The occurrences on `first_day` and the six days after it: the planner's own list for the
/// coming week (it knows the days skipped), and beyond it the repeating appointments' days
/// and the one-off appointments, from the list of every appointment.
fn occurrences(planner: &PlannerStatus, first_day: NaiveDate) -> Vec<Appointment> {
    let today = Local::now().date_naive();
    let last_day = first_day + Duration::days(DAYS_SHOWN - 1);
    let listed_until = today + Duration::days(LISTED_DAYS_AHEAD);
    let day_of = |time: DateTime<Utc>| time.with_timezone(&Local).date_naive();
    let shown = |appointment: &Appointment| {
        day_of(appointment.end) >= first_day && day_of(appointment.start) <= last_day
    };
    let mut found: Vec<Appointment> = planner
        .appointments
        .iter()
        .filter(|appointment| shown(appointment))
        .cloned()
        .collect();
    for listed in &planner.appointment_list {
        let next = &listed.next;
        if !next.repeats() {
            if day_of(next.start) > listed_until && shown(next) {
                found.push(next.clone());
            }
            continue;
        }
        let series = task_planner::series_id(&next.id).to_string();
        let start_minutes = minutes_of(next.start);
        let length = next.end - next.start;
        let first_beyond = (listed_until + Duration::days(1)).max(first_day);
        for day in first_beyond.iter_days().take_while(|day| *day <= last_day) {
            let weekday = day.weekday().num_days_from_monday() as u8;
            if day < day_of(next.start) || !next.repeat_weekdays.contains(&weekday) {
                continue;
            }
            let Some(start) = moment(day, start_minutes) else {
                continue;
            };
            found.push(Appointment {
                id: format!("{series}@{day}"),
                start,
                end: start + length,
                ..next.clone()
            });
        }
    }
    found.sort_by_key(|appointment| appointment.start);
    found.dedup_by(|later, earlier| later.id == earlier.id);
    found
}

impl FocusApp {
    /// The calendar of the appointments, and the window of the one clicked.
    pub(super) fn appointment_calendar_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let today = Local::now().date_naive();
        let first_day = self
            .todo_ui
            .appointment_first_day
            .unwrap_or(today)
            .max(today);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(first_day > today, egui::Button::new("◀ 앞 7일"))
                .clicked()
            {
                self.todo_ui.appointment_first_day =
                    Some((first_day - Duration::days(DAYS_SHOWN)).max(today));
            }
            if ui
                .add_enabled(first_day > today, egui::Button::new("오늘"))
                .clicked()
            {
                self.todo_ui.appointment_first_day = None;
            }
            if ui.button("다음 7일 ▶").clicked() {
                self.todo_ui.appointment_first_day = Some(first_day + Duration::days(DAYS_SHOWN));
            }
        });
        let days: Vec<NaiveDate> = first_day.iter_days().take(DAYS_SHOWN as usize).collect();
        let columns: Vec<GridColumn> = days
            .iter()
            .map(|day| GridColumn {
                title: crate::timetable::weekday_korean(*day).to_string(),
                subtitle: day.format("%m-%d").to_string(),
                today: *day == today,
            })
            .collect();
        let running = planner
            .assignment
            .as_ref()
            .and_then(|assignment| assignment.appointment_id.clone());
        let found = occurrences(planner, first_day);
        // An appointment over midnight is two blocks with the same key.
        let mut blocks = Vec::new();
        for appointment in &found {
            for (column, day) in days.iter().enumerate() {
                let Some((day_start, day_end)) = moment(*day, 0).zip(moment(*day, MINUTES_PER_DAY))
                else {
                    continue;
                };
                let start = appointment.start.max(day_start);
                let end = appointment.end.min(day_end);
                if end <= start {
                    continue;
                }
                let to_minutes = |time: DateTime<Utc>| {
                    ((time - day_start)
                        .num_minutes()
                        .clamp(0, i64::from(MINUTES_PER_DAY))) as u32
                };
                blocks.push(GridBlock {
                    key: appointment.id.clone(),
                    column,
                    start: to_minutes(start),
                    end: to_minutes(end),
                    label: appointment.title.clone(),
                    color: if running.as_deref() == Some(appointment.id.as_str()) {
                        RUNNING
                    } else {
                        BLUE
                    },
                    // One over midnight is changed in the form.
                    movable: appointment.start >= day_start && appointment.end <= day_end,
                });
            }
        }
        let now = Local::now();
        let now_mark = days
            .iter()
            .position(|day| *day == today)
            .map(|column| (column, now.hour() * 60 + now.minute()));
        let action = self.todo_ui.appointment_grid.ui(
            ui,
            "appointment_grid",
            &columns,
            &blocks,
            8,
            now_mark,
        );
        match action {
            Some(GridAction::Create { column, start, end }) => {
                let end = if end >= MINUTES_PER_DAY { 0 } else { end };
                self.todo_ui.appointment_form = AppointmentForm {
                    date: days[column].format("%Y-%m-%d").to_string(),
                    start: clock_text(start),
                    end: clock_text(end),
                    ..Default::default()
                };
                self.todo_ui.appointment_editing = None;
                self.todo_ui.appointment_form_open = true;
                self.todo_ui.appointment_scroll_to_form = true;
            }
            Some(GridAction::Open { key }) => self.todo_ui.appointment_opened = Some(key),
            Some(GridAction::Change {
                key,
                column,
                start,
                end,
            }) => {
                if let Some(appointment) = found.iter().find(|appointment| appointment.id == key) {
                    if let (Some(new_start), Some(new_end)) =
                        (moment(days[column], start), moment(days[column], end))
                    {
                        // A repeating appointment changes on every day, from that day on.
                        self.send(
                            "todo_change",
                            json!({
                                "change": {
                                    "kind": "edit_appointment",
                                    "appointment_id": task_planner::series_id(&appointment.id),
                                    "appointment": {
                                        "title": appointment.title,
                                        "notes": appointment.notes,
                                        "start": new_start,
                                        "end": new_end,
                                        "repeat_weekdays": appointment.repeat_weekdays,
                                    },
                                },
                                "reason": "",
                                "via": "to-do tab",
                            }),
                        );
                    }
                }
            }
            None => {}
        }
        self.opened_appointment_ui(ui, &found);
    }

    /// The window of the appointment clicked in the calendar: when, what, and the buttons.
    fn opened_appointment_ui(&mut self, ui: &mut egui::Ui, found: &[Appointment]) {
        let Some(key) = self.todo_ui.appointment_opened.clone() else {
            return;
        };
        let Some(appointment) = found
            .iter()
            .find(|appointment| appointment.id == key)
            .cloned()
        else {
            self.todo_ui.appointment_opened = None;
            return;
        };
        let idle = !self.pending.load(Ordering::SeqCst);
        let mut open = true;
        let mut close = false;
        egui::Window::new("약속")
            .id(egui::Id::new("appointment_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.strong(&appointment.title);
                ui.label(super::appointment_time_text(appointment.start, appointment.end));
                if appointment.repeats() {
                    ui.label(format!(
                        "{} 반복",
                        task_planner::weekdays_korean(&appointment.repeat_weekdays)
                    ));
                }
                if !appointment.notes.is_empty() {
                    ui.small(&appointment.notes);
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(idle, egui::Button::new("고치기")).clicked() {
                        self.open_appointment_form(&appointment);
                        close = true;
                    }
                    if appointment.repeats()
                        && ui
                            .add_enabled(idle, egui::Button::new("이번만 빼기"))
                            .on_hover_text("이 날짜의 약속만 뺍니다. 다음 반복부터는 그대로 합니다.")
                            .clicked()
                    {
                        self.send(
                            "todo_change",
                            json!({
                                "change": { "kind": "remove_appointment", "appointment_id": appointment.id },
                                "reason": "",
                            }),
                        );
                        close = true;
                    }
                    let remove_label = if appointment.repeats() {
                        "반복 전체 지우기"
                    } else {
                        "지우기"
                    };
                    if ui.add_enabled(idle, egui::Button::new(remove_label)).clicked() {
                        self.send(
                            "todo_change",
                            json!({
                                "change": {
                                    "kind": "remove_appointment",
                                    "appointment_id": task_planner::series_id(&appointment.id),
                                },
                                "reason": "",
                            }),
                        );
                        close = true;
                    }
                });
            });
        if !open || close {
            self.todo_ui.appointment_opened = None;
        }
    }

    /// Open the appointment form to edit `appointment` (every day of a repeating one).
    pub(super) fn open_appointment_form(&mut self, appointment: &Appointment) {
        self.todo_ui.appointment_form = AppointmentForm::filled(
            &AppointmentInput {
                title: appointment.title.clone(),
                notes: appointment.notes.clone(),
                start: appointment.start,
                end: appointment.end,
                away_from_computer: None,
                repeat_weekdays: appointment.repeat_weekdays.clone(),
            },
            "",
        );
        self.todo_ui.appointment_editing =
            Some(task_planner::series_id(&appointment.id).to_string());
        self.todo_ui.appointment_form_open = true;
        self.todo_ui.appointment_scroll_to_form = true;
    }
}
