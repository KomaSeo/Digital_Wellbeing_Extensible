//! Responsibility: Draw cheat time ("비상 사용") on the Settings tab: what is left and the start
//! button, and how it is given: the charges, whether unused minutes gather, the hours it may be
//! used in, the longest use, and what a week under these rules gives (the owner: "비상 사용의
//! 사용 조건을 좀 더 커스터마이징을 하고 싶어"; the owner chose this screen from a mockup).

use super::strict_hours::{HoursWords, WeekHoursEditor};
use super::*;
use crate::timetable::moment_text;
use crate::todo::minutes_text;
use chrono::NaiveTime;
use task_planner::{ChargeTable, CheatConfig};

const DAY_NAMES: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];
/// How far the lines under a switch are set in.
const INDENT: f32 = 24.0;

/// Responsibility: Hold one charge as the user writes it (its time may be half typed).
#[derive(Clone)]
struct ChargeRow {
    weekdays: [bool; 7],
    time_text: String,
    minutes: u32,
}

impl ChargeRow {
    fn time(&self) -> Option<NaiveTime> {
        NaiveTime::parse_from_str(self.time_text.trim(), "%H:%M").ok()
    }

    /// What is wrong with it, if anything: such a row counts for nothing.
    fn problem(&self) -> Option<&'static str> {
        if self.time().is_none() {
            Some("충전 시각을 24시간제로 적으세요(예: 18:00).")
        } else if !self.weekdays.contains(&true) {
            Some("충전할 요일을 하나 이상 고르세요.")
        } else {
            None
        }
    }
}

/// Responsibility: Keep the charge rows and the hours grid between frames.
#[derive(Default)]
pub(super) struct CheatEditor {
    rows: Vec<ChargeRow>,
    /// The charges the rows were last written as; others mean the settings changed elsewhere.
    written: Option<Vec<String>>,
    hours: WeekHoursEditor,
}

impl CheatEditor {
    /// The charges, one row each.
    fn charges_ui(&mut self, ui: &mut egui::Ui, charges: &mut Vec<String>) {
        if self.written.as_ref() != Some(charges) {
            self.rows = charges.iter().filter_map(|text| row_of(text)).collect();
            self.written = Some(charges.clone());
        }
        let mut remove = None;
        let mut changed = false;
        for (index, row) in self.rows.iter_mut().enumerate() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (on, name) in row.weekdays.iter_mut().zip(DAY_NAMES) {
                    changed |= ui.toggle_value(on, name).changed();
                }
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_space(4.0);
                changed |= ui
                    .add(
                        egui::TextEdit::singleline(&mut row.time_text)
                            .hint_text("18:00")
                            .desired_width(50.0),
                    )
                    .changed();
                ui.label("에");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut row.minutes)
                            .range(1..=5040)
                            .suffix("분"),
                    )
                    .changed();
                if ui.button("빼기").clicked() {
                    remove = Some(index);
                }
            });
            if let Some(problem) = row.problem() {
                ui.colored_label(RED, problem);
            }
        }
        if let Some(index) = remove {
            self.rows.remove(index);
            changed = true;
        }
        if ui.button("충전 더하기").clicked() {
            self.rows.push(ChargeRow {
                weekdays: [true; 7],
                time_text: "18:00".into(),
                minutes: 15,
            });
            changed = true;
        }
        if changed {
            *charges = charges_of(&self.rows);
            self.written = Some(charges.clone());
        }
    }
}

fn row_of(text: &str) -> Option<ChargeRow> {
    let (weekdays, time, minutes) = task_planner::parse_charge(text)?;
    Some(ChargeRow {
        weekdays: std::array::from_fn(|day| weekdays.contains(&(day as u8))),
        time_text: time.format("%H:%M").to_string(),
        minutes,
    })
}

/// The rows as `planner.json` keeps them; rows of the same moment add up.
fn charges_of(rows: &[ChargeRow]) -> Vec<String> {
    let mut table = ChargeTable::default();
    for row in rows.iter().filter(|row| row.problem().is_none()) {
        let Some(time) = row.time() else { continue };
        for (day, on) in row.weekdays.iter().enumerate() {
            if *on {
                table.add(day as u8, time, row.minutes);
            }
        }
    }
    table.entries()
}

