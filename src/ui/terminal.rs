use eframe::egui::{text::LayoutJob, Color32, FontId, Stroke, TextFormat};

/// 接收区片段样式，颜色与原 WebView 版本的 CSS 保持一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Timestamp,
    Arrow,
    HexLabel,
    AsciiLabel,
    /// 报文内容；仅此类片段解析 ANSI 转义序列
    Data,
    EventMarker,
    Connected,
    Disconnected,
    Error,
    Warning,
    Peer,
    Info,
}

impl Style {
    fn from_cache(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Timestamp,
            1 => Self::Arrow,
            2 => Self::HexLabel,
            3 => Self::AsciiLabel,
            4 => Self::Data,
            5 => Self::EventMarker,
            6 => Self::Connected,
            7 => Self::Disconnected,
            8 => Self::Error,
            9 => Self::Warning,
            10 => Self::Peer,
            11 => Self::Info,
            _ => return None,
        })
    }

    /// 原版 CSS 中 font-weight ≥ 600 的片段
    fn bold(self) -> bool {
        !matches!(self, Self::Data)
    }

    fn color(self) -> Color32 {
        match self {
            Self::Timestamp => Color32::from_rgb(0x00, 0x8b, 0x8b),
            Self::Arrow => Color32::from_rgb(0x1f, 0x6f, 0xeb),
            Self::HexLabel => Color32::from_rgb(0xb1, 0x5c, 0x00),
            Self::AsciiLabel | Self::Connected => Color32::from_rgb(0x18, 0x79, 0x4e),
            Self::Data => Color32::from_rgb(0x20, 0x20, 0x20),
            Self::EventMarker => Color32::from_rgb(0x6b, 0x72, 0x80),
            Self::Disconnected | Self::Info => Color32::from_rgb(0x5f, 0x6b, 0x73),
            Self::Error => Color32::from_rgb(0xb4, 0x23, 0x18),
            Self::Warning => Color32::from_rgb(0xa1, 0x5c, 0x00),
            Self::Peer => Color32::from_rgb(0x6f, 0x42, 0xc1),
        }
    }
}

/// 接收区的一行，由带样式的片段组成。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Line {
    spans: Vec<(Style, String)>,
}

impl Line {
    fn span(mut self, style: Style, text: impl Into<String>) -> Self {
        self.spans.push((style, text.into()));
        self
    }

    #[cfg(test)]
    pub(crate) fn data(text: &str) -> Self {
        Self::default().span(Style::Data, text)
    }

    fn spans_from(mut self, other: Line) -> Self {
        self.spans.extend(other.spans);
        self
    }

    /// 去除 ANSI 序列后的纯文本，字符位置与 `layout` 结果一致，用于选区与复制。
    pub(crate) fn plain(&self) -> String {
        layout(self, false).text
    }

    /// 将一行编码为缓存文件记录。缓存保留样式片段，读回后仍可按当前 ANSI 设置绘制。
    pub(crate) fn cache_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(
            4 + self
                .spans
                .iter()
                .map(|(_, text)| 5 + text.len())
                .sum::<usize>(),
        );
        bytes.extend_from_slice(&(self.spans.len() as u32).to_le_bytes());
        for (style, text) in &self.spans {
            bytes.push(*style as u8);
            bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
        bytes
    }

