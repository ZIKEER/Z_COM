//! 数据图表：按规则从报文中提取数值，以一天内的时间为横轴绘制曲线并汇总表格。
//!
//! 实时数据与导入的日志各自保存一份数据集；横轴范围 0–24 时，跨天时实时数据清空重画。

use chrono::{NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use eframe::egui::{self, Color32};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

const DAY: f64 = 86_400.0;
/// 单条曲线最多保留的点数；约 32 MB，超出时丢弃最早的 10%
const MAX_POINTS: usize = 2_000_000;
const MIN_SPAN: f64 = 1.0;
const DEFAULT_SPAN: f64 = 600.0;

/// 规则中的一个字段：`{名称}`、`{名称:类型}`、`{名称:单位}` 或 `{名称:类型:单位}`
#[derive(Clone, Debug, PartialEq)]
struct Field {
    name: String,
    hex: bool,
    unit: String,
}

/// 图表窗口的显示方式，持久化在配置中
pub(crate) const VIEWS: &[(&str, &str)] = &[
    ("both", "曲线+表格"),
    ("rules", "规则配置"),
];

/// 编译后的规则与半包缓冲；实时接收与日志导入各用一份
#[derive(Clone, Default)]
struct Parser {
    rules: Vec<(Regex, Vec<Field>)>,
    /// 按规则中首次出现的顺序排列的字段，曲线配色与表格行序都以此为准
    fields: Vec<Field>,
    buffer: String,
}

impl Parser {
    fn compile(template: &str) -> Result<Self, String> {
        let placeholder = Regex::new(r"\{([^{}:]+)(?::([^{}:]*))?(?::([^{}]*))?\}").unwrap();
        let mut rules = Vec::new();
        let mut ordered: Vec<Field> = Vec::new();
        for template in template
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let has_ignored_field = placeholder
                .captures_iter(template)
                .any(|capture| capture[1].trim() == "_");
            let mut pattern = String::new();
            let mut cursor = 0;
            let mut fields = Vec::new();
            for capture in placeholder.captures_iter(template) {
                let entire = capture.get(0).unwrap();
                pattern.push_str(&literal(&template[cursor..entire.start()], has_ignored_field));
                let name = capture[1].trim();
                if name.is_empty() {
                    return Err("字段名不能为空".into());
                }
                let second = capture.get(2).map_or("", |value| value.as_str().trim());
                let third = capture.get(3).map(|value| value.as_str().trim());
                // 第二段是类型时第三段为单位；否则第二段本身就是单位（`{温度:℃}`）
                let (kind, unit) = match (second, third) {
                    ("" | "number" | "int" | "hex" | "hex0x", unit) => (
                        if second.is_empty() { "number" } else { second },
                        unit.unwrap_or(""),
                    ),
                    (unit, None) => ("number", unit),
                    (other, Some(_)) => {
                        return Err(format!(
                            "字段 {name} 的类型 {other} 无效，可用 number、int、hex、hex0x"
                        ));
                    }
                };
                let value_pattern = match kind {
                    "hex0x" => "0[xX][0-9a-fA-F]+",
                    "hex" => "0[xX][0-9a-fA-F]+|[0-9a-fA-F]+",
                    "int" => "-?\\d+",
                    _ => "-?\\d+(?:\\.\\d+)?(?:[eE][+-]?\\d+)?",
                };
                cursor = entire.end();
                if name == "_" {
                    pattern.push_str("(?:");
                    pattern.push_str(value_pattern);
                    pattern.push(')');
                    continue;
                }
                let field = Field {
                    name: name.to_owned(),
                    hex: kind.starts_with("hex"),
                    unit: unit.to_owned(),
                };
                match ordered.iter_mut().find(|known| known.name == field.name) {
                    // 同名字段在多条规则中出现时，以首次声明的单位为准，后续规则可省略单位
                    Some(known) if known.unit.is_empty() => known.unit = field.unit.clone(),
                    Some(_) => {}
                    None => ordered.push(field.clone()),
                }
                fields.push(field);
                pattern.push('(');
                pattern.push_str(value_pattern);
                pattern.push(')');
            }
            pattern.push_str(&literal(&template[cursor..], has_ignored_field));
            if fields.is_empty() {
                return Err("模板中至少需要一个用于输出的 {字段名} 占位符".into());
            }
            rules.push((
                Regex::new(&pattern).map_err(|error| error.to_string())?,
                fields,
            ));
        }
        Ok(Self {
            rules,
            fields: ordered,
            buffer: String::new(),
        })
    }

    /// 追加报文并解析完整记录；半包留在缓冲中等待后续数据。返回解析出的记录数
    fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(&Field, f64)) -> usize {
        if self.rules.is_empty() {
            return 0;
        }
        self.buffer.push_str(&String::from_utf8_lossy(bytes));
        let mut consumed = 0;
        let mut records = 0;
        for (matcher, fields) in &self.rules {
            for captures in matcher.captures_iter(&self.buffer) {
                if captures.get(0).unwrap().end() == self.buffer.len()
                    && !self.buffer.ends_with(['\r', '\n'])
                {
                    continue;
                }
                records += 1;
                for (index, field) in fields.iter().enumerate() {
                    let raw = &captures[index + 1];
                    let value = if field.hex {
                        i64::from_str_radix(
                            raw.trim_start_matches("0x").trim_start_matches("0X"),
                            16,
                        )
                        .map(|value| value as f64)
                        .ok()
                    } else {
                        raw.parse::<f64>().ok()
                    };
                    if let Some(value) = value.filter(|value| value.is_finite()) {
                        emit(field, value);
                    }
                }
                consumed = consumed.max(captures.get(0).unwrap().end());
            }
        }
        self.buffer.drain(..consumed);
        if self.buffer.len() > 65536 {
            self.buffer.clear();
        }
        records
    }
}

/// 一天的数据：每条曲线按时间递增保存 `[一天内秒数, 数值]`
#[derive(Default)]
struct Dataset {
    date: Option<NaiveDate>,
    series: BTreeMap<String, Vec<[f64; 2]>>,
    /// 每分钟解析出的记录数，用于全天时间轴的数据密度
    minutes: Vec<u32>,
    last_time: Option<f64>,
    /// 数据变化计数，用于判断绘制缓存是否失效
    version: u64,
}

impl Dataset {
    fn clear(&mut self, date: Option<NaiveDate>) {
        *self = Self {
            date,
            version: self.version + 1,
            ..Default::default()
        };
    }

    fn push(&mut self, name: &str, time: f64, value: f64) {
        let series = self.series.entry(name.to_owned()).or_default();
        // 系统时间回拨时保持单调，保证二分查找有效
        let time = series.last().map_or(time, |last| time.max(last[0]));
        series.push([time, value]);
        if series.len() > MAX_POINTS {
            series.drain(..MAX_POINTS / 10);
        }
        self.last_time = Some(self.last_time.map_or(time, |last| last.max(time)));
        self.version += 1;
    }

    fn mark(&mut self, time: f64, records: usize) {
        if records == 0 {
            return;
        }
        if self.minutes.is_empty() {
            self.minutes = vec![0; 1440];
        }
        let minute = ((time / 60.0) as usize).min(1439);
        self.minutes[minute] = self.minutes[minute].saturating_add(records as u32);
    }

    fn ingest(&mut self, parser: &mut Parser, bytes: &[u8], time: f64) {
        let mut values = Vec::new();
        let records = parser.feed(bytes, |field, value| {
            values.push((field.name.clone(), value))
        });
        for (name, value) in values {
            self.push(&name, time, value);
        }
        self.mark(time, records);
    }
}

struct History {
    name: String,
    path: PathBuf,
    data: Dataset,
}

type ImportResult = Result<Option<History>, String>;

