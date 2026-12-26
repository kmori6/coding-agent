mod composer;
mod conversation;
mod footer;
mod markdown;

use std::collections::HashMap;
use std::future::pending;
use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::cursor::{MoveTo, RestorePosition, SavePosition, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use crossterm::style::{Print, ResetColor, SetForegroundColor};
use crossterm::terminal::{
    BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
    LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::{CrosstermBackend, IntoCrossterm};
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use tempfile::NamedTempFile;
use tokio::process::Child;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};
use unicode_width::UnicodeWidthStr;

use self::{
    composer::Composer,
    conversation::ConversationLayout,
    footer::Footer,
    markdown::{AnswerPart, MarkdownStream},
};
use super::{UiConfig, diff};
use crate::agent::agent_loop::AgentEvent;
use crate::llms::{ResponseEvent, TextPhase, Usage, WebSearchAction, WebSearchStatus};

const FRAME_DELAY: Duration = Duration::from_millis(40);
const SCROLL_FRAME_DELAY: Duration = Duration::from_millis(12);
const SPINNER_DELAY: Duration = Duration::from_millis(150);
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SECONDARY_COLOR: Color = Color::DarkGray;
const TOOL_RUNNING_COLOR: Color = Color::Yellow;

pub(crate) enum Action {
    Submit(String),
    Cancel,
    Exit,
    Redraw,
}

struct ToolRow {
    name: String,
    summary: String,
    state: ToolState,
}

enum ToolState {
    Running,
    Complete,
    Failed(String),
    Unconfirmed,
}

enum Item {
    User(String),
    Phase(String),
    Commentary { item_id: String, text: String },
    Tool(ToolRow),
    Assistant(AnswerPart, String),
    Usage(String),
    Notice(String),
}

pub(crate) struct TerminalUi {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    events: Option<EventStream>,
    input: Composer,
    footer: Footer,
    items: Vec<Item>,
    conversation: ConversationLayout,
    answer: Option<MarkdownStream>,
    running_tools: HashMap<String, usize>,
    web_searches: HashMap<String, usize>,
    diff_task: Option<JoinHandle<Result<Option<NamedTempFile>>>>,
    pager: Option<(Child, NamedTempFile)>,
    diff_status: Option<String>,
    active: bool,
    thinking: bool,
    redraw_at: Option<Instant>,
    last_draw_at: Option<Instant>,
    spinner_at: Option<Instant>,
    spinner_frame: usize,
    spinner_cells: Vec<(Position, Color)>,
}

impl TerminalUi {
    pub(crate) fn new(config: &UiConfig<'_>) -> Result<Self> {
        enable_raw_mode().context("could not enable terminal raw mode")?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(
            stdout,
            EnterAlternateScreen,
            Clear(ClearType::All),
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            restore_terminal(stdout);
            return Err(error).context("could not enter terminal UI");
        }
        let terminal = match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(terminal) => terminal,
            Err(error) => {
                restore_terminal(io::stdout());
                return Err(error).context("could not initialize terminal UI");
            }
        };
        Ok(Self {
            terminal,
            events: Some(EventStream::new()),
            input: Composer::default(),
            footer: Footer::new(config),
            items: Vec::new(),
            conversation: ConversationLayout::default(),
            answer: None,
            running_tools: HashMap::new(),
            web_searches: HashMap::new(),
            diff_task: None,
            pager: None,
            diff_status: None,
            active: false,
            thinking: false,
            redraw_at: None,
            last_draw_at: None,
            spinner_at: None,
            spinner_frame: 0,
            spinner_cells: Vec::new(),
        })
    }

    pub(crate) fn draw(&mut self) -> Result<()> {
        self.redraw_at = None;
        if self.pager.is_some() {
            return Ok(());
        }

        let status = self.diff_status.as_deref();
        let cleared = self.input.take_cleared_area();
        if !cleared.is_empty() {
            queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
            for y in cleared.top()..cleared.bottom() {
                queue!(
                    self.terminal.backend_mut(),
                    MoveTo(0, y),
                    Clear(ClearType::CurrentLine)
                )?;
            }
        }

        self.spinner_cells.clear();
        let result = self
            .terminal
            .draw(|frame| {
                let area = frame.area();
                if area.is_empty() {
                    return;
                }
                let footer_height = u16::from(area.height >= 2);
                let separator_height = u16::from(area.height >= 4);
                let gap_height = u16::from(area.height >= 6);
                let main_height = area.height - footer_height - separator_height - gap_height;
                let status_height = u16::from(status.is_some() && main_height >= 2);
                let input_height = self
                    .input
                    .height(area.width, main_height.saturating_sub(status_height + 1));
                let history = Rect::new(
                    area.x,
                    area.y,
                    area.width,
                    main_height - input_height - status_height,
                );
                self.conversation.update(history.width, &self.items);
                self.spinner_cells.extend(
                    self.conversation
                        .render(frame, history, self.thinking)
                        .map(|position| (position, SECONDARY_COLOR)),
                );
                self.spinner_cells.extend(
                    self.running_tools
                        .values()
                        .filter_map(|index| self.conversation.tool_position(history, *index))
                        .map(|position| (position, TOOL_RUNNING_COLOR)),
                );
                self.input.render(
                    frame,
                    Rect::new(
                        area.x,
                        history.bottom() + status_height + gap_height,
                        area.width,
                        input_height,
                    ),
                    true,
                );
                if let Some(status) = status
                    && status_height != 0
                {
                    frame.render_widget(
                        Line::styled(
                            truncate(status, usize::from(area.width)),
                            Style::default().fg(Color::Gray),
                        ),
                        Rect::new(area.x, history.bottom(), area.width, 1),
                    );
                }
                if separator_height != 0 {
                    frame.render_widget(
                        Line::styled(
                            "─".repeat(usize::from(area.width)),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Rect::new(area.x, area.bottom() - footer_height - 1, area.width, 1),
                    );
                }
                if footer_height != 0 {
                    frame.render_widget(
                        self.footer.line(area.width),
                        Rect::new(area.x, area.bottom() - 1, area.width, 1),
                    );
                }

                // These rows were cleared outside Ratatui's buffer.
                let cleared = cleared.intersection(area);
                for y in cleared.top()..cleared.bottom() {
                    for x in cleared.left()..cleared.right() {
                        let cell = &mut frame.buffer_mut()[(x, y)];
                        if cell.symbol() != " " {
                            cell.set_diff_option(CellDiffOption::AlwaysUpdate);
                        }
                    }
                }
            })
            .map(|_| ());
        if !cleared.is_empty() {
            execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)?;
        }
        result.context("could not draw terminal UI")?;
        if self.spinner_cells.is_empty() {
            self.spinner_at = None;
        } else {
            self.spinner_at
                .get_or_insert_with(|| Instant::now() + SPINNER_DELAY);
            self.paint_spinner()?;
        }
        self.last_draw_at = Some(Instant::now());
        Ok(())
    }

    fn paint_spinner(&mut self) -> Result<()> {
        let output = self.terminal.backend_mut();
        queue!(output, SavePosition)?;
        let mut foreground = None;
        for &(cell, color) in &self.spinner_cells {
            if foreground != Some(color) {
                queue!(output, SetForegroundColor(color.into_crossterm()))?;
                foreground = Some(color);
            }
            queue!(
                output,
                MoveTo(cell.x, cell.y),
                Print(SPINNER[self.spinner_frame])
            )?;
        }
        queue!(output, ResetColor, RestorePosition)?;
        output.flush()?;
        Ok(())
    }

    pub(crate) async fn next_action(&mut self) -> Result<Action> {
        loop {
            tokio::select! {
                event = async { self.events.as_mut().unwrap().next().await }, if self.events.is_some() => {
                    let event = event.context("terminal input stream closed")??;
                    if let Some(action) = self.handle_event(event) {
                        return Ok(action);
                    }
                }
                patch = async { self.diff_task.as_mut().unwrap().await }, if self.diff_task.is_some() => {
                    self.diff_task = None;
                    match patch.context("could not collect diff").and_then(|result| result) {
                        Ok(Some(patch)) => {
                            self.diff_status = None;
                            self.open_pager(patch)?;
                        }
                        Ok(None) => self.diff_status = Some("変更ファイルはありません".to_owned()),
                        Err(error) => self.diff_status = Some(safe_text(&format!("差分を表示できません · {error:#}"))),
                    }
                    return Ok(Action::Redraw);
                }
                result = async { self.pager.as_mut().unwrap().0.wait().await }, if self.pager.is_some() => {
                    self.pager = None;
                    self.resume_terminal()?;
                    self.diff_status = match result {
                        Ok(status) if status.success() => None,
                        Ok(status) => Some(format!("差分ビューア終了 · {status}")),
                        Err(error) => Some(safe_text(&format!("差分ビューア終了 · {error}"))),
                    };
                    return Ok(Action::Redraw);
                }
                _ = wait_until(self.redraw_at), if self.pager.is_none() => return Ok(Action::Redraw),
                _ = wait_until(self.spinner_at), if self.pager.is_none() => {
                    self.spinner_at = Some(Instant::now() + SPINNER_DELAY);
                    self.spinner_frame = (self.spinner_frame + 1) % SPINNER.len();
                    self.paint_spinner()?;
                }
            }
        }
    }

    pub(crate) fn request_diff(&mut self, workspace: &Path, path: Option<PathBuf>) {
        if let Some(task) = self.diff_task.take() {
            task.abort();
        }
        self.diff_status = Some("差分を取得中".to_owned());
        self.diff_task = Some(tokio::spawn(diff::prepare(workspace.to_owned(), path)));
    }

    fn open_pager(&mut self, patch: NamedTempFile) -> Result<()> {
        self.spinner_at = None;
        self.events = None;
        execute!(
            self.terminal.backend_mut(),
            DisableMouseCapture,
            DisableBracketedPaste,
            Clear(ClearType::All),
            MoveTo(0, 0),
            Show
        )?;

        match diff::page(patch.path()) {
            Ok(child) => self.pager = Some((child, patch)),
            Err(error) => {
                self.resume_terminal()?;
                self.diff_status = Some(safe_text(&format!("差分を表示できません · {error:#}")));
            }
        }
        Ok(())
    }

    fn resume_terminal(&mut self) -> Result<()> {
        execute!(
            self.terminal.backend_mut(),
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        // The pager changed the screen contents, so reset the fullscreen buffers.
        self.terminal.resize(self.terminal.size()?.into())?;
        self.events = Some(EventStream::new());
        Ok(())
    }

    fn handle_event(&mut self, event: Event) -> Option<Action> {
        match event {
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                let cleared_status = self.diff_task.is_none() && self.diff_status.take().is_some();
                self.handle_key(key)
                    .or(cleared_status.then_some(Action::Redraw))
            }
            Event::Paste(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                self.input
                    .insert_str(safe_text(&text))
                    .then_some(Action::Redraw)
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll(3),
                MouseEventKind::ScrollDown => self.scroll(-3),
                _ => None,
            },
            Event::Resize(..) => Some(Action::Redraw),
            _ => None,
        }
    }

    pub(crate) fn handle_agent_event(&mut self, event: AgentEvent) {
        self.schedule_draw(Instant::now() + FRAME_DELAY);
        match event {
            AgentEvent::ModelRequestStarted => {
                self.finish_answer();
                self.web_searches.clear();
                self.thinking = true;
            }
            AgentEvent::Response(ResponseEvent::TextDelta {
                item_id,
                phase,
                text,
            }) => {
                if !text.trim().is_empty() {
                    self.thinking = false;
                }
                let text = safe_text(&text);
                match phase {
                    TextPhase::Commentary => {
                        self.finish_answer();
                        if let Some(Item::Commentary {
                            item_id: id,
                            text: current,
                        }) = self.items.last_mut()
                            && *id == item_id
                        {
                            current.push_str(&text);
                            self.conversation.invalidate_from(self.items.len() - 1);
                        } else {
                            self.items.push(Item::Commentary { item_id, text });
                        }
                    }
                    TextPhase::Answer => {
                        if self
                            .answer
                            .as_ref()
                            .is_some_and(|answer| answer.id != item_id)
                        {
                            self.finish_answer();
                        }
                        let stream = self
                            .answer
                            .get_or_insert_with(|| MarkdownStream::new(item_id, self.items.len()));
                        let changed = stream.append(&mut self.items, &text);
                        self.conversation.invalidate_from(changed);
                    }
                }
            }
            AgentEvent::Response(ResponseEvent::WebSearch {
                call_id,
                action,
                status,
            }) => self.update_web_search(call_id, action, status),
            AgentEvent::Status(status) => {
                self.finish_answer();
                self.items.push(Item::Phase(safe_text(&status)));
            }
            AgentEvent::ToolStarted {
                call_id,
                name,
                arguments,
            } => {
                let name = safe_text(&name);
                let summary = tool_summary(&name, &arguments);
                self.start_tool(call_id, name, summary);
            }
            AgentEvent::ToolFinished {
                call_id,
                name,
                failure,
            } => {
                let state = failure.map_or(ToolState::Complete, |error| {
                    ToolState::Failed(safe_text(&error))
                });
                self.finish_tool(call_id, safe_text(&name), None, state);
            }
            AgentEvent::ContextUsage(tokens) => self.footer.update_context(tokens),
        }
    }

    fn update_web_search(
        &mut self,
        call_id: String,
        action: Option<WebSearchAction>,
        status: WebSearchStatus,
    ) {
        let index = match self.web_searches.get(&call_id) {
            Some(&index) => index,
            None => {
                self.start_tool(call_id.clone(), "web_search".to_owned(), String::new());
                let index = self.items.len() - 1;
                self.web_searches.insert(call_id.clone(), index);
                index
            }
        };
        let Item::Tool(tool) = &mut self.items[index] else {
            return;
        };
        if let Some(action) = action {
            let (label, target) = match action {
                WebSearchAction::Search {
                    query,
                    other_queries,
                } if other_queries > 0 => {
                    let query = truncate(&safe_text(&query).replace('\n', " "), 38);
                    ("", Some(format!("{query} · ほか{other_queries}件")))
                }
                WebSearchAction::Search { query, .. } => ("", Some(query)),
                WebSearchAction::OpenPage(url) => ("ページを開く", url),
                WebSearchAction::FindInPage(url) => ("ページ内検索", url),
            };
            if let Some(target) = target {
                let target = safe_text(&target).replace('\n', " ");
                tool.summary = if label.is_empty() {
                    target
                } else {
                    format!("{label} · {target}")
                };
            } else if tool.summary.is_empty() {
                tool.summary = label.to_owned();
            }
        }
        match status {
            WebSearchStatus::Running => {}
            WebSearchStatus::Complete => tool.state = ToolState::Complete,
            WebSearchStatus::Failed => tool.state = ToolState::Failed(String::new()),
            WebSearchStatus::Unconfirmed if matches!(tool.state, ToolState::Running) => {
                tool.state = ToolState::Unconfirmed;
            }
            WebSearchStatus::Unconfirmed => {}
        }
        if !matches!(tool.state, ToolState::Running) {
            self.running_tools.remove(&call_id);
        }
        self.conversation.invalidate_from(index);
    }

    fn start_tool(&mut self, call_id: String, name: String, summary: String) {
        self.thinking = false;
        self.finish_answer();
        self.running_tools.insert(call_id, self.items.len());
        self.items.push(Item::Tool(ToolRow {
            name,
            summary,
            state: ToolState::Running,
        }));
    }

    fn finish_tool(
        &mut self,
        call_id: String,
        name: String,
        summary: Option<String>,
        state: ToolState,
    ) {
        if let Some(index) = self.running_tools.remove(&call_id)
            && let Item::Tool(tool) = &mut self.items[index]
        {
            tool.state = state;
            if let Some(summary) = summary {
                tool.summary = summary;
            }
            // A completed read can join the preceding row.
            let adjacent = index.checked_sub(1).filter(|previous| {
                name == "read" && conversation::is_completed_read(&self.items[*previous])
            });
            self.conversation.invalidate_from(adjacent.unwrap_or(index));
        } else {
            self.finish_answer();
            self.items.push(Item::Tool(ToolRow {
                name,
                summary: summary.unwrap_or_default(),
                state,
            }));
        }
    }

    fn finish_answer(&mut self) {
        if let Some(answer) = self.answer.take() {
            self.conversation
                .invalidate_from(answer.finish(&mut self.items));
        }
    }

    pub(crate) fn add_user_prompt(&mut self, prompt: &str) {
        self.finish_answer();
        self.items.push(Item::User(safe_text(prompt)));
        self.active = true;
        self.conversation.follow_end();
        self.redraw_at = Some(Instant::now());
    }

    pub(crate) fn finish_turn(&mut self, usage: &Usage) {
        self.finish_answer();
        self.active = false;
        self.thinking = false;
        for (_, index) in self.running_tools.drain() {
            if let Item::Tool(tool) = &mut self.items[index] {
                tool.state = ToolState::Failed(String::new());
                self.conversation.invalidate_from(index);
            }
        }
        if let Some(summary) = usage.summary() {
            self.items.push(Item::Usage(summary));
        }
    }

    pub(crate) fn add_notice(&mut self, message: impl Into<String>) {
        self.finish_answer();
        self.items.push(Item::Notice(safe_text(&message.into())));
    }

    fn schedule_draw(&mut self, deadline: Instant) {
        self.redraw_at = Some(
            self.redraw_at
                .map_or(deadline, |scheduled| scheduled.min(deadline)),
        );
    }

    fn scroll(&mut self, rows: isize) -> Option<Action> {
        if !self.conversation.scroll(rows) {
            return None;
        }
        if let Some(last_draw) = self.last_draw_at {
            let next_frame = last_draw + SCROLL_FRAME_DELAY;
            if next_frame > Instant::now() {
                self.schedule_draw(next_frame);
                return None;
            }
        }
        Some(Action::Redraw)
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(if self.active {
                Action::Cancel
            } else {
                Action::Exit
            });
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d') {
            return (!self.active && self.input.is_blank()).then_some(Action::Exit);
        }
        match key.code {
            KeyCode::PageUp => return self.scroll(8),
            KeyCode::PageDown => return self.scroll(-8),
            _ => {}
        }
        if key.code == KeyCode::Enter && !key.modifiers.contains(KeyModifiers::SHIFT) {
            return self.input.submit().map(Action::Submit);
        }
        self.input.input(key);
        Some(Action::Redraw)
    }
}

