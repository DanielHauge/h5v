use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};

use crate::{
    configure,
    health::HealthStatus,
    ui::{
        chrome::truncate_to_width,
        command::render_command_dialog,
        help::render_help,
        logs::render_logs,
        main_display::render_main_display,
        panes::{render_separator, split_panes, PaneSeparator, PaneSizes, PaneSplit},
        state::{self, AppState, AppToast, Mode},
        tree_view::render_tree,
    },
    GIT_VERSION,
};

use super::dialogs::{
    render_attribute_create_dialog, render_attribute_delete_dialog,
    render_fixed_string_overflow_dialog, render_fixed_string_resize_dialog,
};

const HEADER_HEIGHT: u16 = 1;
const COMMAND_BAR_HEIGHT: u16 = 6;

pub(crate) fn primary_text_style() -> Style {
    let mut style = Style::default().fg(configure::themed_color(|colors| colors.text.primary));
    if configure::prefers_strong_text() {
        style = style.bold();
    }
    style
}

pub(super) fn draw_app_frame(
    frame: &mut Frame<'_>,
    state: &mut AppState<'_>,
    new_version: Option<&str>,
) {
    let command_over_multichart = matches!(state.mode, Mode::Command)
        && matches!(state.command_return_mode, Mode::MultiChart);
    state.ui_layout = state::UiLayoutState::default();
    if !matches!(state.mode, Mode::Normal) {
        state.pane_sizes.drag = None;
    }
    let content_area = render_header(frame, frame.area(), state, new_version);
    let command_area = match state.mode {
        Mode::Command => command_modal_area(content_area),
        _ => Rect::new(0, 0, 0, 0),
    };

    if let Mode::Help = state.mode {
        render_help(frame, content_area, state);
        render_toast_overlay(frame, state, command_area);
        return;
    }
    if let Mode::Logs = state.mode {
        render_logs(frame, content_area, state);
        render_toast_overlay(frame, state, command_area);
        return;
    }
    if matches!(state.mode, Mode::MultiChart) || command_over_multichart {
        state.multi_chart.render(frame, content_area);
        if matches!(state.mode, Mode::Command) {
            render_command_dialog(frame, command_area, state);
        }
        render_toast_overlay(frame, state, command_area);
        return;
    }

    let show_tree_view = state.show_tree_view;
    state.stacked_tree_layout =
        use_stacked_tree_layout(content_area, &state.mode, state.show_tree_view);

    let main_display_area = match show_tree_view {
        true => {
            let (areas, separator) = make_panels_rect(content_area, &state.mode, &state.pane_sizes);
            state.ui_layout.tree_separator = separator;
            let (tree_area, main_display_area) = (areas[0], areas[1]);
            render_tree(frame, tree_area, state);
            main_display_area
        }
        false => content_area,
    };

    match state.mode {
        Mode::Search => {}
        Mode::Command
        | Mode::Normal
        | Mode::AttributeCreateDialog
        | Mode::AttributeDeleteDialog
        | Mode::FixedStringOverflowDialog
        | Mode::FixedStringResizeDialog => {
            let Some(selected_node) = state
                .treeview
                .get(state.tree_view_cursor)
                .map(|item| item.node.clone())
            else {
                render_error(frame, "Error: no tree node is currently selected");
                return;
            };
            match render_main_display(frame, &main_display_area, &selected_node, state) {
                Ok(()) => {}
                Err(error) => render_error(frame, &format!("Error: {error}")),
            }
        }
        Mode::Help => {}
        Mode::Logs => {}
        Mode::MultiChart => {}
    }

    if matches!(state.mode, Mode::Normal) {
        let separators = [
            state.ui_layout.tree_separator,
            state.ui_layout.attributes_separator,
        ];
        if !separators
            .iter()
            .flatten()
            .any(|separator| Some(separator.kind) == state.pane_sizes.drag)
        {
            state.pane_sizes.drag = None;
        }
        for separator in separators.into_iter().flatten() {
            render_separator(
                frame,
                separator,
                state.pane_sizes.drag == Some(separator.kind),
            );
        }
    }

    match state.mode {
        Mode::Command => render_command_dialog(frame, command_area, state),
        Mode::AttributeCreateDialog => render_attribute_create_dialog(frame, content_area, state),
        Mode::AttributeDeleteDialog => render_attribute_delete_dialog(frame, content_area, state),
        Mode::FixedStringOverflowDialog => {
            render_fixed_string_overflow_dialog(frame, content_area, state)
        }
        Mode::FixedStringResizeDialog => {
            render_fixed_string_resize_dialog(frame, content_area, state)
        }
        _ => {}
    }
    render_toast_overlay(frame, state, command_area);
}

