use super::receive_buffer::{MEMORY_LIMIT, ReceiveBuffer};
use crate::ui::terminal::Line;
use eframe::egui::{self, Color32, Sense};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    line: u64,
    character: usize,
}

const LINE_HEIGHT: f32 = 18.0;
const SELECTION: Color32 = Color32::from_rgb(190, 220, 255);

/// 一条数据排版后的前缀与正文；正文按剩余宽度自动换行，续行与正文列对齐。
struct LineLayout {
    prefix: Arc<egui::Galley>,
    body: Arc<egui::Galley>,
    prefix_bold: Arc<egui::Galley>,
    body_bold: Arc<egui::Galley>,
    indent: f32,
    prefix_chars: usize,
}

const MIN_BODY_WIDTH: f32 = 40.0;

impl LineLayout {
    fn height(&self) -> f32 {
        self.body.size().y.max(LINE_HEIGHT)
    }

    /// 行内坐标对应的字符位置（前缀与正文连续编号，与 `Line::plain` 一致）
    fn character_at(&self, position: egui::Vec2) -> usize {
        if position.x < self.indent && position.y < LINE_HEIGHT {
            self.prefix.cursor_from_pos(position).ccursor.index
        } else {
            self.prefix_chars
                + self
                    .body
                    .cursor_from_pos(position - egui::vec2(self.indent, 0.0))
                    .ccursor
                    .index
        }
    }

    fn paint_selection(&self, painter: &egui::Painter, origin: egui::Pos2, begin: usize, finish: usize) {
        for (galley, offset, first) in [
            (&self.prefix, egui::Vec2::ZERO, 0),
            (&self.body, egui::vec2(self.indent, 0.0), self.prefix_chars),
        ] {
            // 换行后按每一显示行分别绘制选区
            let mut row_start = first;
            for row in &galley.rows {
                let row_end = row_start + row.char_count_excluding_newline();
                let from = begin.max(row_start);
                let to = finish.min(row_end);
                if from < to {
                    let left = row.x_offset(from - row_start);
                    let right = row.x_offset(to - row_start);
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            origin + offset + egui::vec2(left, row.min_y()),
                            origin + offset + egui::vec2(right, row.max_y()),
                        ),
                        0.0,
                        SELECTION,
                    );
                }
                row_start += row.char_count_including_newline();
            }
        }
    }

    fn paint(&self, painter: &egui::Painter, origin: egui::Pos2) {
        let body = origin + egui::vec2(self.indent, 0.0);
        let bold = egui::vec2(0.6, 0.0);
        let text = Color32::from_gray(32);
        painter.galley(origin, self.prefix.clone(), text);
        painter.galley(body, self.body.clone(), text);
        painter.galley(origin + bold, self.prefix_bold.clone(), Color32::TRANSPARENT);
        painter.galley(body + bold, self.body_bold.clone(), Color32::TRANSPARENT);
    }
}

#[derive(Default)]
pub(crate) struct ReceiveView {
    /// 上一帧看到的末行编号（不含），用于判断是否有新数据到达
    seen_end: u64,
    /// 上一帧“自动滚动”勾选状态，用于检测刚被勾选的时刻
    auto_scroll_last: bool,
    /// 待贴底：刚勾选或有新数据到达，跟随可用时执行一次后清除
    pin_to_bottom: bool,
    anchor: Option<Position>,
    cursor: Option<Position>,
    dragging: bool,
    focused: bool,
    scroll_offset: egui::Vec2,
    reset_scroll: bool,
    copy_error: Option<String>,
}

impl ReceiveView {
    pub fn clear(&mut self) {
        *self = Self::default();
        self.reset_scroll = true;
    }
    pub fn select_all(&mut self, lines: &mut ReceiveBuffer) {
        if lines.len() > 0 {
            self.anchor = Some(Position {
                line: 0,
                character: 0,
            });
            let last = lines.line(lines.len() - 1);
            self.cursor = Some(Position {
                line: lines.len() - 1,
                character: last
                    .map(|line| line.plain().chars().count())
                    .unwrap_or_default(),
            });
        }
    }
    #[cfg(test)]
    fn selected(&self, lines: &mut ReceiveBuffer) -> String {
        let Some((start, end)) = self.range() else {
            return String::new();
        };
        self.text_range(lines, start, end).unwrap_or_default()
    }

