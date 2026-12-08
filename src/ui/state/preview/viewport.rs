use ratatui::layout::Rect;

use crate::{
    data::{DatasetPlotingData, PreviewSelection},
    ui::chart_math::{clamp_axis_range, normalized_axis_bounds, point_in_rect, zoom_axis_range},
    ui::preview::chart::{
        preview_effective_x_domain, preview_visible_index_window, preview_x_from_ratio,
        preview_x_ratio,
    },
};

use super::{
    ChartPreviwState, PreviewChartDragState, PreviewChartMode, PreviewChartRoi,
    PreviewChartViewport, PreviewChartZoomMode, PREVIEW_CHART_VISIBLE_POINT_LIMIT,
};
use crate::ui::mchart::ChartAxisScale;

impl ChartPreviwState {
    pub fn axis_scale_is_available(&self, x_axis: bool, scale: ChartAxisScale) -> bool {
        self.axis_scale_is_available_for_renderer(x_axis, scale, true)
    }

    pub fn axis_scale_is_available_for_renderer(
        &self,
        x_axis: bool,
        scale: ChartAxisScale,
        supports_symlog: bool,
    ) -> bool {
        if scale == ChartAxisScale::Linear {
            return true;
        }
        let supported = if x_axis {
            self.mode.supports_x_log_scale()
        } else {
            self.mode.supports_y_log_scale()
        };
        if !supported || (scale == ChartAxisScale::SymLog && !supports_symlog) {
            return supported;
        }
        let Some(data) = self.current_data.as_ref() else {
            return true;
        };
        if scale == ChartAxisScale::SymLog {
            return true;
        }
        let viewport = self.effective_viewport().unwrap_or(PreviewChartViewport {
            x_min: self.selection_x_min(),
            x_max: f64::INFINITY,
            y_min: f64::NEG_INFINITY,
            y_max: f64::INFINITY,
        });
        let Some((start, end)) =
            preview_visible_index_window(data, viewport, self.selection_x_min())
        else {
            return false;
        };
        let points = &data.data[start..=end];
        match (self.mode, x_axis) {
            (PreviewChartMode::Histogram, true) => {
                points.iter().all(|(_, y)| y.is_finite() && *y > 0.0)
            }
            (PreviewChartMode::BoxPlot, false) => {
                points.iter().all(|(_, y)| y.is_finite() && *y > 0.0)
            }
            (_, true) => points.iter().all(|(x, _)| {
                let x = self.selection_x_min() + *x;
                x.is_finite() && x > 0.0
            }),
            (_, false) => points.iter().all(|(_, y)| y.is_finite() && *y > 0.0),
        }
    }

    pub fn effective_axis_scale(&self, x_axis: bool) -> ChartAxisScale {
        self.effective_axis_scale_for_renderer(x_axis, true)
    }

    pub fn effective_axis_scale_for_renderer(
        &self,
        x_axis: bool,
        supports_symlog: bool,
    ) -> ChartAxisScale {
        let scale = if x_axis {
            self.x_axis_scale
        } else {
            self.y_axis_scale
        };
        if self.axis_scale_is_available_for_renderer(x_axis, scale, supports_symlog) {
            scale
        } else {
            ChartAxisScale::Linear
        }
    }

    pub fn toggle_axis_scale(&mut self, x_axis: bool) -> bool {
        let current = self.effective_axis_scale(x_axis);
        let Some(next) = [
            ChartAxisScale::Linear,
            ChartAxisScale::Logarithmic,
            ChartAxisScale::SymLog,
        ]
        .into_iter()
        .cycle()
        .skip_while(|scale| *scale != current)
        .skip(1)
        .find(|scale| self.axis_scale_is_available(x_axis, *scale)) else {
            unreachable!("linear scale is always available in the scale cycle");
        };
        if x_axis {
            self.set_x_axis_scale(next)
        } else {
            self.set_y_axis_scale(next)
        }
        true
    }

    pub fn set_x_axis_scale(&mut self, scale: ChartAxisScale) {
        let next = if self.mode.supports_x_log_scale() {
            scale
        } else {
            ChartAxisScale::Linear
        };
        if self.x_axis_scale != next {
            self.x_axis_scale = next;
            self.invalidate_render();
        }
    }

