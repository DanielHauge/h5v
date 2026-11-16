use std::sync::LazyLock;

use itertools::Itertools;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};
use syntect::{
    easy::HighlightLines,
    highlighting::ThemeSet,
    parsing::{SyntaxDefinition, SyntaxSet},
    util::LinesWithEndings,
};

use crate::{
    configure,
    h5f::{DatasetHandle, H5FNode, Node},
};

pub fn render_string<T: ToString>(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    string: T,
    hl: Option<String>,
) {
    match hl {
        Some(hl) => render_hl_string(f, area, node, string, hl),
        None => render_raw_string(f, area, node, string, primary_text_style()),
    }
}

pub(crate) fn render_unsigned_scalar(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    value: u64,
    is_boolean: bool,
) {
    if let Some(text) = is_boolean
        .then(|| super::render::boolean_text(value))
        .flatten()
    {
        render_raw_string(f, area, node, text, super::render::boolean_style());
    } else {
        render_raw_string(f, area, node, value, primary_text_style());
    }
}

fn split_display_lines(string: &str) -> Vec<&str> {
    string.split('\n').collect()
}

// Display untrusted text without passing terminal or directional controls through.
// Keep document line endings and tabs; the stored value is never changed.
fn display_text(string: &str) -> String {
    string
        .char_indices()
        .map(|(index, ch)| {
            let line_ending = ch == '\r' && string.as_bytes().get(index + 1) == Some(&b'\n');
            if (ch.is_control() && !matches!(ch, '\n' | '\t') && !line_ending)
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                '\u{fffd}'
            } else {
                ch
            }
        })
        .collect()
}

fn clamp_line_offset(node: &mut H5FNode, total_lines: usize, viewport_height: usize) -> usize {
    let max_offset = total_lines.saturating_sub(viewport_height.max(1));
    let clamped = node.line_offset.min(max_offset);
    node.line_offset = clamped;
    clamped
}

fn syntect_to_ratatui_style(style: syntect::highlighting::Style) -> ratatui::style::Style {
    // let bg = style.background;
    let fg = style.foreground;
    ratatui::style::Style::default()
        .fg(ratatui::style::Color::Rgb(fg.r, fg.g, fg.b))
        // .bg(ratatui::style::Color::Rgb(bg.r, bg.g, bg.b))
        .add_modifier(
            if style
                .font_style
                .contains(syntect::highlighting::FontStyle::BOLD)
            {
                ratatui::style::Modifier::BOLD
            } else {
                ratatui::style::Modifier::empty()
            },
        )
        .add_modifier(
            if style
                .font_style
                .contains(syntect::highlighting::FontStyle::UNDERLINE)
            {
                ratatui::style::Modifier::UNDERLINED
            } else {
                ratatui::style::Modifier::empty()
            },
        )
        .add_modifier(
            if style
                .font_style
                .contains(syntect::highlighting::FontStyle::ITALIC)
            {
                ratatui::style::Modifier::ITALIC
            } else {
                ratatui::style::Modifier::empty()
            },
        )
}

fn primary_text_style() -> Style {
    let mut style = Style::default().fg(configure::themed_color(|colors| colors.text.primary));
    if configure::prefers_strong_text() {
        style = style.bold();
    }
    style
}

fn highlight_theme_name() -> &'static str {
    if configure::prefers_strong_text() {
        "base16-ocean.light"
    } else {
        "base16-ocean.dark"
    }
}

static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(|| {
    let defaults = SyntaxSet::load_defaults_newlines();
    let Ok(toml) =
        SyntaxDefinition::load_from_str(include_str!("syntaxes/TOML.sublime-syntax"), true, None)
    else {
        return defaults;
    };
    let mut builder = defaults.into_builder();
    builder.add(toml);
    builder.build()
});
static THEME_SET: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);

pub fn highlighted_lines(string: &str, hl: &str) -> Option<Vec<Line<'static>>> {
    let syntax = SYNTAX_SET.find_syntax_by_extension(hl)?;
    let mut h = HighlightLines::new(syntax, &THEME_SET.themes[highlight_theme_name()]);
    let string = if hl == "json" {
        serde_json::from_str::<serde_json::Value>(string)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
            .unwrap_or_else(|| string.to_string())
    } else {
        string.to_string()
    };
    let string = display_text(&string);

    let mut highlighted = Vec::new();
    for line in LinesWithEndings::from(&string) {
        let ranges = h
            .highlight_line(line, &SYNTAX_SET)
            .unwrap_or_else(|_| vec![(syntect::highlighting::Style::default(), line)]);
        let spans = ranges
            .into_iter()
            .map(|(style, text)| Span::styled(text.to_string(), syntect_to_ratatui_style(style)))
            .collect::<Vec<_>>();
        highlighted.push(Line::from(spans));
    }
    Some(highlighted)
}

