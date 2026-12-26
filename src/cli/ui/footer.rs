use std::{env, path::PathBuf};

use ratatui::style::Style;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::{SECONDARY_COLOR, safe_text, truncate};
use crate::cli::UiConfig;

pub(super) struct Footer {
    workspace: String,
    directory: String,
    model: String,
    context: String,
    compact_context: String,
    compact_threshold: Option<u64>,
}

impl Footer {
    pub(super) fn new(config: &UiConfig<'_>) -> Self {
        let workspace = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .and_then(|home| {
                config.workspace.strip_prefix(home).ok().map(|relative| {
                    if relative.as_os_str().is_empty() {
                        "~".to_owned()
                    } else {
                        format!("~/{}", relative.display())
                    }
                })
            })
            .unwrap_or_else(|| config.workspace.display().to_string());
        let mut footer = Self {
            workspace: safe_text(&workspace).replace('\n', " "),
            directory: config
                .workspace
                .file_name()
                .map(|name| safe_text(&name.to_string_lossy()).replace('\n', " "))
                .unwrap_or_default(),
            model: safe_text(&format!("{} ({})", config.model, config.reasoning_effort))
                .replace('\n', " "),
            context: String::new(),
            compact_context: String::new(),
            compact_threshold: config.compact_threshold,
        };
        footer.update_context(0);
        footer
    }

    pub(super) fn update_context(&mut self, tokens: u64) {
        let used = compact_tokens(tokens);
        if let Some(threshold) = self.compact_threshold {
            let percent = (tokens.saturating_mul(100) / threshold).min(100);
            self.compact_context = format!("Context {percent}%");
            self.context = format!(
                "{} ({used} / {})",
                self.compact_context,
                compact_tokens(threshold)
            );
        } else {
            self.context = format!("Context {used}");
            self.compact_context.clone_from(&self.context);
        }
    }

    pub(super) fn line(&self, width: u16) -> Line<'static> {
        let width = usize::from(width);
        let mut details = format!("{} · {}", self.context, self.model);
        let minimum_path_width = self.workspace.as_str().width().min(8) + 2;
        if details.as_str().width() + minimum_path_width > width {
            let compact = format!("{} · {}", self.compact_context, self.model);
            if details.as_str().width() > width
                || compact.as_str().width() + minimum_path_width <= width
            {
                details = truncate(&compact, width);
            }
        }
        let details_width = details.as_str().width();
        let workspace_width = width.saturating_sub(details_width + 2);
        let style = Style::default().fg(SECONDARY_COLOR);
        if workspace_width >= 4 {
            let workspace = if self.workspace.as_str().width() <= workspace_width {
                self.workspace.clone()
            } else {
                truncate(&format!("…/{}", self.directory), workspace_width)
            };
            let gap = width - workspace.as_str().width() - details_width;
            Line::styled(format!("{workspace}{}{details}", " ".repeat(gap)), style)
        } else {
            Line::styled(details, style).right_aligned()
        }
    }
}

fn compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}m", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}