pub(super) fn render_error(frame: &mut Frame<'_>, error: &str) {
    let error_text = Text::from(error);
    let error_paragraph = Paragraph::new(error_text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(
                    Style::default().fg(configure::themed_color(|colors| colors.text.error)),
                )
                .border_type(ratatui::widgets::BorderType::Rounded)
                .title(configure::configured_symbol(|symbols| symbols.title.error))
                .title_style(
                    Style::default()
                        .fg(configure::themed_color(|colors| colors.surface.panel_title))
                        .bold(),
                )
                .title_alignment(Alignment::Center),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(error_paragraph, frame.area());
}

fn make_panels_rect(
    area: Rect,
    mode: &Mode,
    sizes: &PaneSizes,
) -> ([Rect; 2], Option<PaneSeparator>) {
    if let Mode::Search = mode {
        (
            [area, Rect::new(area.right(), area.y, 0, area.height)],
            None,
        )
    } else {
        let layout = configure::current_auto_layout_settings();
        let tree_constraint = layout.tree.unfocused.as_constraint();
        if area.width < 100 {
            return split_panes(
                area,
                PaneSplit::TreeHeight,
                [Constraint::Percentage(30), Constraint::Fill(1)],
                sizes,
            );
        }

        split_panes(
            area,
            PaneSplit::TreeWidth,
            [tree_constraint, Constraint::Fill(1)],
            sizes,
        )
    }
}

fn use_stacked_tree_layout(area: Rect, mode: &Mode, show_tree_view: bool) -> bool {
    show_tree_view && !matches!(mode, Mode::Search) && area.width < 100
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::{
        configure::{
            reset_config, set_auto_layout_settings, AutoLayoutSettings, LayoutSize,
            PanelLayoutSizes, ThemeName,
        },
        ui::{
            panes::PaneSizes,
            state::{Focus, LastFocused, Mode},
            test_support::renderer_state,
        },
    };

    use super::{draw_app_frame, make_panels_rect};
    use ratatui::{backend::TestBackend, layout::Rect, Terminal};

    #[test]
    fn tree_width_uses_the_default_unfocused_size_regardless_of_focus_setting() {
        let _guard = crate::test_support::serial_test_guard();
        reset_config(ThemeName::Dark);
        let sizes = PaneSizes::default();
        let (default_panels, _) = make_panels_rect(Rect::new(0, 0, 120, 40), &Mode::Normal, &sizes);
        assert_eq!(default_panels[0].width, 19);

        set_auto_layout_settings(&AutoLayoutSettings {
            tree: PanelLayoutSizes::new(LayoutSize::max(60), LayoutSize::percent(16)),
            attributes: PanelLayoutSizes::new(LayoutSize::max(12), LayoutSize::cells(5)),
            content: PanelLayoutSizes::new(LayoutSize::fill(), LayoutSize::fill()),
        });

        let (panels, _) = make_panels_rect(Rect::new(0, 0, 120, 40), &Mode::Normal, &sizes);
        assert_eq!(panels[0].width, 19);

        reset_config(ThemeName::Dark);
    }

    #[test]
    fn narrow_layout_uses_a_height_not_the_tree_width_constraint() {
        let _guard = crate::test_support::serial_test_guard();
        reset_config(ThemeName::Dark);
        let (panels, _) = make_panels_rect(
            Rect::new(0, 0, 80, 50),
            &Mode::Normal,
            &PaneSizes::default(),
        );

        assert_eq!(panels[0].height, 15);
        assert_eq!(panels[1].height, 35);
    }

    #[test]
    fn pane_rectangles_are_stable_across_focus_metadata_and_manual_sizes() {
        let _guard = crate::test_support::serial_test_guard();
        reset_config(ThemeName::Dark);
        set_auto_layout_settings(&AutoLayoutSettings {
            tree: PanelLayoutSizes::new(LayoutSize::max(60), LayoutSize::percent(26)),
            attributes: PanelLayoutSizes::new(LayoutSize::max(12), LayoutSize::cells(8)),
            content: PanelLayoutSizes::new(LayoutSize::fill(), LayoutSize::cells(4)),
        });
        let mut state = renderer_state();
        state.show_tree_view = true;
        state.root.borrow_mut().computed_attributes = Some(crate::h5f::ComputedAttributes {
            longest_name_length: 0,
            attributes: vec![],
            rendered_rows: vec![],
        });
        state.compute_tree_view();
        for (width, height) in [(120, 40), (80, 40)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for manual in [false, true] {
                state.pane_sizes = if manual {
                    PaneSizes {
                        tree_width: Some(40),
                        tree_height: Some(10),
                        attributes_height: Some(6),
                        ..Default::default()
                    }
                } else {
                    PaneSizes::default()
                };
                let mut expected = None;
                for focus in [
                    Focus::Content,
                    Focus::Attributes,
                    Focus::Tree(LastFocused::Content),
                    Focus::Tree(LastFocused::Attributes),
                ] {
                    state.focus = focus;
                    terminal
                        .draw(|f| draw_app_frame(f, &mut state, None))
                        .unwrap();
                    let rectangles = (
                        state.ui_layout.tree.unwrap().outer,
                        state.ui_layout.attributes.as_ref().unwrap().outer,
                        state.ui_layout.content.unwrap(),
                    );
                    assert_eq!(rectangles.1.height, if manual { 6 } else { 8 });
                    if let Some(expected) = expected {
                        assert_eq!(rectangles, expected);
                    } else {
                        expected = Some(rectangles);
                    }
                }
                state
                    .root
                    .borrow_mut()
                    .computed_attributes
                    .as_mut()
                    .unwrap()
                    .rendered_rows = (0..30)
                    .map(|i| crate::h5f::RenderedAttributeRow::section(&format!("Section {i}")))
                    .collect();
                terminal
                    .draw(|f| draw_app_frame(f, &mut state, None))
                    .unwrap();
                assert_eq!(state.ui_layout.content.unwrap(), expected.unwrap().2);
                // Metadata becoming unavailable cannot resize the panes either.
                state.root.borrow_mut().computed_attributes = None;
                terminal
                    .draw(|f| draw_app_frame(f, &mut state, None))
                    .unwrap();
                assert_eq!(state.ui_layout.content.unwrap(), expected.unwrap().2);
                state.root.borrow_mut().computed_attributes =
                    Some(crate::h5f::ComputedAttributes {
                        longest_name_length: 0,
                        attributes: vec![],
                        rendered_rows: vec![],
                    });
            }
        }
        reset_config(ThemeName::Dark);
    }

    #[test]
    fn pane_border_colors_follow_focus_in_dark_and_light_layouts() {
        let _guard = crate::test_support::serial_test_guard();
        for theme in [ThemeName::Dark, ThemeName::Light] {
            reset_config(theme);
            let active = crate::configure::themed_color(|colors| colors.accent.symbol);
            let inactive = crate::configure::themed_color(|colors| colors.help.muted);
            assert_ne!(active, inactive);
            for width in [120, 80] {
                let mut state = renderer_state();
                state.show_tree_view = true;
                state.root.borrow_mut().computed_attributes =
                    Some(crate::h5f::ComputedAttributes {
                        longest_name_length: 0,
                        attributes: vec![],
                        rendered_rows: vec![],
                    });
                state.compute_tree_view();
                let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
                for focus in [
                    Focus::Content,
                    Focus::Attributes,
                    Focus::Tree(LastFocused::Content),
                    Focus::Tree(LastFocused::Attributes),
                ] {
                    state.focus = focus.clone();
                    terminal
                        .draw(|frame| draw_app_frame(frame, &mut state, None))
                        .unwrap();
                    let panes = [
                        (
                            state.ui_layout.tree.unwrap().outer,
                            matches!(focus, Focus::Tree(_)),
                        ),
                        (
                            state.ui_layout.attributes.as_ref().unwrap().outer,
                            matches!(focus, Focus::Attributes),
                        ),
                        (
                            state.ui_layout.content.unwrap(),
                            matches!(focus, Focus::Content),
                        ),
                    ];
                    let buffer = terminal.backend().buffer();
                    for (area, focused) in panes {
                        for position in [
                            (area.x, area.y),
                            (area.right() - 1, area.y),
                            (area.x, area.bottom() - 1),
                            (area.right() - 1, area.bottom() - 1),
                        ] {
                            let cell = &buffer[position];
                            assert!(
                                matches!(cell.symbol(), "╭" | "╮" | "╰" | "╯"),
                                "missing pane border at {position:?}"
                            );
                            assert_eq!(cell.fg, if focused { active } else { inactive });
                        }
                    }
                    for (area, focused) in &panes[..2] {
                        assert_eq!(
                            buffer[(area.x, area.y)].bg,
                            crate::configure::themed_color(|colors| {
                                if *focused {
                                    colors.surface.focus_bg
                                } else {
                                    colors.surface.bg
                                }
                            })
                        );
                    }
                    let tree = state.ui_layout.tree.as_ref().unwrap();
                    assert_eq!(
                        buffer[(tree.inner.x, tree.inner.y)].bg,
                        crate::configure::themed_color(|colors| {
                            if matches!(focus, Focus::Tree(_)) {
                                colors.surface.highlight_bg
                            } else {
                                colors.surface.bg
                            }
                        })
                    );
                    for separator in [
                        state.ui_layout.tree_separator.unwrap(),
                        state.ui_layout.attributes_separator.unwrap(),
                    ] {
                        let rendered: String = (separator.area.y..separator.area.bottom())
                            .flat_map(|y| {
                                (separator.area.x..separator.area.right())
                                    .map(move |x| buffer[(x, y)].symbol())
                            })
                            .collect();
                        assert!(rendered.contains(if separator.area.width == 1 {
                            "↔"
                        } else {
                            "↕"
                        }));
                        assert!(!rendered.contains("drag"));
                    }
                }
            }
        }
        reset_config(ThemeName::Dark);
    }

    #[test]
    fn content_outline_survives_empty_dataset_views() {
        use crate::ui::{state::ContentShowMode, test_support::dataset_node};

        let _guard = crate::test_support::serial_test_guard();
        reset_config(ThemeName::Dark);
        let temporary = tempfile::NamedTempFile::new().unwrap();
        let file = hdf5_metno::File::create(temporary.path()).unwrap();
        let dataset = file
            .new_dataset::<f64>()
            .shape((0, 2, 2))
            .create("empty")
            .unwrap();
        let mut state = renderer_state();
        *state.root.borrow_mut() = dataset_node(&dataset);
        state.compute_tree_view();
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        for mode in [
            ContentShowMode::Preview,
            ContentShowMode::Matrix,
            ContentShowMode::Heatmap,
        ] {
            state.content_mode = mode.handle();
            for focus in [Focus::Content, Focus::Attributes] {
                state.focus = focus.clone();
                terminal
                    .draw(|frame| draw_app_frame(frame, &mut state, None))
                    .unwrap();
                let area = state.ui_layout.content.unwrap();
                let border = &terminal.backend().buffer()[(area.x, area.y)];
                assert_eq!(border.symbol(), "╭");
                assert_eq!(
                    border.fg,
                    crate::configure::themed_color(|colors| {
                        if matches!(focus, Focus::Content) {
                            colors.accent.symbol
                        } else {
                            colors.help.muted
                        }
                    })
                );
            }
        }
    }

    #[test]
    fn mouse_drags_resize_the_rendered_borders_in_wide_and_stacked_layouts() {
        use crate::ui::input::handle_input_event;
        use ratatui::crossterm::event::{
            Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let _guard = crate::test_support::serial_test_guard();
        reset_config(ThemeName::Dark);
        for width in [120, 80] {
            let mut state = renderer_state();
            state.show_tree_view = true;
            state.compute_tree_view();
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
            terminal
                .draw(|f| draw_app_frame(f, &mut state, None))
                .unwrap();
            for tree in [true, false] {
                let separator = if tree {
                    state.ui_layout.tree_separator.unwrap()
                } else {
                    state.ui_layout.attributes_separator.unwrap()
                };
                let mut position = (separator.area.x, separator.area.y);
                for kind in [
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::Drag(MouseButton::Left),
                    MouseEventKind::Up(MouseButton::Left),
                ] {
                    if matches!(kind, MouseEventKind::Drag(_)) {
                        if tree && width >= 100 {
                            position.0 += 4;
                        } else {
                            position.1 += 4;
                        }
                    }
                    handle_input_event(
                        &mut state,
                        Event::Mouse(MouseEvent {
                            kind,
                            column: position.0,
                            row: position.1,
                            modifiers: KeyModifiers::NONE,
                        }),
                    )
                    .unwrap();
                    terminal
                        .draw(|f| draw_app_frame(f, &mut state, None))
                        .unwrap();
                }
                let resized = if tree {
                    state.ui_layout.tree_separator.unwrap()
                } else {
                    state.ui_layout.attributes_separator.unwrap()
                };
                assert_eq!(resized.size, separator.size + 4);
                assert!(state.pane_sizes.drag.is_none());
                assert!(matches!(state.focus, Focus::Content));
            }
        }
    }

    #[test]
    fn hidden_search_and_tiny_panes_have_no_phantom_separators() {
        let _guard = crate::test_support::serial_test_guard();
        reset_config(ThemeName::Dark);
        let mut state = renderer_state();
        state.compute_tree_view();
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|f| draw_app_frame(f, &mut state, None))
            .unwrap();
        assert!(state.ui_layout.tree_separator.is_none());
        assert!(state.ui_layout.attributes_separator.is_none());
        state.show_tree_view = true;
        state.pane_sizes.tree_width = Some(42);
        state.pane_sizes.attributes_height = Some(6);
        terminal
            .draw(|f| draw_app_frame(f, &mut state, None))
            .unwrap();
        let content = state.ui_layout.content.unwrap();
        state.show_tree_view = false;
        terminal
            .draw(|f| draw_app_frame(f, &mut state, None))
            .unwrap();
        assert!(state.ui_layout.tree_separator.is_none());
        assert!(state.ui_layout.attributes_separator.is_none());
        state.show_tree_view = true;
        terminal
            .draw(|f| draw_app_frame(f, &mut state, None))
            .unwrap();
        assert_eq!(state.ui_layout.content.unwrap(), content);
        state.content_mode = crate::ui::state::ContentShowMode::Heatmap.handle();
        terminal
            .draw(|f| draw_app_frame(f, &mut state, None))
            .unwrap();
        assert!(state.ui_layout.tree_separator.is_some());
        assert!(state.ui_layout.attributes_separator.is_none());
        state.mode = Mode::Search;
        terminal
            .draw(|f| draw_app_frame(f, &mut state, None))
            .unwrap();
        assert!(state.ui_layout.tree_separator.is_none());
        assert!(state.ui_layout.attributes_separator.is_none());
        state.mode = Mode::Normal;
        state.content_mode = crate::ui::state::ContentShowMode::Preview.handle();
        for (width, height) in [(1, 1), (3, 2), (8, 5), (80, 4)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|f| draw_app_frame(f, &mut state, None))
                .unwrap();
            assert!(state.ui_layout.tree_separator.is_none());
        }
    }
}

fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &mut AppState<'_>,
    new_version: Option<&str>,
) -> Rect {
    if area.height <= HEADER_HEIGHT {
        return area;
    }

    let sections =
        Layout::vertical([Constraint::Length(HEADER_HEIGHT), Constraint::Min(0)]).split(area);
    let header_area = sections[0];
    let body_area = sections[1];

    let columns = Layout::horizontal([
        Constraint::Percentage(32),
        Constraint::Percentage(40),
        Constraint::Percentage(28),
    ])
    .split(header_area);

    frame.render_widget(
        Paragraph::new(Line::raw("")).style(
            Style::default()
                .bg(configure::themed_color(|colors| colors.surface.bg_val3))
                .fg(configure::themed_color(|colors| colors.text.primary)),
        ),
        header_area,
    );

    let left = Line::from(vec![
        Span::styled(
            if state.readonly {
                configure::configured_symbol(|symbols| symbols.badge.readonly)
            } else {
                configure::configured_symbol(|symbols| symbols.badge.writable)
            },
            Style::default()
                .fg(if state.readonly {
                    configure::themed_color(|colors| colors.status.readonly)
                } else {
                    configure::themed_color(|colors| colors.status.writable)
                })
                .bold(),
        ),
        if state.file_watch.linked {
            Span::styled(
                configure::configured_symbol(|symbols| symbols.badge.linked),
                Style::default().fg(configure::themed_color(|colors| colors.status.linked)),
            )
        } else {
            Span::raw("")
        },
        if state.compatibility_mode {
            Span::styled(
                configure::configured_symbol(|symbols| symbols.badge.compatibility_mode),
                Style::default()
                    .fg(configure::themed_color(|colors| colors.status.compability))
                    .bold(),
            )
        } else {
            Span::raw("")
        },
        if state.configuration_warning.is_some() {
            Span::styled(
                " ! config ",
                Style::default()
                    .fg(configure::themed_color(|colors| colors.toast.warning))
                    .bold(),
            )
        } else {
            Span::raw("")
        },
    ]);
    frame.render_widget(Paragraph::new(left).style(primary_text_style()), columns[0]);

    let mut center = vec![
        Span::styled(
            " h5v ",
            Style::default()
                .fg(configure::themed_color(|colors| colors.content.app_brand))
                .bg(configure::themed_color(|colors| colors.surface.title_bg))
                .bold(),
        ),
        Span::raw(" "),
        Span::styled(
            GIT_VERSION,
            Style::default()
                .fg(configure::themed_color(|colors| colors.content.app_version))
                .bold(),
        ),
    ];
    if let Some(new_version) = new_version {
        center.push(Span::raw("  "));
        center.push(Span::styled(
            format!("update available: {new_version}"),
            Style::default()
                .fg(configure::themed_color(|colors| {
                    colors.status.update_available
                }))
                .bold(),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(center))
            .style(primary_text_style())
            .alignment(Alignment::Center),
        columns[1],
    );

    let mchart_label = format!(
        " 📊 mchart [{}/{}] ",
        state.multi_chart.visible_item_count(),
        state.multi_chart.chart_items().len()
    );
    let mchart_style = if matches!(state.mode, Mode::MultiChart) {
        Style::default()
            .fg(configure::themed_color(|colors| colors.accent.selection_fg))
            .bg(configure::themed_color(|colors| colors.accent.selection_bg))
            .bold()
    } else {
        Style::default()
            .fg(configure::themed_color(|colors| colors.help.description))
            .bg(configure::themed_color(|colors| colors.surface.help_key_bg))
            .bold()
    };
    let right = Line::from(vec![
        Span::styled(mchart_label.clone(), mchart_style),
        Span::raw(" "),
        Span::styled(
            "(type ? for help)",
            Style::default().fg(configure::themed_color(|colors| colors.content.help_hint)),
        ),
    ]);
    let health_badge = health_badge_spans(state);
    let right = if health_badge.is_empty() {
        right
    } else {
        let mut spans = right.spans;
        spans.push(Span::raw(" "));
        spans.extend(health_badge);
        Line::from(spans)
    };
    let right_width = right.width() as u16;
    let mchart_width = Line::from(mchart_label.as_str()).width() as u16;
    let right_start_x = columns[2]
        .x
        .saturating_add(columns[2].width.saturating_sub(right_width));
    state.ui_layout.mchart_toggle = Some(Rect {
        x: right_start_x,
        y: columns[2].y,
        width: mchart_width,
        height: columns[2].height,
    });
    state.ui_layout.help_toggle = Some(Rect {
        x: right_start_x.saturating_add(mchart_width + 1),
        y: columns[2].y,
        width: right_width.saturating_sub(mchart_width + 1),
        height: columns[2].height,
    });
    frame.render_widget(
        Paragraph::new(right).alignment(Alignment::Right),
        columns[2],
    );
    body_area
}

fn health_badge_spans(state: &AppState<'_>) -> Vec<Span<'static>> {
    let (warning_count, fail_count) = health_issue_counts(state);
    let mut spans = Vec::new();
    if warning_count > 0 {
        spans.push(Span::styled(
            format!(
                "{warning_count}{}",
                health_status_symbol(HealthStatus::Warning)
            ),
            Style::default()
                .fg(configure::themed_color(|colors| colors.toast.warning))
                .bold(),
        ));
    }
    if fail_count > 0 {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            format!("{fail_count}{}", health_status_symbol(HealthStatus::Fail)),
            Style::default()
                .fg(configure::themed_color(|colors| colors.text.error))
                .bold(),
        ));
    }
    spans
}

