use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::{
    error::AppError,
    ui::{
        attributes::navigate_metadata_grid,
        chart_math::point_in_rect,
        panes::PaneSplit,
        state::{AttributeViewSelection, ContentShowMode, Focus, HelpTab, Mode},
    },
};

use super::{super::state::AppState, EventResult};

pub(super) fn handle_global_mouse_event(
    state: &mut AppState<'_>,
    mouse_event: MouseEvent,
) -> Result<Option<EventResult>, AppError> {
    match mouse_event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if state
                .ui_layout
                .mchart_toggle
                .is_some_and(|rect| point_in_rect(rect, mouse_event.column, mouse_event.row))
            {
                state.mode = if matches!(state.mode, Mode::MultiChart) {
                    Mode::Normal
                } else {
                    Mode::MultiChart
                };
                state.pending_chord = None;
                return Ok(Some(EventResult::Redraw));
            }
            if state
                .ui_layout
                .help_toggle
                .is_some_and(|rect| point_in_rect(rect, mouse_event.column, mouse_event.row))
            {
                if matches!(state.mode, Mode::Help) {
                    state.mode = state.help_return_mode.clone();
                } else {
                    state.help_return_mode = state.mode.clone();
                    if has_header_health_issues(state) {
                        state.help.selected_tab = HelpTab::Health;
                        state.help.health_section = 0;
                    }
                    state.help.scroll_offset = 0;
                    state.mode = Mode::Help;
                }
                state.pending_chord = None;
                return Ok(Some(EventResult::Redraw));
            }

            fn has_header_health_issues(state: &AppState<'_>) -> bool {
                crate::compat::run_runtime_healthcheck(
                    crate::compat::current(),
                    state.image_protocol_enabled,
                )
                .into_iter()
                .any(|result| result.status != crate::health::HealthStatus::Healthy)
                    || crate::health::reported_health_issues()
                        .into_iter()
                        .any(|issue| issue.result.status != crate::health::HealthStatus::Healthy)
                    || crate::configure::current_registry_snapshot()
                        .plugins()
                        .any(|plugin| plugin.health_status != crate::health::HealthStatus::Healthy)
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

pub(super) fn handle_normal_mouse_event(
    state: &mut AppState<'_>,
    mouse_event: MouseEvent,
) -> Result<EventResult, AppError> {
    state.pending_chord = None;

    if let Some(result) = handle_pane_mouse(state, mouse_event) {
        return Ok(result);
    }

    match mouse_event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            handle_left_click(state, mouse_event.column, mouse_event.row, false)
        }
        MouseEventKind::Down(MouseButton::Right) => {
            if crate::ui::preview::chart::zoom_histogram_selection(state) {
                Ok(EventResult::Redraw)
            } else if let EventResult::Redraw =
                handle_preview_chart_right_mouse_down(state, mouse_event.column, mouse_event.row)?
            {
                Ok(EventResult::Redraw)
            } else {
                handle_right_mouse_down(state, mouse_event.column, mouse_event.row)
            }
        }
        MouseEventKind::Drag(MouseButton::Right) => {
            if let EventResult::Redraw =
                handle_preview_chart_right_mouse_drag(state, mouse_event.column, mouse_event.row)?
            {
                Ok(EventResult::Redraw)
            } else {
                handle_right_mouse_drag(state, mouse_event.column, mouse_event.row)
            }
        }
        MouseEventKind::Up(MouseButton::Right) => {
            if let EventResult::Redraw =
                handle_preview_chart_right_mouse_up(state, mouse_event.column, mouse_event.row)?
            {
                Ok(EventResult::Redraw)
            } else {
                handle_right_mouse_up(state, mouse_event.column, mouse_event.row)
            }
        }
        MouseEventKind::ScrollUp => {
            if let EventResult::Redraw =
                handle_attributes_scroll(state, mouse_event.column, mouse_event.row, true)?
            {
                Ok(EventResult::Redraw)
            } else if let EventResult::Redraw = handle_preview_chart_scroll(
                state,
                mouse_event.column,
                mouse_event.row,
                mouse_event.modifiers,
                true,
            )? {
                Ok(EventResult::Redraw)
            } else {
                handle_heatmap_scroll(state, mouse_event.column, mouse_event.row, true)
            }
        }
        MouseEventKind::ScrollDown => {
            if let EventResult::Redraw =
                handle_attributes_scroll(state, mouse_event.column, mouse_event.row, false)?
            {
                Ok(EventResult::Redraw)
            } else if let EventResult::Redraw = handle_preview_chart_scroll(
                state,
                mouse_event.column,
                mouse_event.row,
                mouse_event.modifiers,
                false,
            )? {
                Ok(EventResult::Redraw)
            } else {
                handle_heatmap_scroll(state, mouse_event.column, mouse_event.row, false)
            }
        }
        _ => Ok(EventResult::Continue),
    }
}