    pub fn set_y_axis_scale(&mut self, scale: ChartAxisScale) {
        let next = if self.mode.supports_y_log_scale() {
            scale
        } else {
            ChartAxisScale::Linear
        };
        if self.y_axis_scale != next {
            self.y_axis_scale = next;
            self.invalidate_render();
        }
    }

    pub(crate) fn invalidate_render(&mut self) {
        self.cancel_loading();
        self.protocol = None;
        self.clipboard_image = None;
        self.error = None;
        self.rendered_mode = None;
        self.rendered_viewport = None;
        self.rendered_roi = None;
        self.rendered_size = None;
        self.cached_previews.clear();
    }

    pub fn cycle_mode(&mut self) -> bool {
        let next = self.mode.next();
        if self.mode == next {
            return false;
        }
        self.cancel_loading();
        self.mode = next;
        if !self.mode.supports_x_log_scale() {
            self.x_axis_scale = ChartAxisScale::Linear;
        }
        if !self.mode.supports_y_log_scale() {
            self.y_axis_scale = ChartAxisScale::Linear;
        }
        if !self.mode.supports_roi() {
            self.roi = None;
            self.drag_state = None;
        }
        true
    }

    pub fn reset_viewport(&mut self) {
        self.cancel_loading();
        self.viewport = None;
        self.data_bounds = None;
        self.current_data = None;
        self.roi = None;
        self.histogram_selection = None;
        self.histogram_range = None;
        self.histogram_history = vec![None];
        self.histogram_history_index = 0;
        self.last_chart_area = None;
        self.last_plot_area = None;
        self.drag_state = None;
    }

    pub fn sync_selection_identity(&mut self, ds_path: &str, selection: &PreviewSelection) {
        if self.ds_loaded.as_deref() != Some(ds_path)
            || self.ds_selection.as_ref() != Some(selection)
        {
            self.reset_viewport();
        }
    }

    pub fn sync_data_bounds(&mut self, bounds: Option<PreviewChartViewport>) {
        self.data_bounds = bounds;
        let Some(full_bounds) = self.data_bounds else {
            self.viewport = None;
            self.current_data = None;
            self.roi = None;
            self.drag_state = None;
            return;
        };
        self.viewport = match self.viewport {
            Some(viewport) => {
                let next = self.clamp_viewport(viewport, full_bounds);
                (!viewport_eq(next, full_bounds)).then_some(next)
            }
            None => None,
        };
    }

    pub fn set_current_data(&mut self, data: Option<DatasetPlotingData>) {
        self.current_data = data;
        if !self.mode.supports_x_log_scale() {
            self.x_axis_scale = ChartAxisScale::Linear;
        }
        if !self.mode.supports_y_log_scale() {
            self.y_axis_scale = ChartAxisScale::Linear;
        }
        if let Some(roi) = self.roi {
            let len = self
                .current_data
                .as_ref()
                .map(|data| data.data.len())
                .unwrap_or(0);
            if roi.start >= len || roi.end >= len {
                self.roi = None;
            }
        }
    }

    pub fn clear_roi(&mut self) -> bool {
        if !self.mode.supports_roi() {
            return false;
        }
        let had_roi = self.roi.is_some();
        self.roi = None;
        if had_roi {
            self.cancel_loading();
        }
        had_roi
    }

    pub fn clear_roi_or_zoom(&mut self) -> bool {
        if self.clear_roi() {
            true
        } else {
            self.clear_zoom()
        }
    }

    pub fn effective_viewport(&self) -> Option<PreviewChartViewport> {
        self.viewport.or(self.data_bounds)
    }

    pub fn has_explicit_viewport(&self) -> bool {
        self.viewport.is_some()
    }

    pub fn set_chart_area(&mut self, area: Option<Rect>) {
        self.last_chart_area = area;
        if area.is_none() {
            self.drag_state = None;
        }
    }

    pub fn set_plot_area(&mut self, area: Option<Rect>) {
        self.last_plot_area = area;
    }

