use std::ops::Range;

use plotters::style::IntoFont;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
    Frame,
};

use crate::{
    configure,
    data::{DatasetPlotingData, SliceSelection},
    h5f::H5FNode,
    ui::{
        chart_math::{
            axis_label_area_size, axis_title_label_area_size, format_axis_number,
            normalized_axis_bounds, raster_chart_layout, RasterChartLayout, RasterChartLayoutHints,
        },
        chart_stats::histogram_summary_with_scale,
        mchart::chart_plot_area_in_rect,
        mchart::ChartAxisScale,
        page_scroll::{compact_count, PageDisplayInfo},
        state::{
            AppState, PreviewAxisScaleHitbox, PreviewChartRoi, PreviewChartViewport,
            PREVIEW_CHART_VISIBLE_POINT_LIMIT,
        },
    },
};

use super::{MAX_PAGE_SIZE, PREVIEW_AXIS_FONT_SIZE, PREVIEW_Y_TICK_MAX};

fn req_matches_paged_chart(page_state: &crate::ui::state::PageState) -> bool {
    matches!(page_state.paged, crate::ui::state::PageType::Chart) && page_state.idx > 0
}

#[derive(Clone, Copy)]
pub(super) enum PreviewYAxisLayout {
    Raster,
    RasterWithTitle,
    TextHitbox,
}

pub(super) fn preview_chart_layout(
    width_px: u32,
    height_px: u32,
    y_bounds: Range<f64>,
    y_layout: PreviewYAxisLayout,
) -> Option<RasterChartLayout> {
    if width_px < 24 || height_px < 16 {
        return None;
    }
    let margin = 10.min(width_px / 12).min(height_px / 12);
    let inner_width = width_px - 2 * margin;
    // The 48px plot target is soft: Plotters omits the Y axis entirely
    // when the label area collapses. Keep a gutter even on small images.
    let min_plot_width = 48.min(inner_width - (inner_width / 2).min(24));
    let y_label_area_size = if matches!(y_layout, PreviewYAxisLayout::TextHitbox) {
        // Keep the text preview's existing mouse geometry; its labels are laid
        // out separately by Ratatui.
        axis_label_area_size(&[y_bounds.end], 30)
    } else {
        // Measure both ends in the actual preview font, including signs and exponents.
        // Use the unzoomed bounds for interactive line/scatter charts so the
        // bitmap and mouse hitbox don't move as the visible ticks change.
        let font = ("sans-serif", PREVIEW_AXIS_FONT_SIZE).into_font();
        let label_width = [y_bounds.start, y_bounds.end]
            .into_iter()
            .filter_map(|value| font.box_size(&format_axis_number(value)).ok())
            .map(|(width, _)| width)
            .max()
            .unwrap_or(0);
        let title_width = if matches!(y_layout, PreviewYAxisLayout::RasterWithTitle) {
            PREVIEW_AXIS_FONT_SIZE + 2
        } else {
            0
        };
        (label_width + 2 * PREVIEW_Y_TICK_MAX + title_width + 4)
            .max(30)
            .min(inner_width / 2)
    };
    Some(raster_chart_layout(
        width_px,
        height_px,
        RasterChartLayoutHints {
            preferred_margin: 10,
            preferred_x_label_area_size: axis_title_label_area_size(PREVIEW_AXIS_FONT_SIZE),
            preferred_y_label_area_size: y_label_area_size,
            preferred_x_label_font_size: PREVIEW_AXIS_FONT_SIZE,
            preferred_y_label_font_size: PREVIEW_AXIS_FONT_SIZE,
            min_plot_width,
            min_plot_height: 40,
        },
    ))
}

pub(super) fn preview_x_min(page_state: &crate::ui::state::PageState) -> f64 {
    if req_matches_paged_chart(page_state) {
        MAX_PAGE_SIZE as f64 * page_state.idx.max(0) as f64
    } else {
        0.0
    }
}