/// The examples the user can fill the rules with, and go on from.
fn examples(current: &CheatConfig) -> [(&'static str, CheatConfig); 3] {
    let charges = |entries: &[&str]| entries.iter().map(|entry| entry.to_string()).collect();
    let plain = CheatConfig {
        mode: CheatMode::Charge,
        carry_over: false,
        hours_limited: false,
        use_limited: false,
        ..current.clone()
    };
    [
        (
            "하루 여러 번 조금씩",
            CheatConfig {
                charges: charges(&["0123456 12:00 15", "0123456 18:00 15", "0123456 22:00 15"]),
                ..plain.clone()
            },
        ),
        (
            "아껴서 주말에 몰아 쓰기",
            CheatConfig {
                charges: charges(&["0123456 05:00 20"]),
                carry_over: true,
                carry_limit_minutes: 140,
                hours_limited: true,
                hours: vec!["56 10:00-23:00".into()],
                ..plain.clone()
            },
        ),
        (
            "저녁에만",
            CheatConfig {
                charges: charges(&["0123456 05:00 60"]),
                hours_limited: true,
                hours: vec!["0123456 19:00-23:00".into()],
                use_limited: true,
                use_minutes: 30,
                rest_minutes: 30,
                ..plain
            },
        ),
    ]
}

/// A part's title.
fn part(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(egui::RichText::new(title).size(16.0).strong());
}

/// Lines that belong to the switch above them.
fn under_switch(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(INDENT);
        ui.vertical(content);
    });
}

/// "매일 05:00에 20분" for an entry of [`CheatConfig::charges`].
fn charge_text(text: &str) -> String {
    task_planner::parse_charge(text).map_or_else(
        || text.to_string(),
        |(weekdays, time, minutes)| {
            format!(
                "{} {}에 {}",
                super::weekdays_text(&weekdays),
                time.format("%H:%M"),
                minutes_text(i64::from(minutes))
            )
        },
    )
}

