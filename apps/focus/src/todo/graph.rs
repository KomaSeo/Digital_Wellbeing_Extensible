//! Responsibility: Draw the to-do list as a node graph on a canvas that pans and zooms. Each
//! to-do is a box (a node) with a dot (a port) on each side; a group is a frame around what
//! it holds. A curved line runs from what comes first (its right dot) to what waits for it
//! (its left dot). The user drags a box to put it anywhere (the place is kept and synced),
//! drags a frame's top bar to move the whole group, drags from a dot to another box or frame
//! to make one wait for the other ("먼저 끝낼 일"), clicks a line to take that order away, and
//! clicks a box to open it where it is. Dropping a box in another frame moves it into that
//! group.

use super::outline_list::{due_label, paint_at_pointer, place_name, BLUE, GREY};
use super::{minutes_text, YELLOW};
use crate::{FocusApp, GREEN, RED};
use eframe::egui;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use task_planner::outline::Outline;
use task_planner::{PlannerStatus, TodoItem};

/// A box's size on the canvas (canvas units; one unit is one point at 100%).
const NODE_WIDTH: f32 = 210.0;
const NODE_HEIGHT: f32 = 72.0;
/// The box's top bar, with its title.
const NODE_HEADER: f32 = 26.0;
/// How far below the box's top bar its dots sit.
const PORT_DOWN: f32 = 11.0;
const PORT_RADIUS: f32 = 5.5;
/// Room between boxes in the first layout: wide across, for the lines.
const GAP_ACROSS: f32 = 70.0;
const GAP_DOWN: f32 = 30.0;
/// Room inside a frame around what it holds, and its top bar with the group's name.
const FRAME_PADDING: f32 = 16.0;
const FRAME_HEADER: f32 = 32.0;
/// How wide the first layout is.
const FIRST_LAYOUT_WIDTH: f32 = 4.0 * (NODE_WIDTH + GAP_ACROSS);
/// The size of an opened box (screen points, whatever the zoom).
const OPENED_WIDTH: f32 = 400.0;
const OPENED_MIN_HEIGHT: f32 = 160.0;
/// How near a line the pointer must be to pick it (screen points).
const LINE_REACH: f32 = 6.0;
const ZOOM_RANGE: (f32, f32) = (0.1, 1.6);
/// The first layout puts the top-level groups side by side in this many columns.
const TOP_GROUP_COLUMNS: usize = 3;
const GROUP_GAP_ACROSS: f32 = 100.0;
/// Text drawn on the graph's own dark canvas. The canvas is dark in both themes, so the
/// theme's text colour (black in the light theme) would be unreadable there.
const GRAPH_TEXT: egui::Color32 = egui::Color32::from_gray(235);
/// Smaller, less important text on the dark canvas (details, dot names).
const GRAPH_WEAK_TEXT: egui::Color32 = egui::Color32::from_gray(175);

/// Responsibility: Hold the part of the canvas the user sees: the canvas point at the view's
/// top left, and how big things are drawn.
pub struct GraphView {
    origin: egui::Pos2,
    zoom: f32,
    placed: bool,
    /// The group whose frame the last right click on the canvas fell in: the open menu adds
    /// into it.
    menu_group: Option<String>,
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            origin: egui::Pos2::ZERO,
            zoom: 1.0,
            placed: false,
            menu_group: None,
        }
    }
}

/// Responsibility: Hold what the user is dragging in the graph.
#[derive(Clone)]
pub enum GraphDrag {
    /// A box, and where it is now (canvas).
    Node { todo_id: String, at: egui::Pos2 },
    /// A frame by its top bar, and how far it has moved (canvas).
    Frame { group_id: String, moved: egui::Vec2 },
    /// A line from a dot of this to-do or group: from its right dot (`from_right`, what is
    /// dropped on waits for it) or its left dot (it waits for what it is dropped on).
    Line { todo_id: String, from_right: bool },
}

/// Responsibility: Say what letting go of a dragged box or line would do.
#[derive(Clone, PartialEq)]
enum Landing {
    /// `waiter_id` waits for `waited_id`.
    Wait {
        waiter_id: String,
        waited_id: String,
    },
    /// The box moves into this group (`None`: the top level).
    Into(Option<String>),
}

/// Responsibility: Hold where each box and frame is on the canvas this frame.
#[derive(Default)]
struct Places {
    nodes: BTreeMap<String, egui::Rect>,
    /// Each group's frame, with how deep it is, outer ones first.
    frames: Vec<(String, egui::Rect, usize)>,
}

impl Places {
    fn of(&self, todo_id: &str) -> Option<egui::Rect> {
        self.nodes.get(todo_id).copied().or_else(|| {
            self.frames
                .iter()
                .find(|(group_id, _, _)| group_id == todo_id)
                .map(|(_, frame, _)| *frame)
        })
    }

    /// The innermost frame holding `point`.
    fn frame_at(&self, point: egui::Pos2) -> Option<&(String, egui::Rect, usize)> {
        self.frames
            .iter()
            .filter(|(_, frame, _)| frame.contains(point))
            .max_by_key(|(_, _, depth)| *depth)
    }
}

/// Responsibility: Turn canvas points into screen points and back.
#[derive(Clone, Copy)]
struct Transform {
    screen: egui::Rect,
    origin: egui::Pos2,
    zoom: f32,
}

impl Transform {
    fn to_screen(self, point: egui::Pos2) -> egui::Pos2 {
        self.screen.min + (point - self.origin) * self.zoom
    }

    fn rect_to_screen(self, rect: egui::Rect) -> egui::Rect {
        egui::Rect::from_min_max(self.to_screen(rect.min), self.to_screen(rect.max))
    }

    fn to_canvas(self, point: egui::Pos2) -> egui::Pos2 {
        self.origin + (point - self.screen.min) / self.zoom
    }
}

