use super::*;
use crate::ui::{Mark, PlotWindow, Reading, RuleRow, model};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tiny_skia::{Paint, PathBuilder, PixmapMut, Stroke, StrokeDash, Transform};

fn density(minutes: &[u32]) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(1440, 30);
    let max = minutes.iter().copied().max().unwrap_or(1).max(1) as f32;
    let pixels = buffer.make_mut_slice();
    for (minute, &count) in minutes.iter().enumerate() {
        let height = ((count as f32 / max).sqrt() * 28.).ceil() as usize;
        for row in 30 - height..30 {
            pixels[row * 1440 + minute] = Rgba8Pixel::new(105, 169, 207, 255);
        }
    }
    Image::from_rgba8_premultiplied(buffer)
}

fn ticks(min: f64, max: f64, extent: u32, time: bool) -> Vec<Mark> {
    let span = max - min;
    if !span.is_finite() || span <= 0. {
        return Vec::new();
    }
    let step = span / (extent / if time { 105 } else { 72 }).max(1) as f64;
    let base = 10f64.powf(step.log10().floor());
    let step = if time {
        [
            0.1, 0.2, 0.5, 1., 2., 5., 10., 15., 30., 60., 120., 300., 600., 900., 1800., 3600.,
            7200., 10800., 21600., 43200., DAY,
        ]
        .into_iter()
        .find(|&value| value >= step)
        .unwrap_or(DAY)
    } else {
        [1., 2., 5., 10.]
            .into_iter()
            .map(|factor| base * factor)
            .find(|&value| value >= step)
            .unwrap_or(step)
    };
    let first = (min / step).ceil() * step;
    (0..128)
        .map(|index| first + index as f64 * step)
        .take_while(|&value| value <= max)
        .map(|value| {
            let fraction = ((value - min) / span) as f32;
            Mark {
                caption: if time {
                    format_clock(value, step < 1.)
                } else {
                    trim_number(value)
                }
                .into(),
                ratio: if time { fraction } else { 1. - fraction },
            }
        })
        .collect()
}

fn grid(canvas: &mut PixmapMut, marks: &[Mark], vertical: bool) {
    let width = canvas.width() as f32;
    let height = canvas.height() as f32;
    let mut paint = Paint::default();
    paint.anti_alias = false;
    for minor in [true, false] {
        let mut path = PathBuilder::new();
        let mut line = |ratio: f32| {
            if vertical {
                let left = (width * ratio).floor() + 0.5;
                path.move_to(left, 0.);
                path.line_to(left, height);
            } else {
                let top = (height * ratio).floor() + 0.5;
                path.move_to(0., top);
                path.line_to(width, top);
            }
        };
        if minor {
            paint.set_color_rgba8(226, 226, 226, 255);
            let step = if marks.len() > 1 {
                (marks[1].ratio - marks[0].ratio).abs() / 10.
            } else {
                0.1
            };
            let origin = marks.first().map_or(0., |mark| mark.ratio) % step;
            if step > 0. {
                for index in 0..1024 {
                    let ratio = origin + step * index as f32;
                    if ratio > 1. {
                        break;
                    }
                    line(ratio);
                }
            }
        } else {
            paint.set_color_rgba8(145, 145, 145, 255);
            for mark in marks {
                line(mark.ratio);
            }
        }
        if let Some(path) = path.finish() {
            canvas.stroke_path(
                &path,
                &paint,
                &Stroke::default(),
                Transform::identity(),
                None,
            );
        }
    }
}