/// One change of the cheat settings as the user reads it.
pub(super) fn edit_text(edit: &Edit) -> String {
    let Some((_, [field])) = edit.path().split_first() else {
        return edit.describe();
    };
    let listed = |items: &[Value]| -> String {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(|item| match field.as_str() {
                "charges" => charge_text(item),
                "hours" => strict_span_text(item),
                _ => item.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let name = match field.as_str() {
        "mode" => "방식",
        "charges" => "충전",
        "carry_over" => "안 쓴 시간 모아 두기",
        "carry_limit_minutes" => "가장 많이 모을 수 있는 시간",
        "hours_limited" => "정한 시간에만 쓰기",
        "hours" => "쓸 수 있는 시간",
        "use_limited" => "한 번에 쓰는 시간을 제한하기",
        "use_minutes" => "한 번에 쓰는 시간",
        "rest_minutes" => "다시 시작할 때까지 쉬는 시간",
        "times" => "저절로 시작하는 시간대",
        _ => return edit.describe(),
    };
    match edit {
        Edit::AddItems { items, .. } => format!("{name} 더하기: {}", listed(items)),
        Edit::RemoveItems { items, .. } => format!("{name} 빼기: {}", listed(items)),
        Edit::Set { value, .. } => {
            let value_text = match value {
                Value::Bool(true) => "켬".to_string(),
                Value::Bool(false) => "끔".to_string(),
                Value::Number(minutes) => minutes_text(minutes.as_i64().unwrap_or_default()),
                Value::String(mode) => match mode.as_str() {
                    "off" => "끄기".to_string(),
                    "charge" => "충전해서 쓰기".to_string(),
                    "times" => "정해진 시간대에 저절로 시작".to_string(),
                    _ => mode.clone(),
                },
                _ => return edit.describe(),
            };
            format!("{name} → {value_text}")
        }
        _ => edit.describe(),
    }
}

/// What a week under `cheat` gives, in a tinted box.
fn outlook_ui(ui: &mut egui::Ui, cheat: &CheatConfig) {
    let days = task_planner::week_outlook(cheat);
    let total: u32 = days.iter().map(|day| day.charged_minutes).sum();
    let longest = days
        .iter()
        .map(|day| day.longest_minutes)
        .max()
        .unwrap_or_default();
    let summary = if total == 0 {
        "충전이 없어서 비상 사용을 쓸 수 없습니다.".to_string()
    } else if longest == 0 {
        "쓸 수 있는 시간이 없어서 비상 사용을 시작할 수 없습니다.".to_string()
    } else {
        let best: Vec<u8> = (0..7_u8)
            .filter(|day| days[usize::from(*day)].longest_minutes == longest)
            .collect();
        let when = if best.len() == 7 {
            "매일".to_string()
        } else {
            let names: Vec<&str> = best
                .iter()
                .map(|day| DAY_NAMES[usize::from(*day)])
                .collect();
            format!("{}요일에", names.join("·"))
        };
        format!(
            "한 주에 모두 {}이 충전됩니다. 한 번에 가장 길게는 {}을 {when} 쓸 수 있습니다.",
            minutes_text(i64::from(total)),
            minutes_text(i64::from(longest))
        )
    };
    ui.add_space(8.0);
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(34, 56, 79))
        .corner_radius(6)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.visuals_mut().override_text_color = Some(egui::Color32::from_rgb(219, 232, 248));
            ui.label(egui::RichText::new("이렇게 됩니다").size(16.0).strong());
            ui.label(summary);
            egui::Grid::new("cheat_outlook")
                .num_columns(8)
                .min_col_width(38.0)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label("요일");
                    for name in DAY_NAMES {
                        ui.label(name);
                    }
                    ui.end_row();
                    let number = |minutes: u32| match minutes {
                        0 => "–".to_string(),
                        minutes => minutes.to_string(),
                    };
                    ui.label("충전되는 분");
                    for day in &days {
                        ui.label(number(day.charged_minutes));
                    }
                    ui.end_row();
                    ui.label("한 번에 쓸 수 있는 분");
                    for day in &days {
                        ui.strong(number(day.longest_minutes));
                    }
                    ui.end_row();
                });
            ui.small(
                "아래 줄은 월요일에 0분으로 시작해 하나도 안 쓰고 모았을 때, 그날 한 번에 가장 길게 쓸 \
                 수 있는 시간입니다. \"–\"는 그날 쓸 수 없다는 뜻입니다.",
            );
        });
}

