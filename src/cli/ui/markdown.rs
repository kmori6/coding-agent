use super::Item;

pub(super) enum AnswerPart {
    Line,
    Block,
    Complete,
}

pub(super) struct MarkdownStream {
    pub(super) id: String,
    start: usize,
    text: String,
    block_start: usize,
    block_item: usize,
    line_start: usize,
    has_tail: bool,
    fence: Option<(char, usize)>,
}

impl MarkdownStream {
    pub(super) fn new(id: String, start: usize) -> Self {
        Self {
            id,
            start,
            text: String::new(),
            block_start: 0,
            block_item: start,
            line_start: 0,
            has_tail: false,
            fence: None,
        }
    }

    pub(super) fn append(&mut self, items: &mut Vec<Item>, delta: &str) -> usize {
        if self.has_tail {
            items.pop();
        }
        let mut changed_from = items.len();
        let previous_end = self.text.len();
        self.text.push_str(delta);

        for (index, _) in self.text[previous_end..].match_indices('\n') {
            let end = previous_end + index + 1;
            let line = &self.text[self.line_start..end - 1];
            let block_ended = match self.fence {
                Some((mark, length)) => {
                    let closed = fence_marker(line).is_some_and(|(found, count, suffix)| {
                        found == mark && count >= length && suffix.trim().is_empty()
                    });
                    if closed {
                        self.fence = None;
                    }
                    closed
                }
                None => {
                    self.fence = fence_marker(line)
                        .filter(|(mark, _, suffix)| *mark != '`' || !suffix.contains('`'))
                        .map(|(mark, count, _)| (mark, count));
                    line.trim().is_empty()
                }
            };

            if block_ended {
                items.truncate(self.block_item);
                changed_from = changed_from.min(self.block_item);
                let block = &self.text[self.block_start..end];
                if !block.trim().is_empty() {
                    items.push(Item::Assistant(AnswerPart::Block, block.to_owned()));
                }
                self.block_start = end;
                self.block_item = items.len();
            } else {
                items.push(Item::Assistant(AnswerPart::Line, line.to_owned()));
            }
            self.line_start = end;
        }

        self.has_tail = self.line_start < self.text.len();
        if self.has_tail {
            items.push(Item::Assistant(
                AnswerPart::Line,
                self.text[self.line_start..].to_owned(),
            ));
        }
        changed_from
    }

    pub(super) fn finish(self, items: &mut Vec<Item>) -> usize {
        // Resolve document-wide Markdown syntax (such as link definitions) once at completion.
        items.truncate(self.start);
        if !self.text.trim().is_empty() {
            items.push(Item::Assistant(AnswerPart::Complete, self.text));
        }
        self.start
    }
}

fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let marker = line.trim_start_matches(' ');
    if line.len() - marker.len() > 3 {
        return None;
    }
    let mark = marker.chars().next()?;
    if !matches!(mark, '`' | '~') {
        return None;
    }
    let count = marker.len() - marker.trim_start_matches(mark).len();
    (count >= 3).then_some((mark, count, &marker[count..]))
}
