use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::{
    Item, SECONDARY_COLOR, TOOL_RUNNING_COLOR, ToolRow, ToolState, markdown::AnswerPart, truncate,
};

const WRAP: Wrap = Wrap { trim: false };

#[derive(Default)]
pub(super) struct ConversationLayout {
    width: u16,
    lines: Vec<Line<'static>>,
    // Exclusive wrapped row offsets for the logical lines.
    line_ends: Vec<usize>,
    item_starts: Vec<usize>,
    scroll_top: Option<usize>,
    top: usize,
    max_top: usize,
}

impl ConversationLayout {
    pub(super) fn invalidate_from(&mut self, item_index: usize) {
        if let Some(&line_index) = self.item_starts.get(item_index) {
            let first = self
                .item_starts
                .partition_point(|start| *start < line_index);
            self.item_starts.truncate(first);
            self.lines.truncate(line_index);
            self.line_ends.truncate(line_index);
        }
    }

    pub(super) fn update(&mut self, width: u16, items: &[Item]) {
        if width != self.width {
            self.invalidate_from(0);
            self.width = width;
        }
        while let Some(item) = items.get(self.item_starts.len()) {
            let index = self.item_starts.len();
            let start = self.lines.len();
            let previous = index.checked_sub(1).map(|index| &items[index]);
            let end = if is_completed_read(item) {
                index
                    + items[index..]
                        .iter()
                        .take_while(|item| is_completed_read(item))
                        .count()
            } else {
                index + 1
            };
            self.item_starts.resize(end, start);
            if end > index + 1 {
                add_gap(&mut self.lines, previous, item);
                let Item::Tool(tool) = item else {
                    unreachable!()
                };
                let mut summary = items[index..end]
                    .iter()
                    .filter_map(|item| match item {
                        Item::Tool(tool) => Some(tool.summary.as_str()),
                        _ => None,
                    })
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(", ");
                if end - index > 3 {
                    summary.push_str(&format!(" +{}", end - index - 3));
                }
                self.lines.push(tool_line(tool, &summary, width));
            } else {
                append_item_lines(&mut self.lines, item, previous, width);
            }

            let mut row = self.line_ends.last().copied().unwrap_or(0);
            for line in &self.lines[start..] {
                row += Paragraph::new(line.clone()).wrap(WRAP).line_count(width);
                self.line_ends.push(row);
            }
        }
    }

    pub(super) fn follow_end(&mut self) {
        self.scroll_top = None;
    }

    pub(super) fn scroll(&mut self, rows: isize) -> bool {
        let pending_top = self.scroll_top.unwrap_or(self.max_top).min(self.max_top);
        let top = pending_top.saturating_add_signed(-rows).min(self.max_top);
        self.scroll_top = (top < self.max_top).then_some(top);
        top != pending_top
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        thinking: bool,
    ) -> Option<Position> {
        if area.is_empty() {
            return None;
        }
        let height = usize::from(area.height);
        let content_rows = self.line_ends.last().copied().unwrap_or(0);
        let thinking_row = thinking.then(|| content_rows + usize::from(content_rows > 0));
        let total_rows = thinking_row.map_or(content_rows, |row| row + 1);
        self.max_top = total_rows.saturating_sub(height);
        self.top = self.scroll_top.unwrap_or(self.max_top).min(self.max_top);
        let bottom = (self.top + height).min(content_rows);

        // Seek to the first logical line in the viewport, then let Paragraph wrap those lines.
        if self.top < bottom {
            let first = self.line_ends.partition_point(|end| *end <= self.top);
            let last = self.line_ends.partition_point(|end| *end < bottom);
            let rows_before_first = first
                .checked_sub(1)
                .map_or(0, |index| self.line_ends[index]);
            let scroll = u16::try_from(self.top - rows_before_first).unwrap_or(u16::MAX);
            let text = Text::from(self.lines[first..=last].to_vec());
            frame.render_widget(Paragraph::new(text).wrap(WRAP).scroll((scroll, 0)), area);
        }

        let position = self.row_position(area, thinking_row?)?;
        frame.render_widget(
            Line::styled(
                truncate("⠋ 考え中... Ctrl+C 中断", usize::from(area.width)),
                Style::default().fg(SECONDARY_COLOR),
            ),
            Rect::new(position.x, position.y, area.width, 1),
        );
        Some(position)
    }

    pub(super) fn tool_position(&self, area: Rect, index: usize) -> Option<Position> {
        if area.is_empty() {
            return None;
        }
        // A running tool always occupies one line after its optional gap.
        let end = self
            .item_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.lines.len());
        let row = self.line_ends.get(end.checked_sub(1)?)?.checked_sub(1)?;
        self.row_position(area, row)
    }

    fn row_position(&self, area: Rect, row: usize) -> Option<Position> {
        let visible_row = row.checked_sub(self.top)?;
        (visible_row < usize::from(area.height))
            .then(|| Position::new(area.x, area.y + visible_row as u16))
    }
}