impl FocusApp {
    pub(super) fn graph_ui(&mut self, ui: &mut egui::Ui, planner: &PlannerStatus) {
        let idle = !self.pending.load(Ordering::SeqCst);
        let outline = Outline::new(&planner.open_todos);
        self.send_graph_positions(idle, planner);

        ui.horizontal_wrapped(|ui| {
            ui.colored_label(GREEN, "■ 지금 할 수 있음");
            ui.colored_label(YELLOW, "■ 먼저 끝낼 일을 기다림");
            ui.colored_label(BLUE, "■ 지금 할 일");
            ui.small("· 틀 = 묶음, 선 = 먼저 끝낼 일(오른쪽 점) → 기다리는 일(왼쪽 점)");
        });
        ui.small(
            "상자를 끌면 그 자리에 놓이고, 다른 틀에 놓으면 그 묶음으로 옮깁니다. 틀의 윗줄을 끌면 \
             묶음이 통째로 움직입니다. 점을 끌어 다른 상자나 틀에 놓으면 순서가 생기고, 선을 누르면 \
             그 순서를 지웁니다. 상자를 누르면 그 자리에서 펼쳐집니다. 빈 곳을 끌거나 휠로 화면을 \
             옮기고, Ctrl+휠로 확대합니다.",
        );

        let base = self.base_places(&outline, planner);
        let content = base
            .nodes
            .values()
            .chain(base.frames.iter().map(|(_, frame, _)| frame))
            .fold(egui::Rect::NOTHING, |all, rect| all.union(*rect));

        // The toolbar: zoom, the whole graph in view, and a fresh layout.
        let mut fit = false;
        let mut tidy = false;
        let mut new_zoom: Option<f32> = None;
        ui.horizontal(|ui| {
            let zoom = self.todo_ui.graph.zoom;
            if ui.button("－").on_hover_text("작게").clicked() {
                new_zoom = Some((zoom / 1.2).max(ZOOM_RANGE.0));
            }
            ui.label(format!("{:.0}%", zoom * 100.0));
            if ui.button("＋").on_hover_text("크게").clicked() {
                new_zoom = Some((zoom * 1.2).min(ZOOM_RANGE.1));
            }
            if ui.button("원래 크기").clicked() {
                new_zoom = Some(1.0);
            }
            if ui
                .button("전체 보기")
                .on_hover_text("모든 상자가 보이게 맞춥니다")
                .clicked()
            {
                fit = true;
            }
            if ui
                .button("다시 배치하기")
                .on_hover_text(
                    "지금 배치를 버리고, 묶음마다 먼저 끝낼 일이 왼쪽에 오게 다시 늘어놓습니다",
                )
                .clicked()
            {
                tidy = true;
            }
        });

        let screen_bottom = ui.ctx().screen_rect().bottom();
        let height = (screen_bottom - ui.cursor().top() - 12.0).max(420.0);
        let (canvas, canvas_response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::click_and_drag(),
        );
        // The group a right click falls in, kept while its menu is open (the owner: "묶음 안에다가
        // 커서대고 오른쪽 클릭 할일/묶음 추가 하면 위치를 자동으로 채워줘").
        if canvas_response.secondary_clicked() || canvas_response.long_touched() {
            let view = Transform {
                screen: canvas,
                origin: self.todo_ui.graph.origin,
                zoom: self.todo_ui.graph.zoom,
            };
            self.todo_ui.graph.menu_group = canvas_response
                .interact_pointer_pos()
                .and_then(|point| base.frame_at(view.to_canvas(point)))
                .map(|(group_id, _, _)| group_id.clone());
        }
        // Right click on an empty place (the owner: "다른 편집 프로그램 보면 오른쪽 클릭 누르면
        // 막 선택할 수 있는 옵션이 뜨던데"): add, and the toolbar's view choices.
        canvas_response.context_menu(|ui| {
            let group = self
                .todo_ui
                .graph
                .menu_group
                .as_deref()
                .and_then(|group_id| outline.get(group_id));
            let parent = group.map(|group| group.id.clone());
            if let Some(group) = group {
                ui.small(format!("묶음: {}", group.title));
            }
            if ui.button("+ 할 일 추가").clicked() {
                self.open_add_form_in(parent.clone(), false);
                ui.close_menu();
            }
            if ui.button("+ 묶음 추가").clicked() {
                self.open_add_form_in(parent, true);
                ui.close_menu();
            }
            ui.separator();
            if ui.button("전체 보기").clicked() {
                fit = true;
                ui.close_menu();
            }
            if ui.button("다시 배치하기").clicked() {
                tidy = true;
                ui.close_menu();
            }
        });
        if !self.todo_ui.graph.placed || fit {
            self.place_view(canvas, content, fit);
        }
        if tidy {
            self.tidy_graph(&outline);
        }
        // The zoom buttons keep the middle of the canvas where it is.
        if let Some(new_zoom) = new_zoom {
            let view = &mut self.todo_ui.graph;
            let middle = view.origin + canvas.size() / 2.0 / view.zoom;
            view.zoom = new_zoom;
            view.origin = middle - canvas.size() / 2.0 / new_zoom;
        }

        // Pan: drag the empty canvas or use the wheel; zoom: Ctrl and the wheel.
        let pointer = ui
            .input(|input| input.pointer.latest_pos())
            .filter(|pointer| canvas.contains(*pointer));
        if canvas_response.dragged() && self.todo_ui.graph_drag.is_none() {
            let zoom = self.todo_ui.graph.zoom;
            self.todo_ui.graph.origin -= canvas_response.drag_delta() / zoom;
        }
        if let Some(pointer) = pointer {
            let (scroll, zoom_delta) = ui.input_mut(|input| {
                let scroll = input.smooth_scroll_delta;
                input.smooth_scroll_delta = egui::Vec2::ZERO;
                (scroll, input.zoom_delta())
            });
            let view = &mut self.todo_ui.graph;
            if zoom_delta != 1.0 {
                let before = view.origin + (pointer - canvas.min) / view.zoom;
                view.zoom = (view.zoom * zoom_delta).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
                view.origin = before - (pointer - canvas.min) / view.zoom;
            } else if scroll != egui::Vec2::ZERO {
                view.origin -= scroll / view.zoom;
            }
        }
        let transform = Transform {
            screen: canvas,
            origin: self.todo_ui.graph.origin,
            zoom: self.todo_ui.graph.zoom,
        };
        let zoom = transform.zoom;
        let painter = ui.painter_at(canvas);
        paint_background(&painter, canvas, transform);

        // Where everything is shown: the dragged box or frame where the pointer has it.
        let mut shown = Places {
            nodes: base.nodes.clone(),
            frames: Vec::new(),
        };
        let mut group_places = self.group_places(planner);
        for (group_id, frame, _) in &base.frames {
            group_places.entry(group_id.clone()).or_insert(frame.min);
        }
        match &self.todo_ui.graph_drag {
            Some(GraphDrag::Node { todo_id, at }) => {
                shown
                    .nodes
                    .insert(todo_id.clone(), egui::Rect::from_min_size(*at, node_size()));
            }
            Some(GraphDrag::Frame { group_id, moved }) => {
                let mut members = members_under(&outline, group_id);
                members.push(group_id.clone());
                for member_id in members {
                    if let Some(rect) = shown.nodes.get_mut(&member_id) {
                        *rect = rect.translate(*moved);
                    }
                    if let Some(place) = group_places.get_mut(&member_id) {
                        *place += *moved;
                    }
                }
            }
            _ => {}
        }
        shown.frames = frames_around(&outline, &shown.nodes, &group_places);
        // While a box is dragged, its group's frame stays where it was, so that letting go
        // outside it takes the box out of the group.
        let landing_frames = if matches!(self.todo_ui.graph_drag, Some(GraphDrag::Node { .. })) {
            base.frames.clone()
        } else {
            shown.frames.clone()
        };

        let current = planner
            .assignment
            .as_ref()
            .and_then(|assignment| assignment.todo_id.as_deref());
        let opened = self
            .todo_ui
            .expanded
            .clone()
            .filter(|todo_id| shown.nodes.contains_key(todo_id));

        // Frames, outer ones first.
        for (group_id, frame, depth) in &shown.frames {
            let Some(group) = outline.get(group_id) else {
                continue;
            };
            let screen_frame = transform.rect_to_screen(*frame);
            let header = egui::Rect::from_min_size(
                screen_frame.min,
                egui::vec2(screen_frame.width(), FRAME_HEADER * zoom),
            );
            // Every hit area stops at the canvas edge: a box scrolled above it would
            // otherwise take the clicks meant for the toolbar.
            let response = ui.interact(
                header.intersect(canvas),
                egui::Id::new(("graph_frame", group_id)),
                if idle {
                    egui::Sense::click_and_drag()
                } else {
                    egui::Sense::hover()
                },
            );
            if response.drag_started() {
                self.todo_ui.graph_drag = Some(GraphDrag::Frame {
                    group_id: group_id.clone(),
                    moved: egui::Vec2::ZERO,
                });
            }
            if response.dragged() {
                if let Some(GraphDrag::Frame { moved, .. }) = &mut self.todo_ui.graph_drag {
                    *moved += response.drag_delta() / zoom;
                }
            }
            if response.hovered() && self.todo_ui.graph_drag.is_none() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            response.context_menu(|ui| self.group_menu_ui(ui, &outline, group, idle));
            paint_frame(&painter, &outline, group, screen_frame, *depth, zoom);
        }

        // Lines from what comes first to what waits for it.
        let opened_place = opened
            .as_deref()
            .and_then(|todo_id| shown.nodes.get(todo_id))
            .map(|rect| {
                egui::Rect::from_min_size(
                    transform.to_screen(rect.min),
                    egui::vec2(
                        OPENED_WIDTH,
                        self.todo_ui.opened_box_height.max(OPENED_MIN_HEIGHT),
                    ),
                )
            });
        let on_a_box = pointer.is_some_and(|pointer| {
            shown
                .nodes
                .values()
                .any(|rect| transform.rect_to_screen(*rect).contains(pointer))
                || opened_place.is_some_and(|place| place.contains(pointer))
        });
        let mut picked_line: Option<(String, String)> = None;
        for waiter in &planner.open_todos {
            let Some(to) = shown.of(&waiter.id) else {
                continue;
            };
            for waited_id in &waiter.after {
                let Some(from) = shown.of(waited_id) else {
                    continue;
                };
                let start = transform.to_screen(right_port(from, is_frame(&outline, waited_id)));
                let end = transform.to_screen(left_port(to, is_frame(&outline, &waiter.id)));
                let points = curve_points(start, end, zoom);
                let pointed = self.todo_ui.graph_drag.is_none()
                    && !on_a_box
                    && picked_line.is_none()
                    && pointer
                        .is_some_and(|pointer| distance_to_curve(pointer, &points) <= LINE_REACH);
                let color = if pointed {
                    GRAPH_TEXT
                } else if outline.is_finished(waited_id) {
                    GREY
                } else {
                    YELLOW
                };
                paint_curve(&painter, &points, color, zoom);
                if pointed {
                    picked_line = Some((waiter.id.clone(), waited_id.clone()));
                }
            }
        }
        if let (Some(_), Some(pointer)) = (&picked_line, pointer) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            paint_at_pointer(ui, pointer, "누르면 이 순서를 지웁니다", GREY);
            if idle && ui.input(|input| input.pointer.primary_clicked()) {
                self.todo_ui.removing_order = picked_line.clone();
            }
        }

