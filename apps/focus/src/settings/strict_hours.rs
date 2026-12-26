//! Responsibility: Edit hours of the week on a grid, the strict hours and the ones cheat time
//! may be used in (the owner: "너무 설정이 불편할 거
//! 같은데 cold turkey blocker의 인터페이스를 참고해볼래?"): drag over a day to add hours, drag
//! a block's edge or middle to change or move it, click it to type its times, choose the days
//! it holds on, or remove it.
//!
//! The grid shows the hours per day (`WeekHours`); `planner.json` keeps them as
//! `"<weekdays> HH:MM-HH:MM"` (`task_planner::StrictHours::times`). Strict mode applies an added
//! entry at once and schedules a removed one, so hours that only grow are added as new entries
//! and the list is written anew only when hours go away.

use crate::week_grid::{clock_text, parse_minutes, GridAction, GridBlock, GridColumn, WeekGrid};
use eframe::egui;
use task_planner::WeekHours;

const DAY_NAMES: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];

/// Put `after` into `times`: only new entries when the hours only grow (applied at once in
/// strict mode), the whole list anew when some go away (scheduled).
fn write_coverage(times: &mut Vec<String>, after: &WeekHours) {
    let before = WeekHours::of(times);
    if after == &before {
        return;
    }
    if after.contains(&before) {
        for entry in after.without(&before).entries() {
            if !times.contains(&entry) {
                times.push(entry);
            }
        }
    } else {
        *times = after.entries();
    }
}

/// Responsibility: Hold the window that edits one strict stretch: its times as typed and the
/// days it holds on.
struct StretchWindow {
    /// The stretch as it was, and the days that had exactly it.
    start: u32,
    end: u32,
    had: [bool; 7],
    start_text: String,
    end_text: String,
    days: [bool; 7],
}

/// Responsibility: Hold the words of one [`WeekHoursEditor`] (the strict hours', or the ones
/// cheat time may be used in).
pub(super) struct HoursWords {
    /// Tells the grids and windows apart; never shown.
    pub id: &'static str,
    pub block: &'static str,
    pub window_title: &'static str,
    pub window_note: &'static str,
}

/// Responsibility: Keep a grid of the week's hours and its window between frames.
#[derive(Default)]
pub(super) struct WeekHoursEditor {
    grid: WeekGrid,
    window: Option<StretchWindow>,
}

