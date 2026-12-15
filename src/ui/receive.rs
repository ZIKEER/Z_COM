use super::receive_buffer::{MEMORY_LIMIT, ReceiveBuffer};
use super::{
    MainWindow, Run,
    terminal::{Parts, layout_parts},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    line: u64,
    character: usize,
}

const HEIGHT: f32 = 18.;

struct VisibleRow {
    rows: usize,
    top: f32,
    start: Position,
    end: usize,
    indent: usize,
}

#[derive(Default)]
pub(crate) struct ReceiveView {
    seen_end: u64,
    following: bool,
    anchor: Option<Position>,
    cursor: Option<Position>,
    dragging: bool,
    offset: f64,
    limit: f64,
    geometry: (usize, f32),
    cell: f32,
    visible: Vec<VisibleRow>,
    clipboard: Option<arboard::Clipboard>,
}

impl ReceiveView {
    fn position(&self, left: f32, top: f32) -> Option<Position> {
        let row = self
            .visible
            .iter()
            .find(|row| row.top + HEIGHT > top)
            .or_else(|| self.visible.last())?;
        let column = (left.max(0.) / self.cell.max(1.)).round() as usize;
        Some(Position {
            line: row.start.line,
            character: (row.start.character + column.saturating_sub(row.indent)).min(row.end),
        })
    }

    pub fn pointer(&mut self, command: &str, left: f32, top: f32) {
        match command {
            "scroll" => self.offset = self.limit * left.clamp(0., 1.) as f64,
            "wheel" => {
                let rows = self
                    .visible
                    .iter()
                    .find(|row| row.start.line == self.offset.floor() as u64)
                    .map_or(1, |row| row.rows);
                self.offset =
                    (self.offset - f64::from(left / HEIGHT) / rows as f64).clamp(0., self.limit);
            }
            "down" | "extend" => {
                self.dragging = true;
                self.cursor = self.position(left, top);
                if command == "down" || self.anchor.is_none() {
                    self.anchor = self.cursor;
                }
            }
            "move" if self.dragging => self.cursor = self.position(left, top),
            "up" => self.dragging = false,
            _ => {}
        }
    }

    fn bottom(lines: &mut ReceiveBuffer, columns: usize, height: f32, ansi: bool) -> f64 {
        let mut space = height;
        for index in (0..lines.len()).rev() {
            let Some(record) = lines.line(index) else {
                break;
            };
            let parts = layout_parts(&record, ansi);
            let rows = wrap(&parts, columns).2;
            let size = HEIGHT * rows as f32;
            if size >= space {
                return index as f64 + f64::from(1. - space / size);
            }
            space -= size;
        }
        0.
    }