async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

impl Drop for TerminalUi {
    fn drop(&mut self) {
        if let Some(task) = self.diff_task.take() {
            task.abort();
        }
        if let Some((child, _)) = self.pager.as_mut() {
            let _ = child.start_kill();
        }
        restore_terminal(self.terminal.backend_mut());
    }
}

fn restore_terminal(mut output: impl Write) {
    let _ = execute!(
        output,
        EndSynchronizedUpdate,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
}

fn tool_summary(name: &str, arguments: &str) -> String {
    let args: serde_json::Value = match serde_json::from_str(arguments) {
        Ok(args) => args,
        Err(_) => return String::new(),
    };
    let value = match name {
        "read" | "edit" | "write" => args["path"].as_str(),
        "shell" => args["command"].as_str(),
        _ => None,
    };
    let Some(value) = value else {
        return String::new();
    };
    let value = value.trim();
    if name == "shell"
        && let Some((first, _)) = value.split_once('\n')
    {
        return format!("{}…", safe_text(first.trim_end()));
    }
    safe_text(value).replace('\n', " ")
}

fn truncate(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_owned();
    }
    let mut text_width = 0;
    let mut clipped = String::new();
    let span = Span::raw(text);
    for grapheme in span.styled_graphemes(Style::default()) {
        text_width += UnicodeWidthStr::width(grapheme.symbol);
        if text_width >= max_width {
            break;
        }
        clipped.push_str(grapheme.symbol);
    }
    clipped.push('…');
    clipped
}

fn safe_text(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\n' => '\n',
            '\t' => ' ',
            character if character.is_control() => '�',
            character => character,
        })
        .collect()
}

pub(crate) fn no_status(_: &str) {}

#[cfg(test)]
mod tests {
    use super::{safe_text, truncate};

    #[test]
    fn truncation_uses_terminal_columns_for_cjk_text() {
        assert_eq!(truncate("日本語とRust", 5), "日本…");
    }

    #[test]
    fn terminal_text_replaces_control_sequences() {
        assert_eq!(safe_text("safe\u{1b}[31m"), "safe�[31m");
    }
}