fn handle_pane_mouse(state: &mut AppState<'_>, event: MouseEvent) -> Option<EventResult> {
    let separators = [
        state.ui_layout.tree_separator,
        state.ui_layout.attributes_separator,
    ];
    let visible = |kind| {
        state.show_tree_view
            && (kind != PaneSplit::AttributesHeight
                || state.active_content_mode() != ContentShowMode::Heatmap)
    };
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let hit = separators.into_iter().flatten().find(|separator| {
                visible(separator.kind) && point_in_rect(separator.area, event.column, event.row)
            });
            state.pane_sizes.drag = hit.map(|separator| separator.kind);
            hit.map(|_| EventResult::Redraw)
        }
        MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
            let kind = state.pane_sizes.drag?;
            let separator = separators
                .into_iter()
                .flatten()
                .find(|separator| separator.kind == kind && visible(kind));
            let Some(separator) = separator else {
                state.pane_sizes.drag = None;
                return Some(EventResult::Redraw);
            };
            let size = separator.dragged_size(event.column, event.row);
            if size != separator.size
                || matches!(event.kind, MouseEventKind::Drag(_))
                || state.pane_sizes.get(kind).is_some()
            {
                state.pane_sizes.set(kind, size);
            }
            if matches!(event.kind, MouseEventKind::Up(_)) {
                state.pane_sizes.drag = None;
            }
            Some(EventResult::Redraw)
        }
        _ => None,
    }
}