        // The boxes, the one being dragged last (on top).
        let mut order: Vec<&String> = shown.nodes.keys().collect();
        if let Some(GraphDrag::Node { todo_id, .. }) = &self.todo_ui.graph_drag {
            order.sort_by_key(|node_id| *node_id == todo_id);
        }
        let dragging_something = self.todo_ui.graph_drag.is_some();
        for todo_id in order {
            if opened.as_deref() == Some(todo_id.as_str()) {
                continue;
            }
            let (Some(todo), Some(rect)) = (outline.get(todo_id), shown.nodes.get(todo_id)) else {
                continue;
            };
            let screen_rect = transform.rect_to_screen(*rect);
            let mut response = ui.interact(
                screen_rect.intersect(canvas),
                egui::Id::new(("graph_box", todo_id)),
                egui::Sense::click_and_drag(),
            );
            if !dragging_something {
                response = response.on_hover_text(hover_text(&outline, todo));
            }
            if response.drag_started() {
                self.todo_ui.graph_drag = Some(GraphDrag::Node {
                    todo_id: todo_id.clone(),
                    at: rect.min,
                });
            }
            if response.dragged() {
                if let Some(GraphDrag::Node { at, .. }) = &mut self.todo_ui.graph_drag {
                    *at += response.drag_delta() / zoom;
                }
            }
            if response.clicked() {
                self.todo_ui.expanded = Some(todo.id.clone());
            }
            response.context_menu(|ui| {
                if todo.group {
                    self.group_menu_ui(ui, &outline, todo, idle);
                } else {
                    self.todo_menu_ui(ui, todo);
                }
            });
            paint_node(
                &painter,
                &outline,
                todo,
                screen_rect,
                zoom,
                current == Some(todo_id.as_str()),
                response.hovered() && !dragging_something,
                planner,
            );
        }

        // The dots, above the boxes and frames so that they can be picked.
        if idle {
            let ports: Vec<(String, egui::Rect, bool)> = shown
                .nodes
                .iter()
                .filter(|(todo_id, _)| opened.as_deref() != Some(todo_id.as_str()))
                .map(|(todo_id, rect)| (todo_id.clone(), *rect, false))
                .chain(
                    shown
                        .frames
                        .iter()
                        .map(|(group_id, frame, _)| (group_id.clone(), *frame, true)),
                )
                .collect();
            for (todo_id, rect, frame) in ports {
                for from_right in [false, true] {
                    let center = transform.to_screen(if from_right {
                        right_port(rect, frame)
                    } else {
                        left_port(rect, frame)
                    });
                    let reach = egui::Rect::from_center_size(center, egui::Vec2::splat(18.0));
                    let response = ui.interact(
                        reach.intersect(canvas),
                        egui::Id::new(("graph_port", &todo_id, from_right)),
                        egui::Sense::drag(),
                    );
                    if response.drag_started() {
                        self.todo_ui.graph_drag = Some(GraphDrag::Line {
                            todo_id: todo_id.clone(),
                            from_right,
                        });
                    }
                    if response.hovered() && !dragging_something {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                        painter.circle_stroke(
                            center,
                            (PORT_RADIUS + 3.0) * zoom.max(0.4),
                            egui::Stroke::new(1.5_f32, GRAPH_TEXT),
                        );
                        paint_at_pointer(
                            ui,
                            center,
                            if from_right {
                                "끌어서 놓은 곳이 이 일을 기다리게 합니다"
                            } else {
                                "끌어서 놓은 곳을 이 일보다 먼저 끝내게 합니다"
                            },
                            GREY,
                        );
                    }
                }
            }
        }

        // The opened box, above everything, as big as its content whatever the zoom.
        if let Some(todo) = opened.as_deref().and_then(|todo_id| outline.get(todo_id)) {
            if let Some(rect) = shown.nodes.get(&todo.id) {
                let height = self.todo_ui.opened_box_height.max(OPENED_MIN_HEIGHT);
                let place = egui::Rect::from_min_size(
                    transform.to_screen(rect.min),
                    egui::vec2(OPENED_WIDTH, height),
                );
                // Nothing under the opened box takes the pointer (only inside the canvas, so
                // that a box half above it leaves the toolbar alone).
                ui.interact(
                    place.intersect(canvas),
                    egui::Id::new("graph_opened_box"),
                    egui::Sense::click(),
                );
                // Only as big as the box: a child as big as the canvas would take the pointer
                // from every box and dot under it.
                let mut clipped = ui.new_child(egui::UiBuilder::new().max_rect(place));
                clipped.set_clip_rect(canvas);
                self.opened_box_ui(
                    &mut clipped,
                    &outline,
                    todo,
                    place,
                    current == Some(todo.id.as_str()),
                    planner,
                );
            }
        }