impl SettingsTab {
    /// Cheat time (the owner: "엄격모드에서 치팅시간을 설정할 수 있도록 해줄래?"): what is left
    /// now, and how it is given. More of it is scheduled in strict mode; less applies at once.
    pub(super) fn cheat_ui(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &SettingsSnapshot,
        protected: bool,
        cheat_now: Option<CheatNow>,
    ) {
        crate::style::section(ui, "비상 사용");
        ui.label(
            "비상 사용은 AI의 창 검사와 AI가 건 차단이 쉬는 시간입니다. 그동안 하던 일은 일시 정지했다가 \
             비상 사용이 끝나면 다시 시작하고, 엄격 모드에서도 화면을 덮지 않습니다. AI에게 묻지 않고, 여기서 정한 시간이 한도입니다.",
        );
        if let Some(cheat_now) = cheat_now {
            self.cheat_now_ui(ui, &cheat_now);
        }
        if let Some(drafts) = &mut self.drafts {
            let cheat = &mut drafts.planner.cheat;
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut cheat.mode, CheatMode::Off, "끄기");
                ui.radio_value(&mut cheat.mode, CheatMode::Charge, "충전해서 쓰기");
                ui.radio_value(
                    &mut cheat.mode,
                    CheatMode::Times,
                    "정해진 시간대에 저절로 시작",
                );
            });
            match cheat.mode {
                CheatMode::Off => {
                    ui.small("비상 사용이 없습니다.");
                }
                CheatMode::Charge => charge_rules_ui(ui, &mut self.cheat_editor, cheat),
                CheatMode::Times => times_ui(
                    ui,
                    &mut cheat.times,
                    self.adding.entry("cheat_times").or_default(),
                ),
            }
        }
        if protected {
            ui.small(
                "엄격 모드에서는 비상 사용 시간을 줄이거나 조건을 좁히면 바로 적용되고, 늘리거나 충전 \
                 시각이나 방식을 바꾸면 예약됩니다.",
            );
        }
        self.block_bar(ui, &CHEAT, snapshot, protected);
    }

    /// The cheat time in force: what is left and "비상 사용 시작" (charges), when it starts by
    /// itself (times of day), or, while it runs, when it ends and "비상 사용 끝내기". The buttons
    /// are here and not in the Work tab (the owner: "치팅 버튼을 일하기가 아니라 설정 창에
    /// 추가해줄래? 뭔가 치팅을 권장하는 느낌이 드네").
    fn cheat_now_ui(&mut self, ui: &mut egui::Ui, cheat_now: &CheatNow) {
        let cheat = &cheat_now.planner.cheat;
        let ready = !cheat_now.busy;
        if cheat_now.message.is_empty() {
            // The last request went through.
            self.cheat_sent = false;
        }
        if let Some(running) = &cheat.running {
            let minutes_left = (running.until - Utc::now()).num_minutes().max(0) + 1;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    GREEN,
                    format!(
                        "지금 비상 사용 중입니다. {}에 끝납니다({} 남음).",
                        crate::todo::local_time(running.until),
                        minutes_text(minutes_left)
                    ),
                );
                if ui
                    .add_enabled(ready, egui::Button::new("비상 사용 끝내기"))
                    .clicked()
                {
                    self.cheat_request = Some("cheat_end");
                    self.cheat_sent = true;
                }
            });
        } else {
            match cheat.mode {
                CheatMode::Off => {}
                CheatMode::Charge => {
                    let appointment = cheat_now
                        .planner
                        .assignment
                        .as_ref()
                        .is_some_and(|assignment| assignment.appointment_id.is_some());
                    let left = cheat.minutes_left.unwrap_or_default();
                    let refusal = if appointment {
                        Some("약속 중에는 비상 사용을 시작할 수 없습니다.")
                    } else if left <= 0 {
                        Some("남은 비상 사용 시간이 없습니다.")
                    } else if cheat.inside_hours == Some(false) {
                        Some("지금은 비상 사용을 쓸 수 있는 시간이 아닙니다.")
                    } else if cheat.rest_until.is_some() {
                        Some("비상 사용이 끝난 뒤 쉬는 중입니다.")
                    } else {
                        None
                    };
                    egui::Frame::new()
                        .fill(ui.visuals().faint_bg_color)
                        .corner_radius(6)
                        .inner_margin(10)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let start = ui
                                    .add_enabled(
                                        ready && refusal.is_none(),
                                        egui::Button::new("비상 사용 시작"),
                                    )
                                    .on_hover_text(
                                        "남은 비상 사용 시간만큼 AI의 창 검사와 AI가 건 차단을 쉽니다. \
                                         하던 일은 일시 정지하고, 비상 사용이 끝나면 다시 시작합니다.",
                                    )
                                    .on_disabled_hover_text(
                                        refusal.unwrap_or("앞의 요청을 기다리는 중입니다."),
                                    );
                                if start.clicked() {
                                    self.cheat_request = Some("cheat_start");
                                    self.cheat_sent = true;
                                }
                                ui.vertical(|ui| {
                                    let (main_line, second_line) = left_lines(cheat);
                                    ui.strong(main_line);
                                    if !second_line.is_empty() {
                                        ui.small(second_line);
                                    }
                                });
                            });
                        });
                }
                CheatMode::Times => {
                    ui.label(format!(
                        "지금은 날마다 {}에 비상 사용이 저절로 시작합니다.",
                        if cheat.times.is_empty() {
                            "(정한 시간대 없음)".to_string()
                        } else {
                            cheat.times.join(", ")
                        }
                    ));
                }
            }
        }
        if self.cheat_sent && !cheat_now.message.is_empty() {
            ui.colored_label(RED, cheat_now.message);
        }
    }
}