pub(super) fn handle_help_mouse_event(
    state: &mut AppState<'_>,
    mouse_event: MouseEvent,
) -> Result<EventResult, AppError> {
    state.pending_chord = None;
    let column = mouse_event.column;
    let row = mouse_event.row;
    match mouse_event.kind {
        MouseEventKind::ScrollUp => {
            let max_scroll = state
                .ui_layout
                .help_scrollbar
                .map(|hitbox| hitbox.content_lines.saturating_sub(hitbox.viewport_lines))
                .unwrap_or(0);
            if state.help_scroll_by(-3, max_scroll) {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
        MouseEventKind::ScrollDown => {
            let max_scroll = state
                .ui_layout
                .help_scrollbar
                .map(|hitbox| hitbox.content_lines.saturating_sub(hitbox.viewport_lines))
                .unwrap_or(0);
            if state.help_scroll_by(3, max_scroll) {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
        MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {}
        _ => return Ok(EventResult::Continue),
    }

    if let Some(scrollbar) = state.ui_layout.help_scrollbar {
        if point_in_rect(scrollbar.area, column, row)
            && scrollbar.area.height > 0
            && scrollbar.content_lines > scrollbar.viewport_lines
        {
            let max_scroll = scrollbar
                .content_lines
                .saturating_sub(scrollbar.viewport_lines);
            let row_offset = row.saturating_sub(scrollbar.area.y) as usize;
            let track_len = scrollbar.area.height.saturating_sub(1) as usize;
            let target = if track_len == 0 {
                0
            } else {
                row_offset.saturating_mul(max_scroll) / track_len
            };
            if state.help_set_scroll(target, max_scroll) {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
    }

    if state
        .ui_layout
        .help_top_bar
        .is_some_and(|rect| point_in_rect(rect, column, row))
    {
        state.mode = state.help_return_mode.clone();
        return Ok(EventResult::Redraw);
    }

    if let Some(tab_hitbox) = state
        .ui_layout
        .help_tabs
        .iter()
        .find(|tab| point_in_rect(tab.area, column, row))
        .copied()
    {
        state.help.selected_tab = tab_hitbox.tab;
        state.help.scroll_offset = 0;
        return Ok(EventResult::Redraw);
    }

    if let Some(item_hitbox) = state
        .ui_layout
        .help_sidebar_items
        .iter()
        .find(|item| point_in_rect(item.area, column, row))
        .copied()
    {
        match item_hitbox.target {
            super::super::state::HelpSidebarTarget::Keymap(section) => {
                state.help.selected_tab = super::super::state::HelpTab::Keymap;
                state.help.keymap_section = section;
            }
            super::super::state::HelpSidebarTarget::Command(section) => {
                state.help.selected_tab = super::super::state::HelpTab::Commands;
                state.help.command_section = section;
            }
            super::super::state::HelpSidebarTarget::Customization(section) => {
                state.help.selected_tab = super::super::state::HelpTab::Configuration;
                state.help.customization_section = section;
            }
            super::super::state::HelpSidebarTarget::MultiChart(section) => {
                state.help.selected_tab = super::super::state::HelpTab::MultiChart;
                state.help.multichart_section = section;
            }
            super::super::state::HelpSidebarTarget::Health(section) => {
                state.help.selected_tab = super::super::state::HelpTab::Health;
                state.help.health_section = section;
            }
        }
        state.help.scroll_offset = 0;
        return Ok(EventResult::Redraw);
    }

    Ok(EventResult::Continue)
}

pub(super) fn handle_logs_mouse_event(
    state: &mut AppState<'_>,
    mouse_event: MouseEvent,
) -> Result<EventResult, AppError> {
    state.pending_chord = None;
    let column = mouse_event.column;
    let row = mouse_event.row;
    match mouse_event.kind {
        MouseEventKind::ScrollUp => {
            if state.logs_scroll_by(-3) {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
        MouseEventKind::ScrollDown => {
            if state.logs_scroll_by(3) {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
        MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {}
        _ => return Ok(EventResult::Continue),
    }

    if let Some(scrollbar) = state.ui_layout.logs_scrollbar {
        if point_in_rect(scrollbar.area, column, row)
            && scrollbar.area.height > 0
            && scrollbar.content_lines > scrollbar.viewport_lines
        {
            let max_scroll = scrollbar
                .content_lines
                .saturating_sub(scrollbar.viewport_lines);
            let row_offset = row.saturating_sub(scrollbar.area.y) as usize;
            let track_len = scrollbar.area.height.saturating_sub(1) as usize;
            let target = if track_len == 0 {
                0
            } else {
                row_offset.saturating_mul(max_scroll) / track_len
            };
            if state.logs_set_scroll(target) {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
    }

    if state
        .ui_layout
        .logs_top_bar
        .is_some_and(|rect| point_in_rect(rect, column, row))
    {
        state.mode = state.logs_return_mode.clone();
        return Ok(EventResult::Redraw);
    }

    if let Some(hitbox) = state
        .ui_layout
        .logs_filters
        .iter()
        .find(|item| point_in_rect(item.area, column, row))
        .copied()
    {
        state.logs.filter_focus = match hitbox.target {
            super::super::state::LogsFilterTarget::Scope => {
                super::super::state::LogsFilterFocus::Scope
            }
            super::super::state::LogsFilterTarget::Level => {
                super::super::state::LogsFilterFocus::Level
            }
            super::super::state::LogsFilterTarget::Handle => {
                super::super::state::LogsFilterFocus::Handle
            }
        };
        if crate::ui::logs::cycle_logs_filter(state, hitbox.target, 1) {
            return Ok(EventResult::Redraw);
        }
        return Ok(EventResult::Continue);
    }

    Ok(EventResult::Continue)
}

fn handle_left_click(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
    toggle_if_selected: bool,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() == ContentShowMode::Preview
        && crate::ui::preview::chart::select_histogram_bin_at(state, column, row)
    {
        state.focus = Focus::Content;
        return Ok(EventResult::Redraw);
    }

    if state.active_content_mode() == ContentShowMode::Preview
        && click_preview_axis_scale(state, column, row)
    {
        state.focus = Focus::Content;
        return Ok(EventResult::Redraw);
    }

    if state.active_content_mode() == ContentShowMode::Preview
        && state.chart_preview_state.cycle_roi_at_position(column, row)
    {
        state.focus = Focus::Content;
        return Ok(EventResult::Redraw);
    }

    if let Some(tab_hitbox) = state
        .ui_layout
        .content_tabs
        .iter()
        .find(|tab| point_in_rect(tab.area, column, row))
        .cloned()
    {
        state.set_content_mode_handle(tab_hitbox.mode);
        state.focus = Focus::Content;
        return Ok(EventResult::Redraw);
    }

    if let Some(matrix_cell) = state
        .ui_layout
        .matrix_cells
        .iter()
        .find(|cell| point_in_rect(cell.area, column, row))
        .copied()
    {
        state.focus = Focus::Content;
        if state.active_content_mode() == ContentShowMode::Heatmap {
            state.heatmap_select_cell(matrix_cell.row, matrix_cell.col);
        } else {
            state.matrix_view_state.cursor_row = matrix_cell.row;
            state.matrix_view_state.cursor_col = matrix_cell.col;
        }
        return Ok(EventResult::Redraw);
    }

    if let Some(setting_hitbox) = state
        .ui_layout
        .heatmap_settings
        .iter()
        .find(|hitbox| point_in_rect(hitbox.area, column, row))
        .copied()
    {
        state.focus = Focus::Content;
        state.heatmap_render.selected_setting = setting_hitbox.setting;
        return Ok(EventResult::Redraw);
    }

    if let Some(matrix_row) = state
        .ui_layout
        .matrix_rows
        .iter()
        .find(|row_hitbox| point_in_rect(row_hitbox.area, column, row))
        .copied()
    {
        state.focus = Focus::Content;
        state.matrix_view_state.cursor_row = matrix_row.row;
        return Ok(EventResult::Redraw);
    }

    if let Some(tree) = state.ui_layout.tree {
        if point_in_rect(tree.outer, column, row) {
            state.focus_tree_from_current();
            if point_in_rect(tree.inner, column, row) {
                let clicked_row = row.saturating_sub(tree.inner.y) as usize;
                let clicked_index = tree.row_offset.saturating_add(clicked_row);
                if clicked_row < tree.visible_rows && clicked_index < state.treeview.len() {
                    let was_selected = state.tree_view_cursor == clicked_index;
                    state.select_tree_view_cursor(clicked_index);
                    if was_selected || toggle_if_selected {
                        let tree_item = &state.treeview[clicked_index];
                        if tree_item.load_more {
                            tree_item.node.borrow_mut().view_loaded += 50;
                            state.compute_tree_view();
                            return Ok(EventResult::Redraw);
                        }
                        if tree_item.node.borrow().is_expandable() {
                            let node = tree_item.node.clone();
                            if node.borrow().expanded && node.borrow().load_error.is_none() {
                                node.borrow_mut().collapse();
                            } else {
                                state.request_tree_children(node);
                            }
                            state.compute_tree_view();
                            return Ok(EventResult::Redraw);
                        }
                    }
                }
            }
            return Ok(EventResult::Redraw);
        }
    }

    if let Some(attributes) = state.ui_layout.attributes.clone() {
        if point_in_rect(attributes.outer, column, row) {
            state.focus = Focus::Attributes;
            if point_in_rect(attributes.inner, column, row) {
                if let Some(cell) = attributes.cells.iter().find(|cell| {
                    point_in_rect(cell.name_area, column, row)
                        || point_in_rect(cell.value_area, column, row)
                }) {
                    let selection = if point_in_rect(cell.name_area, column, row) {
                        AttributeViewSelection::Name
                    } else {
                        AttributeViewSelection::Value
                    };
                    if let Some(tree_item) = state.treeview.get(state.tree_view_cursor) {
                        let mut node = tree_item.node.borrow_mut();
                        node.attributes_view_cursor.attribute_index = cell.row_index;
                        node.attributes_view_cursor.attribute_view_selection = selection;
                    }
                }
            }
            return Ok(EventResult::Redraw);
        }
    }

    if let Some(content) = state.ui_layout.content {
        if point_in_rect(content, column, row) {
            state.focus = Focus::Content;
            return Ok(EventResult::Redraw);
        }
    }

    Ok(EventResult::Continue)
}

fn click_preview_axis_scale(state: &mut AppState<'_>, column: u16, row: u16) -> bool {
    let Some(hitbox) = state
        .ui_layout
        .preview_axis_scales
        .iter()
        .find(|hitbox| point_in_rect(hitbox.area, column, row))
        .copied()
    else {
        return false;
    };
    if hitbox.x_axis {
        state.chart_preview_state.set_x_axis_scale(hitbox.scale);
    } else {
        state.chart_preview_state.set_y_axis_scale(hitbox.scale);
    }
    true
}

fn handle_heatmap_scroll(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
    zoom_in: bool,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Heatmap {
        return Ok(EventResult::Continue);
    }
    let Some(matrix_cell) = state
        .ui_layout
        .matrix_cells
        .iter()
        .find(|cell| point_in_rect(cell.area, column, row))
        .copied()
    else {
        return Ok(EventResult::Continue);
    };
    state.focus = Focus::Content;
    if state.zoom_heatmap_step(Some((matrix_cell.row, matrix_cell.col)), zoom_in) {
        Ok(EventResult::Redraw)
    } else {
        Ok(EventResult::Continue)
    }
}

fn handle_preview_chart_scroll(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
    modifiers: KeyModifiers,
    zoom_in: bool,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Preview {
        return Ok(EventResult::Continue);
    }
    if state.chart_preview_state.histogram_history_at_position(
        column,
        row,
        histogram_wheel_history_back(zoom_in),
    ) {
        state.focus = Focus::Content;
        return Ok(EventResult::Redraw);
    }
    let zoom_mode = preview_chart_zoom_mode(modifiers);
    let changed = if zoom_in {
        state
            .chart_preview_state
            .zoom_in_at_position(column, row, 10.0, zoom_mode)
    } else {
        state
            .chart_preview_state
            .zoom_out_at_position(column, row, 10.0, zoom_mode)
    };
    if changed {
        state.focus = Focus::Content;
        Ok(EventResult::Redraw)
    } else {
        Ok(EventResult::Continue)
    }
}

fn histogram_wheel_history_back(scroll_up: bool) -> bool {
    !scroll_up
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::ui::{
        panes::{split_panes, PaneSizes},
        state::{AttributesHitbox, TreeHitbox},
        test_support::renderer_state,
    };
    use ratatui::layout::{Constraint, Rect};

    fn mouse(state: &mut AppState<'_>, kind: MouseEventKind, column: u16, row: u16) {
        handle_normal_mouse_event(
            state,
            MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        )
        .unwrap();
    }

    fn layout(state: &mut AppState<'_>, width: u16) -> (Rect, Rect, Rect) {
        let kind = if width < 100 {
            PaneSplit::TreeHeight
        } else {
            PaneSplit::TreeWidth
        };
        let ([tree, main], separator) = split_panes(
            Rect::new(2, 3, width, 40),
            kind,
            [Constraint::Percentage(30), Constraint::Fill(1)],
            &state.pane_sizes,
        );
        state.ui_layout.tree_separator = separator;
        state.ui_layout.tree = Some(TreeHitbox {
            outer: tree,
            inner: Rect::default(),
            row_offset: 0,
            visible_rows: 0,
        });
        let ([attributes, content], separator) = split_panes(
            main,
            PaneSplit::AttributesHeight,
            [Constraint::Length(8), Constraint::Fill(1)],
            &state.pane_sizes,
        );
        state.ui_layout.attributes_separator = separator;
        state.ui_layout.attributes = Some(AttributesHitbox {
            outer: attributes,
            inner: Rect::default(),
            cells: vec![],
        });
        state.ui_layout.content = Some(content);
        (tree, attributes, content)
    }

    #[test]
    fn tree_separator_drag_changes_only_width_and_releases_outside() {
        let _guard = crate::test_support::serial_test_guard();
        let mut state = renderer_state();
        state.show_tree_view = true;
        let before = layout(&mut state, 120);
        let border = state.ui_layout.tree_separator.unwrap().area;
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        assert!(matches!(state.focus, Focus::Content));
        assert!(state.pane_sizes.tree_width.is_none());
        mouse(
            &mut state,
            MouseEventKind::Up(MouseButton::Left),
            border.x,
            border.y,
        );
        assert!(state.pane_sizes.tree_width.is_none());
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        mouse(
            &mut state,
            MouseEventKind::Drag(MouseButton::Left),
            border.x + 12,
            u16::MAX,
        );
        let after = layout(&mut state, 120);
        assert_eq!(after.0.width, before.0.width + 12);
        assert_eq!(after.1.height, before.1.height);
        assert_eq!(after.2.width, before.2.width - 12);
        assert!(state.pane_sizes.attributes_height.is_none());
        assert!(state.pane_sizes.tree_height.is_none());
        mouse(
            &mut state,
            MouseEventKind::Up(MouseButton::Left),
            u16::MAX,
            u16::MAX,
        );
        assert!(state.pane_sizes.drag.is_none());
        assert_eq!(layout(&mut state, 120).0.width, 96);
        mouse(&mut state, MouseEventKind::Drag(MouseButton::Left), 0, 0);
        assert_eq!(state.pane_sizes.tree_width, Some(96));
    }

    #[test]
    fn attributes_separator_drag_changes_only_height_and_clamps_at_both_ends() {
        let _guard = crate::test_support::serial_test_guard();
        let mut state = renderer_state();
        state.show_tree_view = true;
        let before = layout(&mut state, 120);
        let border = state.ui_layout.attributes_separator.unwrap().area;
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        assert!(matches!(state.focus, Focus::Content));
        mouse(
            &mut state,
            MouseEventKind::Drag(MouseButton::Left),
            0,
            border.y + 4,
        );
        let after = layout(&mut state, 120);
        assert_eq!(after.0, before.0);
        assert_eq!(after.1.height, before.1.height + 4);
        assert_eq!(after.2.height, before.2.height - 4);
        assert!(state.pane_sizes.tree_width.is_none());
        mouse(
            &mut state,
            MouseEventKind::Drag(MouseButton::Left),
            u16::MAX,
            u16::MAX,
        );
        assert_eq!(layout(&mut state, 120).1.height, 36);
        mouse(&mut state, MouseEventKind::Up(MouseButton::Left), 0, 0);
        assert_eq!(layout(&mut state, 120).1.height, 3);
        assert!(state.pane_sizes.drag.is_none());
    }

    #[test]
    fn stacked_tree_drag_uses_height_and_preserves_wide_preference() {
        let _guard = crate::test_support::serial_test_guard();
        let mut state = renderer_state();
        state.show_tree_view = true;
        state.pane_sizes = PaneSizes {
            tree_width: Some(45),
            attributes_height: Some(6),
            ..Default::default()
        };
        let before = layout(&mut state, 80);
        let border = state.ui_layout.tree_separator.unwrap().area;
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        mouse(
            &mut state,
            MouseEventKind::Drag(MouseButton::Left),
            u16::MAX,
            border.y + 5,
        );
        let after = layout(&mut state, 80);
        assert_eq!(after.0.height, before.0.height + 5);
        assert_eq!(after.1.height, 6);
        assert_eq!(state.pane_sizes.tree_width, Some(45));
        assert_eq!(state.pane_sizes.attributes_height, Some(6));
        mouse(&mut state, MouseEventKind::Drag(MouseButton::Left), 0, 0);
        assert_eq!(layout(&mut state, 80).0.height, 4);
        mouse(
            &mut state,
            MouseEventKind::Up(MouseButton::Left),
            u16::MAX,
            u16::MAX,
        );
        assert_eq!(layout(&mut state, 80).0.height, 32);
        assert!(state.pane_sizes.drag.is_none());
    }

    #[test]
    fn hidden_panes_and_unanchored_drags_do_not_resize_and_clicks_still_focus() {
        let _guard = crate::test_support::serial_test_guard();
        let mut state = renderer_state();
        let (_, attributes, content) = layout(&mut state, 120);
        let border = state.ui_layout.tree_separator.unwrap().area;
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        assert!(state.pane_sizes.drag.is_none());
        state.show_tree_view = true;
        state.content_mode = ContentShowMode::Heatmap.handle();
        let border = state.ui_layout.attributes_separator.unwrap().area;
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        assert!(state.pane_sizes.drag.is_none());
        state.content_mode = ContentShowMode::Preview.handle();
        mouse(&mut state, MouseEventKind::Drag(MouseButton::Left), 60, 30);
        assert!(state.pane_sizes.tree_width.is_none());
        assert!(state.pane_sizes.attributes_height.is_none());
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            attributes.x + 2,
            attributes.y + 1,
        );
        assert!(matches!(state.focus, Focus::Attributes));
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            content.x + 2,
            content.y + 1,
        );
        assert!(matches!(state.focus, Focus::Content));
        assert!(state.pane_sizes.drag.is_none());
    }

    #[test]
    fn terminal_resize_cancels_drag_and_discards_stale_targets() {
        let _guard = crate::test_support::serial_test_guard();
        let mut state = renderer_state();
        state.show_tree_view = true;
        layout(&mut state, 120);
        let border = state.ui_layout.tree_separator.unwrap().area;
        mouse(
            &mut state,
            MouseEventKind::Down(MouseButton::Left),
            border.x,
            border.y,
        );
        super::super::handle_input_event(
            &mut state,
            ratatui::crossterm::event::Event::Resize(80, 20),
        )
        .unwrap();
        assert!(state.pane_sizes.drag.is_none());
        assert!(state.ui_layout.tree_separator.is_none());
        assert!(state.ui_layout.attributes_separator.is_none());
        mouse(&mut state, MouseEventKind::Drag(MouseButton::Left), 20, 10);
        assert!(state.pane_sizes.tree_width.is_none());
    }

    #[test]
    fn histogram_wheel_directions_are_reversed_from_zoom() {
        assert!(!histogram_wheel_history_back(true));
        assert!(histogram_wheel_history_back(false));
    }
}

fn handle_attributes_scroll(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
    up: bool,
) -> Result<EventResult, AppError> {
    let Some(attributes_hitbox) = state.ui_layout.attributes.as_ref() else {
        return Ok(EventResult::Continue);
    };
    if !point_in_rect(attributes_hitbox.outer, column, row) {
        return Ok(EventResult::Continue);
    }

    let tree_item = &state.treeview[state.tree_view_cursor];
    let mut node = tree_item.node.borrow_mut();
    let Some(current_index) = node.normalize_attribute_selection()? else {
        return Ok(EventResult::Continue);
    };
    let selection = node.attributes_view_cursor.attribute_view_selection;
    let direction = if up {
        crate::ui::input::keymap::Direction::Up
    } else {
        crate::ui::input::keymap::Direction::Down
    };
    let destination = {
        let attributes = node.read_attributes()?;
        navigate_metadata_grid(
            attributes,
            attributes_hitbox.outer.width,
            current_index,
            selection,
            direction,
        )
    };

    state.focus = Focus::Attributes;
    if let Some((new_index, new_selection)) = destination {
        node.attributes_view_cursor.attribute_index = new_index;
        node.attributes_view_cursor.attribute_view_selection = new_selection;
        Ok(EventResult::Redraw)
    } else {
        Ok(EventResult::Continue)
    }
}

fn handle_preview_chart_right_mouse_down(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Preview {
        return Ok(EventResult::Continue);
    }
    state.focus = Focus::Content;
    state
        .chart_preview_state
        .start_drag_at_position(column, row);
    Ok(EventResult::Continue)
}

fn handle_preview_chart_right_mouse_drag(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Preview {
        return Ok(EventResult::Continue);
    }
    if state.chart_preview_state.drag_state.is_none() {
        return Ok(EventResult::Continue);
    }
    state.focus = Focus::Content;
    if state.chart_preview_state.drag_to_position(column, row) {
        Ok(EventResult::Redraw)
    } else {
        Ok(EventResult::Continue)
    }
}

fn handle_preview_chart_right_mouse_up(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Preview {
        return Ok(EventResult::Continue);
    }
    state.focus = Focus::Content;
    let drag_state = match state.chart_preview_state.drag_state {
        Some(drag_state) => drag_state,
        None => {
            if state
                .chart_preview_state
                .chart_contains_position(column, row)
                && state.chart_preview_state.zoom_to_roi()
            {
                return Ok(EventResult::Redraw);
            }
            return Ok(EventResult::Continue);
        }
    };
    if state
        .chart_preview_state
        .finish_drag_at_position(column, row)
    {
        Ok(EventResult::Redraw)
    } else {
        let click_without_drag = column == drag_state.anchor_column && row == drag_state.anchor_row;
        state.chart_preview_state.end_drag();
        if click_without_drag && state.chart_preview_state.zoom_to_roi() {
            return Ok(EventResult::Redraw);
        }
        Ok(EventResult::Continue)
    }
}

fn preview_chart_zoom_mode(modifiers: KeyModifiers) -> crate::ui::state::PreviewChartZoomMode {
    if modifiers.contains(KeyModifiers::CONTROL) {
        crate::ui::state::PreviewChartZoomMode::XOnly
    } else if modifiers.contains(KeyModifiers::SHIFT) {
        crate::ui::state::PreviewChartZoomMode::YOnly
    } else {
        crate::ui::state::PreviewChartZoomMode::Uniform
    }
}

fn handle_right_mouse_down(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Heatmap {
        return Ok(EventResult::Continue);
    }
    let Some(matrix_cell) = state
        .ui_layout
        .matrix_cells
        .iter()
        .find(|cell| point_in_rect(cell.area, column, row))
        .copied()
    else {
        return Ok(EventResult::Continue);
    };
    state.focus = Focus::Content;
    if state.start_heatmap_drag(matrix_cell.row, matrix_cell.col) {
        Ok(EventResult::Redraw)
    } else {
        Ok(EventResult::Continue)
    }
}

fn handle_right_mouse_drag(
    state: &mut AppState<'_>,
    _column: u16,
    _row: u16,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() == ContentShowMode::Heatmap
        && state.heatmap_render.drag_state.is_some()
    {
        return Ok(EventResult::Continue);
    }
    Ok(EventResult::Continue)
}

fn handle_right_mouse_up(
    state: &mut AppState<'_>,
    column: u16,
    row: u16,
) -> Result<EventResult, AppError> {
    if state.active_content_mode() != ContentShowMode::Heatmap {
        return Ok(EventResult::Continue);
    }
    let Some(drag_state) = state.heatmap_render.drag_state else {
        return Ok(EventResult::Continue);
    };
    let release_cell = state
        .ui_layout
        .matrix_cells
        .iter()
        .find(|cell| point_in_rect(cell.area, column, row))
        .map(|cell| (cell.row, cell.col))
        .unwrap_or((drag_state.anchor_row, drag_state.anchor_col));
    state.focus = Focus::Content;
    if release_cell == (drag_state.anchor_row, drag_state.anchor_col) {
        state.end_heatmap_drag();
        if state.heatmap_render.selected_cells.is_some() && state.zoom_heatmap(None, true) {
            return Ok(EventResult::Redraw);
        }
        return Ok(EventResult::Continue);
    }
    if state.finish_heatmap_drag(release_cell.0, release_cell.1) {
        Ok(EventResult::Redraw)
    } else {
        Ok(EventResult::Continue)
    }
}