pub(crate) fn preview_effective_x_domain(
    data: &DatasetPlotingData,
    viewport: PreviewChartViewport,
    x_min: f64,
    logarithmic: bool,
) -> Option<(f64, f64)> {
    if !logarithmic {
        return Some((viewport.x_min, viewport.x_max));
    }
    let (start, end) = preview_visible_index_window(data, viewport, x_min)?;
    let (min, max) = data.data[start..=end]
        .iter()
        .map(|(x, _)| x_min + x)
        .filter(|x| x.is_finite() && *x > 0.0)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), x| {
            (min.min(x), max.max(x))
        });
    (min.is_finite() && max.is_finite()).then_some((min, max.max(min * 2.0)))
}

pub(crate) fn preview_x_from_ratio(domain: (f64, f64), logarithmic: bool, ratio: f64) -> f64 {
    let ratio = ratio.clamp(0.0, 1.0);
    if logarithmic {
        (domain.0.ln() + (domain.1.ln() - domain.0.ln()) * ratio).exp()
    } else {
        domain.0 + (domain.1 - domain.0) * ratio
    }
}

pub(crate) fn preview_x_ratio(domain: (f64, f64), logarithmic: bool, x: f64) -> f64 {
    if logarithmic {
        ((x.max(domain.0).min(domain.1).ln() - domain.0.ln()) / (domain.1.ln() - domain.0.ln()))
            .clamp(0.0, 1.0)
    } else {
        ((x - domain.0) / (domain.1 - domain.0)).clamp(0.0, 1.0)
    }
}

pub(crate) fn preview_chart_data_bounds(
    data_preview: &DatasetPlotingData,
    x_min: f64,
) -> Option<PreviewChartViewport> {
    let (x_min, x_max) = normalized_axis_bounds(x_min, x_min + preview_x_axis_max(data_preview))?;
    let (y_min, y_max) = normalized_axis_bounds(data_preview.min, data_preview.max)?;
    Some(PreviewChartViewport {
        x_min,
        x_max,
        y_min,
        y_max,
    })
}

pub(super) fn preview_view_info(
    state: &mut AppState<'_>,
    total_items: usize,
) -> Option<PageDisplayInfo<'static>> {
    if !state.chart_preview_state.has_explicit_viewport() {
        return None;
    }
    let viewport = state.chart_preview_state.viewport?;
    let range_start = viewport.x_min.floor().max(0.0) as usize;
    let range_end = (viewport.x_max.ceil().max(viewport.x_min) as usize)
        .saturating_add(1)
        .min(total_items.max(1));
    Some(PageDisplayInfo {
        title: "View",
        current: 0,
        total: 1,
        range_start,
        range_end: range_end.max(range_start.saturating_add(1).min(total_items.max(1))),
        total_items: total_items.max(1),
        unit: "pts",
    })
}