pub fn render_hl_string<T: ToString>(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    string: T,
    hl: String,
) {
    let syntax = match SYNTAX_SET.find_syntax_by_extension(&hl) {
        Some(s) => s,
        None => return render_raw_string(f, area, node, string, primary_text_style()),
    };
    let mut h = HighlightLines::new(syntax, &THEME_SET.themes[highlight_theme_name()]);
    let string = string.to_string();
    let string = if hl == "json" {
        serde_json::from_str::<serde_json::Value>(&string)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
            .unwrap_or(string)
    } else {
        string
    };
    let string = display_text(&string);
    let total_lines = split_display_lines(&string).len().max(1);
    let line_offset = clamp_line_offset(node, total_lines, area.height as usize);
    let mut escaped_lines = Vec::new();

    let mut skips = line_offset;
    for line in LinesWithEndings::from(&string) {
        let ranges: Vec<(syntect::highlighting::Style, &str)> = h
            .highlight_line(line, &SYNTAX_SET)
            .unwrap_or_else(|_| vec![(syntect::highlighting::Style::default(), line)]);
        let mut spans = vec![];
        for (style, text) in ranges {
            let style = syntect_to_ratatui_style(style);
            let mut span = Span::raw(text);
            span.style = style;
            spans.push(span);
        }
        if skips > 0 {
            skips -= 1;
        } else {
            escaped_lines.push(Line::from(spans));
            if escaped_lines.len() >= area.height as usize {
                break;
            }
        }
    }
    let visible_line_count = escaped_lines.len().max(1);
    let line_num = (line_offset + visible_line_count).to_string().len() as u16;
    let (line_num_area, text_area) = split_string_linenumber(*area, line_num);
    render_linenums(f, &line_num_area, line_offset, visible_line_count);
    let string = Text::from(escaped_lines);
    f.render_widget(
        Paragraph::new(string)
            .style(primary_text_style())
            .wrap(Wrap { trim: false }),
        text_area,
    );
}

fn split_string_linenumber(area: Rect, max: u16) -> (Rect, Rect) {
    let chunks = Layout::default()
        .direction(ratatui::layout::Direction::Horizontal)
        .constraints([Constraint::Length(max), Constraint::Min(0)])
        .spacing(1)
        .split(area);
    (chunks[0], chunks[1])
}

fn render_linenums(f: &mut Frame, area: &Rect, line_offset: usize, visible_lines: usize) {
    let first_line_num = line_offset + 1;
    let line_nums: Vec<String> = (first_line_num..first_line_num + visible_lines)
        .map(|n| n.to_string())
        .collect();
    let lines = Text::from(line_nums.join("\n"));
    f.render_widget(
        Paragraph::new(lines)
            .style(
                ratatui::style::Style::default()
                    .fg(configure::themed_color(|colors| colors.text.line_num)),
            )
            .alignment(Alignment::Right)
            .wrap(Wrap { trim: false }),
        *area,
    );
}

fn render_raw_string<T: ToString>(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    string: T,
    style: Style,
) {
    let string = display_text(&string.to_string());
    let lines = split_display_lines(&string);
    let line_offset = clamp_line_offset(node, lines.len().max(1), area.height as usize);
    let visible_lines = lines
        .iter()
        .skip(line_offset)
        .take(area.height as usize)
        .map(|line| {
            line.chars()
                .skip(node.col_offset.max(0) as usize)
                .collect::<String>()
        })
        .map(Line::from)
        .collect_vec();
    let visible_line_count = visible_lines.len().max(1);
    let line_num = (line_offset + visible_line_count).to_string().len() as u16;
    let (line_num_area, text_area) = split_string_linenumber(*area, line_num);
    render_linenums(f, &line_num_area, line_offset, visible_line_count);
    let string = Text::from(visible_lines);

    f.render_widget(
        Paragraph::new(string)
            .style(style)
            .wrap(Wrap { trim: false }),
        text_area,
    );
}

pub fn render_error<T: ToString>(f: &mut Frame, area: &Rect, error: T) {
    f.render_widget(
        Paragraph::new(error.to_string()).style(
            ratatui::style::Style::default()
                .fg(configure::themed_color(|colors| colors.text.error)),
        ),
        *area,
    );
}