#[derive(Clone, Copy)]
enum TimelineDrag {
    Start,
    End,
    Move(f64),
    Create(f64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedRule {
    pub enabled: bool,
    pub pattern: String,
}

pub(crate) fn active_template(rules: &[SavedRule]) -> String {
    rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| rule.pattern.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn legacy_rules(template: &str) -> Vec<SavedRule> {
    template
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|pattern| SavedRule {
            enabled: true,
            pattern: pattern.to_owned(),
        })
        .collect()
}

type CacheKey = (u64, bool, u64, u64);

struct Visible {
    key: (CacheKey, usize),
    lines: Vec<(String, Vec<(Vec<[f64; 2]>, bool)>)>,
}

/// 字段在所选范围内的统计：最新值、最小值、最大值、点数
type Stats = (f64, f64, f64, usize);

fn nearest_at(points: &[[f64; 2]], time: f64) -> Option<[f64; 2]> {
    let index = points.partition_point(|point| point[0] < time);
    [
        index.checked_sub(1).and_then(|i| points.get(i)),
        points.get(index),
    ]
    .into_iter()
    .flatten()
    .min_by(|a, b| (a[0] - time).abs().total_cmp(&(b[0] - time).abs()))
    .copied()
}

/// 查找与 `time` 完全相等的点，用于按时间戳对齐多条曲线导出 CSV
fn exact_at(points: &[[f64; 2]], time: f64) -> Option<[f64; 2]> {
    let index = points.partition_point(|point| point[0] < time);
    points.get(index).copied().filter(|point| point[0] == time)
}

/// 超过常见采样间隔三倍（至少 5 秒）的两点之间表示数据断档。
fn gap_threshold(points: &[[f64; 2]]) -> f64 {
    let mut intervals: Vec<f64> = points.windows(2).map(|pair| pair[1][0] - pair[0][0])
        .filter(|span| *span > 0.0 && span.is_finite()).take(1024).collect();
    // 点数不足以估算采样周期时，以一分钟作为断档阈值。
    if intervals.len() < 2 { return 60.0; }
    intervals.sort_by(f64::total_cmp);
    (intervals[(intervals.len() - 1) / 4] * 3.0).max(5.0)
}

fn reading_at(points: &[[f64; 2]], time: f64) -> Option<[f64; 2]> {
    let nearest = nearest_at(points, time)?;
    let threshold = gap_threshold(points);
    ((nearest[0] - time).abs() <= threshold).then_some(nearest)
}

fn line_segments(points: &[[f64; 2]], threshold: f64) -> Vec<(Vec<[f64; 2]>, bool)> {
    let mut segments = Vec::new();
    let Some(&first) = points.first() else { return segments; };
    let mut solid = vec![first];
    for pair in points.windows(2) {
        if pair[1][0] - pair[0][0] > threshold {
            segments.push((std::mem::take(&mut solid), false));
            segments.push((vec![pair[0], pair[1]], true));
            solid.push(pair[1]);
        } else {
            solid.push(pair[1]);
        }
    }
    segments.push((solid, false));
    segments
}

#[derive(Default)]
pub(crate) struct NativePlot {
    pub open: bool,
    pub template: String,
    pub(crate) saved_rules: Vec<SavedRule>,
    pub(crate) rules_path: PathBuf,
    pub view: String,
    /// 收起右侧表格以扩大曲线区域，不持久化
    table_hidden: bool,
    pub(crate) scales: BTreeMap<String, f64>,
    cursor_time: Option<f64>,
    cursor_y: Option<f64>,
    /// 日志所在目录，作为导入对话框的初始目录
    pub log_directory: PathBuf,
    parser: Parser,
    live: Dataset,
    history: Option<History>,
    importing: Option<Receiver<ImportResult>>,
    paused: bool,
    error: String,
    notice: String,
    /// 当前显示的时间范围（一天内秒数）
    range: (f64, f64),
    follow: bool,
    initialized: bool,
    start_draft: String,
    end_draft: String,
    timeline_drag: Option<TimelineDrag>,
    plot_width: f32,
    visible: Option<Visible>,
    summary: Option<(CacheKey, BTreeMap<String, Stats>)>,
    rules_view_active: bool,
    rule_draft: Vec<SavedRule>,
    new_rule: String,
}

impl NativePlot {
    /// 调试预览：打开窗口并按当前规则填充一小时示例数据，便于截图检查布局
    pub fn preview(&mut self, rules: bool) {
        self.open = true;
        if rules {
            self.view = "rules".into();
        }
        if self.parser.rules.is_empty() {
            self.template = "t={温度:℃},v={电压:int:mV},i={电流:mA},r={寄存器:hex0x}\\r\\n".into();
            let _ = self.compile(None);
        }
        self.rule_draft = if self.saved_rules.is_empty() {
            legacy_rules(&self.template)
        } else {
            self.saved_rules.clone()
        };
        let now = chrono::Local::now().naive_local();
        for step in 0..720 {
            let phase = step as f64 / 60.0;
            let line = format!(
                "t={:.2},v={},i={:.1},r=0x{:02X}\r\n",
                25.0 + phase.sin() * 3.0,
                3300 + (phase.cos() * 40.0) as i64,
                120.0 + (phase * 0.7).sin() * 15.0,
                step % 256
            );
            let at = now - chrono::Duration::seconds((720 - step) * 5);
            if at.date() == now.date() {
                self.consume(line.as_bytes(), at);
            }
        }
    }

    /// 实时数据：窗口关闭时也持续记录，打开后可查看当天完整曲线
    pub fn consume(&mut self, bytes: &[u8], at: NaiveDateTime) {
        if self.paused || self.parser.rules.is_empty() {
            return;
        }
        let date = at.date();
        if self.live.date != Some(date) {
            self.live.clear(Some(date));
            self.parser.buffer.clear();
        }
        self.live
            .ingest(&mut self.parser, bytes, seconds_of_day(at));
    }

    /// 编译 `template`；失败时保留已生效的规则。已导入日志时按新规则重新解析
    pub fn compile(&mut self, context: Option<&egui::Context>) -> Result<(), String> {
        self.parser = Parser::compile(&self.template)?;
        if let (Some(path), Some(context)) = (
            self.history.as_ref().map(|history| history.path.clone()),
            context,
        ) {
            self.import(Some(path), context.clone());
        }
        Ok(())
    }

    fn active(&self) -> &Dataset {
        self.history
            .as_ref()
            .map_or(&self.live, |history| &history.data)
    }

    fn cache_key(&self) -> CacheKey {
        (
            self.active().version,
            self.history.is_some(),
            self.range.0.to_bits(),
            self.range.1.to_bits(),
        )
    }

    fn field(&self, name: &str) -> Option<&Field> {
        self.parser.fields.iter().find(|field| field.name == name)
    }

    fn unit(&self, name: &str) -> &str {
        self.field(name).map_or("", |field| field.unit.as_str())
    }

    fn scale(&self, name: &str) -> f64 {
        self.scales
            .get(name)
            .copied()
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(1.0)
    }

    /// 字段名列表：先按规则声明顺序，再补上规则之外但数据集中存在的字段（如导入的 CSV）
    fn series_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .parser
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect();
        for name in self.active().series.keys() {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }

    fn color(&self, name: &str) -> Color32 {
        let index = self
            .parser
            .fields
            .iter()
            .position(|field| field.name == name)
            .unwrap_or_else(|| {
                self.parser.fields.len()
                    + self
                        .active()
                        .series
                        .keys()
                        .position(|key| key == name)
                        .unwrap_or(0)
            });
        series_color(index)
    }

    /// 选择日志文件（`path` 为空时弹出对话框）并在后台解析
    fn import(&mut self, path: Option<PathBuf>, context: egui::Context) {
        let mut parser = self.parser.clone();
        parser.buffer.clear();
        let directory = self.log_directory.clone();
        let (sender, receiver) = mpsc::channel();
        self.importing = Some(receiver);
        std::thread::spawn(move || {
            let path = path.or_else(|| {
                rfd::FileDialog::new()
                    .set_title("导入日志")
                    .add_filter("Z_COM 日志", &["txt", "log"])
                    .set_directory(&directory)
                    .pick_file()
            });
            let result = match path {
                Some(path) => parse_log_file(&path, &mut parser).map(Some),
                None => Ok(None),
            };
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    fn poll_import(&mut self) {
        let Some(receiver) = &self.importing else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("导入线程异常退出".into()),
        };
        self.importing = None;
        match result {
            Ok(Some(history)) => {
                self.notice = if history.data.series.is_empty() {
                    "日志中没有匹配当前规则的数据".into()
                } else {
                    String::new()
                };
                let reimport = self
                    .history
                    .as_ref()
                    .is_some_and(|previous| previous.path == history.path);
                let first = history
                    .data
                    .series
                    .values()
                    .filter_map(|points| points.first())
                    .map(|point| point[0])
                    .fold(f64::INFINITY, f64::min);
                let last = history.data.last_time;
                self.history = Some(history);
                self.follow = false;
                // 首次导入时显示有数据的整段时间；规则变化后的重新解析保持当前范围
                if !reimport {
                    match (first.is_finite(), last) {
                        (true, Some(last)) => self.set_range(first, last.max(first + MIN_SPAN)),
                        _ => self.range = (0.0, DAY),
                    }
                }
            }
            Ok(None) => {}
            Err(error) => self.notice = error,
        }
    }

    /// 选择 CSV 文件并在后台解析；格式需与 `export_csv` 一致：首列 `time`，其余列为字段名
    fn import_csv(&mut self, context: egui::Context) {
        let directory = self.log_directory.clone();
        let (sender, receiver) = mpsc::channel();
        self.importing = Some(receiver);
        std::thread::spawn(move || {
            let path = rfd::FileDialog::new()
                .set_title("导入 CSV")
                .add_filter("CSV", &["csv"])
                .set_directory(&directory)
                .pick_file();
            let result = match path {
                Some(path) => parse_csv_file(&path).map(Some),
                None => Ok(None),
            };
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    /// 将当前显示的数据集（实时或历史）导出为 CSV：首列 `time`，其余列按字段顺序排列
    fn export_csv(&mut self) {
        match self.build_csv() {
            Ok((date, content)) => {
                let path = rfd::FileDialog::new()
                    .set_title("导出 CSV")
                    .add_filter("CSV", &["csv"])
                    .set_directory(&self.log_directory)
                    .set_file_name(format!("plot_{date}.csv"))
                    .save_file();
                if let Some(path) = path {
                    match std::fs::write(&path, content) {
                        Ok(()) => self.notice.clear(),
                        Err(error) => self.notice = format!("导出失败：{error}"),
                    }
                }
            }
            Err(error) => self.notice = error,
        }
    }

    fn build_csv(&self) -> Result<(NaiveDate, String), String> {
        let dataset = self.active();
        let date = dataset.date.ok_or("没有可导出的数据")?;
        let names = self.series_names();
        let mut times: Vec<f64> = dataset
            .series
            .values()
            .flat_map(|points| points.iter().map(|point| point[0]))
            .collect();
        times.sort_by(f64::total_cmp);
        times.dedup();
        if names.is_empty() || times.is_empty() {
            return Err("没有可导出的数据".into());
        }
        let mut content = String::from("time");
        for name in &names {
            content.push(',');
            content.push_str(name);
        }
        for time in times {
            content.push('\n');
            content.push_str(&timestamp(date, time));
            for name in &names {
                content.push(',');
                if let Some(point) = dataset.series.get(name).and_then(|points| exact_at(points, time)) {
                    content.push_str(&trim_number(point[1]));
                }
            }
        }
        Ok((date, content))
    }

    fn back_to_live(&mut self) {
        self.history = None;
        self.notice.clear();
        self.follow = true;
        self.range = (0.0, DEFAULT_SPAN);
    }

    fn set_range(&mut self, start: f64, end: f64) {
        let span = (end - start).clamp(MIN_SPAN, DAY);
        let start = start.clamp(0.0, DAY - span);
        self.range = (start, start + span);
    }

    fn latest_or_now(&self) -> f64 {
        self.active().last_time.unwrap_or_else(|| {
            if self.history.is_some() {
                DAY
            } else {
                seconds_of_day(chrono::Local::now().naive_local())
            }
        })
    }

    /// 跟随模式下保持跨度不变，右端对齐最新数据
    fn apply_follow(&mut self) {
        if !self.follow || self.history.is_some() {
            return;
        }
        let span = self.range.1 - self.range.0;
        let latest = self.latest_or_now();
        self.set_range(latest - span, latest.max(span));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        if !VIEWS.iter().any(|(key, _)| *key == self.view) {
            self.view = "both".into();
        }
        if !self.initialized {
            self.initialized = true;
            self.follow = true;
            self.range = (0.0, DEFAULT_SPAN);
        }
        self.poll_import();
        self.apply_follow();
        self.toolbar_ui(ui);
        if self.view == "rules" {
            if !self.rules_view_active {
                self.rule_draft = self.saved_rules.clone();
                self.new_rule.clear();
                self.error.clear();
            }
            self.rules_view_active = true;
            self.rule_dialog_ui(ui);
            return;
        }
        self.rules_view_active = false;
        self.range_ui(ui);
        if self.cursor_time.is_none() {
            self.cursor_time = Some(self.range.1);
        }
        egui::TopBottomPanel::bottom("plot-timeline")
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 4)))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                self.timeline_ui(ui);
                self.status_ui(ui);
            });
        if !self.table_hidden {
            egui::SidePanel::right("plot-table")
                .resizable(true)
                .default_width(300.0)
                .width_range(300.0..=(ui.available_width() * 0.7).max(300.0))
                .show_inside(ui, |ui| self.table_ui(ui));
        }
        self.plot_ui(ui);
    }

    fn toolbar_ui(&mut self, ui: &mut egui::Ui) {
        let previous_view = self.view.clone();
        ui.horizontal_wrapped(|ui| {
            super::app::mode_switch(ui, &mut self.view, VIEWS, true);
            if self.view == "rules" {
                return;
            }
            ui.separator();
            let importing = self.importing.is_some();
            if ui
                .add_enabled(
                    !importing,
                    egui::Button::new(if importing {
                        "导入中…"
                    } else {
                        "导入日志"
                    }),
                )
                .on_hover_text("选择一个 log_日期.txt，按当前规则解析接收数据并绘制当天曲线")
                .clicked()
            {
                if self.parser.rules.is_empty() {
                    self.notice = "请先在“规则配置”中添加解析规则".into();
                } else {
                    self.notice.clear();
                    self.import(None, ui.ctx().clone());
                }
            }
            if ui
                .add_enabled(
                    !importing,
                    egui::Button::new(if importing { "导入中…" } else { "导入 CSV" }),
                )
                .on_hover_text("选择一个首列为 time、其余列为字段名的 CSV 文件并绘制当天曲线")
                .clicked()
            {
                self.notice.clear();
                self.import_csv(ui.ctx().clone());
            }
            if ui
                .button("导出 CSV")
                .on_hover_text("将当前曲线数据（实时或历史）导出为 CSV")
                .clicked()
            {
                self.export_csv();
            }
            if let Some(history) = &self.history {
                let label = format!(
                    "历史：{}{}",
                    history.name,
                    history
                        .data
                        .date
                        .map(|date| format!("（{date}）"))
                        .unwrap_or_default()
                );
                if ui
                    .button("返回实时")
                    .on_hover_text("实时数据在查看历史期间仍在后台记录")
                    .clicked()
                {
                    self.back_to_live();
                }
                ui.label(egui::RichText::new(label).color(Color32::from_rgb(0xb1, 0x5c, 0x00)));
            } else {
                if ui
                    .button(if self.paused { "继续" } else { "暂停" })
                    .on_hover_text("暂停期间不记录实时数据")
                    .clicked()
                {
                    self.paused = !self.paused;
                }
                if ui
                    .button("清除")
                    .on_hover_text("清除今天的实时曲线与表格数据")
                    .clicked()
                {
                    let date = self.live.date;
                    self.live.clear(date);
                    self.parser.buffer.clear();
                }
            }
            ui.separator();
            self.scale_menu(ui);
            // 贴在当前行最右侧；空间不足时不强行插入空白，交给 horizontal_wrapped 正常换行，避免重叠
            let label = if self.table_hidden { "‹ 展开表格" } else { "› 收起表格" };
            let font = egui::TextStyle::Button.resolve(ui.style());
            let text_width = ui
                .fonts(|fonts| fonts.layout_no_wrap(label.into(), font, Color32::WHITE))
                .size()
                .x;
            let button_width = text_width + ui.spacing().button_padding.x * 2.0;
            let remaining = ui.max_rect().right() - ui.cursor().left();
            if remaining > button_width + ui.spacing().item_spacing.x {
                ui.add_space(remaining - button_width - ui.spacing().item_spacing.x);
            }
            if ui
                .button(label)
                .on_hover_text("收起表格以扩大曲线区域，再次点击可恢复")
                .clicked()
            {
                self.table_hidden = !self.table_hidden;
            }
        });
        if previous_view == "rules" && self.view != "rules" {
            if let Err(error) = self.save_rule_draft(ui.ctx()) {
                self.error = error;
                self.view = previous_view;
            }
        }
    }

    fn scale_menu(&mut self, ui: &mut egui::Ui) {
        let names: Vec<_> = self
            .parser
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect();
        ui.menu_button("曲线倍率 ▾", |ui| {
            ui.label("仅改变绘图高度；表格与读数保留原始值");
            for name in &names {
                ui.horizontal(|ui| {
                    ui.label(name);
                    let mut scale = self.scale(name);
                    ui.label("×");
                    ui.add(
                        egui::DragValue::new(&mut scale)
                            .range(0.000001..=1_000_000.0)
                            .speed(0.01)
                            .max_decimals(6),
                    )
                    .on_hover_text("可直接输入自定义倍率；只影响曲线位置");
                    if scale == 1.0 {
                        self.scales.remove(name);
                    } else {
                        self.scales.insert(name.clone(), scale);
                    }
                });
            }
        });
    }

    fn save_rule_draft(&mut self, context: &egui::Context) -> Result<(), String> {
        let mut rules: Vec<_> = self
            .rule_draft
            .iter()
            .filter(|rule| !rule.pattern.trim().is_empty())
            .cloned()
            .collect();
        rules.extend(legacy_rules(&self.new_rule));
        if rules == self.saved_rules {
            self.new_rule.clear();
            self.error.clear();
            return Ok(());
        }
        let template = active_template(&rules);
        let parser = Parser::compile(&template)?;
        let content = serde_json::to_string_pretty(&rules)
            .map_err(|error| format!("保存规则失败：{error}"))?;
        std::fs::write(&self.rules_path, content)
            .map_err(|error| format!("保存规则失败：{error}"))?;
        self.saved_rules = rules;
        self.template = template;
        self.parser = parser;
        if let Some(path) = self.history.as_ref().map(|history| history.path.clone()) {
            self.import(Some(path), context.clone());
        }
        self.rule_draft = self.saved_rules.clone();
        self.new_rule.clear();
        self.error.clear();
        Ok(())
    }

    fn range_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let mut apply = false;
            for (label, draft, id) in [
                ("开始", &mut self.start_draft, "plot-range-start"),
                ("结束", &mut self.end_draft, "plot-range-end"),
            ] {
                ui.label(label);
                let response = ui.add(
                    egui::TextEdit::singleline(draft)
                        .id(egui::Id::new(id))
                        .desired_width(92.0)
                        .hint_text("HH:MM:SS")
                        .font(egui::TextStyle::Monospace),
                );
                apply |= response.lost_focus();
            }
            if apply {
                match (parse_clock(&self.start_draft), parse_clock(&self.end_draft)) {
                    (Some(start), Some(end)) if end > start => {
                        self.follow = false;
                        self.set_range(start, end);
                        self.notice.clear();
                    }
                    _ => self.notice = "时间格式为 HH:MM[:SS]，结束时间需晚于开始时间".into(),
                }
            }
            ui.separator();
            let latest = self.latest_or_now();
            for (label, span) in [("最近 10 分钟", 600.0), ("最近 1 小时", 3600.0)] {
                if ui.button(label).clicked() {
                    self.set_range(latest - span, latest.max(span));
                    self.follow = self.history.is_none();
                }
            }
            if ui.button("全天").clicked() {
                self.follow = false;
                self.range = (0.0, DAY);
            }
            if self.history.is_none() {
                super::app::check(ui, &mut self.follow, "跟随最新")
                    .on_hover_text("窗口右端对齐最新数据；拖动曲线或时间轴后自动关闭");
            }
        });
        // 未在编辑时，输入框始终显示当前范围
        for (draft, id, value) in [
            (&mut self.start_draft, "plot-range-start", self.range.0),
            (&mut self.end_draft, "plot-range-end", self.range.1),
        ] {
            if !ui.memory(|memory| memory.has_focus(egui::Id::new(id))) {
                *draft = format_clock(value, false);
            }
        }
    }

    fn status_ui(&self, ui: &mut egui::Ui) {
        if !self.notice.is_empty() {
            ui.colored_label(Color32::from_rgb(0xb4, 0x23, 0x18), &self.notice);
        }
        ui.horizontal(|ui| {
            let data = self.active();
            let points: usize = data.series.values().map(Vec::len).sum();
            ui.weak(format!(
                "{} 个字段 · {} 个数据点{}",
                self.parser.fields.len(),
                points,
                data.date
                    .map(|date| format!(" · {date}"))
                    .unwrap_or_default()
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(if self.history.is_some() {
                    "历史日志"
                } else if self.paused {
                    "已暂停"
                } else if self.follow {
                    "跟随最新"
                } else {
                    "实时记录中"
                });
            });
        });
    }

    fn rule_dialog_ui(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.heading("规则配置");
                ui.label("每行一条历史规则；勾选后参与解析，关闭的规则继续保存在配置文件中。");
                ui.label("类型可选 :int、:hex、:hex0x；单位写在最后，如 {温度:℃}、{电压:int:mV}。支持 \\r \\n 转义。");
                ui.label("{_} 或 {_:int} 可匹配变化的数值，跳过该字段的输出。");
                ui.label(
                    egui::RichText::new("示例：temp={温度:℃},voltage={电压:int:mV}\\r\\n")
                        .monospace()
                        .color(Color32::from_rgb(0x7a, 0x3f, 0x00)),
                );
                let table_width = ui.available_width();
                let editor_width = (table_width - 120.0).max(200.0);
                egui::ScrollArea::vertical().max_height((ui.available_height() * 0.55).max(150.0)).show(ui, |ui| {
                    ui.set_min_width(table_width);
                    ui.horizontal(|ui| {
                        ui.add_sized([42.0, 20.0], egui::Label::new(egui::RichText::new("启用").strong()));
                        ui.add_sized([editor_width, 20.0], egui::Label::new(egui::RichText::new("规则表达式").strong()));
                        ui.strong("操作");
                    });
                    ui.separator();
                    let mut remove = None;
                    for (index, rule) in self.rule_draft.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add_sized([42.0, 24.0], egui::Checkbox::without_text(&mut rule.enabled));
                            // TextEdit 使用实际分配宽度排版，内容超出时自动增高。
                            ui.add(egui::TextEdit::multiline(&mut rule.pattern)
                                .desired_width(editor_width).desired_rows(1)
                                .font(egui::TextStyle::Monospace));
                            if ui.button("删除").clicked() { remove = Some(index); }
                        });
                        ui.separator();
                    }
                    if let Some(index) = remove { self.rule_draft.remove(index); }
                });
                ui.add_space(8.0);
                ui.strong("新增规则");
                ui.add(egui::TextEdit::multiline(&mut self.new_rule)
                    .desired_width(ui.available_width()).desired_rows(3)
                    .hint_text("每行一条规则，例如 temp={温度:℃}\r\n")
                    .font(egui::TextStyle::Monospace));
                ui.horizontal(|ui| {
                    if ui.button("＋ 添加到规则列表").clicked() {
                        self.rule_draft.extend(legacy_rules(&self.new_rule));
                        self.new_rule.clear();
                    }
                });
                ui.label(egui::RichText::new("关闭的规则会保留，可随时重新勾选。支持 :int、:hex、:hex0x 和单位。").small().color(Color32::GRAY));
                if !self.error.is_empty() {
                    ui.colored_label(Color32::DARK_RED, &self.error);
                }
                if self.rule_draft != self.saved_rules || !self.new_rule.trim().is_empty() {
                    ui.colored_label(Color32::from_rgb(0xa0, 0x60, 0x00), "有未保存修改，切换页面时自动保存并应用");
                }
            });
    }

    /// 可见范围内的曲线，按像素列降采样（每列保留首尾与最小、最大值，峰值不丢失）
    fn visible_lines(&mut self) -> &Visible {
        let columns = (self.plot_width.max(200.0) as usize).min(4000);
        let key = (self.cache_key(), columns);
        if !self
            .visible
            .as_ref()
            .is_some_and(|visible| visible.key == key)
        {
            let (start, end) = self.range;
            let mut lines = Vec::new();
            for (name, points) in &self.active().series {
                // 多取范围外的一个点，使曲线延伸到边界
                let lower = points
                    .partition_point(|point| point[0] < start)
                    .saturating_sub(1);
                let upper = (points.partition_point(|point| point[0] <= end) + 1).min(points.len());
                let threshold = gap_threshold(points);
                let mut reduced = Vec::new();
                for (segment, dashed) in line_segments(&points[lower..upper], threshold) {
                    let samples = if dashed { segment } else { downsample(&segment, start, end, columns) };
                    reduced.push((samples, dashed));
                }
                lines.push((name.clone(), reduced));
            }
            self.visible = Some(Visible { key, lines });
        }
        self.visible.as_ref().unwrap()
    }

    fn summary(&mut self) -> &BTreeMap<String, Stats> {
        let key = self.cache_key();
        if !self
            .summary
            .as_ref()
            .is_some_and(|(cached, _)| *cached == key)
        {
            let (start, end) = self.range;
            let mut rows = BTreeMap::new();
            for (name, points) in &self.active().series {
                let lower = points.partition_point(|point| point[0] < start);
                let upper = points.partition_point(|point| point[0] <= end);
                let slice = &points[lower..upper];
                if let Some(last) = slice.last() {
                    let (low, high) = slice
                        .iter()
                        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), point| {
                            (low.min(point[1]), high.max(point[1]))
                        });
                    rows.insert(name.clone(), (last[1], low, high, slice.len()));
                }
            }
            self.summary = Some((key, rows));
        }
        &self.summary.as_ref().unwrap().1
    }

    fn plot_ui(&mut self, ui: &mut egui::Ui) {
        let (start, end) = self.range;
        let styles: BTreeMap<String, (Color32, String)> = self
            .active()
            .series
            .keys()
            .map(|name| {
                let unit = self.unit(name);
                let label = if unit.is_empty() {
                    name.clone()
                } else {
                    format!("{name} ({unit})")
                };
                let scale = self.scale(name);
                let label = if scale == 1.0 {
                    label
                } else {
                    format!("{label} ×{scale}")
                };
                (name.clone(), (self.color(name), label))
            })
            .collect();
        let empty = self.active().series.is_empty();
        let hint = self.empty_hint();
        let scales = self.scales.clone();
        let visible = self.visible_lines();
        let scaled_lines: Vec<_> = visible
            .lines
            .iter()
            .map(|(name, segments)| {
                let scale = scales
                    .get(name)
                    .copied()
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .unwrap_or(1.0);
                (
                    name.clone(),
                    segments.iter().map(|(points, dashed)| {
                        (points.iter().map(|point| [point[0], point[1] * scale]).collect::<Vec<_>>(), *dashed)
                    }).collect::<Vec<_>>(),
                )
            })
            .collect();
        let auto_y = scaled_lines
            .iter()
            .flat_map(|(_, segments)| {
                segments.iter().flat_map(|(points, _)| points.iter())
                    .filter(|point| point[0] >= start && point[0] <= end && point[1].is_finite())
                    .map(|point| point[1])
            })
            .fold(None::<(f64, f64)>, |range, value| {
                Some(range.map_or((value, value), |(low, high)| {
                    (low.min(value), high.max(value))
                }))
            });
        let (low, high) = auto_y.unwrap_or((0.0, 1.0));
        let padding = if high > low { (high - low) * 0.06 } else { 1.0 };
        let bounds =
            egui_plot::PlotBounds::from_min_max([start, low - padding], [end, high + padding]);
        // 横轴完全由时间范围控制，纵轴每帧按可见数据自动适配
        let response = egui_plot::Plot::new("data_plot")
            .legend(egui_plot::Legend::default().position(egui_plot::Corner::RightBottom))
            .show_grid([true, true])
            .allow_zoom([true, false])
            .allow_drag(false)
            .allow_scroll([true, false])
            .allow_boxed_zoom(false)
            .allow_double_click_reset(false)
            .x_grid_spacer(egui_plot::uniform_grid_spacer(time_steps))
            .x_axis_formatter(|mark, range| {
                format_clock(mark.value, range.end() - range.start() < 10.0)
            })
            .show_x(false)
            .show_y(false)
            .show(ui, |plot| {
                plot.set_plot_bounds(bounds);
                for (name, segments) in &scaled_lines {
                    let (color, label) = styles[name].clone();
                    for (points, dashed) in segments {
                        let line = egui_plot::Line::new(label.clone(), points.clone())
                            .color(color).allow_hover(false);
                        plot.line(if *dashed { line.style(egui_plot::LineStyle::dashed_dense()) } else { line });
                    }
                }
            });
        self.plot_width = response.response.rect.width();
        // set_plot_bounds 每帧从 self.range 重建边界；直接将水平拖动写回范围。
        if response.response.dragged_by(egui::PointerButton::Primary) {
            let width = response.transform.frame().width().max(1.0) as f64;
            let shift = -response.response.drag_delta().x as f64 * (end - start) / width;
            if shift != 0.0 {
                self.follow = false;
                self.set_range(start + shift, end + shift);
                ui.ctx().request_repaint();
            }
        }
        // 曲线上的缩放回写到时间范围，并关闭跟随
        let after = response.transform.bounds();
        let (new_start, new_end) = (after.min()[0], after.max()[0]);
        let tolerance = (end - start) * 1e-6;
        if !response.response.dragged()
            && ((new_start - start).abs() > tolerance || (new_end - end).abs() > tolerance)
        {
            self.follow = false;
            self.set_range(new_start, new_end);
        }
        if let Some(pointer) = response
            .response
            .hover_pos()
            .filter(|p| response.transform.frame().contains(*p))
        {
            let coordinate = response.transform.value_from_position(pointer);
            let time = coordinate.x.clamp(0.0, DAY);
            self.cursor_y = Some(coordinate.y);
            if self.cursor_time != Some(time) {
                self.cursor_time = Some(time);
                ui.ctx().request_repaint();
            }
        }
        if let Some(time) = self.cursor_time {
            let marker_x = response.transform.position_from_point_x(time.clamp(start, end));
            let painter = ui.painter().with_clip_rect(*response.transform.frame());
            painter.vline(marker_x, response.transform.frame().y_range(), egui::Stroke::new(1.0_f32, Color32::from_rgb(0x00, 0x78, 0xd4)));
            if let Some(y) = self.cursor_y {
                let marker_y = response.transform.position_from_point_y(y);
                if response.transform.frame().y_range().contains(marker_y) {
                    painter.hline(response.transform.frame().x_range(), marker_y, egui::Stroke::new(1.0_f32, Color32::from_rgb(0x00, 0x78, 0xd4)));
                }
            }
        }
        if let Some(pointer) = response.response.hover_pos()
            .filter(|pointer| response.transform.frame().contains(*pointer))
        {
            let time = response.transform.value_from_position(pointer).x.clamp(start, end);
            let values: Vec<_> = self
                .active()
                .series
                .iter()
                .map(|(name, points)| {
                    (name.clone(), self.unit(name).to_owned(), self.color(name), reading_at(points, time))
                })
                .collect();
            let plot_rect = *response.transform.frame();
            let overlay_width = (plot_rect.width() - 16.0).min(270.0).max(0.0);
            let overlay_height = (22.0 * (values.len() + 1) as f32 + 8.0).min(plot_rect.height() - 8.0);
            let origin = egui::pos2(
                (pointer.x + 14.0).min(plot_rect.right() - overlay_width - 4.0).max(plot_rect.left() + 4.0),
                (pointer.y + 14.0).min(plot_rect.bottom() - overlay_height - 4.0).max(plot_rect.top() + 4.0),
            );
            let overlay = egui::Rect::from_min_size(origin, egui::vec2(overlay_width, overlay_height));
            let painter = ui.painter_at(plot_rect);
            painter.rect_filled(
                overlay,
                3.0,
                Color32::from_rgba_unmultiplied(255, 255, 255, 235),
            );
            painter.rect_stroke(
                overlay,
                3.0,
                egui::Stroke::new(1.0_f32, Color32::LIGHT_GRAY),
                egui::StrokeKind::Inside,
            );
            let painter = painter.with_clip_rect(overlay.shrink(2.0));
            painter.text(
                overlay.left_top() + egui::vec2(8.0, 7.0),
                egui::Align2::LEFT_TOP,
                format_clock(time, true),
                egui::FontId::proportional(13.0),
                Color32::BLACK,
            );
            for (index, (name, unit, color, point)) in values.iter().enumerate() {
                let suffix = if unit.is_empty() {
                    String::new()
                } else {
                    format!(" {unit}")
                };
                painter.text(
                    overlay.left_top() + egui::vec2(8.0, 29.0 + index as f32 * 22.0),
                    egui::Align2::LEFT_TOP,
                    point.map_or_else(
                        || format!("{name}: —"),
                        |point| format!("{name}: {}{suffix} ({})", trim_number(point[1]), format_clock(point[0], true)),
                    ),
                    egui::FontId::proportional(12.0),
                    *color,
                );
            }
        }
        if empty {
            ui.painter().text(
                response.response.rect.center(),
                egui::Align2::CENTER_CENTER,
                hint,
                egui::FontId::proportional(16.0),
                Color32::from_rgb(139, 150, 157),
            );
        }
    }

    fn empty_hint(&self) -> &'static str {
        if self.parser.rules.is_empty() {
            "请先在“规则配置”中添加解析规则"
        } else if self.importing.is_some() {
            "正在导入日志…"
        } else {
            "等待接收数据…"
        }
    }

    /// 全天时间轴：按分钟显示数据密度；拖动选区两端调整范围，拖动中间平移，空白处拖动重新框选
    fn timeline_ui(&mut self, ui: &mut egui::Ui) {
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 46.0),
            egui::Sense::click_and_drag(),
        );
        let bar =
            egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.bottom() - 14.0));
        let to_x = |time: f64| bar.left() + (time / DAY) as f32 * bar.width();
        let to_time = |x: f32| (((x - bar.left()) / bar.width()) as f64 * DAY).clamp(0.0, DAY);
        let muted = Color32::from_rgb(0x66, 0x70, 0x78);
        let accent = Color32::from_rgb(0x00, 0x78, 0xd4);
        let painter = ui.painter_at(rect);
        painter.rect_filled(bar, 2.0, Color32::WHITE);
        let minutes = &self.active().minutes;
        if let Some(&peak) = minutes.iter().max().filter(|peak| **peak > 0) {
            let scale = (peak as f32 + 1.0).ln();
            let width = (bar.width() / 1440.0).max(1.0);
            for (minute, &count) in minutes.iter().enumerate().filter(|(_, count)| **count > 0) {
                let height = ((count as f32 + 1.0).ln() / scale).max(0.15) * (bar.height() - 4.0);
                let x = to_x(minute as f64 * 60.0);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(x, bar.bottom() - 2.0 - height),
                        egui::pos2(x + width, bar.bottom() - 2.0),
                    ),
                    0.0,
                    Color32::from_rgb(0x8f, 0xb8, 0xe8),
                );
            }
        }
        for hour in (0..=24).step_by(3) {
            let x = to_x(hour as f64 * 3600.0);
            painter.vline(
                x,
                bar.y_range(),
                egui::Stroke::new(1.0_f32, Color32::from_rgb(0xe0, 0xe4, 0xe7)),
            );
            let align = match hour {
                0 => egui::Align2::LEFT_TOP,
                24 => egui::Align2::RIGHT_TOP,
                _ => egui::Align2::CENTER_TOP,
            };
            painter.text(
                egui::pos2(x, bar.bottom() + 1.0),
                align,
                format!("{hour:02}:00"),
                egui::FontId::proportional(10.5),
                muted,
            );
        }
        let left = to_x(self.range.0);
        let right = to_x(self.range.1).max(left + 2.0);
        painter.rect_filled(
            egui::Rect::from_min_max(egui::pos2(left, bar.top()), egui::pos2(right, bar.bottom())),
            0.0,
            accent.gamma_multiply(0.18),
        );
        for x in [left, right] {
            painter.rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(x, bar.center().y),
                    egui::vec2(4.0, bar.height()),
                ),
                1.0,
                accent,
            );
        }
        painter.rect_stroke(
            bar,
            2.0,
            egui::Stroke::new(1.0_f32, Color32::from_rgb(0xa9, 0xa9, 0xa9)),
            egui::StrokeKind::Inside,
        );

        if let Some(position) = response.hover_pos() {
            let left_dist = (position.x - left).abs();
            let right_dist = (position.x - right).abs();
            let near_left = left_dist <= 4.0 && left_dist < right_dist;
            let near_right = right_dist <= 4.0 && right_dist < left_dist;
            ui.ctx().set_cursor_icon(if near_left || near_right {
                egui::CursorIcon::ResizeHorizontal
            } else if position.x > left && position.x < right {
                egui::CursorIcon::Grab
            } else {
                egui::CursorIcon::PointingHand
            });
        }
        let pointer = response.interact_pointer_pos();
        if response.drag_started() {
            // drag_started 触发时指针通常已移动数像素；用按下时的位置识别原始边界。
            if let Some(position) = ui.ctx().input(|input| input.pointer.press_origin()) {
                let time = to_time(position.x);
                let left_dist = (position.x - left).abs();
                let right_dist = (position.x - right).abs();
                // 边界拖动的判定：距离边界4像素以内，且距离该边界比另一边界更近
                let drag_type = if left_dist <= 4.0 && left_dist < right_dist {
                    TimelineDrag::Start
                } else if right_dist <= 4.0 && right_dist < left_dist {
                    TimelineDrag::End
                } else if position.x > left && position.x < right {
                    TimelineDrag::Move(time - self.range.0)
                } else {
                    TimelineDrag::Create(time)
                };
                self.timeline_drag = Some(drag_type);
            }
        }
        if let (Some(drag), Some(position), true) =
            (self.timeline_drag, pointer, response.dragged())
        {
            let time = to_time(position.x);
            self.follow = false;
            match drag {
                TimelineDrag::Start => {
                    let new_start = time.min(self.range.1 - MIN_SPAN);
                    self.set_range(new_start, self.range.1);
                }
                TimelineDrag::End => {
                    let new_end = time.max(self.range.0 + MIN_SPAN);
                    self.set_range(self.range.0, new_end);
                }
                TimelineDrag::Move(offset) => {
                    let span = self.range.1 - self.range.0;
                    self.set_range(time - offset, time - offset + span);
                }
                TimelineDrag::Create(anchor) => self.set_range(
                    anchor.min(time),
                    anchor.max(time).max(anchor.min(time) + MIN_SPAN),
                ),
            }
        }
        if response.drag_stopped() {
            self.timeline_drag = None;
        }
        // 单击：保持跨度，把选区移到点击位置
        if response.clicked() {
            if let Some(position) = pointer {
                let span = self.range.1 - self.range.0;
                let center = to_time(position.x);
                self.follow = false;
                self.set_range(center - span / 2.0, center + span / 2.0);
            }
        }
        response.on_hover_text(format!(
            "{} – {}\n拖动两端调整范围，拖动中间平移，在空白处拖动重新框选，单击移动到该时刻",
            format_clock(self.range.0, false),
            format_clock(self.range.1, false)
        ));
    }

    fn table_ui(&mut self, ui: &mut egui::Ui) {
        let names = self.series_names();
        let rows: Vec<(String, String, bool, Color32)> = names
            .iter()
            .map(|name| {
                let hex = self.field(name).is_some_and(|field| field.hex);
                (
                    name.clone(),
                    self.unit(name).to_owned(),
                    hex,
                    self.color(name),
                )
            })
            .collect();
        let hint = self.empty_hint();
        let stats = self.summary().clone();
        let line = Color32::from_rgb(0xe0, 0xe4, 0xe7);
        let muted = Color32::from_rgb(0x66, 0x70, 0x78);
        let text = Color32::from_gray(32);
        egui::ScrollArea::vertical()
            .id_salt("plot-table-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| ui.label(egui::RichText::new(hint).color(muted)));
                    return;
                }
                let width = ui.available_width();
                // Keep all three statistics visible in the side panel.
                let column = (width * 0.2).clamp(48.0, 95.0);
                let name_width = (width * 0.25).clamp(65.0, 180.0);
                let value_right =
                    18.0 + name_width + (width - 18.0 - name_width - column * 2.0).max(60.0) - 8.0;
                let row = |ui: &mut egui::Ui, height: f32, fill: Option<Color32>| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
                    if let Some(fill) = fill {
                        ui.painter().rect_filled(rect, 0.0, fill);
                    }
                    ui.painter().hline(
                        rect.x_range(),
                        rect.bottom() - 0.5,
                        egui::Stroke::new(1.0_f32, line),
                    );
                    rect
                };
                let at = |rect: egui::Rect, x: f32| egui::pos2(rect.left() + x, rect.center().y);
                let header = row(ui, 27.0, Some(Color32::from_rgb(0xf0, 0xf0, 0xf0)));
                let font = egui::FontId::proportional(12.0);
                let painter = ui.painter();
                painter.text(
                    at(header, 18.0),
                    egui::Align2::LEFT_CENTER,
                    "字段",
                    font.clone(),
                    text,
                );
                painter.text(
                    at(header, value_right),
                    egui::Align2::RIGHT_CENTER,
                    "最新值",
                    font.clone(),
                    text,
                );
                {
                    painter.text(
                        at(header, value_right + column),
                        egui::Align2::RIGHT_CENTER,
                        "最小",
                        font.clone(),
                        text,
                    );
                    painter.text(
                        at(header, value_right + column * 2.0),
                        egui::Align2::RIGHT_CENTER,
                        "最大",
                        font,
                        text,
                    );
                }
                for (name, unit, hex, color) in rows {
                    let rect = row(ui, 30.0, None);
                    let painter = ui.painter();
                    painter.rect_filled(
                        egui::Rect::from_center_size(at(rect, 9.0), egui::vec2(8.0, 8.0)),
                        2.0,
                        color,
                    );
                    let galley = painter.layout_no_wrap(
                        name.clone(),
                        egui::FontId::proportional(13.0),
                        text,
                    );
                    let clip = egui::Rect::from_min_size(
                        egui::pos2(rect.left() + 18.0, rect.top()),
                        egui::vec2(name_width - 6.0, rect.height()),
                    );
                    painter.with_clip_rect(clip).galley(
                        egui::pos2(clip.left(), rect.center().y - galley.size().y / 2.0),
                        galley,
                        text,
                    );
                    match stats.get(&name) {
                        Some(&(last, low, high, count)) => {
                            painter.text(
                                at(rect, value_right),
                                egui::Align2::RIGHT_CENTER,
                                with_unit(&display_value(last, hex), &unit),
                                egui::FontId::monospace(14.0),
                                text,
                            );
                            {
                                for (offset, value) in [(1.0, low), (2.0, high)] {
                                    painter.text(
                                        at(rect, value_right + column * offset),
                                        egui::Align2::RIGHT_CENTER,
                                        display_value(value, hex),
                                        egui::FontId::monospace(12.0),
                                        muted,
                                    );
                                }
                            }
                            ui.interact(
                                rect,
                                ui.id().with(("plot-row", &name)),
                                egui::Sense::hover(),
                            )
                            .on_hover_text(format!("所选时间范围内 {count} 个数据点"));
                        }
                        None => {
                            painter.text(
                                at(rect, value_right),
                                egui::Align2::RIGHT_CENTER,
                                "—",
                                egui::FontId::monospace(14.0),
                                muted,
                            );
                        }
                    }
                }
            });
    }
}

