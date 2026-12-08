use std::time::Instant;

use ratatui::{
    layout::{Alignment, Rect},
    style::Style,
    widgets::{Clear, Paragraph, Wrap},
    Frame,
};
use ratatui_image::ResizeEncodeRender;

use crate::{
    configure,
    error::AppError,
    h5f::Node,
    ui::{
        perf,
        state::{
            AppState, ChartPreviewKey, ChartPreviewLoadRequest, ChartPreviewSource,
            ChartPreviewWork,
        },
        std_comp_render::render_error,
    },
};

fn render_chart_too_small(f: &mut Frame<'_>, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    f.render_widget(Clear, area);
    let paragraph = Paragraph::new("Chart preview needs more space")
        .style(Style::default().fg(configure::themed_color(|colors| colors.help.description)))
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });
    f.render_widget(paragraph, area);
}

pub(super) fn clear_active_chart_preview(state: &mut AppState<'_>) {
    state.chart_preview_state.clear_rendered_preview();
    state.chart_preview_state.reset_viewport();
}

pub(super) fn render_chart_protocol_state(
    f: &mut Frame<'_>,
    chart_area: Rect,
    state: &mut AppState<'_>,
    is_pending: bool,
) -> Result<(), AppError> {
    if is_pending {
        if state
            .chart_preview_state
            .show_loading_indicator(f.count(), Instant::now())
        {
            super::context::render_chart_loading(f, chart_area);
        }
        return Ok(());
    }
    if let Some(ref error) = state.chart_preview_state.error {
        f.render_widget(Clear, chart_area);
        render_error(
            f,
            &chart_area,
            format!("Error loading chart preview: {}", error),
        );
        return Ok(());
    }
    if let Some(ref mut protocol) = state.chart_preview_state.protocol {
        if chart_area.is_empty() {
            return Ok(());
        }
        f.render_widget(Clear, chart_area);
        // The worker already encoded this render key's exact size. Never resize from the UI.
        protocol.render(chart_area, f.buffer_mut());
    }
    Ok(())
}