    pub(crate) fn from_cache_bytes(bytes: &[u8]) -> Option<Self> {
        let mut cursor = 0usize;
        let count = read_u32(bytes, &mut cursor)? as usize;
        if count > bytes.len().saturating_sub(4) / 5 {
            return None;
        }
        let mut spans = Vec::with_capacity(count);
        for _ in 0..count {
            let style = Style::from_cache(*bytes.get(cursor)?)?;
            cursor += 1;
            let length = read_u32(bytes, &mut cursor)? as usize;
            let end = cursor.checked_add(length)?;
            let text = String::from_utf8(bytes.get(cursor..end)?.to_vec()).ok()?;
            cursor = end;
            spans.push((style, text));
        }
        (cursor == bytes.len()).then_some(Self { spans })
    }
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> Option<u32> {
    let end = cursor.checked_add(4)?;
    let value = u32::from_le_bytes(bytes.get(*cursor..end)?.try_into().ok()?);
    *cursor = end;
    Some(value)
}

/// 原版 ASCII 模式续行缩进宽度，等于 `[HH:MM:SS.mmm] ← ASCII: ` 的长度。
const ASCII_PREFIX_WIDTH: usize = 24;

pub(crate) fn event_line(timestamp: &str, kind: &str, message: &str) -> Line {
    let (style, label) = match kind {
        "connected" => (Style::Connected, "连接"),
        "disconnected" => (Style::Disconnected, "断开"),
        "error" => (Style::Error, "错误"),
        "warning" => (Style::Warning, "警告"),
        "peer" => (Style::Peer, "客户端"),
        _ => (Style::Info, "提示"),
    };
    Line::default()
        .span(Style::Timestamp, format!("[{timestamp}]"))
        .span(Style::Data, " ")
        .span(Style::EventMarker, "◆")
        .span(Style::Data, " ")
        .span(style, format!("{label}: {message}"))
}

pub(crate) fn data_lines(
    timestamp: &str,
    received: bool,
    bytes: &[u8],
    mode: &str,
    ansi: bool,
) -> Vec<Line> {
    let arrow = if received { "←" } else { "→" };
    let stamp = format!("[{timestamp}]");
    let hex = || {
        bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let prefix = |label_style: Style, label: &str| {
        Line::default()
            .span(Style::Arrow, arrow)
            .span(Style::Data, " ")
            .span(label_style, label)
            .span(Style::Data, " ")
    };
    match mode {
        "HEX" => vec![Line::default()
            .span(Style::Timestamp, stamp)
            .span(Style::Data, " ")
            .spans_from(prefix(Style::HexLabel, "HEX:"))
            .span(Style::Data, hex())],
        "MIXED" => {
            let mut lines = vec![
                Line::default().span(Style::Timestamp, stamp),
                prefix(Style::HexLabel, "HEX:").span(Style::Data, hex()),
            ];
            for (index, content) in split_lines(&display_ascii(bytes, ansi))
                .into_iter()
                .enumerate()
            {
                lines.push(if index == 0 {
                    prefix(Style::AsciiLabel, "ASCII:").span(Style::Data, content)
                } else {
                    Line::default().span(Style::Data, content)
                });
            }
            lines
        }
        _ => split_lines(&display_ascii(bytes, true))
            .into_iter()
            .enumerate()
            .map(|(index, content)| {
                if index == 0 {
                    Line::default()
                        .span(Style::Timestamp, stamp.clone())
                        .span(Style::Data, " ")
                        .spans_from(prefix(Style::AsciiLabel, "ASCII:"))
                        .span(Style::Data, content)
                } else {
                    Line::default()
                        .span(Style::Data, " ".repeat(ASCII_PREFIX_WIDTH))
                        .span(Style::Data, content)
                }
            })
            .collect(),
    }
}

/// 控制字符显示为 Unicode 控制图符（␍␊ 等），LF 之后换行；`retain_escape` 时保留 ESC 供 ANSI 解析。
fn display_ascii(bytes: &[u8], retain_escape: bool) -> String {
    let mut output = String::with_capacity(bytes.len());
    for byte in bytes {
        match *byte {
            0x1b if retain_escape => output.push('\u{1b}'),
            0..=0x1f => {
                output.push(char::from_u32(0x2400 + u32::from(*byte)).unwrap());
                if *byte == b'\n' {
                    output.push('\n');
                }
            }
            0x20..=0x7e => output.push(char::from(*byte)),
            0x7f => output.push('␡'),
            _ => output.push_str(&format!("\\x{byte:02x}")),
        }
    }
    output
}

fn split_lines(content: &str) -> Vec<String> {
    let mut lines: Vec<String> = content.split('\n').map(str::to_owned).collect();
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

pub(crate) fn layout(line: &Line, ansi: bool) -> LayoutJob {
    layout_job(&line.spans, ansi, false)
}

/// 一行拆成两段排版：前缀（时间戳、箭头、标签或续行缩进）与正文（最后一个片段）。
/// 正文单独按剩余宽度换行，使自动换行的续行对齐到正文列（悬挂缩进）。
pub(crate) struct Parts {
    pub prefix: LayoutJob,
    pub body: LayoutJob,
    /// 粗体叠加层，字形位置与 `prefix` / `body` 完全一致，仅粗体片段可见。
    /// 等宽字体的粗体字宽不同会破坏对齐，因此以偏移重绘模拟原版的 font-weight。
    pub prefix_bold: LayoutJob,
    pub body_bold: LayoutJob,
}

pub(crate) fn layout_parts(line: &Line, ansi: bool) -> Parts {
    let split = line.spans.len().saturating_sub(1);
    let (prefix, body) = line.spans.split_at(split);
    let mut parts = Parts {
        prefix: layout_job(prefix, ansi, false),
        body: layout_job(body, ansi, false),
        prefix_bold: layout_job(prefix, ansi, true),
        body_bold: layout_job(body, ansi, true),
    };
    // 终端式换行：排满整行再折行，避免长单词前出现孤立的 `[`
    for job in [&mut parts.body, &mut parts.body_bold] {
        job.wrap.break_anywhere = true;
    }
    parts
}

fn layout_job(spans: &[(Style, String)], ansi: bool, overlay: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    for (style, text) in spans {
        let format = TextFormat {
            font_id: FontId::monospace(12.5),
            color: style.color(),
            line_height: Some(18.0),
            ..Default::default()
        };
        let first = job.sections.len();
        if *style == Style::Data {
            append_ansi(&mut job, text, format, ansi);
        } else {
            job.append(text, 0.0, format);
        }
        if overlay && !style.bold() {
            for section in &mut job.sections[first..] {
                section.format.color = Color32::TRANSPARENT;
                section.format.background = Color32::TRANSPARENT;
                section.format.underline = Stroke::NONE;
            }
        } else if overlay {
            for section in &mut job.sections[first..] {
                section.format.background = Color32::TRANSPARENT;
            }
        }
    }
    job
}

fn append_ansi(job: &mut LayoutJob, text: &str, base: TextFormat, ansi: bool) {
    let mut format = base.clone();
    let mut remaining = text;
    while let Some(position) = remaining.find('\u{1b}') {
        if position > 0 {
            job.append(&remaining[..position], 0.0, format.clone());
        }
        remaining = &remaining[position + 1..];
        if let Some(sequence) = remaining.strip_prefix('[') {
            if let Some(end) = sequence.find(|character: char| ('@'..='~').contains(&character)) {
                if ansi && sequence.as_bytes()[end] == b'm' {
                    apply_sgr(&sequence[..end], &base, &mut format);
                }
                remaining = &sequence[end + 1..];
                continue;
            }
        }
        job.append("␛", 0.0, format.clone());
    }
    if !remaining.is_empty() {
        job.append(remaining, 0.0, format);
    }
}

fn apply_sgr(parameters: &str, base: &TextFormat, format: &mut TextFormat) {
    let codes: Vec<u16> = parameters
        .split(';')
        .map(|value| value.parse().unwrap_or(0))
        .collect();
    let mut index = 0;
    while index < codes.len() {
        let code = codes[index];
        match code {
            0 => *format = base.clone(),
            1 => format.extra_letter_spacing = 0.3,
            22 => format.extra_letter_spacing = 0.0,
            4 => format.underline = Stroke::new(1.0_f32, format.color),
            24 => format.underline = Stroke::NONE,
            30..=37 => format.color = color(code - 30),
            90..=97 => format.color = color(code - 90 + 8),
            40..=47 => format.background = color(code - 40),
            100..=107 => format.background = color(code - 100 + 8),
            39 => format.color = base.color,
            49 => format.background = Color32::TRANSPARENT,
            38 | 48 => {
                let parsed = if codes.get(index + 1) == Some(&5) {
                    codes
                        .get(index + 2)
                        .filter(|value| **value <= 255)
                        .map(|value| (color(*value), 2))
                } else if codes.get(index + 1) == Some(&2)
                    && codes
                        .get(index + 2..index + 5)
                        .is_some_and(|values| values.iter().all(|value| *value <= 255))
                {
                    Some((
                        Color32::from_rgb(
                            codes[index + 2] as u8,
                            codes[index + 3] as u8,
                            codes[index + 4] as u8,
                        ),
                        4,
                    ))
                } else {
                    None
                };
                if let Some((color, consumed)) = parsed {
                    if code == 38 {
                        format.color = color;
                    } else {
                        format.background = color;
                    }
                    index += consumed;
                }
            }
            _ => {}
        }
        index += 1;
    }
}

fn color(index: u16) -> Color32 {
    let palette = [
        0x20252b, 0xc83f49, 0x3c884e, 0xa87500, 0x3569b8, 0x8a55a3, 0x147d86, 0xd9dde2, 0x6b7280,
        0xff6b74, 0x62b875, 0xe0b43c, 0x6495e5, 0xb981cf, 0x35aab5, 0xffffff,
    ];
    if index < 16 {
        let value = palette[index as usize];
        return Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8);
    }
    if index < 232 {
        let levels = [0, 95, 135, 175, 215, 255];
        let value = index - 16;
        return Color32::from_rgb(
            levels[(value / 36) as usize],
            levels[(value / 6 % 6) as usize],
            levels[(value % 6) as usize],
        );
    }
    Color32::from_gray((8 + (index.min(255) - 232) * 10) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_true_color_and_strips_controls_for_copy() {
        let line = Line::data("\u{1b}[38;2;1;2;3mhello\u{1b}[0m");
        assert_eq!(line.plain(), "hello");
        assert_eq!(
            layout(&line, true).sections[0].format.color,
            Color32::from_rgb(1, 2, 3)
        );
        assert_eq!(Line::data("bad\u{1b}[").plain(), "bad␛[");
    }

    #[test]
    fn received_brackets_keep_data_color() {
        let lines = data_lines(
            "15:00:22.863",
            true,
            b"start\r\n[  0.001][a.c]\r\n",
            "ASCII",
            false,
        );
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].plain(), "[15:00:22.863] ← ASCII: start␍␊");
        assert_eq!(
            lines[1].plain(),
            format!("{}[  0.001][a.c]␍␊", " ".repeat(24))
        );
        assert!(lines[1]
            .spans
            .iter()
            .all(|(style, _)| *style == Style::Data));
    }

    #[test]
    fn prefix_and_body_split_matches_plain_text() {
        let mut lines = data_lines("10:00:00.000", true, b"head
next line", "ASCII", true);
        lines.push(event_line("10:00:00.000", "error", "boom"));
        for line in &lines {
            let parts = layout_parts(line, true);
            assert_eq!(format!("{}{}", parts.prefix.text, parts.body.text), line.plain());
            assert!(parts.body.wrap.break_anywhere);
        }
        assert_eq!(layout_parts(&lines[0], true).body.text, "head␊");
        assert_eq!(layout_parts(&lines[1], true).prefix.text, " ".repeat(24));
    }

    #[test]
    fn mixed_and_event_lines_match_original_layout() {
        let lines = data_lines("10:00:00.000", false, b"A\nB", "MIXED", false);
        let plain: Vec<_> = lines.iter().map(Line::plain).collect();
        assert_eq!(
            plain,
            ["[10:00:00.000]", "→ HEX: 41 0A 42", "→ ASCII: A␊", "B"]
        );
        let event = event_line("10:00:00.000", "connected", "串口 COM5 已连接");
        assert_eq!(event.plain(), "[10:00:00.000] ◆ 连接: 串口 COM5 已连接");
        assert_eq!(event.spans.last().unwrap().0, Style::Connected);
    }
}