    fn clamp_viewport(
        &self,
        viewport: PreviewChartViewport,
        bounds: PreviewChartViewport,
    ) -> PreviewChartViewport {
        let (x_min, x_max) =
            clamp_axis_range(viewport.x_min, viewport.x_max, bounds.x_min, bounds.x_max);
        let (y_min, y_max) =
            clamp_axis_range(viewport.y_min, viewport.y_max, bounds.y_min, bounds.y_max);
        PreviewChartViewport {
            x_min,
            x_max,
            y_min,
            y_max,
        }
    }

    fn set_explicit_viewport(&mut self, viewport: Option<PreviewChartViewport>) -> bool {
        let Some(full_bounds) = self.data_bounds else {
            return false;
        };
        let next = viewport
            .map(|value| self.clamp_viewport(value, full_bounds))
            .filter(|value| !viewport_eq(*value, full_bounds));
        if self.viewport == next {
            return false;
        }
        self.cancel_loading();
        self.viewport = next;
        true
    }

    pub fn clear_zoom(&mut self) -> bool {
        if self.mode == PreviewChartMode::Histogram {
            let changed = self.histogram_selection.is_some()
                || self.histogram_range.is_some()
                || self.histogram_history.len() > 1;
            self.histogram_selection = None;
            self.histogram_range = None;
            self.histogram_history = vec![None];
            self.histogram_history_index = 0;
            if changed {
                self.invalidate_render();
            }
            return changed;
        }
        self.set_explicit_viewport(None)
    }

    pub(crate) fn set_histogram_selection(
        &mut self,
        selection: Option<super::PreviewHistogramSelection>,
    ) {
        if self.histogram_selection != selection {
            self.histogram_selection = selection;
            self.invalidate_render();
        }
    }

    pub(crate) fn set_histogram_range(&mut self, range: super::PreviewHistogramRange) {
        if self.histogram_range != Some(range) {
            self.histogram_range = Some(range);
            self.histogram_history
                .truncate(self.histogram_history_index + 1);
            self.histogram_history.push(Some(range));
            self.histogram_history_index = self.histogram_history.len() - 1;
            self.invalidate_render();
        }
    }

    pub(crate) fn histogram_history_back(&mut self) -> bool {
        if self.mode != PreviewChartMode::Histogram || self.histogram_history_index == 0 {
            return false;
        }
        self.histogram_history_index -= 1;
        self.histogram_range = self.histogram_history[self.histogram_history_index];
        self.histogram_selection = None;
        self.invalidate_render();
        true
    }

    pub(crate) fn histogram_history_forward(&mut self) -> bool {
        if self.mode != PreviewChartMode::Histogram
            || self.histogram_history_index + 1 >= self.histogram_history.len()
        {
            return false;
        }
        self.histogram_history_index += 1;
        self.histogram_range = self.histogram_history[self.histogram_history_index];
        self.histogram_selection = None;
        self.invalidate_render();
        true
    }

    pub(crate) fn histogram_history_at_position(
        &mut self,
        column: u16,
        row: u16,
        back: bool,
    ) -> bool {
        if !self
            .last_plot_area
            .is_some_and(|area| point_in_rect(area, column, row))
        {
            return false;
        }
        if back {
            self.histogram_history_back()
        } else {
            self.histogram_history_forward()
        }
    }

    pub fn pan_by(&mut self, dx_percent: f64, dy_percent: f64) -> bool {
        if !self.mode.supports_viewport() {
            return false;
        }
        let Some(current) = self.effective_viewport() else {
            return false;
        };
        let x_log = self.x_axis_scale == ChartAxisScale::Logarithmic;
        let x_domain = self.current_data.as_ref().and_then(|data| {
            preview_effective_x_domain(data, current, self.selection_x_min(), x_log)
        });
        let (x_min, x_max) = if let Some((min, max)) = x_domain {
            let shift = if x_log {
                (max.ln() - min.ln()) * dx_percent / 100.0
            } else {
                (max - min) * dx_percent / 100.0
            };
            if x_log {
                ((min.ln() + shift).exp(), (max.ln() + shift).exp())
            } else {
                (min + shift, max + shift)
            }
        } else {
            let shift = (current.x_max - current.x_min) * dx_percent / 100.0;
            (current.x_min + shift, current.x_max + shift)
        };
        let y_shift = (current.y_max - current.y_min) * dy_percent / 100.0;
        self.set_explicit_viewport(Some(PreviewChartViewport {
            x_min,
            x_max,
            y_min: current.y_min + y_shift,
            y_max: current.y_max + y_shift,
        }))
    }