pub(super) fn queue_chart_preview_load(
    f: &mut Frame<'_>,
    chart_area: Rect,
    state: &mut AppState<'_>,
    node: &Node,
    current_key: ChartPreviewKey,
    source: ChartPreviewSource,
) -> Result<(), AppError> {
    if !current_key.has_viable_render_size() {
        state.chart_preview_state.clear_rendered_preview();
        render_chart_too_small(f, chart_area);
        return Ok(());
    }

    let is_pending = state
        .chart_preview_state
        .observe_request(&current_key, f.count());
    let chart_loaded =
        state.chart_preview_state.current_request_key().as_ref() == Some(&current_key);

    if is_pending {
        return render_chart_protocol_state(f, chart_area, state, true);
    }

    if chart_loaded {
        perf::metrics().preview.cache_hits.increment();
        return render_chart_protocol_state(f, chart_area, state, false);
    }

    let source = if let Some((clipboard_image, data_bounds, data_preview)) =
        state.chart_preview_state.touch_cached_preview(&current_key)
    {
        perf::metrics().preview.cache_hits.increment();
        ChartPreviewSource::Cached {
            clipboard_image,
            data_bounds,
            data_preview,
        }
    } else if state.should_debounce_preview(node) {
        perf::metrics().preview.debounce_skips.increment();
        return render_chart_protocol_state(f, chart_area, state, true);
    } else {
        source
    };

    let token = state.chart_preview_state.begin_loading(current_key.clone());
    state
        .chart_preview_state
        .observe_request(&current_key, f.count());
    if state
        .chart_preview_state
        .tx_load_chartpreview
        .send(ChartPreviewWork::Load(ChartPreviewLoadRequest {
            token,
            key: current_key,
            source,
            page_state: state.page_state.clone(),
            picker: state.multi_chart.picker.clone(),
        }))
        .is_err()
    {
        state.chart_preview_state.cancel_loading();
        state.chart_preview_state.error = Some("Chart preview worker is unavailable".to_string());
        return render_chart_protocol_state(f, chart_area, state, false);
    }
    perf::metrics().preview.requests_queued.increment();
    render_chart_protocol_state(f, chart_area, state, true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{
        data::{DatasetPlotingData, PreviewSelection, SliceSelection},
        ui::{
            mchart::ChartAxisScale,
            state::{
                ClipboardImageData, Focus, LastFocused, PreviewChartMode, PreviewChartRoi,
                PreviewChartViewport, CHART_PREVIEW_CACHE_CAPACITY,
            },
            test_support::renderer_state,
        },
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn chart_preview_accepts_second_roi_click_before_the_first_render_finishes() {
        let area = Rect::new(0, 0, 32, 12);
        let key = ChartPreviewKey {
            ds_path: "/dataset".into(),
            selection: PreviewSelection {
                index: vec![0],
                x: 0,
                slice: SliceSelection::All,
            },
            mode: PreviewChartMode::Line,
            x_axis_scale: ChartAxisScale::Linear,
            y_axis_scale: ChartAxisScale::Linear,
            viewport: None,
            roi: None,
            histogram_selection: None,
            histogram_range: None,
            width: area.width,
            height: area.height,
        };
        let data = DatasetPlotingData {
            data: vec![(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)],
            length: 3,
            min: 1.0,
            max: 3.0,
        };
        let bounds = PreviewChartViewport {
            x_min: 0.0,
            x_max: 2.0,
            y_min: 1.0,
            y_max: 3.0,
        };
        let refresh_hitbox = |state: &mut AppState<'_>| {
            let plot = state
                .chart_preview_state
                .current_data
                .as_ref()
                .and_then(|data| {
                    super::super::preview_chart_interaction_plot_area(state, area, data)
                });
            state.chart_preview_state.set_chart_area(plot);
            state.chart_preview_state.set_plot_area(plot);
        };

        for use_cache in [true, false] {
            let (tx, loads) = channel();
            let mut state = renderer_state();
            state.image_protocol_enabled = true;
            state.chart_preview_state.tx_load_chartpreview = tx;
            state.chart_preview_state.ds_loaded = Some(key.ds_path.clone());
            state.chart_preview_state.ds_selection = Some(key.selection.clone());
            state.chart_preview_state.sync_data_bounds(Some(bounds));
            state
                .chart_preview_state
                .set_current_data(Some(data.clone()));
            refresh_hitbox(&mut state);
            let plot = state.chart_preview_state.last_plot_area.unwrap();
            assert!(state
                .chart_preview_state
                .cycle_roi_at_position(plot.x, plot.y));
            let first_key = ChartPreviewKey {
                roi: state.chart_preview_state.roi,
                ..key.clone()
            };
            if use_cache {
                state.chart_preview_state.cache_preview(
                    first_key.clone(),
                    ClipboardImageData {
                        width: 1,
                        height: 1,
                        bytes: vec![1, 2, 3, 255],
                    },
                    bounds,
                    data.clone(),
                    CHART_PREVIEW_CACHE_CAPACITY,
                );
            }

            let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            let mut draw = |state: &mut AppState<'_>, key: &ChartPreviewKey| {
                terminal
                    .draw(|frame| {
                        refresh_hitbox(state);
                        queue_chart_preview_load(
                            frame,
                            area,
                            state,
                            &Node::Broken(key.ds_path.clone()),
                            key.clone(),
                            ChartPreviewSource::Precomputed {
                                data_preview: data.clone(),
                            },
                        )
                        .unwrap();
                    })
                    .unwrap();
            };
            // The fake worker holds the request and never publishes a result.
            draw(&mut state, &first_key);
            draw(&mut state, &first_key);
            let ChartPreviewWork::Load(first) = loads.try_recv().unwrap() else {
                panic!("expected chart load");
            };
            assert_eq!(
                matches!(first.source, ChartPreviewSource::Cached { .. }),
                use_cache
            );
            assert!(loads.try_recv().is_err());
            assert!(state.chart_preview_state.protocol.is_none());
            assert!(state.chart_preview_state.clipboard_image.is_none());
            assert!(!first.token.is_cancelled());

            assert!(
                state
                    .chart_preview_state
                    .cycle_roi_at_position(plot.right() - 1, plot.y),
                "second ROI click was dropped with cached encode = {use_cache}"
            );
            assert_eq!(
                state.chart_preview_state.roi,
                Some(PreviewChartRoi {
                    start: 0,
                    end: 2,
                    precise: true,
                    selection_count: 2,
                })
            );
            assert!(first.token.is_cancelled());
            assert!(state
                .chart_preview_state
                .finish_loading(&first.token)
                .is_none());

            let mut other = key.clone();
            if use_cache {
                other.selection.slice = SliceSelection::FromTo(1, 3);
            } else {
                other.ds_path = "/other".into();
            }
            draw(&mut state, &other);
            assert!(state.chart_preview_state.current_data.is_none());
            assert!(!state
                .chart_preview_state
                .cycle_roi_at_position(plot.x, plot.y));
        }
    }

    #[test]
    fn chart_preview_keeps_only_one_live_request_and_supersedes_it_for_a_debounced_cache_hit() {
        let (tx, loads) = channel();
        let mut state = renderer_state();
        state.chart_preview_state.tx_load_chartpreview = tx;
        let area = Rect::new(0, 0, 24, 10);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let key = ChartPreviewKey {
            ds_path: "live".into(),
            selection: PreviewSelection {
                index: vec![],
                x: 0,
                slice: SliceSelection::All,
            },
            mode: PreviewChartMode::Line,
            x_axis_scale: ChartAxisScale::Linear,
            y_axis_scale: ChartAxisScale::Linear,
            viewport: None,
            roi: None,
            histogram_selection: None,
            histogram_range: None,
            width: area.width,
            height: area.height,
        };
        let data = DatasetPlotingData {
            data: vec![(0.0, 1.0)],
            length: 1,
            min: 1.0,
            max: 1.0,
        };
        let mut draw = |state: &mut AppState<'_>, key: &ChartPreviewKey| {
            terminal
                .draw(|frame| {
                    queue_chart_preview_load(
                        frame,
                        area,
                        state,
                        &Node::Broken(key.ds_path.clone()),
                        key.clone(),
                        ChartPreviewSource::Precomputed {
                            data_preview: data.clone(),
                        },
                    )
                    .unwrap();
                })
                .unwrap();
        };
        draw(&mut state, &key);
        draw(&mut state, &key);
        let ChartPreviewWork::Load(request) = loads.try_recv().unwrap() else {
            panic!("expected chart load");
        };
        assert!(loads.try_recv().is_err());
        assert!(!request.token.is_cancelled());

        let cached_key = ChartPreviewKey {
            ds_path: "cached".into(),
            ..key
        };
        let image = ClipboardImageData {
            width: 1,
            height: 1,
            bytes: vec![1, 2, 3, 255],
        };
        state.chart_preview_state.cache_preview(
            cached_key.clone(),
            image.clone(),
            PreviewChartViewport {
                x_min: 0.0,
                x_max: 1.0,
                y_min: 0.0,
                y_max: 1.0,
            },
            data.clone(),
            CHART_PREVIEW_CACHE_CAPACITY,
        );
        state.focus = Focus::Tree(LastFocused::Content);
        state.preview_debounce_path = Some(cached_key.ds_path.clone());
        state.preview_debounce_until = Some(Instant::now() + Duration::from_secs(60));
        assert!(state.should_debounce_preview(&Node::Broken(cached_key.ds_path.clone())));
        draw(&mut state, &cached_key);
        draw(&mut state, &cached_key);

        assert!(request.token.is_cancelled());
        let ChartPreviewWork::Load(cached) = loads.try_recv().unwrap() else {
            panic!("expected cached chart encode");
        };
        assert!(matches!(
            cached.source,
            ChartPreviewSource::Cached { clipboard_image, .. } if clipboard_image == image
        ));
        assert!(!cached.token.is_cancelled());
        assert!(state.chart_preview_state.pending_key.is_some());
        assert!(state.chart_preview_state.clipboard_image.is_none());
        assert!(loads.try_recv().is_err());
    }
}