impl NativePlot {
    fn paint(&mut self, ui: &PlotWindow, width: u32, height: u32, low: f64, high: f64) {
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
        let Some(mut canvas) = PixmapMut::from_bytes(buffer.make_mut_bytes(), width, height) else {
            return;
        };
        canvas.fill(tiny_skia::Color::WHITE);
        let (start, end) = self.range;
        let times = ticks(start, end, width, true);
        let levels = ticks(low, high, height, false);
        grid(&mut canvas, &times, true);
        grid(&mut canvas, &levels, false);
        ui.set_times(model(times));
        ui.set_levels(model(levels));
        let styles: Vec<_> = self
            .active()
            .series
            .keys()
            .map(|name| (self.scale(name), self.color(name)))
            .collect();
        for ((_, segments), (scale, ink)) in self.visible_lines().lines.iter().zip(styles) {
            let mut paint = Paint::default();
            paint.set_color_rgba8(ink.red(), ink.green(), ink.blue(), 255);
            let mut stroke = Stroke {
                width: 1.45,
                ..Default::default()
            };
            for (points, dashed) in segments {
                let mut path = PathBuilder::new();
                for (index, &[time, value]) in points.iter().enumerate() {
                    let left = ((time - start) / (end - start) * width as f64)
                        .clamp(-65536., 65536.) as f32;
                    let top = ((high - value * scale) / (high - low) * height as f64)
                        .clamp(-65536., 65536.) as f32;
                    if points.len() == 1 {
                        path.push_circle(left, top, 1.5);
                    } else if index == 0 {
                        path.move_to(left, top);
                    } else {
                        path.line_to(left, top);
                    }
                }
                if let Some(path) = path.finish() {
                    stroke.dash = if *dashed {
                        StrokeDash::new(vec![4., 4.], 0.)
                    } else {
                        None
                    };
                    canvas.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
        }
        ui.set_graph(Image::from_rgba8_premultiplied(buffer));
    }

    pub fn show(&mut self, ui: &PlotWindow) {
        self.open = true;
        if !self.initialized {
            self.initialized = true;
            self.follow = true;
            self.range = (0.0, DEFAULT_SPAN);
        }
        ui.set_collapsed(self.table_hidden);
        self.rules_view_active = false;
        self.render(ui, true);
    }

    pub fn close(&mut self, ui: &PlotWindow) {
        self.open = false;
        self.table_hidden = ui.get_collapsed();
        self.timeline_drag = None;
        self.frame = None;
        self.visible = None;
        self.cursor = None;
    }

    fn sync_rules(&self, ui: &PlotWindow) {
        ui.set_rules(model(self.rule_draft.iter().map(|item| RuleRow {
            enabled: item.enabled,
            pattern: item.pattern.clone().into(),
        })));
        ui.set_new_rule(self.new_rule.clone().into());
    }

    pub fn action(&mut self, ui: &PlotWindow, key: &str, wake: &Wake) {
        match key {
            "rules" => self.view = "rules".into(),
            "chart" if self.view == "rules" => {
                self.new_rule = ui.get_new_rule().into();
                match self.save_rule_draft(wake) {
                    Ok(()) => self.view = "both".into(),
                    Err(error) => self.error = error,
                }
            }
            "add" => {
                self.rule_draft.extend(legacy_rules(&ui.get_new_rule()));
                self.new_rule.clear();
                self.sync_rules(ui);
            }
            "log" => self.import(None, wake.clone()),
            "csv" => self.import_csv(wake.clone()),
            "export" => self.export_csv(),
            "live" => self.back_to_live(),
            "pause" => self.paused = !self.paused,
            "clear" => {
                self.live.clear(self.live.date);
                self.parser.buffer.clear();
            }
            "follow" => self.follow = !self.follow,
            "10m" | "1h" => {
                let span = if key == "10m" { DEFAULT_SPAN } else { 3600.0 };
                let latest = self.latest_or_now();
                self.set_range(latest - span, latest.max(span));
                self.follow = self.history.is_none();
                self.notice.clear();
            }
            "day" => {
                self.follow = false;
                self.range = (0.0, DAY);
                self.notice.clear();
            }
            _ => return,
        }
        self.render(ui, true);
    }

    pub fn edit(&mut self, ui: &PlotWindow, key: &str, index: usize, value: &str) {
        match key {
            "toggle" | "pattern" | "remove" => {
                let Some(rule) = self.rule_draft.get_mut(index) else {
                    return;
                };
                match key {
                    "pattern" => {
                        rule.pattern = value.into();
                        return;
                    }
                    "toggle" => rule.enabled = !rule.enabled,
                    _ => {
                        self.rule_draft.remove(index);
                    }
                }
                self.new_rule = ui.get_new_rule().into();
                self.sync_rules(ui);
            }
            "scale" => {
                if let Some(name) = self.series_names().get(index)
                    && let Ok(scale) = value.trim().parse::<f64>()
                    && scale.is_finite()
                {
                    if scale == 1.0 {
                        self.scales.remove(name);
                    } else {
                        self.scales
                            .insert(name.clone(), scale.clamp(0.000001, 1_000_000.));
                    }
                }
            }
            "start" | "end" => {
                let (mut start, mut end) = self.range;
                if let Some(time) = parse_clock(value) {
                    if key == "start" {
                        start = time;
                    } else {
                        end = time;
                    }
                    if start < end {
                        self.follow = false;
                        self.set_range(start, end);
                        self.notice.clear();
                        self.render(ui, true);
                        return;
                    }
                }
                self.notice = "时间格式为 HH:MM[:SS]，结束时间需晚于开始时间".into();
            }
            _ => return,
        }
        self.render(ui, true);
    }

    pub fn pointer(&mut self, ui: &PlotWindow, key: &str, ratio: f64, delta: f64) {
        if key == "hover" {
            self.cursor = Some(ratio);
            self.update_hover(ui);
        } else {
            self.navigate(key, ratio, delta);
        }
    }

    fn navigate(&mut self, key: &str, ratio: f64, delta: f64) {
        let (start, end) = self.range;
        let span = end - start;
        let time = ratio.clamp(0., 1.) * DAY;
        match key {
            "pan" | "wheel" => {
                let shift = span * if key == "pan" { ratio } else { -delta / 1000. };
                self.set_range(start + shift, end + shift);
            }
            "zoom" => {
                let zoomed = (span * (-delta / 400.).exp()).clamp(MIN_SPAN, DAY);
                let left = start + (span - zoomed) * ratio;
                self.set_range(left, left + zoomed);
            }
            "begin" => {
                let tolerance = delta * DAY;
                self.timeline_drag = Some(
                    if (time - start).abs().min((time - end).abs()) <= tolerance {
                        if time < (start + end) / 2.0 {
                            TimelineDrag::Start
                        } else {
                            TimelineDrag::End
                        }
                    } else if (start..end).contains(&time) {
                        TimelineDrag::Move(time - start)
                    } else {
                        TimelineDrag::Create(time)
                    },
                );
            }
            "drag" | "finish" => {
                match self.timeline_drag {
                    Some(TimelineDrag::Start) => self.set_range(time.min(end - MIN_SPAN), end),
                    Some(TimelineDrag::End) => self.set_range(start, time.max(start + MIN_SPAN)),
                    Some(TimelineDrag::Move(offset)) => {
                        self.set_range(time - offset, time - offset + span)
                    }
                    Some(TimelineDrag::Create(anchor)) => {
                        if key == "finish" && time == anchor {
                            self.set_range(time - span / 2., time + span / 2.);
                        } else {
                            self.set_range(time.min(anchor), time.max(anchor));
                        }
                    }
                    None => return,
                }
                if key == "finish" {
                    self.timeline_drag = None;
                }
            }
            _ => return,
        }
        self.follow = false;
    }

    fn update_hover(&self, ui: &PlotWindow) {
        let Some(ratio) = self.cursor else { return };
        let time = self.range.0 + ratio * (self.range.1 - self.range.0);
        let mut label = format_clock(time, true);
        for (name, points) in &self.active().series {
            let value = reading_at(points, time).map_or_else(
                || "—".into(),
                |point| {
                    with_unit(
                        &display_value(point[1], self.field(name).is_some_and(|field| field.hex)),
                        self.unit(name),
                    )
                },
            );
            label.push_str(&format!("\n{name}   {value}"));
        }
        ui.set_hover_label(label.into());
    }

    pub fn render(&mut self, ui: &PlotWindow, force: bool) {
        let importing = self.importing.is_some();
        self.poll_import();
        if self.view == "rules" {
            if !self.rules_view_active {
                self.rules_view_active = true;
                self.rule_draft = self.saved_rules.clone();
                self.new_rule.clear();
                self.sync_rules(ui);
                ui.set_editing(true);
            }
            ui.set_error(self.error.clone().into());
            return;
        }
        self.rules_view_active = false;
        ui.set_editing(false);
        if force || self.active().last_time.is_some() {
            self.apply_follow();
        }
        let width = (ui.get_graph_width() as u32).clamp(1, 8192);
        let height = (ui.get_graph_height() as u32).clamp(1, 4320);
        let frame = (self.cache_key(), width, height);
        if !force && self.frame == Some(frame) && importing == self.importing.is_some() {
            return;
        }
        self.frame = Some(frame);
        self.plot_width = width as f32;
        ui.set_history(self.history.is_some());
        ui.set_source(self.history.as_ref().map_or_else(Default::default, |item| {
            format!("历史：{}", item.name).into()
        }));
        ui.set_paused(self.paused);
        ui.set_importing(self.importing.is_some());
        ui.set_follow(self.follow);
        ui.set_start(format_clock(self.range.0, false).into());
        ui.set_end(format_clock(self.range.1, false).into());
        ui.set_lower((self.range.0 / DAY) as f32);
        ui.set_upper((self.range.1 / DAY) as f32);
        ui.set_notice(self.notice.clone().into());
        let data = self.active();
        let names = self.series_names();
        let count: usize = data.series.values().map(Vec::len).sum();
        let date = data
            .date
            .map(|date| format!(" · {date}"))
            .unwrap_or_default();
        ui.set_status(format!("{} 个字段 · {count} 个数据点{date}", names.len()).into());
        ui.set_hint(if count == 0 { self.empty_hint() } else { "" }.into());
        ui.set_density(density(&data.minutes));
        let summary = self.summary().clone();
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        let mut rows = Vec::new();
        for name in &names {
            let scale = self.scale(name);
            let unit = self.unit(name);
            let hex = self.field(name).is_some_and(|field| field.hex);
            let legend = if unit.is_empty() {
                name.clone()
            } else {
                format!("{name} ({unit})")
            };
            let legend = if scale == 1.0 {
                legend
            } else {
                format!("{legend} ×{}", trim_number(scale))
            };
            let (latest, min, max) = if let Some(&(last, min, max, _)) = summary.get(name) {
                low = low.min(min * scale);
                high = high.max(max * scale);
                (
                    with_unit(&display_value(last, hex), unit),
                    display_value(min, hex),
                    display_value(max, hex),
                )
            } else {
                ("—".into(), "—".into(), "—".into())
            };
            rows.push(Reading {
                name: name.clone().into(),
                legend: legend.into(),
                ink: self.color(name),
                scale: trim_number(scale).into(),
                latest: latest.into(),
                low: min.into(),
                high: max.into(),
            });
        }
        ui.set_readings(model(rows));
        if !low.is_finite() || !high.is_finite() {
            low = 0.;
            high = 1.;
        }
        let pad = if high > low {
            (high - low) * 0.05
        } else {
            low.abs().max(1.) * 0.1
        };
        self.paint(ui, width, height, low - pad, high + pad);
        self.update_hover(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_anchors_at_cursor_and_pan_stays_inside_one_day() {
        let mut chart = NativePlot {
            range: (10., 610.),
            follow: true,
            ..Default::default()
        };
        chart.navigate("zoom", 0.25, 150.);
        assert!(!chart.follow);
        assert!((chart.range.0 + (chart.range.1 - chart.range.0) * 0.25 - 160.).abs() < 1e-7);
        chart.navigate("pan", -10., 0.);
        assert_eq!(chart.range.0, 0.);
        chart.navigate("pan", 1000., 0.);
        assert_eq!(chart.range.1, DAY);
    }

    #[test]
    fn timeline_supports_reverse_selection_and_drag() {
        let mut chart = NativePlot {
            range: (0., 600.),
            ..Default::default()
        };
        chart.navigate("begin", 0.75, 0.01);
        chart.navigate("finish", 0.25, 0.);
        assert_eq!(chart.range, (DAY / 4., DAY * 0.75));
        chart.navigate("begin", 0.5, 0.01);
        chart.navigate("finish", 0.75, 0.);
        assert_eq!(chart.range, (DAY / 2., DAY));
    }
}
