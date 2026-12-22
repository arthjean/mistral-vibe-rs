use super::click_chain::{ClickChain, Granularity, is_word_character, word_span};
use super::diagnostics::safe_link_spans;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cell {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptView {
    lines: Vec<String>,
    origin_row: u16,
    anchor: Option<Cell>,
    head: Option<Cell>,
    dragged: bool,
    load_more_line: Option<usize>,
    row_actions: Vec<(usize, RowAction)>,
    chain: ClickChain<(u16, u16)>,
    pressed: Option<Cell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowAction {
    Link { column: usize, url: String },
    Toggle(String),
}

impl RowAction {
    #[must_use]
    pub fn indented(self, columns: usize) -> Self {
        match self {
            Self::Link { column, url } => Self::Link {
                column: column + columns,
                url,
            },
            toggle @ Self::Toggle(_) => toggle,
        }
    }
}

impl TranscriptView {
    pub fn publish(&mut self, origin_row: u16, lines: Vec<String>) {
        if self.lines != lines {
            let reflowed = self.lines.len() != lines.len();
            self.lines = lines;
            if reflowed {
                self.clear_selection();
            }
        }
        self.origin_row = origin_row;
    }

    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn set_load_more_line(&mut self, line: Option<usize>) {
        self.load_more_line = line;
    }

    pub fn set_row_actions(&mut self, actions: Vec<(usize, RowAction)>) {
        self.row_actions = actions;
    }

    #[must_use]
    pub fn toggle_at(&self, cell: Cell) -> Option<&str> {
        self.row_actions
            .iter()
            .find_map(|(line, action)| match action {
                RowAction::Toggle(key) if *line == cell.line => Some(key.as_str()),
                _ => None,
            })
    }

    #[must_use]
    pub fn is_load_more(&self, cell: Cell) -> bool {
        self.load_more_line == Some(cell.line)
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
        self.head = None;
        self.dragged = false;
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selected_text().is_some()
    }

    #[must_use]
    pub fn cell_at(&self, column: u16, row: u16) -> Option<Cell> {
        let line = usize::from(row.checked_sub(self.origin_row)?);
        let text = self.lines.get(line)?;
        Some(Cell {
            line,
            column: usize::from(column).min(text.chars().count()),
        })
    }

    pub fn begin_selection(&mut self, cell: Cell) {
        self.anchor = Some(cell);
        self.head = Some(cell);
        self.dragged = false;
    }

    pub fn press(&mut self, cell: Cell, spot: (u16, u16), now_ms: u64) {
        let granularity = self.chain.press(spot, now_ms);
        self.pressed = Some(cell);
        match self.span_at(cell, granularity) {
            Some((start, end)) => {
                self.anchor = Some(start);
                self.head = Some(end);
                self.dragged = false;
            }
            None => self.begin_selection(cell),
        }
    }

    #[must_use]
    pub const fn granularity(&self) -> Granularity {
        self.chain.granularity()
    }

    fn span_at(&self, cell: Cell, granularity: Granularity) -> Option<(Cell, Cell)> {
        let characters = self.lines.get(cell.line)?.chars().collect::<Vec<_>>();
        let (start, end) = match granularity {
            Granularity::Character => return None,
            Granularity::Word => word_span(characters.len(), cell.column, |index| {
                is_word_character(characters[index])
            })?,
            Granularity::Line => (0, characters.len()),
        };
        let at = |column| Cell {
            line: cell.line,
            column,
        };
        Some((at(start), at(end)))
    }

    pub fn extend_selection(&mut self, cell: Cell) {
        if self.anchor.is_none() {
            self.begin_selection(cell);
            return;
        }
        let granularity = self.chain.granularity();
        if let (Some(pressed), false) = (self.pressed, granularity == Granularity::Character) {
            let (low, high) = (pressed.min(cell), pressed.max(cell));
            let start = self.span_at(low, granularity).map_or(low, |span| span.0);
            let end = self.span_at(high, granularity).map_or(high, |span| span.1);
            if (self.anchor, self.head) != (Some(start), Some(end)) {
                self.anchor = Some(start);
                self.head = Some(end);
                self.dragged = true;
                self.chain.mark_dragged();
            }
            return;
        }
        if self.head != Some(cell) {
            self.dragged = true;
        }
        self.head = Some(cell);
    }

    #[must_use]
    pub fn is_click(&self) -> bool {
        !self.dragged
    }

    pub fn move_selection(&mut self, lines: isize) -> bool {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return false;
        };
        let anchor = *self.anchor.get_or_insert(Cell {
            line: last,
            column: self.lines.get(last).map_or(0, |text| text.chars().count()),
        });
        let head = self.head.unwrap_or(anchor);
        let selected = if head == anchor {
            0
        } else {
            anchor.line.saturating_sub(head.line).saturating_add(1)
        };
        let target = selected
            .saturating_add_signed(lines)
            .min(anchor.line.saturating_add(1));
        self.head = Some(if target == 0 {
            anchor
        } else {
            Cell {
                line: anchor.line.saturating_add(1).saturating_sub(target),
                column: 0,
            }
        });
        self.dragged = true;
        target != selected
    }

    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.ordered_bounds()?;
        if start == end {
            return None;
        }
        let mut selected: Vec<String> = Vec::new();
        for line in start.line..=end.line {
            let text = self.lines.get(line)?;
            let characters = text.chars().collect::<Vec<_>>();
            let from = if line == start.line { start.column } else { 0 };
            let to = if line == end.line {
                end.column.min(characters.len())
            } else {
                characters.len()
            };
            selected.push(
                characters
                    .get(from..to)
                    .unwrap_or_default()
                    .iter()
                    .collect(),
            );
        }
        let selected: String = selected.join("\n");
        (!selected.trim().is_empty()).then_some(selected)
    }

    #[must_use]
    pub fn selection_ranges(&self) -> Vec<(usize, usize, usize)> {
        let Some((start, end)) = self.ordered_bounds() else {
            return Vec::new();
        };
        (start.line..=end.line)
            .filter_map(|line| {
                let width = self.lines.get(line)?.chars().count();
                let from = if line == start.line { start.column } else { 0 };
                let to = if line == end.line {
                    end.column.min(width)
                } else {
                    width
                };
                (from < to).then_some((line, from, to))
            })
            .collect()
    }

    #[must_use]
    pub fn link_at(&self, cell: Cell) -> Option<String> {
        let text = self.lines.get(cell.line)?;
        let labeled = self
            .row_actions
            .iter()
            .find_map(|(line, action)| match action {
                RowAction::Link { column, url } if *line == cell.line => Some((*column, url)),
                _ => None,
            });
        if let Some((column, url)) = labeled {
            return (cell.column >= column && cell.column < text.chars().count())
                .then(|| url.clone());
        }
        let characters = text.chars().collect::<Vec<_>>();
        for (start, end) in safe_link_spans(text) {
            let start = text[..start].chars().count();
            let end = text[..end].chars().count();
            if (start..end).contains(&cell.column) {
                return Some(characters.get(start..end)?.iter().collect());
            }
        }
        None
    }

    fn ordered_bounds(&self) -> Option<(Cell, Cell)> {
        let (anchor, head) = (self.anchor?, self.head?);
        Some(if anchor <= head {
            (anchor, head)
        } else {
            (head, anchor)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> TranscriptView {
        let mut view = TranscriptView::default();
        view.publish(
            2,
            vec![
                "> deploy the service".to_owned(),
                "See https://ratatui.rs for details".to_owned(),
                "and file:///etc/passwd is not a link".to_owned(),
            ],
        );
        view
    }

    #[test]
    fn a_click_chain_selects_the_word_then_the_line_and_drags_by_words() {
        let mut view = view();
        let cell = Cell { line: 0, column: 5 };
        view.press(cell, (5, 2), 0);
        assert!(view.is_click() && !view.has_selection());
        view.press(cell, (5, 2), 100);
        assert_eq!(view.selected_text().as_deref(), Some("deploy"));
        view.press(cell, (5, 2), 200);
        assert_eq!(
            view.selected_text().as_deref(),
            Some("> deploy the service")
        );

        view.press(cell, (5, 2), 1_000);
        view.press(cell, (5, 2), 1_100);
        view.extend_selection(Cell { line: 1, column: 1 });
        assert_eq!(
            view.selected_text().as_deref(),
            Some("deploy the service\nSee")
        );
        assert!(!view.is_click());
    }

    #[test]
    fn a_labeled_link_resolves_only_over_its_label() {
        let mut view = view();
        view.set_row_actions(vec![(
            0,
            RowAction::Link {
                column: 4,
                url: "https://example.com".to_owned(),
            },
        )]);
        assert_eq!(view.link_at(Cell { line: 0, column: 3 }), None);
        assert_eq!(
            view.link_at(Cell { line: 0, column: 4 }).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            view.link_at(Cell {
                line: 0,
                column: "> deploy the service".len()
            }),
            None
        );
    }

    #[test]
    fn coordinates_outside_the_transcript_never_resolve_to_a_cell() {
        let view = view();
        assert_eq!(view.cell_at(0, 1), None);
        assert_eq!(view.cell_at(0, 5), None);
        assert_eq!(view.cell_at(2, 2), Some(Cell { line: 0, column: 2 }));
        assert_eq!(
            view.cell_at(200, 2),
            Some(Cell {
                line: 0,
                column: "> deploy the service".len()
            })
        );
    }

    #[test]
    fn dragging_selects_across_lines_and_a_click_selects_nothing() {
        let mut view = view();
        view.begin_selection(Cell { line: 0, column: 2 });
        assert!(view.is_click());
        assert_eq!(view.selected_text(), None);

        view.extend_selection(Cell { line: 1, column: 3 });
        assert!(!view.is_click());
        assert_eq!(
            view.selected_text().as_deref(),
            Some("deploy the service\nSee")
        );

        let mut backward = view.clone();
        backward.begin_selection(Cell { line: 1, column: 3 });
        backward.extend_selection(Cell { line: 0, column: 2 });
        assert_eq!(backward.selected_text(), view.selected_text());

        view.clear_selection();
        assert!(!view.has_selection());
    }

    #[test]
    fn the_selection_is_reachable_and_reversible_without_a_pointer() {
        let mut view = view();
        assert!(view.move_selection(1), "the first move opens a selection");
        assert_eq!(
            view.selected_text().as_deref(),
            Some("and file:///etc/passwd is not a link")
        );
        assert!(view.move_selection(1));
        assert_eq!(
            view.selected_text().as_deref(),
            Some("See https://ratatui.rs for details\nand file:///etc/passwd is not a link")
        );
        assert!(view.move_selection(9));
        assert!(!view.move_selection(9));
        assert_eq!(view.selected_text().unwrap().lines().count(), 3);
        view.move_selection(-9);
        assert_eq!(view.selected_text(), None);

        assert!(!TranscriptView::default().move_selection(1));
    }

    #[test]
    fn only_safe_links_activate_and_only_under_their_own_span() {
        let view = view();
        assert_eq!(
            view.link_at(Cell { line: 1, column: 6 }).as_deref(),
            Some("https://ratatui.rs")
        );
        assert_eq!(view.link_at(Cell { line: 1, column: 0 }), None);
        assert_eq!(
            view.link_at(Cell {
                line: 1,
                column: 30
            }),
            None
        );
        assert_eq!(view.link_at(Cell { line: 2, column: 6 }), None);
    }

    #[test]
    fn a_reflowed_transcript_drops_a_selection_it_can_no_longer_describe() {
        let mut view = view();
        view.begin_selection(Cell { line: 0, column: 0 });
        view.extend_selection(Cell { line: 1, column: 3 });
        assert!(view.has_selection());

        view.publish(
            2,
            vec![
                "> deploy the service".to_owned(),
                "See https://ratatui.rs for details now".to_owned(),
                "and file:///etc/passwd is not a link".to_owned(),
            ],
        );
        assert!(view.has_selection());

        view.publish(2, vec!["> deploy the".to_owned()]);
        assert!(!view.has_selection());
        assert_eq!(view.cell_at(2, 3), None);
    }
}