pub(super) fn copy_page_display_info(info: &PageDisplayInfo<'static>) -> PageDisplayInfo<'static> {
    PageDisplayInfo {
        title: info.title,
        current: info.current,
        total: info.total,
        range_start: info.range_start,
        range_end: info.range_end,
        total_items: info.total_items,
        unit: info.unit,
    }
}

fn preview_stats_lines(
    label: &str,
    slice: &[(f64, f64)],
    precise_value: bool,
    is_boolean: bool,
) -> Option<Vec<Line<'static>>> {
    if slice.is_empty() {
        return None;
    }
    let label_style = Style::default().fg(configure::themed_color(|colors| colors.text.type_desc));
    let value_style = if configure::prefers_strong_text() {
        Style::default()
            .fg(configure::themed_color(|colors| colors.text.primary))
            .bold()
    } else {
        Style::default().fg(configure::themed_color(|colors| colors.text.primary))
    };
    let start_x = slice.first()?.0;
    let end_x = slice.last()?.0;
    if precise_value {
        let value = slice[0].1;
        let value_span = if is_boolean && (value == 0.0 || value == 1.0) {
            Span::styled(
                crate::ui::render::boolean_text(value as u64).unwrap_or_default(),
                crate::ui::render::boolean_style(),
            )
        } else {
            Span::styled(format!("{value:.4}"), value_style)
        };
        return Some(vec![
            Line::from(vec![
                Span::styled(format!("{label} "), label_style),
                Span::styled(format!("x {:.1}", start_x), value_style),
            ]),
            Line::from(vec![Span::styled("value ", label_style), value_span]),
        ]);
    }
    let count = slice.len();
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut sum = 0.0;
    let mut finite = 0usize;
    for &(_, y) in slice {
        if y.is_finite() {
            min = min.min(y);
            max = max.max(y);
            sum += y;
            finite += 1;
        }
    }
    if finite == 0 {
        return None;
    }
    Some(vec![
        Line::from(vec![
            Span::styled(format!("{label} "), label_style),
            Span::styled(format!("{start_x:.1}..{end_x:.1}  "), value_style),
            Span::styled("count ", label_style),
            Span::styled(format!("{count}"), value_style),
        ]),
        Line::from(vec![
            Span::styled("mean ", label_style),
            Span::styled(format!("{:.4}  ", sum / finite as f64), value_style),
            Span::styled("min/max ", label_style),
            Span::styled(format!("{min:.4}/{max:.4}"), value_style),
        ]),
    ])
}

pub(super) fn preview_stats_info(
    state: &AppState<'_>,
    is_boolean: bool,
) -> Option<Vec<Line<'static>>> {
    if state.chart_preview_state.mode == crate::ui::state::PreviewChartMode::Histogram {
        return histogram_info_lines(state);
    }
    let data = state.chart_preview_state.current_data.as_ref()?;
    if data.data.is_empty() {
        return None;
    }
    if let Some(roi) = state.chart_preview_state.roi {
        if roi.start < data.data.len() {
            let end = roi
                .end
                .min(data.data.len().saturating_sub(1))
                .max(roi.start);
            return preview_stats_lines(
                "ROI",
                &data.data[roi.start..=end],
                roi.selection_count == 1 && roi.precise,
                is_boolean,
            );
        }
    }
    let viewport = state.chart_preview_state.effective_viewport()?;
    let x_min = match state
        .chart_preview_state
        .ds_selection
        .as_ref()
        .map(|selection| &selection.slice)
    {
        Some(SliceSelection::FromTo(start, _)) => *start as f64,
        _ => 0.0,
    };
    let (start, end) = preview_visible_index_window(data, viewport, x_min)?;
    preview_stats_lines("View", &data.data[start..=end], false, is_boolean)
}

pub(super) fn preview_context_height(mode: crate::ui::state::PreviewChartMode) -> u16 {
    if mode == crate::ui::state::PreviewChartMode::Histogram {
        // Reserve both stats rows even while loading so the plot size stays stable.
        return 4;
    }
    5
}