    pub fn zoom_with_anchor(
        &mut self,
        percent: f64,
        anchor_x_ratio: f64,
        anchor_y_ratio: f64,
        zoom_in: bool,
        mode: PreviewChartZoomMode,
    ) -> bool {
        if !self.mode.supports_viewport() {
            return false;
        }
        let Some(bounds) = self.data_bounds else {
            return false;
        };
        let Some(current) = self.effective_viewport() else {
            return false;
        };

        let (x_min, x_max) = match mode {
            PreviewChartZoomMode::Uniform | PreviewChartZoomMode::XOnly => {
                let logarithmic = self.x_axis_scale == ChartAxisScale::Logarithmic;
                let domain = self.current_data.as_ref().and_then(|data| {
                    preview_effective_x_domain(data, current, self.selection_x_min(), logarithmic)
                });
                let bounds_domain = self.current_data.as_ref().and_then(|data| {
                    preview_effective_x_domain(data, bounds, self.selection_x_min(), logarithmic)
                });
                if logarithmic {
                    let Some(domain) = domain else { return false };
                    let Some(bounds_domain) = bounds_domain else {
                        return false;
                    };
                    let anchor_x_ratio = preview_x_ratio(
                        domain,
                        true,
                        preview_x_from_ratio(domain, true, anchor_x_ratio),
                    );
                    let (min, max) = zoom_axis_range(
                        domain.0.ln(),
                        domain.1.ln(),
                        bounds_domain.0.ln(),
                        bounds_domain.1.ln(),
                        anchor_x_ratio,
                        percent,
                        zoom_in,
                    );
                    (min.exp(), max.exp())
                } else {
                    zoom_axis_range(
                        current.x_min,
                        current.x_max,
                        bounds.x_min,
                        bounds.x_max,
                        anchor_x_ratio,
                        percent,
                        zoom_in,
                    )
                }
            }
            PreviewChartZoomMode::YOnly => (current.x_min, current.x_max),
        };
        let (y_min, y_max) = match mode {
            PreviewChartZoomMode::Uniform | PreviewChartZoomMode::YOnly => zoom_axis_range(
                current.y_min,
                current.y_max,
                bounds.y_min,
                bounds.y_max,
                anchor_y_ratio,
                percent,
                zoom_in,
            ),
            PreviewChartZoomMode::XOnly => (current.y_min, current.y_max),
        };
        let changed = self.set_explicit_viewport(Some(PreviewChartViewport {
            x_min,
            x_max,
            y_min,
            y_max,
        }));
        if changed {
            self.roi = None;
        }
        changed
    }

    pub fn zoom_in_at_position(
        &mut self,
        column: u16,
        row: u16,
        percent: f64,
        mode: PreviewChartZoomMode,
    ) -> bool {
        if !self.mode.supports_viewport() {
            return false;
        }
        let Some(chart_area) = self.last_plot_area else {
            return false;
        };
        if !point_in_rect(chart_area, column, row) {
            return false;
        }
        let relative_x = column.saturating_sub(chart_area.x) as f64;
        let relative_y = row.saturating_sub(chart_area.y) as f64;
        let x_denom = chart_area.width.saturating_sub(1).max(1) as f64;
        let y_denom = chart_area.height.saturating_sub(1).max(1) as f64;
        self.zoom_with_anchor(
            percent,
            relative_x / x_denom,
            1.0 - (relative_y / y_denom),
            true,
            mode,
        )
    }