        let dropped = self.graph_drag_ui(
            ui,
            &outline,
            &shown,
            &landing_frames,
            transform,
            pointer,
            idle,
        );
        let removed = self.remove_order_ui(ui, &outline);
        // A box never put anywhere follows the first layout, which changes with every new
        // order or group. Once the user changes something here, every such box stays where
        // it was shown, so that nothing jumps.
        if dropped || removed {
            self.keep_unplaced(planner, &base);
        }
    }

    /// Keep the place of every box and group the user never put anywhere.
    fn keep_unplaced(&mut self, planner: &PlannerStatus, base: &Places) {
        let unplaced: Vec<(String, egui::Pos2)> = base
            .nodes
            .iter()
            .map(|(todo_id, rect)| (todo_id.clone(), rect.min))
            .chain(
                base.frames
                    .iter()
                    .map(|(group_id, frame, _)| (group_id.clone(), frame.min)),
            )
            .filter(|(todo_id, _)| self.saved_position(planner, todo_id).is_none())
            .collect();
        for (todo_id, point) in unplaced {
            self.put_graph_position(&todo_id, point);
        }
    }

    /// Where every box goes before any dragging: where the user put it, or (for one never
    /// moved) below the boxes of its group, or where the first layout puts it. Frames are
    /// filled in from the boxes.
    fn base_places(&self, outline: &Outline, planner: &PlannerStatus) -> Places {
        let mut first = Places::default();
        first_layout(
            outline,
            None,
            egui::pos2(0.0, 0.0),
            FIRST_LAYOUT_WIDTH,
            0,
            &mut first,
        );
        let mut nodes: BTreeMap<String, egui::Rect> = BTreeMap::new();
        let mut unplaced: Vec<&TodoItem> = Vec::new();
        for row in outline.rows() {
            let todo = row.todo;
            if todo.group {
                continue;
            }
            match self.saved_position(planner, &todo.id) {
                Some(point) => {
                    nodes.insert(
                        todo.id.clone(),
                        egui::Rect::from_min_size(point, node_size()),
                    );
                }
                None => unplaced.push(todo),
            }
        }
        // A box never moved goes under the boxes of its group the user did put somewhere, or
        // (when there are none) where the first layout puts it.
        let saved = nodes.clone();
        let mut stacked: BTreeMap<Option<String>, f32> = BTreeMap::new();
        for todo in unplaced {
            let parent_id = outline.parent(&todo.id).map(|parent| parent.id.clone());
            let siblings: Vec<egui::Rect> = saved
                .iter()
                .filter(|(other_id, _)| {
                    outline.parent(other_id).map(|parent| parent.id.clone()) == parent_id
                })
                .map(|(_, rect)| *rect)
                .collect();
            let rect = if siblings.is_empty() {
                first
                    .nodes
                    .get(&todo.id)
                    .copied()
                    .unwrap_or_else(|| egui::Rect::from_min_size(egui::Pos2::ZERO, node_size()))
            } else {
                let left = siblings
                    .iter()
                    .map(|rect| rect.left())
                    .fold(f32::MAX, f32::min);
                let bottom = siblings
                    .iter()
                    .map(|rect| rect.bottom())
                    .fold(f32::MIN, f32::max);
                let top = stacked.entry(parent_id).or_insert(bottom + GAP_DOWN);
                let rect = egui::Rect::from_min_size(egui::pos2(left, *top), node_size());
                *top += NODE_HEIGHT + GAP_DOWN;
                rect
            };
            nodes.insert(todo.id.clone(), rect);
        }
        let mut empty_groups = self.group_places(planner);
        for (group_id, frame, _) in &first.frames {
            empty_groups.entry(group_id.clone()).or_insert(frame.min);
        }
        let frames = frames_around(outline, &nodes, &empty_groups);
        Places { nodes, frames }
    }

    /// Where a to-do or group was put: just now on this PC, or as the planner keeps it.
    fn saved_position(&self, planner: &PlannerStatus, todo_id: &str) -> Option<egui::Pos2> {
        self.todo_ui
            .graph_moved
            .get(todo_id)
            .or_else(|| planner.graph_positions.get(todo_id))
            .map(|place| egui::pos2(place.left, place.top))
    }

    /// Where each group was put (used only for a group with nothing in it).
    fn group_places(&self, planner: &PlannerStatus) -> BTreeMap<String, egui::Pos2> {
        planner
            .open_todos
            .iter()
            .filter(|todo| todo.group)
            .filter_map(|group| {
                self.saved_position(planner, &group.id)
                    .map(|point| (group.id.clone(), point))
            })
            .collect()
    }

    /// Send the places the user gave boxes, one request at a time, and forget the local
    /// copies the planner now has.
    fn send_graph_positions(&mut self, idle: bool, planner: &PlannerStatus) {
        self.todo_ui.graph_moved.retain(|todo_id, position| {
            planner.graph_positions.get(todo_id) != Some(position)
                && planner.open_todos.iter().any(|todo| &todo.id == todo_id)
        });
        if idle && !self.todo_ui.graph_unsent.is_empty() {
            let positions = std::mem::take(&mut self.todo_ui.graph_unsent);
            let positions: BTreeMap<String, task_planner::GraphPlace> = positions
                .into_iter()
                .filter(|(todo_id, _)| planner.open_todos.iter().any(|todo| &todo.id == todo_id))
                .collect();
            if !positions.is_empty() {
                self.send("graph_positions_put", json!({ "positions": positions }));
            }
        }
    }

    /// Keep a box's new place here at once and send it when the agent is free.
    fn put_graph_position(&mut self, todo_id: &str, point: egui::Pos2) {
        let position = task_planner::GraphPlace {
            left: point.x.round(),
            top: point.y.round(),
        };
        self.todo_ui
            .graph_moved
            .insert(todo_id.to_string(), position);
        self.todo_ui
            .graph_unsent
            .insert(todo_id.to_string(), position);
    }

    /// Show the canvas from its top left, or (`fit`) the whole graph.
    fn place_view(&mut self, canvas: egui::Rect, content: egui::Rect, fit: bool) {
        let view = &mut self.todo_ui.graph;
        view.placed = true;
        if !content.is_positive() {
            view.origin = egui::pos2(-20.0, -20.0);
            return;
        }
        if fit {
            let margin = 30.0;
            let zoom = ((canvas.width() - 2.0 * margin) / content.width())
                .min((canvas.height() - 2.0 * margin) / content.height())
                .clamp(ZOOM_RANGE.0, 1.0);
            view.zoom = zoom;
            // Centred across, from the top down, so that no empty band sits above the graph.
            view.origin = egui::pos2(
                content.center().x - canvas.width() / 2.0 / zoom,
                content.min.y - margin / zoom,
            );
        } else {
            view.origin = content.min - egui::vec2(20.0, 20.0);
        }
    }

    /// Put every box and group where the first layout puts it, and keep those places.
    fn tidy_graph(&mut self, outline: &Outline) {
        let mut first = Places::default();
        first_layout(
            outline,
            None,
            egui::pos2(0.0, 0.0),
            FIRST_LAYOUT_WIDTH,
            0,
            &mut first,
        );
        for (todo_id, rect) in first.nodes {
            self.put_graph_position(&todo_id, rect.min);
        }
        for (group_id, frame, _) in first.frames {
            self.put_graph_position(&group_id, frame.min);
        }
    }

    /// What a drag in progress would do, shown at the pointer, and what letting go does.
    #[allow(clippy::too_many_arguments)]
    fn graph_drag_ui(
        &mut self,
        ui: &egui::Ui,
        outline: &Outline,
        shown: &Places,
        landing_frames: &[(String, egui::Rect, usize)],
        transform: Transform,
        pointer: Option<egui::Pos2>,
        idle: bool,
    ) -> bool {
        let Some(drag) = self.todo_ui.graph_drag.clone() else {
            return false;
        };
        let painter = ui.painter_at(transform.screen);
        let released = ui.input(|input| !input.pointer.any_down());
        let canvas_pointer = pointer.map(|pointer| transform.to_canvas(pointer));
        let mut landing: Option<Landing> = None;
        match &drag {
            GraphDrag::Node { todo_id, .. } => {
                let parent_id = outline.parent(todo_id).map(|parent| parent.id.clone());
                if let (Some(pointer), Some(canvas_pointer)) = (pointer, canvas_pointer) {
                    let target = landing_frames
                        .iter()
                        .filter(|(group_id, frame, _)| {
                            frame.contains(canvas_pointer)
                                && !members_under(outline, todo_id).contains(group_id)
                        })
                        .max_by_key(|(_, _, depth)| *depth);
                    let target_id = target.map(|(group_id, _, _)| group_id.clone());
                    if idle && target_id != parent_id {
                        landing = Some(Landing::Into(target_id.clone()));
                        let text = match target {
                            Some((group_id, frame, _)) => {
                                painter.rect_stroke(
                                    transform.rect_to_screen(*frame),
                                    8.0,
                                    egui::Stroke::new(2.5_f32, BLUE),
                                    egui::StrokeKind::Inside,
                                );
                                let title = outline
                                    .get(group_id)
                                    .map(|group| group.title.clone())
                                    .unwrap_or_default();
                                format!("묶음 \"{title}\"(으)로 옮기기")
                            }
                            None => "묶음에서 빼서 맨 위 단계로 옮기기".to_string(),
                        };
                        paint_at_pointer(ui, pointer, &text, BLUE);
                    }
                }
            }
            GraphDrag::Line {
                todo_id,
                from_right,
            } => {
                let Some(from) = shown.of(todo_id) else {
                    self.todo_ui.graph_drag = None;
                    return false;
                };
                let frame = is_frame(outline, todo_id);
                let start = transform.to_screen(if *from_right {
                    right_port(from, frame)
                } else {
                    left_port(from, frame)
                });
                if let (Some(pointer), Some(canvas_pointer)) = (pointer, canvas_pointer) {
                    let (curve_start, curve_end) = if *from_right {
                        (start, pointer)
                    } else {
                        (pointer, start)
                    };
                    paint_curve(
                        &painter,
                        &curve_points(curve_start, curve_end, transform.zoom),
                        BLUE,
                        transform.zoom,
                    );
                    // The box under the pointer, or else the innermost frame.
                    let target = shown
                        .nodes
                        .iter()
                        .find(|(node_id, rect)| {
                            *node_id != todo_id && rect.contains(canvas_pointer)
                        })
                        .map(|(node_id, rect)| (node_id.clone(), *rect))
                        .or_else(|| {
                            shown
                                .frame_at(canvas_pointer)
                                .filter(|(group_id, _, _)| group_id != todo_id)
                                .map(|(group_id, frame, _)| (group_id.clone(), *frame))
                        });
                    match target {
                        Some((target_id, target_rect)) => {
                            let (waiter_id, waited_id) = if *from_right {
                                (target_id.clone(), todo_id.clone())
                            } else {
                                (todo_id.clone(), target_id.clone())
                            };
                            let target_screen = transform.rect_to_screen(target_rect);
                            match why_not_wait(outline, &waiter_id, &waited_id) {
                                None => {
                                    painter.rect_stroke(
                                        target_screen,
                                        6.0,
                                        egui::Stroke::new(3.0_f32, BLUE),
                                        egui::StrokeKind::Outside,
                                    );
                                    let title = |todo_id: &str| {
                                        outline
                                            .get(todo_id)
                                            .map(|todo| todo.title.clone())
                                            .unwrap_or_default()
                                    };
                                    paint_at_pointer(
                                        ui,
                                        pointer,
                                        &format!(
                                            "\"{}\" 전에 \"{}\" 먼저",
                                            title(&waiter_id),
                                            title(&waited_id)
                                        ),
                                        BLUE,
                                    );
                                    landing = Some(Landing::Wait {
                                        waiter_id,
                                        waited_id,
                                    });
                                }
                                Some(reason) => {
                                    painter.rect_stroke(
                                        target_screen,
                                        6.0,
                                        egui::Stroke::new(3.0_f32, RED),
                                        egui::StrokeKind::Outside,
                                    );
                                    paint_at_pointer(ui, pointer, &reason, RED);
                                }
                            }
                        }
                        None => paint_at_pointer(ui, pointer, "상자나 틀에 놓으세요", GREY),
                    }
                }
            }
            GraphDrag::Frame { .. } => {}
        }
        if !released {
            return false;
        }
        self.todo_ui.graph_drag = None;
        match drag {
            GraphDrag::Node { todo_id, at } => {
                self.put_graph_position(&todo_id, at);
                if let Some(Landing::Into(parent)) = landing {
                    self.send(
                        "todo_change",
                        json!({
                            "change": {
                                "kind": "move",
                                "todo_id": todo_id,
                                "parent": parent,
                                "before": null,
                            },
                            "reason": "",
                        }),
                    );
                }
            }
            GraphDrag::Frame { group_id, moved } => {
                // `shown` already has everything inside where the frame was taken. A group's
                // own place matters only while it holds nothing.
                if moved.length() > 0.5 {
                    let mut members = members_under(outline, &group_id);
                    members.push(group_id);
                    for member_id in members {
                        if let Some(rect) = shown.of(&member_id) {
                            self.put_graph_position(&member_id, rect.min);
                        }
                    }
                }
            }
            GraphDrag::Line { .. } => {
                if let Some(Landing::Wait {
                    waiter_id,
                    waited_id,
                }) = landing
                {
                    let mut after = outline
                        .get(&waiter_id)
                        .map(|todo| todo.after.clone())
                        .unwrap_or_default();
                    after.push(waited_id);
                    self.send(
                        "todo_change",
                        json!({
                            "change": { "kind": "set_after", "todo_id": waiter_id, "after": after },
                            "reason": "",
                        }),
                    );
                }
            }
        }
        true
    }

    /// A box opened in place: its title and place, what it waits for and what waits for it,
    /// and the same details and buttons as in the list. Its height is kept for the next
    /// frame.
    /// A to-do box's right-click menu: open it, edit it, add another to its group, remove it
    /// (asked in the opened box, as there).
    fn todo_menu_ui(&mut self, ui: &mut egui::Ui, todo: &TodoItem) {
        if ui.button("펼치기").clicked() {
            self.todo_ui.expanded = Some(todo.id.clone());
            ui.close_menu();
        }
        if ui.button("고치기").clicked() {
            self.open_edit_form(todo);
            ui.close_menu();
        }
        if let Some(parent) = &todo.parent {
            if ui.button("같은 묶음에 할 일 추가").clicked() {
                self.open_add_form_in(Some(parent.clone()), false);
                ui.close_menu();
            }
        }
        ui.separator();
        if ui.button("지우기…").clicked() {
            self.todo_ui.expanded = Some(todo.id.clone());
            self.todo_ui.removing = Some(todo.id.clone());
            self.todo_ui.remove_reason.clear();
            ui.close_menu();
        }
    }

    /// A group's right-click menu (its frame's top line, or its box when empty): add a to-do
    /// or a group in it, edit it, remove it when empty (as the list's "…" menu).
    fn group_menu_ui(
        &mut self,
        ui: &mut egui::Ui,
        outline: &Outline,
        group: &TodoItem,
        idle: bool,
    ) {
        if ui.button("이 묶음에 할 일 추가").clicked() {
            self.open_add_form_in(Some(group.id.clone()), false);
            ui.close_menu();
        }
        if ui.button("이 묶음에 묶음 추가").clicked() {
            self.open_add_form_in(Some(group.id.clone()), true);
            ui.close_menu();
        }
        if ui.button("묶음 고치기").clicked() {
            self.open_edit_form(group);
            ui.close_menu();
        }
        ui.separator();
        let empty = outline.children(Some(&group.id)).is_empty();
        let remove = ui
            .add_enabled(idle && empty, egui::Button::new("묶음 지우기"))
            .on_disabled_hover_text("안의 할 일을 먼저 옮기거나 지우세요");
        if remove.clicked() {
            self.send(
                "todo_change",
                json!({
                    "change": { "kind": "remove", "todo_id": group.id },
                    "reason": "",
                }),
            );
            ui.close_menu();
        }
    }

    fn opened_box_ui(
        &mut self,
        ui: &mut egui::Ui,
        outline: &Outline,
        todo: &TodoItem,
        place_rect: egui::Rect,
        is_current: bool,
        planner: &PlannerStatus,
    ) {
        let painter = ui.painter_at(place_rect.expand(4.0));
        // Lighter than the closed boxes, so the text fields inside stand out.
        painter.rect_filled(place_rect, 8.0, ui.visuals().window_fill);
        painter.rect_stroke(
            place_rect,
            8.0,
            egui::Stroke::new(2.0_f32, BLUE),
            egui::StrokeKind::Inside,
        );
        let mut inner = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(place_rect.shrink(10.0))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let mut close = false;
        inner.horizontal_wrapped(|ui| {
            if is_current {
                ui.colored_label(GREEN, "지금");
            } else if !outline.blockers(&todo.id).is_empty() {
                ui.colored_label(YELLOW, "🔒");
            }
            ui.label(egui::RichText::new(&todo.title).strong().size(15.0));
            if let Some((text, color, source)) = due_label(outline, todo) {
                ui.colored_label(color, text).on_hover_text(source);
            }
            if ui.small_button("접기").clicked() {
                close = true;
            }
        });
        let path = outline.path_text(&todo.id);
        if !path.is_empty() {
            inner.colored_label(BLUE, path);
        }
        let blockers: Vec<String> = outline
            .blockers(&todo.id)
            .iter()
            .map(|blocker| place_name(outline, blocker))
            .collect();
        if !blockers.is_empty() {
            inner.colored_label(YELLOW, format!("먼저 끝낼 일: {}", blockers.join(", ")));
        }
        let waiting: Vec<String> = outline
            .waiting_for(&todo.id)
            .iter()
            .map(|waiter| place_name(outline, waiter))
            .collect();
        if !waiting.is_empty() {
            inner.colored_label(BLUE, format!("이 일이 끝나야: {}", waiting.join(", ")));
        }
        self.todo_details_ui(&mut inner, todo, planner);
        let used = inner.min_rect().height() + 20.0;
        if (used - self.todo_ui.opened_box_height).abs() > 1.0 {
            self.todo_ui.opened_box_height = used;
            ui.ctx().request_repaint();
        }
        if close {
            self.todo_ui.expanded = None;
        }
    }

    /// The window that asks before a line the user clicked is taken away.
    fn remove_order_ui(&mut self, ui: &mut egui::Ui, outline: &Outline) -> bool {
        let Some((waiter_id, waited_id)) = self.todo_ui.removing_order.clone() else {
            return false;
        };
        let (Some(waiter), Some(waited)) = (outline.get(&waiter_id), outline.get(&waited_id))
        else {
            self.todo_ui.removing_order = None;
            return false;
        };
        let idle = !self.pending.load(Ordering::SeqCst);
        let mut removed = false;
        let mut open = true;
        let mut close = false;
        egui::Window::new("순서 지우기")
            .id(egui::Id::new("remove_order_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ui.ctx(), |ui| {
                ui.label(format!(
                    "\"{}\"은(는) 더 이상 \"{}\"을(를) 기다리지 않습니다.",
                    place_name(outline, waiter),
                    place_name(outline, waited)
                ));
                ui.horizontal(|ui| {
                    if ui.add_enabled(idle, egui::Button::new("지우기")).clicked() {
                        let after: Vec<String> = waiter
                            .after
                            .iter()
                            .filter(|entry| **entry != waited_id)
                            .cloned()
                            .collect();
                        self.send(
                            "todo_change",
                            json!({
                                "change": { "kind": "set_after", "todo_id": waiter_id, "after": after },
                                "reason": "",
                            }),
                        );
                        removed = true;
                        close = true;
                    }
                    if ui.button("취소").clicked() {
                        close = true;
                    }
                });
            });
        if !open || close {
            self.todo_ui.removing_order = None;
        }
        removed
    }
}