fn seconds_of_day(at: NaiveDateTime) -> f64 {
    let time = at.time();
    time.num_seconds_from_midnight() as f64 + time.nanosecond().min(999_999_999) as f64 / 1e9
}

/// `HH:MM:SS`；`millis` 时追加毫秒。24:00:00 表示当天结束
fn format_clock(seconds: f64, millis: bool) -> String {
    let total = (seconds.clamp(0.0, DAY) * 1000.0).round() as u64;
    let (hours, minutes, secs, ms) = (
        total / 3_600_000,
        total / 60_000 % 60,
        total / 1000 % 60,
        total % 1000,
    );
    if millis {
        format!("{hours:02}:{minutes:02}:{secs:02}.{ms:03}")
    } else {
        format!("{hours:02}:{minutes:02}:{secs:02}")
    }
}

/// 解析 `HH:MM`、`HH:MM:SS` 或 `HH:MM:SS.mmm`（全角冒号同样可用）
fn parse_clock(text: &str) -> Option<f64> {
    let normalized = text.trim().replace('：', ":");
    let parts: Vec<&str> = normalized.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let hours: u32 = parts[0].parse().ok()?;
    let minutes: u32 = parts[1].parse().ok()?;
    let seconds: f64 = match parts.get(2) {
        Some(value) => value.parse().ok()?,
        None => 0.0,
    };
    if minutes >= 60 || !(0.0..60.0).contains(&seconds) {
        return None;
    }
    let total = hours as f64 * 3600.0 + minutes as f64 * 60.0 + seconds;
    (total <= DAY).then_some(total)
}