fn health_issue_counts(state: &AppState<'_>) -> (usize, usize) {
    let runtime = crate::compat::run_runtime_healthcheck(
        crate::compat::current(),
        state.image_protocol_enabled,
    );
    let snapshot = configure::current_registry_snapshot();
    let plugin_statuses = snapshot.plugins().map(|plugin| plugin.health_status);
    let reported_statuses = crate::health::reported_health_issues()
        .into_iter()
        .map(|issue| issue.result.status);
    runtime
        .into_iter()
        .map(|result| result.status)
        .chain(plugin_statuses)
        .chain(reported_statuses)
        .fold((0usize, 0usize), |(warning, fail), status| match status {
            HealthStatus::Healthy => (warning, fail),
            HealthStatus::Warning => (warning + 1, fail),
            HealthStatus::Fail => (warning, fail + 1),
        })
}

fn health_status_symbol(status: HealthStatus) -> &'static str {
    match status {
        HealthStatus::Healthy => "●",
        HealthStatus::Warning => "▲",
        HealthStatus::Fail => "✖",
    }
}

fn command_modal_area(area: Rect) -> Rect {
    if area.width == 0 || area.height == 0 {
        return Rect::new(0, 0, 0, 0);
    }
    let width = area.width.clamp(24, 96);
    let height = area.height.min(COMMAND_BAR_HEIGHT.max(6));
    let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
    let y = area
        .y
        .saturating_add(3)
        .min(area.bottom().saturating_sub(height).max(area.y));
    Rect::new(x, y, width, height)
}