fn histogram_info_lines(state: &AppState<'_>) -> Option<Vec<Line<'static>>> {
    let data = state.chart_preview_state.current_data.as_ref()?;
    let viewport = state.chart_preview_state.effective_viewport()?;
    let x_min = state.chart_preview_state.selection_x_min();
    let (start, end) = preview_visible_index_window(data, viewport, x_min)?;
    let range = state.chart_preview_state.histogram_range;
    let values = data.data[start..=end]
        .iter()
        .map(|(_, value)| *value)
        .filter(|value| {
            value.is_finite()
                && range.is_none_or(|range| *value >= range.min && *value <= range.max)
        })
        .collect::<Vec<_>>();
    let scale = state
        .chart_preview_state
        .effective_axis_scale_for_renderer(true, state.image_protocol_enabled);
    let summary = histogram_summary_with_scale(&values, scale)?;
    let first = summary.bins.first()?;
    let width = first.end - first.start;
    let construction = if scale == ChartAxisScale::Linear {
        format!(
            "{} bins · first {} · width {}",
            summary.bin_count,
            format_axis_number(first.start),
            format_axis_number(width)
        )
    } else {
        let scale_name = match scale {
            ChartAxisScale::Logarithmic => "log",
            ChartAxisScale::SymLog => "symlog",
            ChartAxisScale::Linear => unreachable!(),
        };
        format!(
            "{} bins · first {} · {}-spaced",
            summary.bin_count,
            format_axis_number(first.start),
            scale_name
        )
    };
    let Some(selection) = state.chart_preview_state.histogram_selection else {
        return Some(vec![Line::from(construction)]);
    };
    let selected = &summary.bins[selection.start.min(summary.bins.len().saturating_sub(1))
        ..=selection.end.min(summary.bins.len().saturating_sub(1))];
    let min = selected.first()?.start;
    let max = selected.last()?.end;
    let count = selected.iter().map(|bin| bin.count).sum::<f64>();
    Some(vec![
        Line::from(construction),
        Line::from(format!(
            "bins {}–{} · {}..{} · count {:.0}",
            selection.start + 1,
            selection.end + 1,
            format_axis_number(min),
            format_axis_number(max),
            count
        )),
    ])
}

fn preview_selection_lines(node: &mut H5FNode, shape: &[usize]) -> Vec<Line<'static>> {
    let label_style = Style::default().fg(configure::themed_color(|colors| colors.text.type_desc));
    let value_style = if configure::prefers_strong_text() {
        Style::default()
            .fg(configure::themed_color(|colors| colors.text.primary))
            .bold()
    } else {
        Style::default().fg(configure::themed_color(|colors| colors.text.primary))
    };
    let separator_style =
        Style::default().fg(configure::themed_color(|colors| colors.surface.break_line));

    let mut shape_spans = vec![Span::styled("Shape ", label_style)];
    for (index, dim) in shape.iter().enumerate() {
        if index > 0 {
            shape_spans.push(Span::styled(" | ", separator_style));
        }
        shape_spans.push(Span::styled(dim.to_string(), value_style));
    }

    let mut slice_spans = vec![Span::styled("Slice ", label_style)];
    for (index, _) in shape.iter().enumerate() {
        if index > 0 {
            slice_spans.push(Span::styled(" | ", separator_style));
        }
        if index == node.selected_x {
            slice_spans.push(Span::styled(
                "X".to_string(),
                Style::default()
                    .fg(configure::themed_color(|colors| colors.accent.selected_dim))
                    .bold(),
            ));
        } else {
            let selected_index = node
                .selected_indexes
                .get(index)
                .copied()
                .unwrap_or_default();
            let style = if index == node.selected_dim {
                Style::default()
                    .fg(configure::themed_color(|colors| colors.text.primary))
                    .bold()
                    .underlined()
                    .underline_color(configure::themed_color(|colors| {
                        colors.accent.selected_index
                    }))
            } else {
                value_style
            };
            slice_spans.push(Span::styled(selected_index.to_string(), style));
        }
    }

    vec![Line::from(shape_spans), Line::from(slice_spans)]
}

