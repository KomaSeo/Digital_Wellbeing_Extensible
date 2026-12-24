//! Responsibility: Draw a week as a calendar grid the user edits with the mouse, as calendar
//! programs do (the owner: "너무 설정이 불편할 거 같은데 cold turkey blocker의 인터페이스를
//! 참고해볼래? … 아니면 구글 캘린더 인터페이스를 참고해도 되고"): the days are columns and
//! the hours rows; dragging over an empty place makes a block, dragging a block's top or
//! bottom edge changes its start or end, dragging its middle moves it (to another day too),
//! and clicking it opens it. Times snap to [`SNAP_MINUTES`].
//!
//! The grid only reports what the user did ([`GridAction`]); the caller changes its data.
//! Used by the strict hours (Settings tab) and the appointments (To-do tab).

use eframe::egui;

/// Blocks start and end on these steps when dragged.
pub(crate) const SNAP_MINUTES: u32 = 15;
pub(crate) const MINUTES_PER_DAY: u32 = 24 * 60;
const HOUR_HEIGHT: f32 = 30.0;
const AXIS_WIDTH: f32 = 42.0;
const HEADER_HEIGHT: f32 = 34.0;
/// How near a block's top or bottom the pointer must be to change its start or end.
const EDGE: f32 = 6.0;
/// The part of the day shown at once; the rest scrolls.
const VISIBLE_HEIGHT: f32 = 12.0 * HOUR_HEIGHT;

/// Responsibility: Name one column (day) of the grid.
pub(crate) struct GridColumn {
    /// "월" or "12-24".
    pub title: String,
    pub subtitle: String,
    /// Today's column is drawn in the selection color.
    pub today: bool,
}

/// Responsibility: Hold one block the grid draws: which column, from when to when (minutes of
/// the day, the end at most [`MINUTES_PER_DAY`]), and how it looks.
#[derive(Clone, Debug)]
pub(crate) struct GridBlock {
    /// The caller's name for it; a block split over two days has the same key twice.
    pub key: String,
    pub column: usize,
    pub start: u32,
    pub end: u32,
    pub label: String,
    pub color: egui::Color32,
    /// It may be dragged (moved or made longer or shorter).
    pub movable: bool,
}

/// Responsibility: Name what the user did on the grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GridAction {
    /// Dragged over (or clicked) an empty place: a new block there.
    Create { column: usize, start: u32, end: u32 },
    /// Clicked a block.
    Open { key: String },
    /// Moved a block, or changed its start or end.
    Change {
        key: String,
        column: usize,
        start: u32,
        end: u32,
    },
}

/// Responsibility: Name what a drag that is under way does.
#[derive(Clone, Debug)]
enum Grab {
    Create {
        anchor: u32,
    },
    /// The pointer was `offset` minutes below the block's start.
    Move {
        key: String,
        offset: u32,
        length: u32,
    },
    Top {
        key: String,
        end: u32,
    },
    Bottom {
        key: String,
        start: u32,
    },
}

/// Responsibility: Keep a grid's drag under way and whether it scrolled to the morning yet.
#[derive(Default)]
pub(crate) struct WeekGrid {
    /// The drag, and the block it would make now: column, start, end.
    grab: Option<(Grab, usize, u32, u32)>,
    scrolled: bool,
}

/// `minutes` as "09:00" ("24:00" for the end of the day).
pub(crate) fn clock_text(minutes: u32) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// "09:00" (or "24:00") as minutes of the day.
pub(crate) fn parse_minutes(text: &str) -> Option<u32> {
    let (hours, minutes) = text.trim().split_once(':')?;
    let hours: u32 = hours.trim().parse().ok()?;
    let minutes: u32 = minutes.trim().parse().ok()?;
    let total = hours * 60 + minutes;
    (minutes < 60 && total <= MINUTES_PER_DAY).then_some(total)
}

fn snap(minutes: f32) -> u32 {
    let step = SNAP_MINUTES as f32;
    ((minutes / step).round() * step).clamp(0.0, MINUTES_PER_DAY as f32) as u32
}