/// What is left and until or from when it can be used; and the next charge and the longest use.
fn left_lines(cheat: &task_planner::CheatView) -> (String, String) {
    let mut main_line = format!(
        "{} 남음",
        minutes_text(cheat.minutes_left.unwrap_or_default())
    );
    match (cheat.inside_hours, cheat.hours_change_at) {
        (Some(false), Some(opens)) => {
            main_line.push_str(&format!(" · {}부터 쓸 수 있습니다", moment_text(opens)));
        }
        (Some(false), None) => main_line.push_str(" · 쓸 수 있는 시간이 정해져 있지 않습니다"),
        _ => match (cheat.rest_until, cheat.hours_change_at) {
            (Some(rested), _) => main_line.push_str(&format!(
                " · 쉬는 중, {}부터 다시 시작할 수 있습니다",
                moment_text(rested)
            )),
            (None, Some(closes)) => {
                main_line.push_str(&format!(" · {}까지 쓸 수 있습니다", moment_text(closes)));
            }
            (None, None) => {}
        },
    }
    let mut parts = Vec::new();
    if let Some((moment, minutes)) = cheat.next_charge {
        let gathers = cheat.carry_limit_minutes.map_or_else(String::new, |limit| {
            format!(" ({}까지 모임)", minutes_text(i64::from(limit)))
        });
        parts.push(format!(
            "{}에 {}이 충전됩니다{gathers}",
            moment_text(moment),
            minutes_text(i64::from(minutes))
        ));
    }
    if let Some(use_minutes) = cheat.use_minutes {
        let mut limits = format!("한 번에 {}까지", minutes_text(i64::from(use_minutes)));
        match cheat.rest_minutes {
            Some(rest) if rest > 0 => {
                limits.push_str(&format!(" 쓰고 {} 쉽니다", minutes_text(i64::from(rest))));
            }
            _ => limits.push_str(" 씁니다"),
        }
        parts.push(limits);
    }
    (main_line, parts.join(" · "))
}

/// The four parts: charges, gathering, hours, the longest use; and what they come to.
fn charge_rules_ui(ui: &mut egui::Ui, editor: &mut CheatEditor, cheat: &mut CheatConfig) {
    ui.horizontal_wrapped(|ui| {
        ui.small("예시로 채우기");
        for (name, example) in examples(cheat) {
            let button = egui::Button::new(name).selected(*cheat == example);
            if ui.add(button).clicked() {
                *cheat = example;
            }
        }
    });

    part(ui, "1. 충전");
    editor.charges_ui(ui, &mut cheat.charges);

    part(ui, "2. 모아 두기");
    ui.checkbox(
        &mut cheat.carry_over,
        "안 쓴 시간을 모아 두었다가 몰아서 쓰기",
    );
    under_switch(ui, |ui| {
        if cheat.carry_over {
            ui.horizontal_wrapped(|ui| {
                ui.label("가장 많이 모을 수 있는 시간");
                ui.add(
                    egui::DragValue::new(&mut cheat.carry_limit_minutes)
                        .range(1..=10080)
                        .suffix("분"),
                );
            });
            let largest = cheat
                .charges
                .iter()
                .filter_map(|charge| task_planner::parse_charge(charge))
                .map(|(_, _, minutes)| minutes)
                .max()
                .unwrap_or_default();
            if largest > cheat.carry_limit_minutes {
                ui.small(format!(
                    "한 번에 충전되는 {}보다 작아서, {}까지 모입니다.",
                    minutes_text(i64::from(largest)),
                    minutes_text(i64::from(largest))
                ));
            }
        } else {
            ui.small("새로 충전될 때 남아 있던 시간은 사라집니다.");
        }
    });

    part(ui, "3. 쓸 수 있는 시간");
    ui.checkbox(&mut cheat.hours_limited, "정한 시간에만 쓰기");
    if cheat.hours_limited {
        under_switch(ui, |ui| {
            ui.small(
                "파란 칸에서만 시작할 수 있고, 파란 칸이 끝나면 비상 사용도 끝납니다. 남은 시간은 그대로 \
                 있습니다. 요일 칸에서 끌면 시간이 생기고, 가장자리를 끌면 시작이나 끝이 바뀝니다. 파란 \
                 칸을 누르면 시각을 적어서 고치거나, 다른 요일에도 넣거나, 지울 수 있습니다.",
            );
        });
        editor.hours.ui(
            ui,
            &mut cheat.hours,
            &HoursWords {
                id: "cheat_hours_grid",
                block: "비상",
                window_title: "쓸 수 있는 시간 고치기",
                window_note:
                    "고른 요일마다 이 시간에 비상 사용을 쓸 수 있습니다. 시각은 24시간제로 \
                              적습니다(자정은 24:00).",
            },
        );
    } else {
        under_switch(ui, |ui| {
            ui.small("언제든 쓸 수 있습니다.");
        });
    }

    part(ui, "4. 한 번에 쓰는 시간");
    ui.checkbox(&mut cheat.use_limited, "한 번에 쓰는 시간을 제한하기");
    if cheat.use_limited {
        under_switch(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("한 번에");
                ui.add(
                    egui::DragValue::new(&mut cheat.use_minutes)
                        .range(1..=720)
                        .suffix("분"),
                );
                ui.label("까지, 끝나면");
                ui.add(
                    egui::DragValue::new(&mut cheat.rest_minutes)
                        .range(0..=1440)
                        .suffix("분"),
                );
                ui.label("뒤에 다시 시작할 수 있음");
            });
            ui.small("일찍 끝내도 쉬는 시간은 같습니다.");
        });
    }

    outlook_ui(ui, cheat);
}