fn node_size() -> egui::Vec2 {
    egui::vec2(NODE_WIDTH, NODE_HEIGHT)
}

fn is_frame(outline: &Outline, todo_id: &str) -> bool {
    outline.get(todo_id).is_some_and(|todo| todo.group)
}

/// The left dot of a box or frame (what it waits for comes in here), on the canvas.
fn left_port(rect: egui::Rect, frame: bool) -> egui::Pos2 {
    let down = if frame {
        FRAME_HEADER / 2.0
    } else {
        NODE_HEADER + PORT_DOWN
    };
    egui::pos2(rect.left(), rect.top() + down)
}

/// The right dot of a box or frame (what waits for it goes out from here), on the canvas.
fn right_port(rect: egui::Rect, frame: bool) -> egui::Pos2 {
    egui::pos2(rect.right(), left_port(rect, frame).y)
}

/// Every to-do and group inside `group_id`, at any depth.
fn members_under(outline: &Outline, group_id: &str) -> Vec<String> {
    let mut members = Vec::new();
    for child in outline.children(Some(group_id)) {
        members.push(child.id.clone());
        if child.group {
            members.extend(members_under(outline, &child.id));
        }
    }
    members
}

/// The frame of each group around the boxes and frames it holds; a group holding nothing
/// gets a small frame where it was put (`empty_places`).
fn frames_around(
    outline: &Outline,
    nodes: &BTreeMap<String, egui::Rect>,
    empty_places: &BTreeMap<String, egui::Pos2>,
) -> Vec<(String, egui::Rect, usize)> {
    fn frame_of(
        outline: &Outline,
        group_id: &str,
        depth: usize,
        nodes: &BTreeMap<String, egui::Rect>,
        empty_places: &BTreeMap<String, egui::Pos2>,
        frames: &mut Vec<(String, egui::Rect, usize)>,
    ) -> egui::Rect {
        let index = frames.len();
        frames.push((group_id.to_string(), egui::Rect::NOTHING, depth));
        let mut inside = egui::Rect::NOTHING;
        for child in outline.children(Some(group_id)) {
            let rect = if child.group {
                frame_of(outline, &child.id, depth + 1, nodes, empty_places, frames)
            } else {
                nodes.get(&child.id).copied().unwrap_or(egui::Rect::NOTHING)
            };
            if rect.is_positive() {
                inside = inside.union(rect);
            }
        }
        let frame = if inside.is_positive() {
            egui::Rect::from_min_max(
                inside.min - egui::vec2(FRAME_PADDING, FRAME_PADDING + FRAME_HEADER),
                inside.max + egui::vec2(FRAME_PADDING, FRAME_PADDING),
            )
        } else {
            let corner = empty_places
                .get(group_id)
                .copied()
                .unwrap_or(egui::Pos2::ZERO);
            egui::Rect::from_min_size(
                corner,
                egui::vec2(
                    NODE_WIDTH + 2.0 * FRAME_PADDING,
                    FRAME_HEADER + 2.0 * FRAME_PADDING,
                ),
            )
        };
        frames[index].1 = frame;
        frame
    }
    let mut frames = Vec::new();
    for group in outline.children(None).into_iter().filter(|todo| todo.group) {
        frame_of(outline, &group.id, 0, nodes, empty_places, &mut frames);
    }
    frames
}