/// 时间轴刻度：在 0.1 秒到 3 小时之间选取整齐的步长
fn time_steps(input: egui_plot::GridInput) -> [f64; 3] {
    const STEPS: [f64; 16] = [
        0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0,
        3600.0, 10800.0,
    ];
    // 三级刻度依次拉开约 4 倍与 16 倍，最大一级才显示时间标签，避免文字重叠
    let pick = |factor: f64| {
        STEPS
            .iter()
            .copied()
            .find(|step| *step >= input.base_step_size * factor)
            .unwrap_or(STEPS[STEPS.len() - 1])
    };
    [pick(1.0), pick(4.0), pick(16.0)]
}

/// 每个像素列保留首、尾、最小、最大点，按时间顺序输出
fn downsample(points: &[[f64; 2]], start: f64, end: f64, columns: usize) -> Vec<[f64; 2]> {
    if points.len() <= columns * 4 {
        return points.to_vec();
    }
    let width = (end - start).max(f64::EPSILON) / columns as f64;
    let bucket = |time: f64| ((time - start) / width).floor();
    let mut output = Vec::with_capacity(columns * 4);
    let mut index = 0;
    while index < points.len() {
        let current = bucket(points[index][0]);
        let (first, mut low, mut high) = (index, index, index);
        while index < points.len() && bucket(points[index][0]) == current {
            if points[index][1] < points[low][1] {
                low = index;
            }
            if points[index][1] > points[high][1] {
                high = index;
            }
            index += 1;
        }
        let mut picks = [first, low, high, index - 1];
        picks.sort_unstable();
        let mut previous = usize::MAX;
        for pick in picks {
            if pick != previous {
                output.push(points[pick]);
                previous = pick;
            }
        }
    }
    output
}