    pub fn zoom_out_at_position(
        &mut self,
        column: u16,
        row: u16,
        percent: f64,
        mode: PreviewChartZoomMode,
    ) -> bool {
        if !self.mode.supports_viewport() {
            return false;
        }
        let Some(chart_area) = self.last_plot_area else {
            return false;
        };
        if !point_in_rect(chart_area, column, row) {
            return false;
        }
        let relative_x = column.saturating_sub(chart_area.x) as f64;
        let relative_y = row.saturating_sub(chart_area.y) as f64;
        let x_denom = chart_area.width.saturating_sub(1).max(1) as f64;
        let y_denom = chart_area.height.saturating_sub(1).max(1) as f64;
        self.zoom_with_anchor(
            percent,
            relative_x / x_denom,
            1.0 - (relative_y / y_denom),
            false,
            mode,
        )
    }

    pub fn start_drag_at_position(&mut self, column: u16, row: u16) -> bool {
        if !self.mode.supports_viewport()
            || !self.mode.supports_roi()
            || !self.chart_contains_position(column, row)
            || self.precise_point_mode()
        {
            return false;
        }
        let Some(viewport) = self.effective_viewport() else {
            return false;
        };
        self.drag_state = Some(PreviewChartDragState {
            anchor_column: column,
            anchor_row: row,
            viewport,
        });
        true
    }

    fn apply_drag_position(&mut self, column: u16, row: u16) -> bool {
        let Some(chart_area) = self.last_chart_area else {
            return false;
        };
        let Some(drag_state) = self.drag_state else {
            return false;
        };
        if chart_area.width <= 1 || chart_area.height <= 1 {
            return false;
        }
        let delta_columns = column as f64 - drag_state.anchor_column as f64;
        let delta_rows = row as f64 - drag_state.anchor_row as f64;
        let x_span = drag_state.viewport.x_max - drag_state.viewport.x_min;
        let y_span = drag_state.viewport.y_max - drag_state.viewport.y_min;
        let x_shift = (delta_columns / chart_area.width.saturating_sub(1) as f64) * x_span;
        let y_shift = (delta_rows / chart_area.height.saturating_sub(1) as f64) * y_span;
        self.set_explicit_viewport(Some(PreviewChartViewport {
            x_min: drag_state.viewport.x_min - x_shift,
            x_max: drag_state.viewport.x_max - x_shift,
            y_min: drag_state.viewport.y_min + y_shift,
            y_max: drag_state.viewport.y_max + y_shift,
        }))
    }

    pub fn drag_to_position(&mut self, column: u16, row: u16) -> bool {
        let _ = (column, row);
        false
    }

    pub fn finish_drag_at_position(&mut self, column: u16, row: u16) -> bool {
        let changed = self.apply_drag_position(column, row);
        self.drag_state = None;
        changed
    }

    pub fn end_drag(&mut self) {
        self.drag_state = None;
    }

    pub fn chart_contains_position(&self, column: u16, row: u16) -> bool {
        self.last_chart_area
            .is_some_and(|chart_area| point_in_rect(chart_area, column, row))
    }

    pub(crate) fn selection_x_min(&self) -> f64 {
        match self.ds_selection.as_ref().map(|selection| &selection.slice) {
            Some(crate::data::SliceSelection::FromTo(start, _)) => *start as f64,
            _ => 0.0,
        }
    }

    fn visible_index_window(&self) -> Option<(usize, usize)> {
        let data = self.current_data.as_ref()?;
        let viewport = self.effective_viewport()?;
        let x_min = self.selection_x_min();
        let start = (viewport.x_min - x_min).floor().max(0.0) as usize;
        let end = (viewport.x_max - x_min)
            .ceil()
            .max(viewport.x_min - x_min)
            .min(data.data.len().saturating_sub(1) as f64) as usize;
        Some((start.min(end), end.max(start.min(end))))
    }

    fn precise_point_mode(&self) -> bool {
        if !self.mode.supports_roi() {
            return false;
        }
        let Some((start, end)) = self.visible_index_window() else {
            return false;
        };
        let Some(chart_area) = self.last_chart_area else {
            return false;
        };
        let visible = end.saturating_sub(start).saturating_add(1);
        visible <= PREVIEW_CHART_VISIBLE_POINT_LIMIT
            && chart_area.width as usize >= visible.saturating_mul(2)
    }