/// The first layout of what `parent` holds (`None`: the top level) from `origin`, `width`
/// wide: its to-dos as boxes in rows, those that come first to the left, then each group
/// inside as a frame below. Returns the height used.
fn first_layout(
    outline: &Outline,
    parent: Option<&str>,
    origin: egui::Pos2,
    width: f32,
    depth: usize,
    places: &mut Places,
) -> f32 {
    let children = outline.children(parent);
    let leaves: Vec<&TodoItem> = children
        .iter()
        .copied()
        .filter(|todo| !todo.group)
        .collect();
    // A to-do that waits for another one here goes after it.
    let mut levels: BTreeMap<String, usize> = BTreeMap::new();
    for _ in 0..leaves.len() {
        for leaf in &leaves {
            let level = leaf
                .after
                .iter()
                .filter_map(|waited_id| levels.get(waited_id).map(|level| level + 1))
                .max()
                .unwrap_or(0);
            levels.insert(leaf.id.clone(), level);
        }
    }
    // To-dos tied by an order here go in columns, one per level, so that the lines run left
    // to right; the others fill rows below them.
    let tied = |leaf: &TodoItem| {
        leaves.iter().any(|other| {
            other.after.iter().any(|waited_id| waited_id == &leaf.id)
                || leaf.after.iter().any(|waited_id| waited_id == &other.id)
        })
    };
    let (chained, loose): (Vec<&TodoItem>, Vec<&TodoItem>) =
        leaves.iter().copied().partition(|leaf| tied(leaf));
    let mut used = 0.0_f32;
    let mut rows_in_level: BTreeMap<usize, usize> = BTreeMap::new();
    let columns = (((width + GAP_ACROSS) / (NODE_WIDTH + GAP_ACROSS)).floor() as usize).max(1);
    for leaf in &chained {
        let level = levels.get(&leaf.id).copied().unwrap_or(0);
        let row = rows_in_level.entry(level).or_insert(0);
        // Levels past the width wrap back to the left, below.
        let band = level / columns;
        let top_left = origin
            + egui::vec2(
                (level % columns) as f32 * (NODE_WIDTH + GAP_ACROSS),
                (band as f32 * 3.0 + *row as f32) * (NODE_HEIGHT + GAP_DOWN),
            );
        *row += 1;
        places.nodes.insert(
            leaf.id.clone(),
            egui::Rect::from_min_size(top_left, node_size()),
        );
        used = used.max(top_left.y - origin.y + NODE_HEIGHT);
    }
    let loose_top = if used > 0.0 { used + GAP_DOWN } else { 0.0 };
    for (index, leaf) in loose.iter().enumerate() {
        let top_left = origin
            + egui::vec2(
                (index % columns) as f32 * (NODE_WIDTH + GAP_ACROSS),
                loose_top + (index / columns) as f32 * (NODE_HEIGHT + GAP_DOWN),
            );
        places.nodes.insert(
            leaf.id.clone(),
            egui::Rect::from_min_size(top_left, node_size()),
        );
        used = used.max(top_left.y - origin.y + NODE_HEIGHT);
    }
    // Groups go below; at the top level they fill columns side by side (each into the
    // shortest one), so that the whole graph is about as wide as it is tall.
    let group_columns = if parent.is_none() {
        TOP_GROUP_COLUMNS
    } else {
        1
    };
    let start = if used > 0.0 { used + GAP_DOWN } else { 0.0 };
    let mut column_bottoms = vec![start; group_columns];
    for group in children.iter().filter(|todo| todo.group) {
        let column = (0..group_columns)
            .min_by(|left, right| column_bottoms[*left].total_cmp(&column_bottoms[*right]))
            .unwrap_or(0);
        let top = origin.y
            + column_bottoms[column]
            + if column_bottoms[column] > start {
                GAP_DOWN
            } else {
                0.0
            };
        let left = origin.x + column as f32 * (width + GROUP_GAP_ACROSS);
        let inner_origin = egui::pos2(left + FRAME_PADDING, top + FRAME_HEADER + FRAME_PADDING);
        let inner_width = (width - 2.0 * FRAME_PADDING).max(NODE_WIDTH);
        let inner = first_layout(
            outline,
            Some(&group.id),
            inner_origin,
            inner_width,
            depth + 1,
            places,
        );
        let height = FRAME_HEADER + 2.0 * FRAME_PADDING + inner;
        places.frames.push((
            group.id.clone(),
            egui::Rect::from_min_size(egui::pos2(left, top), egui::vec2(width, height)),
            depth,
        ));
        column_bottoms[column] = top - origin.y + height;
    }
    column_bottoms.into_iter().fold(used, f32::max)
}