/// `date` 与一天内秒数合成完整时间戳，格式与日志时间戳一致，供 CSV 导出/导入互认
fn timestamp(date: NaiveDate, seconds: f64) -> String {
    let millis = (seconds.clamp(0.0, DAY - 0.001) * 1000.0).round() as u32;
    let time = NaiveTime::from_num_seconds_from_midnight_opt(millis / 1000, (millis % 1000) * 1_000_000)
        .unwrap_or_default();
    NaiveDateTime::new(date, time)
        .format("%Y-%m-%d %H:%M:%S%.3f")
        .to_string()
}

/// 读取由 `export_csv` 导出（或手工整理）的 CSV：首列 `time`，其余列为字段名，按行解析为数据集
fn parse_csv_file(path: &Path) -> Result<History, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("读取 CSV 失败：{error}"))?;
    let mut lines = text.lines();
    let header = lines.next().ok_or("CSV 文件为空")?;
    let mut columns = header.split(',');
    if columns.next().map(str::trim) != Some("time") {
        return Err("CSV 第一列需为 time".into());
    }
    let names: Vec<String> = columns.map(|name| name.trim().to_owned()).collect();
    if names.is_empty() {
        return Err("CSV 中没有数据列".into());
    }
    let mut data = Dataset::default();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(',');
        let Some(Ok(at)) = fields
            .next()
            .map(|stamp| NaiveDateTime::parse_from_str(stamp.trim(), "%Y-%m-%d %H:%M:%S%.3f"))
        else {
            continue;
        };
        match data.date {
            None => data.date = Some(at.date()),
            Some(date) if date != at.date() => continue,
            Some(_) => {}
        }
        let time = seconds_of_day(at);
        let mut records = 0;
        for (name, value) in names.iter().zip(fields) {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            if let Ok(value) = value.parse::<f64>()
                && value.is_finite()
            {
                data.push(name, time, value);
                records += 1;
            }
        }
        data.mark(time, records);
    }
    if data.date.is_none() {
        return Err("CSV 中没有有效的数据行".into());
    }
    Ok(History {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: path.to_path_buf(),
        data,
    })
}