    fn roi_at_position(&self, column: u16, row: u16) -> Option<PreviewChartRoi> {
        let chart_area = self.last_plot_area?;
        if !point_in_rect(chart_area, column, row) || chart_area.width == 0 {
            return None;
        }
        let (visible_start, visible_end) = self.visible_index_window()?;
        let visible_len = visible_end.saturating_sub(visible_start).saturating_add(1);
        if visible_len == 0 {
            return None;
        }
        let ratio = column.saturating_sub(chart_area.x) as f64
            / chart_area.width.saturating_sub(1).max(1) as f64;
        let x = self.current_data.as_ref().and_then(|data| {
            preview_effective_x_domain(
                data,
                self.effective_viewport()?,
                self.selection_x_min(),
                self.x_axis_scale == ChartAxisScale::Logarithmic,
            )
            .map(|domain| {
                preview_x_from_ratio(
                    domain,
                    self.x_axis_scale == ChartAxisScale::Logarithmic,
                    ratio,
                )
            })
        })?;
        if self.precise_point_mode() {
            let idx = preview_index_at_x(x, self.selection_x_min(), true);
            let idx = idx.clamp(visible_start, visible_end);
            return Some(PreviewChartRoi {
                start: idx,
                end: idx,
                precise: true,
                selection_count: 1,
            });
        }
        let start = preview_index_at_x(x, self.selection_x_min(), false);
        let end = preview_index_at_x(x, self.selection_x_min(), true);
        Some(PreviewChartRoi {
            start: start.clamp(visible_start, visible_end),
            end: end
                .clamp(visible_start, visible_end)
                .max(start.clamp(visible_start, visible_end)),
            precise: false,
            selection_count: 1,
        })
    }

    pub fn cycle_roi_at_position(&mut self, column: u16, row: u16) -> bool {
        if !self.mode.supports_roi() {
            return false;
        }
        let Some(hit) = self.roi_at_position(column, row) else {
            return false;
        };
        self.cancel_loading();
        self.roi = match self.roi {
            None => Some(hit),
            Some(existing) if existing.selection_count < 2 => Some(PreviewChartRoi {
                start: existing.start.min(hit.start),
                end: existing.end.max(hit.end),
                precise: existing.precise && hit.precise,
                selection_count: 2,
            }),
            Some(_) => None,
        };
        true
    }

    pub fn zoom_to_roi(&mut self) -> bool {
        if !self.mode.supports_roi() || !self.mode.supports_viewport() {
            return false;
        }
        let Some(roi) = self.roi else {
            return false;
        };
        let Some(data) = self.current_data.as_ref() else {
            return false;
        };
        let x_min = self.selection_x_min();
        let start = roi.start.min(data.data.len().saturating_sub(1));
        let end = roi.end.min(data.data.len().saturating_sub(1)).max(start);
        let slice = &data.data[start..=end];
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;
        for &(_, y) in slice {
            if y.is_finite() {
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
        }
        let x_start = if self.x_axis_scale == ChartAxisScale::Logarithmic {
            data.data[start..=end]
                .iter()
                .map(|(x, _)| x_min + x)
                .find(|x| *x > 0.0)
                .unwrap_or(x_min + start as f64)
        } else {
            x_min + start as f64
        };
        let x_end = x_min + end as f64 + if roi.precise { 0.0 } else { 1.0 };
        let Some((x_min, x_max)) = normalized_axis_bounds(x_start, x_end) else {
            return false;
        };
        let Some((y_min, y_max)) = normalized_axis_bounds(y_min, y_max) else {
            return false;
        };
        let changed = self.set_explicit_viewport(Some(PreviewChartViewport {
            x_min,
            x_max,
            y_min,
            y_max,
        }));
        if changed {
            self.roi = None;
        }
        changed
    }
}

impl PreviewChartMode {
    pub fn supports_x_log_scale(self) -> bool {
        matches!(self, Self::Line | Self::Scatter | Self::Histogram)
    }