pub fn render_empty_dataset(f: &mut Frame, area: &Rect) {
    let text = Text::from(vec![
        Line::from("This dataset is gloriously empty."),
        Line::from(""),
        Line::from("No rows. No values. Just pure potential."),
        Line::from(""),
        Line::from("   (a tiny void is vibing here)"),
    ]);
    let paragraph = Paragraph::new(text)
        .style(primary_text_style())
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(
                    ratatui::style::Style::default()
                        .fg(configure::themed_color(|colors| colors.surface.break_line)),
                )
                .title(configure::configured_symbol(|symbols| {
                    symbols.title.empty_dataset
                }))
                .title_alignment(Alignment::Center),
        );
    f.render_widget(paragraph, *area);
}

pub fn render_unsupported_rendering(f: &mut Frame, area: &Rect, selected_node: &Node, desc: &str) {
    let (ds, _) = match selected_node {
        Node::Dataset(DatasetHandle::Loaded(ds), attr) => (ds, attr),
        _ => return,
    };

    let inner_area = area.inner(ratatui::layout::Margin {
        horizontal: 2,
        vertical: 1,
    });
    let unsupported_msg = format!("Unsupported preview for dataset: {}", ds.name());
    f.render_widget(
        Paragraph::new(unsupported_msg).style(primary_text_style()),
        inner_area,
    );
    let why = format!("Reason: {}", desc);
    f.render_widget(
        Paragraph::new(why).style(primary_text_style()),
        inner_area.inner(ratatui::layout::Margin {
            horizontal: 2,
            vertical: 1,
        }),
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{display_text, highlighted_lines, render_string, SYNTAX_SET, THEME_SET};
    use crate::h5f::{H5FNode, Node};
    use ratatui::{backend::TestBackend, style::Style, text::Line, Terminal};
    use syntect::{easy::HighlightLines, parsing::SyntaxDefinition};

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn token_style(lines: &[Line<'_>], token: &str) -> Style {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains(token))
            .unwrap_or_else(|| panic!("missing highlighted token: {token}"))
            .style
    }

    fn draw(node: &mut H5FNode, text: &str, hint: Option<&str>, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(60, height)).unwrap();
        terminal
            .draw(|frame| {
                render_string(frame, &frame.area(), node, text, hint.map(str::to_owned));
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .chunks(60)
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn toml_grammar_loads_and_colors_comments_keys_and_strings() {
        let grammar = SyntaxDefinition::load_from_str(
            include_str!("syntaxes/TOML.sublime-syntax"),
            true,
            None,
        )
        .expect("bundled TOML grammar must load");
        assert_eq!(grammar.name, "TOML");
        assert_eq!(
            SYNTAX_SET.find_syntax_by_extension("toml").unwrap().name,
            "TOML"
        );

        let lines = highlighted_lines("# settings\nname = \"Ada\"\n", "toml").unwrap();
        let comment = token_style(&lines, "# settings");
        let key = token_style(&lines, "name");
        let string = token_style(&lines, "Ada");
        assert_ne!(comment, key);
        assert_ne!(key, string);
        assert_ne!(comment, string);

        let mut plain = HighlightLines::new(
            SYNTAX_SET.find_syntax_plain_text(),
            &THEME_SET.themes[super::highlight_theme_name()],
        );
        let plain_style = super::syntect_to_ratatui_style(
            plain.highlight_line("name", &SYNTAX_SET).unwrap()[0].0,
        );
        for style in [comment, key, string] {
            assert_ne!(style, plain_style);
        }
    }

    #[test]
    fn toml_preserves_formatting_and_multiline_string_state() {
        let source = concat!(
            "# settings\n",
            "[owner.details]\n",
            "\tname = \"Ada\"  # inline comment\n",
            "'literal key' = 'unchanged \\ text'\n",
            "description = \"\"\"first\n",
            "# not a comment\n",
            "  last\"\"\"\n",
            "literal = '''first\n",
            "# also a string\n",
            "last'''\n",
            "enabled = true\n",
            "started = 1979-05-27T07:32:00Z\n",
            "values = [1, -2.5e+3, 0xFF, false, { nested = 'inside table' }]\n",
            "[[items]]\n",
            "count = 1_000\n",
        );
        let lines = highlighted_lines(source, "toml").unwrap();
        assert_eq!(text(&lines), source);
        assert_eq!(lines.len(), source.lines().count());
        let string = token_style(&lines, "Ada");
        assert_eq!(token_style(&lines, "# not a comment"), string);
        assert_eq!(token_style(&lines, "# also a string"), string);
        assert_eq!(token_style(&lines, "inside table"), string);
        assert_ne!(token_style(&lines, "true"), string);
        assert_ne!(token_style(&lines, "1979-05-27T07:32:00Z"), string);
        assert_ne!(token_style(&lines, "1_000"), token_style(&lines, "count"));
    }

    #[test]
    fn json_hint_still_pretty_prints() {
        let lines = highlighted_lines("{\"pandas_version\":\"2.0\"}", "json").unwrap();
        assert_eq!(text(&lines), "{\n  \"pandas_version\": \"2.0\"\n}");
    }

    #[test]
    fn invalid_json_highlights_as_raw_text() {
        let lines = highlighted_lines("{not json}", "json").expect("json syntax is available");

        let rendered: String = lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(rendered, "{not json}");
    }

    #[test]
    fn unicode_horizontal_scroll_preserves_line_numbers() {
        let mut node = H5FNode::new(Node::Broken("unused".into()));
        node.line_offset = 1;
        node.col_offset = 1;
        let rows = draw(&mut node, "éclair\n東京 / α\n🙂id\nASCII", None, 2);
        // TestBackend keeps a blank cell under the second column of a wide glyph.
        assert_eq!(rows, ["2 京  / α", "3 id"]);
        assert_eq!(node.line_offset, 1);
        assert_eq!(node.col_offset, 1);

        node.line_offset = 0;
        node.col_offset = 2;
        assert_eq!(draw(&mut node, "éclair", None, 1), ["1 lair"]);
        node.col_offset = 100;
        assert_eq!(draw(&mut node, "東京", None, 1), ["1"]);
    }

    #[test]
    fn raw_scroll_clamps_and_retains_ascii_spacing_and_empty_lines() {
        let mut node = H5FNode::new(Node::Broken("unused".into()));
        node.line_offset = 99;
        node.col_offset = 2;
        assert_eq!(
            draw(&mut node, "zero\none\ntwo\nthree\n", None, 2),
            ["4 ree", "5"]
        );
        assert_eq!(node.line_offset, 3);
        node.col_offset = -1;
        assert_eq!(draw(&mut node, "ASCII", None, 1), ["1 ASCII"]);
    }

    #[test]
    fn unknown_hint_uses_raw_preview_and_unicode_scrolling() {
        let mut node = H5FNode::new(Node::Broken("unused".into()));
        node.col_offset = 1;
        assert_eq!(draw(&mut node, "éraw", Some("arrow-schema"), 1), ["1 raw"]);
        assert!(highlighted_lines("raw", "unknown-h5v-syntax").is_none());
    }

    #[test]
    fn display_controls_are_inert_but_newlines_and_tabs_remain() {
        let source = "safe\u{1b}[31m\u{07}\u{009b}\u{202e}text\tend\nnext";
        let expected = "safe�[31m���text\tend\nnext";
        assert_eq!(display_text(source), expected);
        let toml = format!("value = '''{source}'''\n");
        assert_eq!(
            text(&highlighted_lines(&toml, "toml").unwrap()),
            display_text(&toml)
        );
        let mut node = H5FNode::new(Node::Broken("unused".into()));
        let rows = draw(&mut node, "left\u{1b}[31m\u{202e}right\nnext", None, 2);
        assert_eq!(rows, ["1 left�[31m�right", "2 next"]);
        assert!(source.contains('\u{1b}'));
    }

    #[test]
    fn crlf_line_endings_retain_text_and_render_as_newlines() {
        let source = "# note\r\nname = 'Ada'\r\n";
        assert_eq!(text(&highlighted_lines(source, "toml").unwrap()), source);
        assert_eq!(display_text("a\rb\r\nc"), "a�b\r\nc");
        let mut node = H5FNode::new(Node::Broken("unused".into()));
        for hint in [None, Some("toml")] {
            assert_eq!(
                draw(&mut node, source, hint, 2),
                ["1 # note", "2 name = 'Ada'"]
            );
        }
    }

    #[test]
    fn toml_render_keeps_existing_line_offset_and_numbers() {
        let mut node = H5FNode::new(Node::Broken("unused".into()));
        node.line_offset = 1;
        let rows = draw(
            &mut node,
            "# note\nname = 'Ada'\nactive = true",
            Some("toml"),
            2,
        );
        assert_eq!(rows, ["2 name = 'Ada'", "3 active = true"]);
        assert_eq!(node.line_offset, 1);
    }
}