    pub fn render(
        &mut self,
        ui: &MainWindow,
        lines: &mut ReceiveBuffer,
        follow: bool,
        ansi: bool,
        force: bool,
    ) {
        let new_data = self.seen_end != lines.len();
        let pin = follow && !self.dragging && (new_data || !self.following);
        self.following = follow;
        if !force && !new_data && !pin {
            return;
        }
        let height = ui.get_rows().max(HEIGHT);
        self.cell = ui.get_cell().max(6.);
        let columns = ((ui.get_cols() / self.cell).floor() as usize).max(5);
        let resized = self.geometry != (columns, height);
        let at_bottom = self.offset >= self.limit;
        if new_data || resized {
            self.limit = Self::bottom(lines, columns, height, ansi);
            self.geometry = (columns, height);
        }
        if pin || (resized && follow && at_bottom) {
            self.offset = self.limit;
        } else {
            self.offset = self.offset.min(self.limit);
        }
        self.seen_end = lines.len();
        ui.set_scroll_size((1. - self.limit / lines.len().max(1) as f64) as f32);
        ui.set_scroll_pos(if self.limit > 0. {
            (self.offset / self.limit) as f32
        } else {
            0.
        });
        if !force && !pin && !resized && !at_bottom && !self.visible.is_empty() {
            return;
        }
        self.visible.clear();
        let mut output = Vec::new();
        let mut top = 0.;
        let first = self.offset.floor() as u64;
        let selection = self.range();
        for index in first..lines.len() {
            if top >= height {
                break;
            }
            let Some(record) = lines.line(index) else {
                break;
            };
            let parts = layout_parts(&record, ansi);
            let (prefix, body, rows) = wrap(&parts, columns);
            if index == first {
                top = -(self.offset.fract() as f32 * rows as f32 * HEIGHT);
            }
            let mut character = 0usize;
            let mut column = 0usize;
            let mut row = VisibleRow {
                top,
                start: Position {
                    line: index,
                    character,
                },
                end: 0,
                indent: 0,
                rows,
            };
            let hidden_rows = (-top / HEIGHT).floor().max(0.) as usize;
            let mut skip = if hidden_rows > 0 {
                prefix + hidden_rows * body
            } else {
                0
            };
            if skip > 0 {
                top += hidden_rows as f32 * HEIGHT;
                column = prefix;
                character = skip;
                row = VisibleRow {
                    top,
                    start: Position {
                        line: index,
                        character,
                    },
                    end: 0,
                    indent: prefix,
                    rows,
                };
            }
            for job in [&parts.prefix, &parts.body] {
                let mut offset = 0;
                for section in &job.sections {
                    if top >= height {
                        break;
                    }
                    let mut source = &job.text[offset..section.end];
                    offset = section.end;
                    if skip > 0 {
                        let advance = skip.min(source.chars().count());
                        source = tail(source, advance);
                        skip -= advance;
                    }
                    while !source.is_empty() && top < height {
                        if column >= prefix + body {
                            row.end = character;
                            if top + HEIGHT > 0. {
                                self.visible.push(row);
                            }
                            top += HEIGHT;
                            row = VisibleRow {
                                top,
                                start: Position {
                                    line: index,
                                    character,
                                },
                                end: 0,
                                indent: prefix,
                                rows,
                            };
                            column = prefix;
                        }
                        let pos = Position {
                            line: index,
                            character,
                        };
                        let selected =
                            selection.is_some_and(|(begin, end)| pos >= begin && pos < end);
                        let mut take = prefix + body - column;
                        if let Some((begin, end)) = selection {
                            for edge in [begin, end] {
                                if edge.line == index && edge.character > character {
                                    take = take.min(edge.character - character);
                                }
                            }
                        }
                        let last = source.len() - tail(source, take).len();
                        let text = &source[..last];
                        let size = text.chars().count();
                        let style = &section.format;
                        if top + HEIGHT > 0. && top < height {
                            output.push(Run {
                                left: column as f32 * self.cell,
                                top,
                                span: size as f32 * self.cell,
                                content: text.into(),
                                fg: style.color,
                                bg: if selected {
                                    slint::Color::from_rgb_u8(190, 220, 255)
                                } else {
                                    style.background
                                },
                                bold: style.bold,
                                underline: style.underline,
                            });
                        }
                        character += size;
                        column += size;
                        source = &source[last..];
                    }
                }
            }
            row.end = character;
            if top + HEIGHT > 0. && top < height {
                self.visible.push(row);
            }
            top += HEIGHT;
        }
        ui.set_runs(super::model(output));
    }
    pub fn clear(&mut self) {
        *self = Self {
            clipboard: self.clipboard.take(),
            ..Default::default()
        };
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

    pub fn copy(&mut self, lines: &mut ReceiveBuffer, all: bool) -> Result<(), String> {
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
            let text = self.text_range(lines, start, end)?;
            if self.clipboard.is_none() {
                self.clipboard = Some(arboard::Clipboard::new().map_err(|err| err.to_string())?);
            }
            if let Some(clipboard) = self.clipboard.as_mut() {
                clipboard.set_text(text).map_err(|err| err.to_string())?;
            }
        }
        Ok(())
    }
    fn range(&self) -> Option<(Position, Position)> {
        let anchor = self.anchor?;
        let cursor = self.cursor?;
        Some((anchor.min(cursor), anchor.max(cursor)))
    }
}

fn tail(text: &str, skip: usize) -> &str {
    text.char_indices()
        .nth(skip)
        .map_or("", |(byte, _)| &text[byte..])
}

fn wrap(parts: &Parts, columns: usize) -> (usize, usize, usize) {
    let prefix = parts
        .prefix
        .text
        .chars()
        .count()
        .min(columns.saturating_sub(5));
    let body = columns - prefix;
    let rows = (parts.body.text.chars().count() + parts.prefix.text.chars().count() - prefix)
        .div_ceil(body)
        .max(1);
    (prefix, body, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::terminal::Line;
    #[test]
    fn scrolling_within_a_large_record_advances_one_visual_row() {
        let mut view = ReceiveView {
            offset: 0.5,
            limit: 0.99,
            visible: vec![VisibleRow {
                top: 0.,
                start: Position {
                    line: 0,
                    character: 500,
                },
                end: 510,
                indent: 0,
                rows: 100,
            }],
            ..Default::default()
        };
        view.pointer("wheel", -HEIGHT, 0.);
        assert!((view.offset - 0.51).abs() < 1e-6);
        assert_eq!(tail("中文abc", 2), "abc");
        assert_eq!(tail("中文abc", 99), "");
    }
    #[test]
    fn pinned_bottom_lands_inside_wrapped_record() {
        let mut lines = ReceiveBuffer::default();
        lines.push(Line::data(&"x".repeat(300))).unwrap();
        assert!((ReceiveView::bottom(&mut lines, 30, 90., true) - 0.5).abs() < 0.001);
    }

    #[test]
    fn paused_view_keeps_position_while_history_grows_and_clear_resets_scroll() {
        let mut view = ReceiveView {
            offset: 5.,
            limit: 12.,
            ..Default::default()
        };
        view.pointer("wheel", -18., 0.);
        assert_eq!(view.offset, 6.);
        view.clear();
        assert_eq!(view.offset, 0.);
    }

    #[test]
    fn drag_selection_starts_at_press_position() {
        let mut view = ReceiveView {
            cell: 8.,
            visible: vec![VisibleRow {
                top: 0.,
                start: Position {
                    line: 1,
                    character: 5,
                },
                end: 24,
                indent: 2,
                rows: 1,
            }],
            ..Default::default()
        };
        view.pointer("down", 32., 0.);
        view.pointer("move", 64., 0.);
        let (start, end) = view.range().unwrap();
        assert_eq!((start.character, end.character), (7, 11));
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