pub(super) fn is_completed_read(item: &Item) -> bool {
    matches!(item, Item::Tool(tool) if tool.name == "read" && matches!(tool.state, ToolState::Complete))
}

fn add_gap(lines: &mut Vec<Line<'static>>, previous: Option<&Item>, item: &Item) {
    let contiguous = matches!(
        (previous, item),
        (Some(Item::Tool(_)), Item::Tool(_))
            | (
                Some(Item::Assistant(AnswerPart::Line, _)),
                Item::Assistant(AnswerPart::Line, _)
            )
    );
    if !contiguous && lines.last().is_some_and(|line| !line.spans.is_empty()) {
        lines.push(Line::default());
    }
}

fn append_item_lines(
    lines: &mut Vec<Line<'static>>,
    item: &Item,
    previous: Option<&Item>,
    width: u16,
) {
    let start = lines.len();
    add_gap(lines, previous, item);
    let content_start = lines.len();
    match item {
        Item::User(text) => {
            let mut parts = text.lines();
            if let Some(first) = parts.next() {
                lines.push(Line::from(vec![
                    Span::styled("›\u{a0}", Style::default().fg(Color::Cyan)),
                    Span::raw(first.to_owned()),
                ]));
            }
            lines.extend(parts.map(|line| Line::from(format!("\u{a0}\u{a0}{line}"))));
        }
        Item::Phase(text) => {
            lines.push(Line::from(Span::styled(
                format!("  {text}"),
                Style::default().fg(Color::Yellow),
            )));
        }
        Item::Commentary { text, .. } => {
            lines.extend(
                text.lines().map(|line| {
                    Line::styled(line.to_owned(), Style::default().fg(SECONDARY_COLOR))
                }),
            );
        }
        Item::Tool(tool) => {
            lines.push(tool_line(tool, &tool.summary, width));
            if let ToolState::Failed(error) = &tool.state
                && !error.is_empty()
            {
                lines.push(Line::styled(
                    format!("  {error}"),
                    Style::default().fg(Color::Red),
                ));
            }
        }
        Item::Assistant(AnswerPart::Line, text) => lines.push(Line::raw(text.clone())),
        Item::Assistant(_, markdown) => {
            let options = tui_markdown::Options::default().table_width(width);
            let rendered = tui_markdown::from_str_with_options(markdown, &options);
            let first = rendered
                .lines
                .iter()
                .position(|line| !line.spans.is_empty());
            let last = rendered
                .lines
                .iter()
                .rposition(|line| !line.spans.is_empty());
            if let (Some(first), Some(last)) = (first, last) {
                lines.extend(
                    rendered
                        .lines
                        .into_iter()
                        .skip(first)
                        .take(last - first + 1)
                        .map(|line| Line {
                            style: line.style,
                            alignment: line.alignment,
                            spans: line
                                .spans
                                .into_iter()
                                .map(|span| Span::styled(span.content.into_owned(), span.style))
                                .collect(),
                        }),
                );
            }
        }
        Item::Usage(text) => {
            lines.push(Line::styled(
                text.clone(),
                Style::default().fg(SECONDARY_COLOR),
            ));
        }
        Item::Notice(text) => {
            lines.push(Line::from(Span::styled(
                text.clone(),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
        }
    }
    if lines.len() == content_start {
        lines.truncate(start);
    }
}

fn tool_line(tool: &ToolRow, summary: &str, width: u16) -> Line<'static> {
    let (icon, color) = match tool.state {
        ToolState::Running => ("⠋", TOOL_RUNNING_COLOR),
        ToolState::Complete => ("✓", Color::Green),
        ToolState::Failed(_) => ("!", Color::Red),
        ToolState::Unconfirmed => ("–", Color::Gray),
    };
    let width = usize::from(width);
    let name = truncate(&tool.name, width.saturating_sub(2));
    let summary = if tool.name == "web_search" && summary.is_empty() {
        match tool.state {
            ToolState::Running => "検索中...",
            ToolState::Complete => "検索完了",
            ToolState::Failed(_) => "検索失敗",
            ToolState::Unconfirmed => "完了通知なし",
        }
    } else {
        summary
    };
    let details = truncate(summary, width.saturating_sub(4 + name.width()).min(60));
    let mut spans = vec![Span::styled(icon, Style::default().fg(color))];
    if !name.is_empty() {
        spans.push(Span::raw(format!(" {name}")));
    }
    if !details.is_empty() {
        spans.push(Span::styled(
            format!("  {details}"),
            Style::default().fg(Color::Gray),
        ));
    }
    Line::from(spans)
}