    fn text_range(
        &self,
        lines: &mut ReceiveBuffer,
        start: Position,
        end: Position,
    ) -> Result<String, String> {
        let mut output = String::new();
        for line_number in start.line..=end.line.min(lines.len().saturating_sub(1)) {
            let Some(line) = lines.line(line_number) else {
                return Err("读取接收缓存失败，未复制".into());
            };
            let plain = line.plain();
            let begin = if line_number == start.line {
                start.character
            } else {
                0
            };
            let finish = if line_number == end.line {
                end.character
            } else {
                plain.chars().count()
            };
            let text = plain
                .chars()
                .skip(begin)
                .take(finish.saturating_sub(begin))
                .collect::<String>();
            let separator = usize::from(line_number != start.line);
            if output.len() + separator + text.len() > MEMORY_LIMIT {
                return Err("复制内容超过 10 MiB，请缩小选区；完整数据可查看日志文件".into());
            }
            if separator != 0 {
                output.push('\n');
            }
            output.push_str(&text);
        }
        Ok(output)
    }

    fn copy(&mut self, context: &egui::Context, lines: &mut ReceiveBuffer, all: bool) {
        let range = if all && lines.len() > 0 {
            Some((
                Position {
                    line: 0,
                    character: 0,
                },
                Position {
                    line: lines.len() - 1,
                    character: usize::MAX,
                },
            ))
        } else {
            self.range()
        };
        if let Some((start, end)) = range {
            match self.text_range(lines, start, end) {
                Ok(text) => context.copy_text(text),
                Err(error) => self.copy_error = Some(error),
            }
        }
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.copy_error.take()
    }
    fn range(&self) -> Option<(Position, Position)> {
        let anchor = self.anchor?;
        let cursor = self.cursor?;
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    fn line_layout(ui: &egui::Ui, line: &Line, ansi: bool, width: f32) -> LineLayout {
        let parts = crate::ui::terminal::layout_parts(line, ansi);
        let shape = |mut job: egui::text::LayoutJob, max_width: f32| {
            job.wrap.max_width = max_width;
            ui.fonts(|fonts| fonts.layout_job(job))
        };
        let prefix = shape(parts.prefix, f32::INFINITY);
        let indent = prefix.size().x;
        let body_width = (width - indent).max(MIN_BODY_WIDTH);
        LineLayout {
            prefix_chars: prefix.text().chars().count(),
            prefix_bold: shape(parts.prefix_bold, f32::INFINITY),
            body: shape(parts.body, body_width),
            body_bold: shape(parts.body_bold, body_width),
            prefix,
            indent,
        }
    }

    /// 滚动范围按每条记录一行计算；底部偏移由末尾记录换行后的实际高度决定，使最后一条完整显示。
    fn bottom_offset(
        ui: &egui::Ui,
        lines: &mut ReceiveBuffer,
        width: f32,
        view_height: f32,
        ansi: bool,
    ) -> f32 {
        let mut below = 0.0;
        for index in (0..lines.len()).rev() {
            let Some(line) = lines.line(index) else {
                break;
            };
            let height = Self::line_layout(ui, &line, ansi, width).height();
            below += height;
            if below >= view_height {
                return index as f32 * LINE_HEIGHT + (below - view_height) / height * LINE_HEIGHT;
            }
        }
        0.0
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        lines: &mut ReceiveBuffer,
        ansi: &mut bool,
        auto_scroll: &mut bool,
    ) -> bool {
        let context = ui.ctx().clone();
        let mut clear = false;
        let viewport = ui.available_rect_before_wrap();
        let width = ui.available_width().max(40.0);
        let view_height =
            (ui.available_height() - ui.spacing().scroll.allocated_width()).max(LINE_HEIGHT);
        // 旧行按需从文件读回，视口外不会进入内存；不保存行高列表。
        let bottom = Self::bottom_offset(ui, lines, width, view_height, *ansi);
        let total = bottom + view_height;
        // 刚勾选或有新数据到达时贴底；其余时候不指定偏移，用户可以自由滚动查看历史。
        // 拖选中时保持位置，待松开后再贴底
        let end = lines.len();
        if end != self.seen_end {
            self.pin_to_bottom = true;
        }
        if *auto_scroll && !self.auto_scroll_last {
            self.pin_to_bottom = true;
        }
        self.seen_end = end;
        self.auto_scroll_last = *auto_scroll;
        let follow = *auto_scroll && !self.dragging;
        let salt = egui::Id::new("receive-scroll");
        let id = ui.make_persistent_id(salt);
        if self.reset_scroll {
            egui::scroll_area::State::default().store(&context, id);
            self.reset_scroll = false;
        }
        let mut area = egui::ScrollArea::vertical()
            .id_salt(salt)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .scroll_offset(self.scroll_offset)
            .auto_shrink([false, false]);
        if follow && self.pin_to_bottom {
            area = area.vertical_scroll_offset(bottom);
            self.pin_to_bottom = false;
        }
        let output = area.show_viewport(ui, |ui, visible| {
            let origin = ui.max_rect().min;
            let pointer = context.input(|input| input.pointer.interact_pos());
            let logical = visible.top().clamp(0.0, bottom);
            let fraction = (logical / LINE_HEIGHT).fract();
            let count = lines.len();
            let mut index = (logical / LINE_HEIGHT).floor() as u64;
            // 视口顶部落在第一条记录的部分高度内，之后的记录紧接其后向下堆叠
            let mut top = f32::NAN;
            while index < count && (top.is_nan() || top < visible.bottom()) {
                let Some(line) = lines.line(index) else {
                    break;
                };
                let layout = Self::line_layout(ui, &line, *ansi, width);
                let height = layout.height();
                if top.is_nan() {
                    top = logical - fraction * height;
                }
                let rect = egui::Rect::from_min_size(
                    origin + egui::vec2(0.0, top),
                    egui::vec2(width, height),
                );
                let line_number = index;
                let response =
                    ui.interact(rect, ui.id().with(line_number), Sense::click_and_drag());
                let position_at = |pointer: egui::Pos2| Position {
                    line: line_number,
                    character: layout.character_at(pointer - rect.min),
                };
                if response.drag_started() || response.clicked() {
                    let origin = context.input(|input| input.pointer.press_origin()).or(pointer);
                    if let Some(pointer) = origin {
                        let position = position_at(pointer);
                        if !context.input(|input| input.modifiers.shift) || self.anchor.is_none() {
                            self.anchor = Some(position);
                        }
                        self.cursor = Some(position);
                        self.dragging = response.drag_started();
                        self.focused = true;
                    }
                }
                if self.dragging && context.input(|input| input.pointer.primary_down()) {
                    if let Some(pointer) = pointer {
                        if pointer.y >= rect.top() && pointer.y < rect.bottom() {
                            self.cursor = Some(position_at(pointer));
                        }
                    }
                }
                if let Some((start, end)) = self.range() {
                    if line_number >= start.line && line_number <= end.line {
                        let begin = if line_number == start.line {
                            start.character
                        } else {
                            0
                        };
                        let finish = if line_number == end.line {
                            end.character
                        } else {
                            usize::MAX
                        };
                        layout.paint_selection(ui.painter(), rect.min, begin, finish);
                    }
                }
                layout.paint(ui.painter(), rect.min);
                response.context_menu(|ui| {
                    if ui.button("复制选区").clicked() {
                        self.copy(&context, lines, false);
                        ui.close_menu();
                    }
                    if ui.button("全选").clicked() {
                        self.select_all(lines);
                        ui.close_menu();
                    }
                    if ui.button("复制全部").clicked() {
                        self.copy(&context, lines, true);
                        ui.close_menu();
                    }
                    ui.checkbox(ansi, "ANSI 颜色显示");
                    if ui.button("清空并重置计数").clicked() {
                        clear = true;
                        ui.close_menu();
                    }
                });
                top += height;
                index += 1;
            }
            ui.set_min_size(egui::vec2(width, total));
            if self.dragging {
                if let Some(pointer) = pointer {
                    if pointer.y < viewport.top() {
                        ui.scroll_with_delta(egui::vec2(0.0, LINE_HEIGHT));
                    }
                    if pointer.y > viewport.bottom() {
                        ui.scroll_with_delta(egui::vec2(0.0, -LINE_HEIGHT));
                    }
                }
            }
        });
        self.scroll_offset = output.state.offset;
        // 移除自动取消勾选逻辑：用户手动滚动后保持勾选状态
        // 允许临时查看历史，用户需显式点击勾选框来停止自动滚动
        if !context.input(|input| input.pointer.primary_down()) {
            self.dragging = false;
        }
        if context.input(|input| {
            input.pointer.any_pressed()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|position| !viewport.contains(position))
        }) {
            self.focused = false;
        }
        if self.focused {
            if context.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::A))
            {
                self.select_all(lines);
            }
            let copy = context.input(|input| {
                input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Copy))
            });
            if copy {
                self.copy(&context, lines, false);
            }
        }
        clear
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: usize) -> ReceiveBuffer {
        let mut lines = ReceiveBuffer::default();
        for index in 0..count {
            lines.push(Line::data(&format!("row {index}"))).unwrap();
        }
        lines
    }

    fn frame(ctx: &egui::Context, view: &mut ReceiveView, lines: &mut ReceiveBuffer, follow: bool) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 300.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                view.ui(ui, lines, &mut false, &mut follow.clone());
            });
        });
    }

    #[test]
    fn paused_view_keeps_position_while_history_grows_and_clear_resets_scroll() {
        let ctx = egui::Context::default();
        let mut view = ReceiveView::default();
        let mut lines = rows(1000);
        for _ in 0..3 {
            frame(&ctx, &mut view, &mut lines, true);
        }
        let bottom = view.scroll_offset.y;
        assert!(bottom > 17000.0);
        frame(&ctx, &mut view, &mut lines, false);
        for index in 1000..10000 {
            lines.push(Line::data(&format!("row {index}"))).unwrap();
        }
        frame(&ctx, &mut view, &mut lines, false);
        assert_eq!(view.scroll_offset.y, bottom);
        // Dragging to 80% of the full scroll range corresponds to about row 8000.
        view.scroll_offset.y = (lines.len() as f32 * LINE_HEIGHT - 284.0) * 0.8;
        frame(&ctx, &mut view, &mut lines, false);
        let row = (view.scroll_offset.y / LINE_HEIGHT) as u64;
        assert!((7980..=8000).contains(&row));
        assert_eq!(lines.line(row).unwrap().plain(), format!("row {row}"));
        frame(&ctx, &mut view, &mut lines, true);
        assert!(view.scroll_offset.y > 179000.0);
        lines.clear();
        view.clear();
        lines.push(Line::data("after clear")).unwrap();
        frame(&ctx, &mut view, &mut lines, false);
        assert_eq!(view.scroll_offset.y, 0.0);
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn drag_selection_starts_at_press_position() {
        let ctx = egui::Context::default();
        let mut view = ReceiveView::default();
        let mut lines = ReceiveBuffer::default();
        lines.push(Line::data("abcdefghij")).unwrap();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 300.0));
        let mut press_x = 0.0;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        let layout = ReceiveView::line_layout(ui, &lines.line(0).unwrap(), false, 600.0);
                        press_x = layout.body.rows[0].x_offset(3) + 2.0;
                    });
            },
        );
        let press = egui::pos2(press_x, 9.0);
        let pointer = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut frame = |input: egui::RawInput| {
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        view.ui(ui, &mut lines, &mut false, &mut false);
                    });
            });
        };
        frame(pointer(vec![egui::Event::PointerMoved(press)]));
        frame(pointer(vec![egui::Event::PointerMoved(press), button(press, true)]));
        let dragged = press + egui::vec2(30.0, 0.0);
        frame(pointer(vec![egui::Event::PointerMoved(dragged)]));
        frame(pointer(vec![egui::Event::PointerMoved(dragged + egui::vec2(10.0, 0.0))]));
        frame(pointer(vec![button(dragged, false)]));
        assert_eq!(view.anchor.map(|position| position.character), Some(3));
    }

    #[test]
    fn pinned_bottom_lands_inside_wrapped_record() {
        let ctx = egui::Context::default();
        let mut view = ReceiveView::default();
        let mut lines = ReceiveBuffer::default();
        for index in 0..200 {
            lines.push(Line::data(&format!("row {index}"))).unwrap();
        }
        lines.push(Line::data(&"长行内容".repeat(600))).unwrap();
        lines.push(Line::data("tail")).unwrap();
        for _ in 0..3 {
            frame(&ctx, &mut view, &mut lines, true);
        }
        let offset = view.scroll_offset.y;
        assert!(offset >= 200.0 * LINE_HEIGHT && offset < 201.0 * LINE_HEIGHT, "offset {offset}");
    }

    #[test]
    fn unicode_selection_and_select_all() {
        let mut view = ReceiveView::default();
        let mut lines = ReceiveBuffer::default();
        for text in ["abc", "中文def", "last"] {
            lines.push(Line::data(text)).unwrap();
        }
        view.anchor = Some(Position {
            line: 0,
            character: 1,
        });
        view.cursor = Some(Position {
            line: 1,
            character: 2,
        });
        assert_eq!(view.selected(&mut lines), "bc\n中文");
        view.select_all(&mut lines);
        assert_eq!(view.selected(&mut lines), "abc\n中文def\nlast");
    }
}