impl WeekGrid {
    /// Draw the grid; `scroll_to_hour` is shown first (once), `now` marks a column and
    /// minute with a line. Returns what the user did this frame.
    pub(crate) fn ui(
        &mut self,
        ui: &mut egui::Ui,
        id_salt: &str,
        columns: &[GridColumn],
        blocks: &[GridBlock],
        scroll_to_hour: u32,
        now: Option<(usize, u32)>,
    ) -> Option<GridAction> {
        if columns.is_empty() {
            return None;
        }
        let count = columns.len() as f32;
        let column_width = ((ui.available_width() - AXIS_WIDTH - 12.0) / count).clamp(48.0, 220.0);
        let width = AXIS_WIDTH + column_width * count;
        let visuals = ui.visuals().clone();
        let line = egui::Stroke::new(1.0_f32, visuals.widgets.noninteractive.bg_stroke.color);
        let small = egui::FontId::proportional(11.0);

        // The day names stay above while the hours scroll.
        let (header, _) =
            ui.allocate_exact_size(egui::vec2(width, HEADER_HEIGHT), egui::Sense::hover());
        let painter = ui.painter_at(header);
        for (index, column) in columns.iter().enumerate() {
            let left = header.left() + AXIS_WIDTH + column_width * index as f32;
            let color = if column.today {
                visuals.selection.bg_fill
            } else {
                visuals.text_color()
            };
            painter.text(
                egui::pos2(left + column_width / 2.0, header.top() + 2.0),
                egui::Align2::CENTER_TOP,
                &column.title,
                small.clone(),
                color,
            );
            painter.text(
                egui::pos2(left + column_width / 2.0, header.top() + 16.0),
                egui::Align2::CENTER_TOP,
                &column.subtitle,
                egui::FontId::proportional(13.0),
                color,
            );
        }

        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(id_salt)
            .max_height(VISIBLE_HEIGHT)
            .min_scrolled_height(VISIBLE_HEIGHT)
            // Dragging makes blocks; the wheel and the bar scroll.
            .drag_to_scroll(false)
            .auto_shrink([false, true]);
        if !self.scrolled {
            scroll = scroll.vertical_scroll_offset(HOUR_HEIGHT * scroll_to_hour.min(12) as f32);
            self.scrolled = true;
        }
        scroll
            .show(ui, |ui| {
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(width, HOUR_HEIGHT * 24.0),
                    egui::Sense::click_and_drag(),
                );
                let painter = ui.painter_at(rect);
                let grid_left = rect.left() + AXIS_WIDTH;
                let y_of = |minutes: u32| rect.top() + HOUR_HEIGHT * minutes as f32 / 60.0;
                let column_left = |column: usize| grid_left + column_width * column as f32;
                // Where a point is: its column and minute of the day (not snapped).
                let place = |point: egui::Pos2| -> (usize, f32) {
                    let column = ((point.x - grid_left) / column_width).floor().max(0.0) as usize;
                    let minutes = ((point.y - rect.top()) / HOUR_HEIGHT * 60.0)
                        .clamp(0.0, MINUTES_PER_DAY as f32);
                    (column.min(columns.len() - 1), minutes)
                };
                let block_rect = |block: &GridBlock| {
                    egui::Rect::from_min_max(
                        egui::pos2(column_left(block.column) + 2.0, y_of(block.start)),
                        egui::pos2(
                            column_left(block.column) + column_width - 2.0,
                            y_of(block.end),
                        ),
                    )
                };
                // The block under a point, and whether the point is on its top or bottom edge.
                let hit = |point: egui::Pos2| -> Option<(&GridBlock, Option<bool>)> {
                    blocks.iter().rev().find_map(|block| {
                        let area = block_rect(block);
                        if !area.contains(point) {
                            return None;
                        }
                        let edges = area.height() > 3.0 * EDGE;
                        let edge = if edges && point.y - area.top() < EDGE {
                            Some(true)
                        } else if edges && area.bottom() - point.y < EDGE {
                            Some(false)
                        } else {
                            None
                        };
                        Some((block, edge))
                    })
                };

                painter.rect_filled(
                    egui::Rect::from_min_max(egui::pos2(grid_left, rect.top()), rect.max),
                    0.0,
                    visuals.faint_bg_color,
                );
                let half = egui::Stroke::new(
                    0.5_f32,
                    visuals
                        .widgets
                        .noninteractive
                        .bg_stroke
                        .color
                        .gamma_multiply(0.5),
                );
                for hour in 0..=24u32 {
                    let y = y_of(hour * 60);
                    painter.line_segment(
                        [egui::pos2(grid_left, y), egui::pos2(rect.right(), y)],
                        line,
                    );
                    if hour < 24 {
                        let middle = y_of(hour * 60 + 30);
                        painter.line_segment(
                            [
                                egui::pos2(grid_left, middle),
                                egui::pos2(rect.right(), middle),
                            ],
                            half,
                        );
                        painter.text(
                            egui::pos2(grid_left - 4.0, y),
                            egui::Align2::RIGHT_TOP,
                            format!("{hour}시"),
                            small.clone(),
                            visuals.weak_text_color(),
                        );
                    }
                }
                for column in 0..=columns.len() {
                    let x = column_left(column);
                    painter.line_segment(
                        [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                        line,
                    );
                }

                // The drag: started, under way, ended.
                let mut action = None;
                if response.drag_started() {
                    let origin = ui
                        .input(|input| input.pointer.press_origin())
                        .unwrap_or_else(|| response.interact_pointer_pos().unwrap_or_default());
                    let (column, minutes) = place(origin);
                    self.grab = match hit(origin) {
                        Some((block, _)) if !block.movable => None,
                        Some((block, Some(true))) => Some((
                            Grab::Top {
                                key: block.key.clone(),
                                end: block.end,
                            },
                            block.column,
                            block.start,
                            block.end,
                        )),
                        Some((block, Some(false))) => Some((
                            Grab::Bottom {
                                key: block.key.clone(),
                                start: block.start,
                            },
                            block.column,
                            block.start,
                            block.end,
                        )),
                        Some((block, None)) => Some((
                            Grab::Move {
                                key: block.key.clone(),
                                offset: (minutes as u32).saturating_sub(block.start),
                                length: block.end - block.start,
                            },
                            block.column,
                            block.start,
                            block.end,
                        )),
                        None => {
                            let anchor = snap(minutes);
                            Some((
                                Grab::Create { anchor },
                                column,
                                anchor,
                                (anchor + SNAP_MINUTES).min(MINUTES_PER_DAY),
                            ))
                        }
                    };
                }
                if let (Some((grab, column, start, end)), Some(pointer)) =
                    (self.grab.as_mut(), response.interact_pointer_pos())
                {
                    let (pointer_column, minutes) = place(pointer);
                    let snapped = snap(minutes);
                    match grab {
                        Grab::Create { anchor, .. } => {
                            *start = snapped.min(*anchor);
                            *end = snapped.max(*anchor);
                            if *end == *start {
                                *end = (*start + SNAP_MINUTES).min(MINUTES_PER_DAY);
                                *start = *end - SNAP_MINUTES;
                            }
                        }
                        Grab::Move { offset, length, .. } => {
                            *column = pointer_column;
                            *start = snap((minutes - *offset as f32).max(0.0))
                                .min(MINUTES_PER_DAY - *length);
                            *end = *start + *length;
                        }
                        Grab::Top { end: fixed, .. } => {
                            *start = snapped.min(fixed.saturating_sub(SNAP_MINUTES));
                        }
                        Grab::Bottom { start: fixed, .. } => {
                            *end = snapped.max(*fixed + SNAP_MINUTES).min(MINUTES_PER_DAY);
                        }
                    }
                }
                if response.drag_stopped() {
                    if let Some((grab, column, start, end)) = self.grab.take() {
                        action = Some(match grab {
                            Grab::Create { .. } => GridAction::Create { column, start, end },
                            Grab::Move { key, .. }
                            | Grab::Top { key, .. }
                            | Grab::Bottom { key, .. } => GridAction::Change {
                                key,
                                column,
                                start,
                                end,
                            },
                        });
                        // A block dropped where it was is no change.
                        if let Some(GridAction::Change {
                            key,
                            column,
                            start,
                            end,
                        }) = &action
                        {
                            let unchanged = blocks.iter().any(|block| {
                                &block.key == key
                                    && block.column == *column
                                    && block.start == *start
                                    && block.end == *end
                            });
                            if unchanged {
                                action = None;
                            }
                        }
                    }
                } else if response.clicked() {
                    if let Some(pointer) = response.interact_pointer_pos() {
                        action = Some(match hit(pointer) {
                            Some((block, _)) => GridAction::Open {
                                key: block.key.clone(),
                            },
                            // A click on an empty place: an hour from there.
                            None => {
                                let (column, minutes) = place(pointer);
                                let start = (minutes as u32 / SNAP_MINUTES * SNAP_MINUTES)
                                    .min(MINUTES_PER_DAY - 60);
                                GridAction::Create {
                                    column,
                                    start,
                                    end: start + 60,
                                }
                            }
                        });
                    }
                }
                if let Some(pointer) = response.hover_pos() {
                    if self.grab.is_none() {
                        match hit(pointer) {
                            Some((block, Some(_))) if block.movable => {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical)
                            }
                            Some((block, None)) if block.movable => {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab)
                            }
                            Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand),
                            None => ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair),
                        }
                    }
                }

                // The blocks, the one being dragged where it would go now.
                let dragged_key = self.grab.as_ref().and_then(|(grab, ..)| match grab {
                    Grab::Create { .. } => None,
                    Grab::Move { key, .. } | Grab::Top { key, .. } | Grab::Bottom { key, .. } => {
                        Some(key.clone())
                    }
                });
                let paint_block = |block: &GridBlock, outlined: bool| {
                    let area = block_rect(block);
                    painter.rect_filled(area, 3.0, block.color.gamma_multiply(0.85));
                    if outlined {
                        painter.rect_stroke(
                            area,
                            3.0,
                            egui::Stroke::new(2.0_f32, visuals.strong_text_color()),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let text = if area.height() >= 2.0 * HOUR_HEIGHT / 2.0 {
                        format!(
                            "{}\n{}~{}",
                            block.label,
                            clock_text(block.start),
                            clock_text(block.end)
                        )
                    } else {
                        block.label.clone()
                    };
                    let galley = ui.fonts(|fonts| {
                        fonts.layout(
                            text,
                            egui::FontId::proportional(11.5),
                            egui::Color32::WHITE,
                            (area.width() - 6.0).max(10.0),
                        )
                    });
                    painter.with_clip_rect(area.shrink(1.0)).galley(
                        area.min + egui::vec2(3.0, 2.0),
                        galley,
                        egui::Color32::WHITE,
                    );
                };
                for block in blocks {
                    if dragged_key.as_deref() != Some(block.key.as_str()) {
                        paint_block(block, false);
                    }
                }
                if let Some((_, column, start, end)) = &self.grab {
                    let template = dragged_key
                        .as_ref()
                        .and_then(|key| blocks.iter().find(|block| &block.key == key));
                    let preview = GridBlock {
                        key: String::new(),
                        column: *column,
                        start: *start,
                        end: *end,
                        label: template.map_or_else(String::new, |block| block.label.clone()),
                        color: template.map_or(visuals.selection.bg_fill, |block| block.color),
                        movable: true,
                    };
                    paint_block(&preview, true);
                }
                if let Some((column, minutes)) = now {
                    let y = y_of(minutes);
                    painter.line_segment(
                        [
                            egui::pos2(column_left(column), y),
                            egui::pos2(column_left(column) + column_width, y),
                        ],
                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(220, 70, 70)),
                    );
                }
                action
            })
            .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_snap_and_read_back() {
        assert_eq!(snap(7.0 * 60.0 + 8.0), 7 * 60 + 15);
        assert_eq!(snap(-5.0), 0);
        assert_eq!(snap(2000.0), MINUTES_PER_DAY);
        assert_eq!(clock_text(9 * 60 + 5), "09:05");
        assert_eq!(parse_minutes("24:00"), Some(MINUTES_PER_DAY));
        assert_eq!(parse_minutes(" 9:30"), Some(570));
        assert_eq!(parse_minutes("24:30"), None);
        assert_eq!(parse_minutes("9"), None);
    }
}