    pub fn supports_y_log_scale(self) -> bool {
        matches!(self, Self::Line | Self::Scatter | Self::BoxPlot)
    }
}

fn viewport_eq(left: PreviewChartViewport, right: PreviewChartViewport) -> bool {
    (left.x_min - right.x_min).abs() < 1e-9
        && (left.x_max - right.x_max).abs() < 1e-9
        && (left.y_min - right.y_min).abs() < 1e-9
        && (left.y_max - right.y_max).abs() < 1e-9
}

fn preview_index_at_x(x: f64, x_min: f64, round: bool) -> usize {
    let index = x - x_min;
    if round {
        index.round().max(0.0) as usize
    } else {
        index.floor().max(0.0) as usize
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        data::DatasetPlotingData,
        ui::{
            mchart::ChartAxisScale,
            preview::chart::{preview_x_from_ratio, preview_x_ratio},
        },
    };

    use super::{preview_index_at_x, ChartPreviwState, PreviewChartMode};
    use crate::ui::state::PreviewHistogramRange;

    fn chart_state() -> ChartPreviwState {
        super::super::tests::chart_state()
    }

    #[test]
    fn log_x_left_click_selects_an_early_index() {
        let x = preview_x_from_ratio((1.0, 1_000.0), true, 0.1);
        assert_eq!(preview_index_at_x(x, 0.0, true), 2);
        assert!(preview_index_at_x(100.0, 0.0, true) > 2);
    }

    #[test]
    fn log_x_screen_transform_round_trips() {
        let domain = (1.0, 1_000.0);
        let ratio = 0.6;
        assert!(
            (preview_x_ratio(domain, true, preview_x_from_ratio(domain, true, ratio)) - ratio)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn symlog_is_available_for_mixed_line_values() {
        let mut state = chart_state();
        state.mode = PreviewChartMode::Line;
        state.set_current_data(Some(DatasetPlotingData {
            data: vec![(-1.0, -1.0), (0.0, 0.0), (1.0, 1.0)],
            length: 3,
            min: -1.0,
            max: 1.0,
        }));
        assert!(!state.axis_scale_is_available(true, ChartAxisScale::Logarithmic));
        assert!(state.axis_scale_is_available(true, ChartAxisScale::SymLog));
    }

    #[test]
    fn histogram_history_drops_forward_states_after_a_new_clip() {
        let mut state = chart_state();
        state.mode = PreviewChartMode::Histogram;
        let first = PreviewHistogramRange { min: 1.0, max: 2.0 };
        let replacement = PreviewHistogramRange { min: 3.0, max: 4.0 };
        state.set_histogram_range(first);
        assert!(state.histogram_history_back());
        state.set_histogram_range(replacement);
        assert_eq!(state.histogram_range, Some(replacement));
        assert!(!state.histogram_history_forward());
        assert!(state.histogram_history_back());
        assert_eq!(state.histogram_range, None);
    }

    #[test]
    fn histogram_wheel_history_requires_the_plot_and_maps_reversed_directions() {
        let mut state = chart_state();
        state.mode = PreviewChartMode::Histogram;
        state.last_plot_area = Some(ratatui::layout::Rect::new(5, 3, 10, 10));
        let first = PreviewHistogramRange { min: 1.0, max: 2.0 };
        let second = PreviewHistogramRange { min: 3.0, max: 4.0 };
        state.set_histogram_range(first);
        state.set_histogram_range(second);

        assert!(!state.histogram_history_at_position(4, 3, true));
        assert_eq!(state.histogram_range, Some(second));
        assert!(state.histogram_history_at_position(5, 3, true));
        assert_eq!(state.histogram_range, Some(first));
        assert!(state.histogram_history_at_position(5, 3, false));
        assert_eq!(state.histogram_range, Some(second));
    }

    #[test]
    fn histogram_reset_clears_history_even_from_the_unclipped_state() {
        let mut state = chart_state();
        state.mode = PreviewChartMode::Histogram;
        state.set_histogram_range(PreviewHistogramRange { min: 1.0, max: 2.0 });
        assert!(state.histogram_history_back());

        assert!(state.clear_zoom());
        assert_eq!(state.histogram_range, None);
        assert_eq!(state.histogram_history, vec![None]);
        assert!(!state.histogram_history_forward());
    }
}