/// A dark canvas with a faint grid of dots that moves with the view.
fn paint_background(painter: &egui::Painter, canvas: egui::Rect, transform: Transform) {
    painter.rect_filled(canvas, 6.0, egui::Color32::from_gray(22));
    let step = 40.0;
    if transform.zoom * step < 12.0 {
        return;
    }
    let first = transform.to_canvas(canvas.min);
    let last = transform.to_canvas(canvas.max);
    let dot = egui::Color32::from_gray(48);
    let mut across = (first.x / step).floor() * step;
    while across <= last.x {
        let mut down = (first.y / step).floor() * step;
        while down <= last.y {
            painter.circle_filled(transform.to_screen(egui::pos2(across, down)), 1.2, dot);
            down += step;
        }
        across += step;
    }
}

fn paint_frame(
    painter: &egui::Painter,
    outline: &Outline,
    group: &TodoItem,
    frame: egui::Rect,
    depth: usize,
    zoom: f32,
) {
    let shade = (18 + 14 * depth.min(4)) as u8;
    painter.rect_filled(
        frame,
        10.0 * zoom,
        egui::Color32::from_rgba_unmultiplied(110, 140, 190, shade),
    );
    painter.rect_stroke(
        frame,
        10.0 * zoom,
        egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgba_unmultiplied(110, 140, 190, 90),
        ),
        egui::StrokeKind::Inside,
    );
    let header =
        egui::Rect::from_min_size(frame.min, egui::vec2(frame.width(), FRAME_HEADER * zoom));
    painter.rect_filled(
        header,
        egui::CornerRadius {
            nw: (10.0 * zoom) as u8,
            ne: (10.0 * zoom) as u8,
            sw: 0,
            se: 0,
        },
        egui::Color32::from_rgba_unmultiplied(110, 140, 190, 46),
    );
    let blockers = outline.blockers(&group.id);
    let count = members_under(outline, &group.id)
        .iter()
        .filter(|member_id| !is_frame(outline, member_id))
        .count();
    let mut title = group.title.clone();
    if !blockers.is_empty() {
        title = format!("🔒 {title}");
    }
    let mut details = vec![format!("할 일 {count}개")];
    if let Some((text, _, _)) = due_label(outline, group) {
        details.push(text);
    }
    let galley = one_line_galley(
        painter,
        title,
        15.0 * zoom,
        if blockers.is_empty() {
            GRAPH_TEXT
        } else {
            YELLOW
        },
        (frame.width() - 24.0 * zoom).max(10.0),
    );
    let title_width = galley.size().x;
    let text_top = header.center().y - galley.size().y / 2.0;
    painter.galley(
        egui::pos2(frame.left() + 14.0 * zoom, text_top),
        galley,
        GRAPH_TEXT,
    );
    let details_galley = one_line_galley(
        painter,
        details.join(" · "),
        12.0 * zoom,
        GRAPH_WEAK_TEXT,
        (frame.width() - title_width - 40.0 * zoom).max(10.0),
    );
    painter.galley(
        egui::pos2(
            frame.left() + 14.0 * zoom + title_width + 10.0 * zoom,
            header.center().y - details_galley.size().y / 2.0,
        ),
        details_galley,
        GRAPH_WEAK_TEXT,
    );
    let port_y = header.center().y;
    paint_port(
        painter,
        egui::pos2(frame.left(), port_y),
        if blockers.is_empty() { BLUE } else { YELLOW },
        zoom,
    );
    paint_port(painter, egui::pos2(frame.right(), port_y), BLUE, zoom);
}