/// The times of day cheat time starts at by itself.
fn times_ui(ui: &mut egui::Ui, times: &mut Vec<String>, text: &mut String) {
    ui.small(
        "날마다 이 시간대에 비상 사용이 저절로 시작하고 끝납니다. 약속 중에는 시작하지 \
         않습니다. 일찍 끝내면 그 시간대에는 다시 시작하지 않습니다.",
    );
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        for (index, time) in times.iter().enumerate() {
            if ui.small_button(format!("{time}  x")).clicked() {
                remove = Some(index);
            }
        }
        if times.is_empty() {
            ui.small("(없음)");
        }
    });
    if let Some(index) = remove {
        times.remove(index);
    }
    let parsed = task_planner::parse_time_of_day(text);
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(text)
                .hint_text("예: 21:00-22:00")
                .desired_width(140.0),
        );
        if ui
            .add_enabled(parsed.is_some(), egui::Button::new("추가"))
            .clicked()
        {
            if let Some((start, end)) = parsed {
                let time = format!("{}-{}", start.format("%H:%M"), end.format("%H:%M"));
                if !times.contains(&time) {
                    times.push(time);
                }
                text.clear();
            }
        }
        if !text.trim().is_empty() && parsed.is_none() {
            ui.colored_label(
                RED,
                "\"시작-끝\"을 24시간제로 적으세요(끝이 같은 날 시작보다 늦게). 자정을 \
                 넘기려면 두 개로 나누세요(23:00-23:59, 00:00-01:00).",
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_written_as_charges_and_half_typed_ones_are_left_out() {
        let mut rows: Vec<ChargeRow> = ["0123456 05:00 20", "56 05:00 10"]
            .iter()
            .filter_map(|text| row_of(text))
            .collect();
        assert_eq!(charges_of(&rows), ["01234 05:00 20", "56 05:00 30"]);
        rows[1].time_text = "5시".into();
        assert!(rows[1].problem().is_some());
        assert_eq!(charges_of(&rows), ["0123456 05:00 20"]);
    }

    #[test]
    fn changes_are_said_in_the_users_words() {
        let edit = Edit::AddItems {
            path: vec!["cheat".into(), "charges".into()],
            items: vec![json!("0123456 18:00 15"), json!("56 10:00 90")],
        };
        assert_eq!(
            edit_text(&edit),
            "충전 더하기: 매일 18:00에 15분, 주말 10:00에 1시간 30분"
        );
        let edit = Edit::Set {
            path: vec!["cheat".into(), "carry_over".into()],
            value: json!(true),
        };
        assert_eq!(edit_text(&edit), "안 쓴 시간 모아 두기 → 켬");
    }
}