impl WeekHoursEditor {
    /// The grid over `times`, which it changes as the user edits.
    pub(super) fn ui(&mut self, ui: &mut egui::Ui, times: &mut Vec<String>, words: &HoursWords) {
        let coverage = WeekHours::of(times);
        let columns: Vec<GridColumn> = DAY_NAMES
            .iter()
            .enumerate()
            .map(|(day, name)| GridColumn {
                title: String::new(),
                subtitle: (*name).into(),
                today: day == today_index(),
            })
            .collect();
        let blocks: Vec<GridBlock> = (0..7)
            .flat_map(|day| {
                coverage
                    .ranges(day)
                    .into_iter()
                    .map(move |(start, end)| GridBlock {
                        key: format!("{day}-{start}-{end}"),
                        column: day,
                        start,
                        end,
                        label: words.block.into(),
                        color: egui::Color32::from_rgb(70, 110, 190),
                        movable: true,
                    })
            })
            .collect();
        // The working day first; earlier and later hours scroll.
        let first_hour = 8;
        let now = chrono::Local::now();
        let now_minute = {
            use chrono::Timelike;
            now.hour() * 60 + now.minute()
        };
        let action = self.grid.ui(
            ui,
            words.id,
            &columns,
            &blocks,
            first_hour,
            Some((today_index(), now_minute)),
        );
        let mut after = coverage.clone();
        match action {
            Some(GridAction::Create { column, start, end }) => {
                after.set(column, start, end, true);
            }
            Some(GridAction::Change {
                key,
                column,
                start,
                end,
            }) => {
                if let Some((day, old_start, old_end)) = parse_key(&key) {
                    after.set(day, old_start, old_end, false);
                    after.set(column, start, end, true);
                }
            }
            Some(GridAction::Open { key }) => {
                if let Some((day, start, end)) = parse_key(&key) {
                    let had: [bool; 7] =
                        std::array::from_fn(|other| coverage.ranges(other).contains(&(start, end)));
                    let mut days = [false; 7];
                    days[day] = true;
                    self.window = Some(StretchWindow {
                        start,
                        end,
                        had,
                        start_text: clock_text(start),
                        end_text: clock_text(end),
                        days: if had.iter().filter(|had| **had).count() > 1 {
                            had
                        } else {
                            days
                        },
                    });
                }
            }
            None => {}
        }
        if let Some(window) = &mut self.window {
            let mut open = true;
            let mut done = false;
            egui::Window::new(words.window_title)
                .id(egui::Id::new((words.id, "window")))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.horizontal(|ui| {
                        ui.label("시작");
                        ui.add(
                            egui::TextEdit::singleline(&mut window.start_text).desired_width(60.0),
                        );
                        ui.label("끝");
                        ui.add(
                            egui::TextEdit::singleline(&mut window.end_text).desired_width(60.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        for (day, name) in DAY_NAMES.iter().enumerate() {
                            ui.checkbox(&mut window.days[day], *name);
                        }
                    });
                    ui.small(words.window_note);
                    let start = parse_minutes(&window.start_text);
                    let end = parse_minutes(&window.end_text);
                    let valid = matches!((start, end), (Some(start), Some(end)) if start < end)
                        && window.days.iter().any(|day| *day);
                    if !valid {
                        ui.colored_label(
                            crate::RED,
                            "시작이 끝보다 이르게, 요일은 하나 이상 고르세요.",
                        );
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(valid, egui::Button::new("적용")).clicked() {
                            if let (Some(start), Some(end)) = (start, end) {
                                for day in 0..7 {
                                    if window.had[day] {
                                        after.set(day, window.start, window.end, false);
                                    }
                                }
                                for day in 0..7 {
                                    if window.days[day] {
                                        after.set(day, start, end, true);
                                    }
                                }
                            }
                            done = true;
                        }
                        if ui
                            .button("지우기")
                            .on_hover_text("고른 요일에서 이 시간을 지웁니다.")
                            .clicked()
                        {
                            for day in 0..7 {
                                if window.days[day] && window.had[day] {
                                    after.set(day, window.start, window.end, false);
                                }
                            }
                            done = true;
                        }
                        if ui.button("닫기").clicked() {
                            done = true;
                        }
                    });
                });
            if !open || done {
                self.window = None;
            }
        }
        write_coverage(times, &after);
    }
}

/// Monday = 0.
fn today_index() -> usize {
    use chrono::Datelike;
    chrono::Local::now().weekday().num_days_from_monday() as usize
}

/// A block's key `"<day>-<start>-<end>"`.
fn parse_key(key: &str) -> Option<(usize, u32, u32)> {
    let mut parts = key.split('-');
    let day = parts.next()?.parse().ok()?;
    let start = parts.next()?.parse().ok()?;
    let end = parts.next()?.parse().ok()?;
    Some((day, start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| entry.to_string()).collect()
    }

    #[test]
    fn the_grid_reads_and_writes_the_entries() {
        // Weekdays 9 to 18, and Monday night to Tuesday 7.
        let coverage = WeekHours::of(&times(&["01234 09:00-18:00", "0 22:00-07:00"]));
        assert_eq!(coverage.ranges(0), vec![(540, 1080), (1320, 1440)]);
        assert_eq!(coverage.ranges(1), vec![(0, 420), (540, 1080)]);
        assert_eq!(coverage.ranges(5), vec![]);
        let entries = coverage.entries();
        assert_eq!(
            entries,
            times(&["1 00:00-07:00", "01234 09:00-18:00", "0 22:00-00:00"])
        );
        // The written entries mean the same hours.
        assert!(WeekHours::of(&entries) == coverage);
    }

    #[test]
    fn growing_hours_only_adds_entries_and_shrinking_writes_them_anew() {
        let mut list = times(&["01234 09:00-18:00"]);
        let mut grown = WeekHours::of(&list);
        grown.set(0, 18 * 60, 19 * 60, true);
        write_coverage(&mut list, &grown);
        // The old entry stays, so strict mode applies the change at once.
        assert_eq!(list, times(&["01234 09:00-18:00", "0 18:00-19:00"]));
        let mut shrunk = WeekHours::of(&list);
        shrunk.set(4, 9 * 60, 18 * 60, false);
        write_coverage(&mut list, &shrunk);
        assert_eq!(list, times(&["123 09:00-18:00", "0 09:00-19:00"]));
    }
}