fn preview_view_lines(info: Option<&PageDisplayInfo<'_>>) -> Vec<Line<'static>> {
    let label_style = Style::default().fg(configure::themed_color(|colors| colors.text.type_desc));
    let value_style = if configure::prefers_strong_text() {
        Style::default()
            .fg(configure::themed_color(|colors| colors.text.primary))
            .bold()
    } else {
        Style::default().fg(configure::themed_color(|colors| colors.text.primary))
    };
    let Some(info) = info else {
        return vec![
            Line::from(vec![
                Span::styled("View ".to_string(), label_style),
                Span::styled("-".to_string(), value_style),
            ]),
            Line::from(vec![
                Span::styled("range ".to_string(), label_style),
                Span::styled("-".to_string(), value_style),
            ]),
        ];
    };
    let size = info.range_end.saturating_sub(info.range_start);
    vec![
        Line::from(vec![
            Span::styled(
                format!(
                    "{} {}/{}  ",
                    info.title,
                    info.current.saturating_add(1),
                    info.total.max(1)
                ),
                value_style,
            ),
            Span::styled("size ".to_string(), label_style),
            Span::styled(
                format!("{} {}", compact_count(size), info.unit),
                value_style,
            ),
        ]),
        Line::from(vec![
            Span::styled("range ".to_string(), label_style),
            Span::styled(
                format!(
                    "{}..{}",
                    compact_count(info.range_start),
                    compact_count(info.range_end.saturating_sub(1))
                ),
                value_style,
            ),
        ]),
    ]
}

pub(super) fn render_chart_loading(f: &mut Frame<'_>, area: Rect) {
    if area.is_empty() {
        return;
    }

    let glyph = configure::configured_symbol(|symbols| symbols.chart.loading_indicator).trim();
    let message = "Rendering chart…";
    let full = Line::from(vec![
        Span::raw(glyph),
        Span::raw(if glyph.is_empty() { "" } else { " " }),
        Span::raw(message),
    ]);
    let line = [
        full,
        Line::raw(message),
        Line::raw("Rendering…"),
        Line::raw(glyph),
    ]
    .into_iter()
    .find(|line| (1..=usize::from(area.width)).contains(&line.width()))
    .unwrap_or_else(|| Line::raw("…"));

    f.render_widget(
        Paragraph::new(line)
            .alignment(Alignment::Center)
            .style(Style::default().fg(configure::themed_color(|colors| colors.help.description))),
        Rect::new(area.x, area.y + area.height / 2, area.width, 1),
    );
}

pub(super) fn render_preview_context_panel(
    f: &mut Frame<'_>,
    area: &Rect,
    node: &mut H5FNode,
    shape: &[usize],
    state: &mut AppState<'_>,
    view_info: Option<&PageDisplayInfo<'_>>,
    stats_lines: Option<&[Line<'static>]>,
) {
    let mode = state.chart_preview_state.mode;
    let title = format!("View & selection [{} · t]", mode.label());
    let control_width = "  X  Lin  Log  Sym ".chars().count() as u16;
    let mut axes = Vec::new();
    for (x_axis, label, selected) in [
        (
            true,
            "X",
            state
                .chart_preview_state
                .effective_axis_scale_for_renderer(true, state.image_protocol_enabled),
        ),
        (
            false,
            "Y",
            state
                .chart_preview_state
                .effective_axis_scale_for_renderer(false, state.image_protocol_enabled),
        ),
    ] {
        if super::preview_axis_scale_supported(state, x_axis)
            && area.width
                > title.chars().count() as u16
                    + control_width.saturating_mul(axes.len() as u16 + 1)
                    + 2
        {
            axes.push((x_axis, label, selected));
        }
    }
    let control_style = |available, scale, selected| {
        if scale == selected {
            Style::default()
                .fg(configure::themed_color(|colors| colors.accent.selection_fg))
                .bg(configure::themed_color(|colors| colors.accent.selection_bg))
                .bold()
        } else if available {
            Style::default()
                .fg(configure::themed_color(|colors| colors.help.description))
                .bg(configure::themed_color(|colors| colors.surface.help_key_bg))
                .bold()
        } else {
            Style::default().fg(configure::themed_color(|colors| colors.help.muted))
        }
    };
    let mut title_spans = vec![Span::raw(title.clone())];
    for (x_axis, label, selected) in &axes {
        title_spans.push(Span::raw(format!("  {label} ")));
        title_spans.push(Span::styled(
            " Lin ",
            control_style(
                state
                    .chart_preview_state
                    .axis_scale_is_available_for_renderer(
                        *x_axis,
                        ChartAxisScale::Linear,
                        state.image_protocol_enabled,
                    ),
                ChartAxisScale::Linear,
                *selected,
            ),
        ));
        title_spans.push(Span::styled(
            " Log ",
            control_style(
                state
                    .chart_preview_state
                    .axis_scale_is_available_for_renderer(
                        *x_axis,
                        ChartAxisScale::Logarithmic,
                        state.image_protocol_enabled,
                    ),
                ChartAxisScale::Logarithmic,
                *selected,
            ),
        ));
        title_spans.push(Span::styled(
            " Sym ",
            control_style(
                state
                    .chart_preview_state
                    .axis_scale_is_available_for_renderer(
                        *x_axis,
                        ChartAxisScale::SymLog,
                        state.image_protocol_enabled,
                    ),
                ChartAxisScale::SymLog,
                *selected,
            ),
        ));
    }
    let title_line = Line::from(title_spans);
    let block = Block::default()
        .title(title_line)
        .title_style(
            Style::default()
                .fg(configure::themed_color(|colors| colors.surface.panel_title))
                .bold(),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(configure::themed_color(|colors| {
            colors.surface.panel_border
        })));
    f.render_widget(block, *area);
    let mut control_x = area
        .x
        .saturating_add(1)
        .saturating_add(title.chars().count() as u16);
    for (x_axis, _, _) in axes {
        control_x = control_x.saturating_add(4);
        for (offset, scale) in [
            (0, ChartAxisScale::Linear),
            (5, ChartAxisScale::Logarithmic),
            (10, ChartAxisScale::SymLog),
        ] {
            if state
                .chart_preview_state
                .axis_scale_is_available_for_renderer(x_axis, scale, state.image_protocol_enabled)
            {
                state
                    .ui_layout
                    .preview_axis_scales
                    .push(PreviewAxisScaleHitbox {
                        area: Rect::new(control_x.saturating_add(offset), area.y, 5, 1),
                        x_axis,
                        scale,
                    });
            }
        }
        control_x = control_x.saturating_add(15);
    }

    let inner = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    let columns = Layout::horizontal([
        Constraint::Fill(5),
        Constraint::Length(1),
        Constraint::Fill(4),
        Constraint::Length(1),
        Constraint::Fill(5),
    ])
    .split(inner);
    let separator_style =
        Style::default().fg(configure::themed_color(|colors| colors.surface.break_line));
    f.render_widget(Paragraph::new("│\n│").style(separator_style), columns[1]);
    f.render_widget(Paragraph::new("│\n│").style(separator_style), columns[3]);
    f.render_widget(
        Paragraph::new(preview_selection_lines(node, shape)),
        columns[0],
    );
    f.render_widget(Paragraph::new(preview_view_lines(view_info)), columns[2]);
    let stats = stats_lines
        .map(|lines| lines.to_vec())
        .unwrap_or_else(|| vec![Line::from("Stats -"), Line::from("")]);
    f.render_widget(Paragraph::new(stats), columns[4]);
}

pub(super) fn preview_roi_range(
    data_preview: &DatasetPlotingData,
    roi: PreviewChartRoi,
    x_min: f64,
) -> Option<(usize, usize)> {
    if data_preview.data.is_empty() || roi.start >= data_preview.data.len() {
        return None;
    }
    let start = roi.start.min(data_preview.data.len().saturating_sub(1));
    let end = roi
        .end
        .min(data_preview.data.len().saturating_sub(1))
        .max(start);
    let _ = x_min;
    Some((start, end))
}

pub(super) fn preview_roi_x_bounds(
    data_preview: &DatasetPlotingData,
    start: usize,
    end: usize,
    x_min: f64,
) -> Option<(f64, f64)> {
    let points = &data_preview.data;
    if points.is_empty() || start >= points.len() || end >= points.len() || start > end {
        return None;
    }
    let start_x = x_min + points[start].0;
    let end_x = x_min + points[end].0;
    let left_step = if start > 0 {
        (points[start].0 - points[start - 1].0).abs()
    } else if points.len() > 1 {
        (points[1].0 - points[0].0).abs()
    } else {
        1.0
    };
    let right_step = if end + 1 < points.len() {
        (points[end + 1].0 - points[end].0).abs()
    } else if end > 0 {
        (points[end].0 - points[end - 1].0).abs()
    } else {
        1.0
    };
    Some((start_x - (left_step / 2.0), end_x + (right_step / 2.0)))
}

pub(crate) fn preview_visible_index_window(
    data_preview: &DatasetPlotingData,
    viewport: PreviewChartViewport,
    x_min: f64,
) -> Option<(usize, usize)> {
    if data_preview.data.is_empty() {
        return None;
    }
    let start = (viewport.x_min - x_min).floor().max(0.0) as usize;
    let end = (viewport.x_max - x_min)
        .ceil()
        .max(viewport.x_min - x_min)
        .min(data_preview.data.len().saturating_sub(1) as f64) as usize;
    Some((start.min(end), end.max(start.min(end))))
}

pub(super) fn preview_visible_points(
    data_preview: &DatasetPlotingData,
    viewport: PreviewChartViewport,
    x_min: f64,
) -> Option<Vec<(f64, f64)>> {
    let (start, end) = preview_visible_index_window(data_preview, viewport, x_min)?;
    let visible = end.saturating_sub(start).saturating_add(1);
    (visible <= PREVIEW_CHART_VISIBLE_POINT_LIMIT).then(|| {
        data_preview.data[start..=end]
            .iter()
            .map(|(x, y)| (x_min + *x, *y))
            .collect()
    })
}

pub(super) fn preview_chart_plot_area(
    chart_area: Rect,
    image_cell_size: (u16, u16),
    y_bounds: Range<f64>,
    y_layout: PreviewYAxisLayout,
) -> Option<Rect> {
    let width_px = chart_area.width as u32 * image_cell_size.0.max(1) as u32;
    let height_px = chart_area.height as u32 * image_cell_size.1.max(1) as u32;
    let layout = preview_chart_layout(width_px, height_px, y_bounds, y_layout)?;
    chart_plot_area_in_rect(
        chart_area,
        width_px,
        height_px,
        (layout.margin + layout.y_label_area_size) as i32..(width_px as i32 - layout.margin as i32),
        layout.margin as i32
            ..(height_px as i32 - (layout.margin + layout.x_label_area_size) as i32),
    )
}

pub(super) fn preview_x_axis_max(data_preview: &DatasetPlotingData) -> f64 {
    match data_preview.length {
        0 | 1 => 1.0,
        len => (len - 1) as f64,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::text::Line;

    use super::preview_context_height;
    use crate::ui::state::PreviewChartMode;

    #[test]
    fn chart_loading_marker_is_centered_without_moving_axis_controls() {
        use crate::{
            configure,
            h5f::{H5FNode, Node},
            ui::{mchart::ChartAxisScale, test_support::renderer_state},
        };
        use ratatui::{backend::TestBackend, layout::Rect, Terminal};

        let _serial = crate::test_support::serial_test_guard();
        let mut terminal = Terminal::new(TestBackend::new(90, 14)).expect("test terminal");
        let mut node = H5FNode::new(Node::Broken("test".into()));
        let mut state = renderer_state();
        state.image_protocol_enabled = true;
        let panel = Rect::new(3, 1, 80, 5);
        let plot = Rect::new(3, 6, 80, 7);
        let glyph = configure::configured_symbol(|symbols| symbols.chart.loading_indicator).trim();
        let message = format!("{glyph} Rendering chart…");
        let message = message.trim_start();
        let message_width = Line::raw(message).width() as u16;
        let center = Rect::new(
            plot.x + (plot.width - message_width) / 2,
            plot.y + plot.height / 2,
            message_width,
            1,
        );
        let mut original_title = None;

        for show_marker in [false, true] {
            state.ui_layout.preview_axis_scales.clear();
            terminal
                .draw(|f| {
                    super::render_preview_context_panel(
                        f,
                        &panel,
                        &mut node,
                        &[42],
                        &mut state,
                        None,
                        None,
                    );
                    if show_marker {
                        super::render_chart_loading(f, plot);
                    }
                })
                .expect("draw preview");
            let buffer = terminal.backend().buffer();
            let row = |area: Rect| {
                (area.x..area.right())
                    .map(|x| buffer[(x, area.y)].symbol())
                    .collect::<String>()
            };
            assert_eq!(state.ui_layout.preview_axis_scales.len(), 6);
            for hitbox in &state.ui_layout.preview_axis_scales {
                assert_eq!(hitbox.area.y, panel.y);
                assert_eq!(
                    row(hitbox.area),
                    match hitbox.scale {
                        ChartAxisScale::Linear => " Lin ",
                        ChartAxisScale::Logarithmic => " Log ",
                        ChartAxisScale::SymLog => " Sym ",
                    },
                );
            }

            if let Some(original) = original_title.as_ref() {
                assert_eq!(&row(panel), original);
                let rendered = row(center);
                assert!(rendered.starts_with(glyph));
                assert!(rendered.ends_with("Rendering chart…"));
                assert_eq!(
                    buffer[(center.x, center.y)].fg,
                    configure::themed_color(|colors| colors.help.description)
                );
            } else {
                original_title = Some(row(panel));
                assert!(row(center).trim().is_empty());
            }
        }
    }

    #[test]
    fn narrow_chart_loading_marker_shortens_instead_of_clipping() {
        use ratatui::{backend::TestBackend, Terminal};

        let _serial = crate::test_support::serial_test_guard();
        for (width, message) in [(16, "Rendering chart…"), (10, "Rendering…")] {
            let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("test terminal");
            terminal
                .draw(|f| super::render_chart_loading(f, f.area()))
                .expect("draw narrow marker");
            let row = (0..width)
                .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
                .collect::<String>();
            assert_eq!(row, message);
        }
    }

    #[test]
    fn boolean_precise_chart_values_are_colored_but_statistics_stay_numeric() {
        use crate::ui::test_support::assert_text_color;
        use ratatui::{
            buffer::Buffer,
            layout::Rect,
            widgets::{Paragraph, Widget},
        };
        let _serial = crate::test_support::serial_test_guard();
        for (value, text) in [(0.0, "false"), (1.0, "true")] {
            let lines = super::preview_stats_lines("ROI", &[(0.0, value)], true, true)
                .expect("point detail");
            let area = Rect::new(0, 0, 50, 2);
            let mut buffer = Buffer::empty(area);
            Paragraph::new(lines).render(area, &mut buffer);
            assert_text_color(
                &buffer,
                area,
                text,
                crate::configure::themed_color(|colors| colors.text.bool_value),
            );
            let numeric = super::preview_stats_lines("ROI", &[(0.0, value)], true, false)
                .expect("numeric detail");
            Paragraph::new(numeric).render(area, &mut buffer);
            assert_text_color(
                &buffer,
                area,
                &format!("{value:.4}"),
                crate::configure::themed_color(|colors| colors.text.primary),
            );
        }
        let unexpected = super::preview_stats_lines("ROI", &[(0.0, 2.0)], true, true)
            .expect("unexpected imported byte");
        assert_eq!(unexpected[1].to_string(), "value 2.0000");
        let stats = super::preview_stats_lines("ROI", &[(0.0, 0.0), (1.0, 1.0)], false, true)
            .expect("statistics");
        assert_eq!(stats[1].to_string(), "mean 0.5000  min/max 0.0000/1.0000");
    }

    #[test]
    fn histogram_context_height_always_reserves_two_stats_rows() {
        assert_eq!(preview_context_height(PreviewChartMode::Histogram), 4);
        for mode in [
            PreviewChartMode::Line,
            PreviewChartMode::Scatter,
            PreviewChartMode::BoxPlot,
        ] {
            assert_eq!(preview_context_height(mode), 5);
        }
    }
}