/// 读取 Z_COM 日志，按 `← HEX:` 行还原接收字节并以该包的时间戳解析
fn parse_log_file(path: &Path, parser: &mut Parser) -> Result<History, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("读取日志失败：{error}"))?;
    let mut data = Dataset::default();
    parse_log(&String::from_utf8_lossy(&bytes), parser, &mut data);
    if data.date.is_none() {
        return Err("文件中没有 Z_COM 日志格式的接收数据".into());
    }
    Ok(History {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: path.to_path_buf(),
        data,
    })
}

fn parse_log(text: &str, parser: &mut Parser, data: &mut Dataset) {
    let mut current: Option<NaiveDateTime> = None;
    for line in text.lines() {
        if let Some(at) = line
            .strip_prefix('[')
            .and_then(|rest| rest.get(..23))
            .and_then(|stamp| NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S%.3f").ok())
        {
            current = Some(at);
            continue;
        }
        let (Some(hex), Some(at)) = (line.trim_start().strip_prefix("← HEX:"), current) else {
            continue;
        };
        // 只绘制一天：以文件中第一条接收数据的日期为准
        match data.date {
            None => data.date = Some(at.date()),
            Some(date) if date != at.date() => continue,
            Some(_) => {}
        }
        let bytes: Vec<u8> = hex
            .split_whitespace()
            .filter_map(|byte| u8::from_str_radix(byte, 16).ok())
            .collect();
        data.ingest(parser, &bytes, seconds_of_day(at));
    }
}

/// 曲线与表格共用的配色，按字段在规则中的顺序分配
fn series_color(index: usize) -> Color32 {
    const PALETTE: [Color32; 10] = [
        Color32::from_rgb(0x1f, 0x6f, 0xeb),
        Color32::from_rgb(0xd9, 0x48, 0x2b),
        Color32::from_rgb(0x18, 0x79, 0x4e),
        Color32::from_rgb(0xb1, 0x5c, 0x00),
        Color32::from_rgb(0x6f, 0x42, 0xc1),
        Color32::from_rgb(0x00, 0x8b, 0x8b),
        Color32::from_rgb(0xc2, 0x18, 0x5b),
        Color32::from_rgb(0x5f, 0x6b, 0x73),
        Color32::from_rgb(0x8a, 0x9a, 0x00),
        Color32::from_rgb(0x35, 0x69, 0xb8),
    ];
    PALETTE[index % PALETTE.len()]
}

fn trim_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        let text = format!("{value:.6}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// 十六进制字段显示原进制并附带十进制
fn display_value(value: f64, hex: bool) -> String {
    if hex {
        format!("0x{:X} ({})", value as i64, value as i64)
    } else {
        trim_number(value)
    }
}

fn with_unit(value: &str, unit: &str) -> String {
    if unit.is_empty() {
        value.to_owned()
    } else {
        format!("{value} {unit}")
    }
}

fn literal(value: &str, same_line_spaces: bool) -> String {
    let value = value
        .replace("\\r\\n", "\n")
        .replace("\\r", "\n")
        .replace("\\n", "\n")
        .replace("␍␊", "\n")
        .replace(['␍', '␊'], "\n");
    let mut output = String::new();
    let mut space = false;
    for character in value.chars() {
        if character == '\n' {
            output.push_str("\\r?\\n");
            space = false;
        } else if character.is_whitespace() {
            if !space {
                output.push_str(if same_line_spaces {
                    r"[^\S\r\n]*"
                } else {
                    r"\s*"
                });
            }
            space = true;
        } else {
            output.push_str(&regex::escape(&character.to_string()));
            space = false;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashed_gaps_keep_solid_samples_separate() {
        let points = [[0.0, 1.0], [1.0, 2.0], [2.0, 3.0], [40.0, 4.0], [41.0, 5.0], [42.0, 6.0]];
        assert_eq!(gap_threshold(&points), 5.0);
        let segments = line_segments(&points, gap_threshold(&points));
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0], (points[..3].to_vec(), false));
        assert_eq!(segments[1], (vec![points[2], points[3]], true));
        assert_eq!(segments[2], (points[3..].to_vec(), false));
        assert_eq!(reading_at(&points, 20.0), None);
        assert_eq!(reading_at(&points, 41.0), Some(points[4]));
    }

    #[test]
    fn scale_config_and_nearest_reading_keep_raw_data() {
        let mut config = crate::models::AppConfig::default();
        config.plot_scales.insert("电压".into(), 0.01);
        let restored: crate::models::AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.plot_scales["电压"], 0.01);
        assert_eq!(
            nearest_at(&[[10.0, 3300.0], [20.0, 3400.0]], 18.0),
            Some([20.0, 3400.0])
        );
    }

    #[test]
    fn saved_rules_keep_disabled_history_out_of_active_parser() {
        let rules = vec![
            SavedRule {
                enabled: true,
                pattern: "a={温度}".into(),
            },
            SavedRule {
                enabled: false,
                pattern: "b={电压}".into(),
            },
        ];
        let restored: Vec<SavedRule> =
            serde_json::from_str(&serde_json::to_string(&rules).unwrap()).unwrap();
        assert_eq!(restored, rules);
        assert_eq!(active_template(&restored), "a={温度}");
        assert_eq!(
            Parser::compile(&active_template(&restored))
                .unwrap()
                .rules
                .len(),
            1
        );
        assert_eq!(legacy_rules("a={温度}\nb={电压}").len(), 2);
    }

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.3f").unwrap()
    }

    fn plot(template: &str) -> NativePlot {
        let mut plot = NativePlot {
            template: template.into(),
            ..Default::default()
        };
        plot.compile(None).unwrap();
        plot
    }

    #[test]
    fn waits_for_complete_split_packets() {
        let mut plot = plot(r"temp={温度},hex={寄存器:hex0x}\r\n");
        plot.consume(b"temp=12", at("2026-10-13 10:00:00.000"));
        assert!(plot.live.series.is_empty());
        plot.consume(b"3,hex=0xFF\r\n", at("2026-10-13 10:00:01.500"));
        assert_eq!(plot.live.series["温度"][0], [36001.5, 123.0]);
        assert_eq!(plot.live.series["寄存器"][0][1], 255.0);
    }

    #[test]
    fn matches_context_without_outputting_ignored_fields() {
        let mut parser = Parser::compile(
            r"fan_smoke_pwm={_:int} fan_smoke_rpm={转速:int:rpm} fan_smoke_current={_}mA\r\n",
        )
        .unwrap();
        assert_eq!(parser.fields.len(), 1);
        let mut values = Vec::new();
        let mut emit = |field: &Field, value| {
            assert_eq!(field.name, "转速");
            assert_eq!(field.unit, "rpm");
            values.push(value);
        };
        assert_eq!(parser.feed(b"fan_smoke_rpm=9999\r\n", &mut emit), 0);
        assert_eq!(
            parser.feed(
                b"fan_smoke_pwm=1000\r\nfan_smoke_rpm=9998 fan_smoke_current=202.9mA\r\n",
                &mut emit,
            ),
            0
        );
        assert_eq!(
            parser.feed(b"fan_smoke_pwm=1000 fan_smoke_rpm=35", &mut emit),
            0
        );
        assert_eq!(
            parser.feed(b"89 fan_smoke_current=202.9mA\r\n", &mut emit),
            1
        );
        assert_eq!(
            parser.feed(
                b"fan_smoke_pwm=1200\tfan_smoke_rpm=3601 fan_smoke_current=198.3mA\r\n",
                &mut emit,
            ),
            1
        );
        assert_eq!(values, [3589.0, 3601.0]);
    }

    #[test]
    fn live_data_restarts_on_new_day() {
        let mut plot = plot("v={v}\\n");
        plot.consume(b"v=1\n", at("2026-10-13 23:59:59.000"));
        plot.consume(b"v=2\n", at("2026-10-14 00:00:01.000"));
        assert_eq!(plot.live.series["v"], vec![[1.0, 2.0]]);
        assert_eq!(plot.live.date, NaiveDate::from_ymd_opt(2026, 10, 14));
    }

    #[test]
    fn rejects_invalid_rules_without_replacing_previous() {
        let mut plot = plot("x={value}");
        plot.template = "x={ :int}".into();
        assert!(plot.compile(None).is_err());
        plot.template = "x={a:bogus:V}".into();
        assert!(plot.compile(None).is_err());
        assert_eq!(plot.parser.rules.len(), 1);
    }

    #[test]
    fn parses_units_and_summarizes_selected_range() {
        let mut plot = plot("t={温度:℃},v={电压:int:mV},r={寄存器:hex0x}\\r\\nt2={温度}\\r\\n");
        let units: Vec<_> = plot
            .parser
            .fields
            .iter()
            .map(|field| (field.name.as_str(), field.unit.as_str()))
            .collect();
        assert_eq!(units, [("温度", "℃"), ("电压", "mV"), ("寄存器", "")]);
        plot.consume(b"t=25.5,v=3300,r=0x1F\r\n", at("2026-10-13 08:00:00.000"));
        plot.consume(b"t2=20.25\r\n", at("2026-10-13 09:00:00.000"));
        plot.consume(b"t2=30\r\n", at("2026-10-13 10:00:00.000"));
        plot.range = (8.0 * 3600.0, 9.5 * 3600.0);
        let rows = plot.summary().clone();
        assert_eq!(rows["温度"], (20.25, 20.25, 25.5, 2));
        assert_eq!(
            with_unit(&display_value(rows["电压"].0, false), plot.unit("电压")),
            "3300 mV"
        );
        assert_eq!(display_value(rows["寄存器"].0, true), "0x1F (31)");
    }

    #[test]
    fn imports_log_using_packet_timestamps() {
        let log = "[2026-10-12 16:05:02.100] 串口 COM5 已连接\n\
[2026-10-12 16:05:03.250]\n ← HEX: 61 72 6D 5F 76 6F 6C 74 61 67 65 3D 34 38 33\n ← ASCII: arm_voltage=483\n\
[2026-10-12 16:05:03.300]\n ← HEX: 32 31 28 6D 56 29 0D 0A\n ← ASCII: 21(mV)␍␊\n\
[2026-10-12 16:05:04.000]\n → HEX: 61 72 6D 5F 76 6F 6C 74 61 67 65 3D 31 0D 0A\n → ASCII: arm_voltage=1␍␊\n";
        let mut parser = Parser::compile("arm_voltage={臂电压:int:mV}(mV)").unwrap();
        let mut data = Dataset::default();
        parse_log(log, &mut parser, &mut data);
        assert_eq!(data.date, NaiveDate::from_ymd_opt(2026, 10, 12));
        // 跨包的报文在后一包的时刻完成解析；发送方向不参与
        assert_eq!(data.series["臂电压"], vec![[57903.3, 48321.0]]);
        assert_eq!(data.minutes[16 * 60 + 5], 1);
    }

    #[test]
    fn csv_export_import_round_trip_keeps_sparse_columns() {
        let mut plot = plot("t={温度},v={电压}\\r\\n\nt2={温度}\\r\\n");
        plot.consume(b"t=25.5,v=3300\r\n", at("2026-10-13 08:00:00.000"));
        plot.consume(b"t2=26\r\n", at("2026-10-13 08:00:01.000"));
        let (date, csv) = plot.build_csv().unwrap();
        assert_eq!(date, NaiveDate::from_ymd_opt(2026, 10, 13).unwrap());
        let mut lines = csv.lines();
        assert_eq!(lines.next().unwrap(), "time,温度,电压");
        assert_eq!(
            lines.next().unwrap(),
            "2026-10-13 08:00:00.000,25.5,3300"
        );
        // 第二行只有温度字段，电压列留空
        assert_eq!(lines.next().unwrap(), "2026-10-13 08:00:01.000,26,");
        assert!(lines.next().is_none());

        let dir = std::env::temp_dir().join(format!("z_com_csv_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plot.csv");
        std::fs::write(&path, &csv).unwrap();
        let history = parse_csv_file(&path).unwrap();
        assert_eq!(history.data.date, Some(date));
        assert_eq!(history.data.series["温度"], vec![[28800.0, 25.5], [28801.0, 26.0]]);
        assert_eq!(history.data.series["电压"], vec![[28800.0, 3300.0]]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn csv_import_rejects_bad_header_and_empty_dataset() {
        let dir = std::env::temp_dir().join(format!("z_com_csv_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad_header = dir.join("bad_header.csv");
        std::fs::write(&bad_header, "温度,电压\n25,3300\n").unwrap();
        assert!(parse_csv_file(&bad_header).is_err());
        let empty = dir.join("empty.csv");
        std::fs::write(&empty, "time,温度\n").unwrap();
        assert!(parse_csv_file(&empty).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clock_round_trip_and_downsample_keeps_peaks() {
        assert_eq!(parse_clock("08:30"), Some(30600.0));
        assert_eq!(parse_clock("23：59：59.5"), Some(86399.5));
        assert_eq!(parse_clock("24:00:00"), Some(DAY));
        assert_eq!(parse_clock("12:60"), None);
        assert_eq!(format_clock(30600.25, true), "08:30:00.250");
        let points: Vec<[f64; 2]> = (0..10_000)
            .map(|index| [index as f64, if index == 5_000 { 99.0 } else { 0.0 }])
            .collect();
        let reduced = downsample(&points, 0.0, 10_000.0, 100);
        assert!(reduced.len() <= 400);
        assert!(reduced.iter().any(|point| point[1] == 99.0));
    }
}
