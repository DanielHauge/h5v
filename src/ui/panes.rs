use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::Style,
    widgets::Paragraph,
    Frame,
};

use crate::configure;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneSplit {
    TreeWidth,
    TreeHeight,
    AttributesHeight,
}

impl PaneSplit {
    fn horizontal(self) -> bool {
        matches!(self, Self::TreeWidth)
    }

    fn minimums(self) -> (u16, u16) {
        match self {
            Self::TreeWidth => (16, 24),
            Self::TreeHeight => (4, 8),
            Self::AttributesHeight => (3, 4),
        }
    }
}

/// Session-local preferences; kept separately from the per-frame hitboxes.
#[derive(Debug, Default)]
pub(crate) struct PaneSizes {
    pub tree_width: Option<u16>,
    pub tree_height: Option<u16>,
    pub attributes_height: Option<u16>,
    pub drag: Option<PaneSplit>,
}

impl PaneSizes {
    pub fn get(&self, split: PaneSplit) -> Option<u16> {
        match split {
            PaneSplit::TreeWidth => self.tree_width,
            PaneSplit::TreeHeight => self.tree_height,
            PaneSplit::AttributesHeight => self.attributes_height,
        }
    }

    pub fn set(&mut self, split: PaneSplit, size: u16) {
        *match split {
            PaneSplit::TreeWidth => &mut self.tree_width,
            PaneSplit::TreeHeight => &mut self.tree_height,
            PaneSplit::AttributesHeight => &mut self.attributes_height,
        } = Some(size);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PaneSeparator {
    pub kind: PaneSplit,
    pub area: Rect,
    parent: Rect,
    pub size: u16,
}

impl PaneSeparator {
    pub fn dragged_size(self, column: u16, row: u16) -> u16 {
        let (position, origin, length) = if self.kind.horizontal() {
            (column, self.parent.x, self.parent.width)
        } else {
            (row, self.parent.y, self.parent.height)
        };
        clamp_size(
            position.saturating_sub(origin).saturating_add(1),
            length,
            self.kind,
        )
    }
}

fn clamp_size(size: u16, length: u16, kind: PaneSplit) -> u16 {
    let (first, second) = kind.minimums();
    if length < first + second {
        // Tiny terminals still divide the available space without overflow.
        return ((u32::from(length) * u32::from(first)) / u32::from(first + second)) as u16;
    }
    size.clamp(first, length - second)
}

/// Reuse the first pane's existing border rather than consuming a divider cell.
pub(crate) fn split_panes(
    area: Rect,
    kind: PaneSplit,
    constraints: [Constraint; 2],
    sizes: &PaneSizes,
) -> ([Rect; 2], Option<PaneSeparator>) {
    let horizontal = kind.horizontal();
    let direction = if horizontal {
        Direction::Horizontal
    } else {
        Direction::Vertical
    };
    let defaults = Layout::default()
        .direction(direction)
        .constraints(constraints)
        .split(area);
    let length = if horizontal { area.width } else { area.height };
    let default_size = if horizontal {
        defaults[0].width
    } else {
        defaults[0].height
    };
    let size = clamp_size(sizes.get(kind).unwrap_or(default_size), length, kind);
    let panes = if horizontal {
        [
            Rect::new(area.x, area.y, size, area.height),
            Rect::new(area.x + size, area.y, length - size, area.height),
        ]
    } else {
        [
            Rect::new(area.x, area.y, area.width, size),
            Rect::new(area.x, area.y + size, area.width, length - size),
        ]
    };
    let (first_min, second_min) = kind.minimums();
    let cross_length = if horizontal { area.height } else { area.width };
    let separator = (length >= first_min + second_min && cross_length >= 3).then(|| {
        let border = if horizontal {
            Rect::new(panes[0].right() - 1, area.y + 1, 1, area.height - 2)
        } else {
            Rect::new(area.x + 1, panes[0].bottom() - 1, area.width - 2, 1)
        };
        PaneSeparator {
            kind,
            area: border,
            parent: area,
            size,
        }
    });
    (panes, separator)
}

pub(crate) fn render_separator(frame: &mut Frame<'_>, separator: PaneSeparator, active: bool) {
    let mut area = separator.area;
    let label = if separator.kind.horizontal() {
        area.y += area.height / 2;
        area.height = 1;
        "↔"
    } else {
        "↕"
    };
    let style = Style::default()
        .fg(configure::themed_color(|colors| {
            if active {
                colors.accent.selection_fg
            } else {
                colors.surface.panel_title
            }
        }))
        .bg(configure::themed_color(|colors| {
            if active {
                colors.accent.selection_bg
            } else {
                colors.surface.bg
            }
        }))
        .bold();
    // Only paint the label, preserving the surrounding border.
    let width = label.chars().count() as u16;
    area.x += area.width.saturating_sub(width) / 2;
    area.width = area.width.min(width);
    frame.render_widget(
        Paragraph::new(label)
            .alignment(Alignment::Center)
            .style(style),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_render_only_resize_symbols() {
        use ratatui::{backend::TestBackend, Terminal};

        let _guard = crate::test_support::serial_test_guard();
        for kind in [
            PaneSplit::TreeWidth,
            PaneSplit::TreeHeight,
            PaneSplit::AttributesHeight,
        ] {
            for width in [8, 120] {
                let (_, separator) = split_panes(
                    Rect::new(0, 0, width, 40),
                    kind,
                    [Constraint::Percentage(30), Constraint::Fill(1)],
                    &PaneSizes::default(),
                );
                let Some(separator) = separator else {
                    continue;
                };
                let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
                for active in [false, true] {
                    terminal
                        .draw(|frame| render_separator(frame, separator, active))
                        .unwrap();
                    let rendered: String = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect();
                    assert_eq!(rendered.trim(), if kind.horizontal() { "↔" } else { "↕" });
                }
            }
        }
    }

    #[test]
    fn pane_splits_stay_inside_tiny_and_resized_terminals() {
        let sizes = PaneSizes {
            tree_width: Some(u16::MAX),
            tree_height: Some(u16::MAX),
            attributes_height: Some(u16::MAX),
            ..Default::default()
        };
        for kind in [
            PaneSplit::TreeWidth,
            PaneSplit::TreeHeight,
            PaneSplit::AttributesHeight,
        ] {
            for length in 0..150 {
                let area = Rect::new(2, 3, length, length);
                let (panes, separator) = split_panes(
                    area,
                    kind,
                    [Constraint::Percentage(30), Constraint::Fill(1)],
                    &sizes,
                );
                assert_eq!(panes[0].union(panes[1]), area);
                assert_eq!(panes[0].intersection(panes[1]).area(), 0);
                if let Some(separator) = separator {
                    let (first, second) = kind.minimums();
                    assert_eq!(separator.dragged_size(0, 0), first);
                    assert_eq!(separator.dragged_size(u16::MAX, u16::MAX), length - second);
                    assert_eq!(separator.area.intersection(area), separator.area);
                }
            }
        }
    }
}