fn render_toast_overlay(frame: &mut Frame<'_>, state: &AppState<'_>, command_area: Rect) {
    let Some((label, message, accent_color)) = toast_parts(&state.toast) else {
        return;
    };
    let area = toast_overlay_area(frame.area(), command_area);
    if area.width == 0 || area.height == 0 {
        return;
    }

    let base_bg = configure::themed_color(|colors| colors.surface.title_bg);
    let base_fg = configure::themed_color(|colors| colors.text.primary);
    let label_fg = configure::themed_color(|colors| colors.surface.bg);
    let label_text = format!(" {label} ");
    let available_message_width = area
        .width
        .saturating_sub(label_text.chars().count() as u16)
        .saturating_sub(1) as usize;
    let message = truncate_to_width(message, available_message_width);

    let line = Line::from(vec![
        Span::styled(
            label_text,
            Style::default().fg(label_fg).bg(accent_color).bold(),
        ),
        Span::styled(" ", Style::default().bg(base_bg)),
        Span::styled(message, Style::default().fg(base_fg).bg(base_bg)),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(base_bg)),
        area,
    );
}

fn toast_overlay_area(frame_area: Rect, command_area: Rect) -> Rect {
    if frame_area.width == 0 || frame_area.height == 0 {
        return Rect::new(0, 0, 0, 0);
    }
    let command_is_bottom_docked =
        command_area.height > 0 && command_area.y > frame_area.y + frame_area.height / 2;
    let y = if command_is_bottom_docked && command_area.y > frame_area.y {
        command_area.y.saturating_sub(1)
    } else {
        frame_area.bottom().saturating_sub(1)
    };
    Rect::new(frame_area.x, y, frame_area.width, 1)
}

fn toast_parts(toast: &AppToast) -> Option<(&'static str, &str, ratatui::style::Color)> {
    match toast {
        AppToast::Empty => None,
        AppToast::Info(message) => Some((
            "INFO",
            message.as_str(),
            configure::themed_color(|colors| colors.toast.info),
        )),
        AppToast::Warning(message) => Some((
            "WARNING",
            message.as_str(),
            configure::themed_color(|colors| colors.toast.warning),
        )),
        AppToast::Error(message) => Some((
            "ERROR",
            message.as_str(),
            configure::themed_color(|colors| colors.text.error),
        )),
    }
}