#[allow(clippy::too_many_arguments)]
fn paint_node(
    painter: &egui::Painter,
    outline: &Outline,
    todo: &TodoItem,
    place: egui::Rect,
    zoom: f32,
    is_current: bool,
    hovered: bool,
    planner: &PlannerStatus,
) {
    let waiting = !outline.blockers(&todo.id).is_empty();
    let rounding = 7.0 * zoom;
    // A soft shadow under the box.
    painter.rect_filled(
        place.translate(egui::vec2(0.0, 3.0 * zoom)),
        rounding,
        egui::Color32::from_black_alpha(90),
    );
    let body = if hovered {
        egui::Color32::from_gray(66)
    } else {
        egui::Color32::from_gray(50)
    };
    painter.rect_filled(place, rounding, body);
    let header =
        egui::Rect::from_min_size(place.min, egui::vec2(place.width(), NODE_HEADER * zoom));
    let header_fill = if is_current {
        egui::Color32::from_rgb(45, 85, 150)
    } else {
        egui::Color32::from_gray(66)
    };
    painter.rect_filled(
        header,
        egui::CornerRadius {
            nw: rounding as u8,
            ne: rounding as u8,
            sw: 0,
            se: 0,
        },
        header_fill,
    );
    let border = if is_current {
        BLUE
    } else if waiting {
        YELLOW
    } else {
        GREEN
    };
    painter.rect_stroke(
        place,
        rounding,
        egui::Stroke::new(if is_current || hovered { 2.5_f32 } else { 1.2 }, border),
        egui::StrokeKind::Inside,
    );
    let mut title = String::new();
    if is_current {
        title.push_str("지금 · ");
    } else if waiting {
        title.push_str("🔒 ");
    }
    title.push_str(&todo.title);
    let title_color = if waiting && !is_current {
        GRAPH_WEAK_TEXT
    } else {
        GRAPH_TEXT
    };
    let galley = one_line_galley(
        painter,
        title,
        14.0 * zoom,
        title_color,
        place.width() - 18.0 * zoom,
    );
    painter.galley(
        egui::pos2(
            place.left() + 9.0 * zoom,
            header.center().y - galley.size().y / 2.0,
        ),
        galley,
        title_color,
    );
    let port_y = place.top() + (NODE_HEADER + PORT_DOWN) * zoom;
    paint_port(
        painter,
        egui::pos2(place.left(), port_y),
        if waiting { YELLOW } else { BLUE },
        zoom,
    );
    paint_port(painter, egui::pos2(place.right(), port_y), BLUE, zoom);
    if zoom < 0.45 {
        return;
    }
    let small = 11.0 * zoom;
    painter.text(
        egui::pos2(place.left() + 10.0 * zoom, port_y),
        egui::Align2::LEFT_CENTER,
        "먼저 끝낼 일",
        egui::FontId::proportional(small),
        GRAPH_WEAK_TEXT,
    );
    painter.text(
        egui::pos2(place.right() - 10.0 * zoom, port_y),
        egui::Align2::RIGHT_CENTER,
        "다음 일",
        egui::FontId::proportional(small),
        GRAPH_WEAK_TEXT,
    );
    let mut details: Vec<String> = Vec::new();
    if let Some((text, _, _)) = due_label(outline, todo) {
        details.push(text);
    }
    details.push(format!("P{}", todo.priority));
    let spent = planner
        .minutes_this_round
        .get(&todo.id)
        .copied()
        .unwrap_or(0);
    if let Some(estimate) = todo.estimate_minutes {
        details.push(format!(
            "{} / {}",
            minutes_text(spent),
            minutes_text(estimate as i64)
        ));
    }
    if todo.repeat {
        details.push("반복".into());
    }
    let galley = one_line_galley(
        painter,
        details.join(" · "),
        12.0 * zoom,
        GRAPH_WEAK_TEXT,
        place.width() - 20.0 * zoom,
    );
    painter.galley(
        egui::pos2(
            place.left() + 10.0 * zoom,
            place.bottom() - 9.0 * zoom - galley.size().y,
        ),
        galley,
        GRAPH_WEAK_TEXT,
    );
}

fn paint_port(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32, zoom: f32) {
    let radius = PORT_RADIUS * zoom.max(0.4);
    painter.circle_filled(center, radius + 1.5, egui::Color32::from_gray(22));
    painter.circle_filled(center, radius, color);
}

/// Points along the curve from a right dot at `start` to a left dot at `end` (screen).
fn curve_points(start: egui::Pos2, end: egui::Pos2, zoom: f32) -> Vec<egui::Pos2> {
    let pull = ((end.x - start.x).abs() / 2.0).max(60.0 * zoom);
    let control_start = start + egui::vec2(pull, 0.0);
    let control_end = end - egui::vec2(pull, 0.0);
    (0..=32)
        .map(|index| {
            let along = index as f32 / 32.0;
            let rest = 1.0 - along;
            let point = start.to_vec2() * rest * rest * rest
                + control_start.to_vec2() * 3.0 * rest * rest * along
                + control_end.to_vec2() * 3.0 * rest * along * along
                + end.to_vec2() * along * along * along;
            point.to_pos2()
        })
        .collect()
}

fn paint_curve(painter: &egui::Painter, points: &[egui::Pos2], color: egui::Color32, zoom: f32) {
    painter.add(egui::Shape::line(
        points.to_vec(),
        egui::Stroke::new((3.0 * zoom).max(1.5), color),
    ));
}

/// How far `point` is from the curve through `points`.
fn distance_to_curve(point: egui::Pos2, points: &[egui::Pos2]) -> f32 {
    points
        .windows(2)
        .map(|pair| distance_to_segment(point, pair[0], pair[1]))
        .fold(f32::MAX, f32::min)
}

fn distance_to_segment(point: egui::Pos2, start: egui::Pos2, end: egui::Pos2) -> f32 {
    let along = end - start;
    let length_squared = along.length_sq();
    if length_squared < 1.0 {
        return (point - start).length();
    }
    let fraction = ((point - start).dot(along) / length_squared).clamp(0.0, 1.0);
    (point - (start + along * fraction)).length()
}

/// Why `waiter_id` cannot wait for `waited_id`, in words for the user; `None` when it can.
fn why_not_wait(outline: &Outline, waiter_id: &str, waited_id: &str) -> Option<String> {
    let waiter = outline.get(waiter_id)?;
    if waiter.after.iter().any(|entry| entry == waited_id) {
        return Some("이미 먼저 끝낼 일입니다".into());
    }
    let mut changed: Vec<TodoItem> = outline
        .rows()
        .into_iter()
        .map(|row| row.todo.clone())
        .collect();
    if let Some(entry) = changed.iter_mut().find(|entry| entry.id == waiter_id) {
        entry.after.push(waited_id.to_string());
    }
    if Outline::new(&changed).waiting_loop().is_some() && outline.waiting_loop().is_none() {
        return Some("서로를 기다리게 되어 이을 수 없습니다".into());
    }
    None
}

/// `text` on one line, cut with "…" to `width`.
fn one_line_galley(
    painter: &egui::Painter,
    text: String,
    size: f32,
    color: egui::Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text, egui::FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

/// The whole name, the deadline and its source, and what it waits for, on hover.
fn hover_text(outline: &Outline, todo: &TodoItem) -> String {
    let mut lines = vec![place_name(outline, todo)];
    if let Some((_, _, source)) = due_label(outline, todo) {
        lines.push(source);
    }
    let blockers: Vec<String> = outline
        .blockers(&todo.id)
        .iter()
        .map(|blocker| place_name(outline, blocker))
        .collect();
    if !blockers.is_empty() {
        lines.push(format!("먼저 끝낼 일: {}", blockers.join(", ")));
    }
    lines.join("\n")
}
