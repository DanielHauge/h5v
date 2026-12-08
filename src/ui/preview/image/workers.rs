use super::*;
use crate::{
    data::DatasetPlotingData,
    ui::{
        app::ChartPreviewLoadedResult,
        perf,
        preview::{chart::render_image_chart_cancellable, pipeline::send_chart_result},
        state::{
            ChartPreviewKey, ChartPreviewToken, ChartPreviewWork, PageState, PreviewChartViewport,
        },
    },
};
use ratatui::layout::Size;
use ratatui_image::ResizeEncodeRender;

mod bounded;

pub(crate) fn handle_image_resize(tx_events: Sender<AppEvent>) -> Sender<ResizeRequest> {
    let (tx_worker, rx_worker) = channel::<ResizeRequest>();

    thread::spawn(move || {
        while let Ok(mut request) = rx_worker.recv() {
            let _resize_timer = perf::metrics().preview.chart_resize.start();
            while let Ok(queued) = rx_worker.try_recv() {
                request = queued;
            }
            match request.resize_encode() {
                Ok(r) => {
                    if let Err(e) =
                        tx_events.send(AppEvent::ImageResized(ImageResizeResult::Success(r)))
                    {
                        eprintln!("Failed to send image redraw event: {}", e);
                    }
                }
                Err(e) => {
                    if let Err(e) = tx_events.send(AppEvent::ImageResized(
                        ImageResizeResult::Error(e.to_string()),
                    )) {
                        eprintln!("Failed to send image redraw event: {}", e);
                    }
                }
            }
        }
    });
    tx_worker
}

pub(crate) fn handle_chartpreview_load(tx_events: Sender<AppEvent>) -> Sender<ChartPreviewWork> {
    spawn_chart_preview_worker(tx_events, read_chart_source, render_chart_request)
}

fn spawn_chart_preview_worker(
    tx_events: Sender<AppEvent>,
    mut read: impl FnMut(ChartPreviewSource) -> Result<DatasetPlotingData, String> + Send + 'static,
    mut render: impl FnMut(
            &ChartPreviewKey,
            &ChartPreviewToken,
            &PageState,
            &Picker,
            DatasetPlotingData,
        ) -> Result<Option<ChartPreviewLoadedResult>, String>
        + Send
        + 'static,
) -> Sender<ChartPreviewWork> {
    let (tx_load, rx_load) = channel();
    thread::spawn(move || {
        'worker: while let Ok(work) = rx_load.recv() {
            let mut req = match work {
                ChartPreviewWork::Load(req) => req,
                ChartPreviewWork::Drain(done) => {
                    let _ = done.send(());
                    continue;
                }
            };
            let _worker_timer = perf::metrics().preview.chart_worker_total.start();
            let mut drained_requests = 0_u64;
            while let Ok(work) = rx_load.try_recv() {
                match work {
                    ChartPreviewWork::Load(queued) => {
                        req = queued;
                        drained_requests += 1;
                    }
                    ChartPreviewWork::Drain(done) => {
                        drop(req);
                        let _ = done.send(());
                        continue 'worker;
                    }
                }
            }
            if drained_requests > 0 {
                perf::metrics()
                    .preview
                    .requests_drained
                    .add(drained_requests);
            }
            if req.token.is_cancelled() {
                continue;
            }
            let result = match req.source {
                ChartPreviewSource::Cached {
                    clipboard_image,
                    data_bounds,
                    data_preview,
                } => encode_cached_chart(
                    &req.key,
                    &req.token,
                    &req.picker,
                    clipboard_image,
                    data_bounds,
                    data_preview,
                ),
                source => {
                    // The read stage owns the dataset handle; it is dropped before rasterization.
                    let data = read(source);
                    if req.token.is_cancelled() {
                        continue;
                    }
                    data.and_then(|data| {
                        render(&req.key, &req.token, &req.page_state, &req.picker, data)
                    })
                }
            };
            let result = match result {
                Ok(Some(result)) => result,
                Ok(None) => continue,
                Err(message) => ChartPreviewLoadedResult::Failure { message },
            };
            send_chart_result(&tx_events, req.token, result);
        }
    });
    tx_load
}

fn read_chart_source(source: ChartPreviewSource) -> Result<DatasetPlotingData, String> {
    match source {
        ChartPreviewSource::Dataset { ds, selection } => {
            let _plot_timer = perf::metrics().preview.chart_worker_plot.start();
            ds.plot(&selection)
                .map_err(|e| format!("Failed to plot data for chart preview: {e}"))
        }
        ChartPreviewSource::ProjectedDataset {
            ds,
            meta,
            selection,
        } => {
            let _plot_timer = perf::metrics().preview.chart_worker_plot.start();
            plot_projected(&ds, &meta, &selection)
                .map_err(|e| format!("Failed to plot projected data for chart preview: {e}"))
        }
        ChartPreviewSource::Precomputed { data_preview } => Ok(data_preview),
        ChartPreviewSource::Cached { .. } => Err("Cached chart must skip the read stage".into()),
    }
}

fn render_chart_request(
    key: &ChartPreviewKey,
    token: &ChartPreviewToken,
    page: &PageState,
    picker: &Picker,
    data_preview: DatasetPlotingData,
) -> Result<Option<ChartPreviewLoadedResult>, String> {
    let is_cancelled = || token.is_cancelled();
    if is_cancelled() {
        return Ok(None);
    }
    let x_min = if matches!(page.paged, PageType::Chart) && page.idx > 0 {
        MAX_PAGE_SIZE as f64 * page.idx as f64
    } else {
        0.0
    };
    if data_preview.min.is_nan() || data_preview.max.is_nan() || data_preview.min.is_infinite() {
        return Err("Data not valid, could not establish min and max bounds for chart\nIt seems the data only contains NaN or infinite values.".to_string());
    }
    let Some(data_bounds) = preview_chart_data_bounds(&data_preview, x_min) else {
        return Err("Data not valid, could not establish chart bounds for preview".to_string());
    };
    if is_cancelled() {
        return Ok(None);
    }

    let font_size = picker.font_size();
    let height = u32::from(key.height) * u32::from(font_size.height);
    let width = u32::from(key.width) * u32::from(font_size.width);
    let mut buffer = vec![0; (height * width * 3) as usize];
    let render_data = data_preview.clone();
    if is_cancelled() {
        return Ok(None);
    }
    let raster_result = render_image_chart_cancellable(
        &mut buffer,
        width,
        height,
        x_min,
        render_data,
        key.mode,
        key.x_axis_scale,
        key.y_axis_scale,
        key.viewport,
        key.roi,
        key.histogram_selection,
        key.histogram_range,
        &is_cancelled,
    );
    if is_cancelled() {
        return Ok(None);
    }
    raster_result.map_err(|e| format!("Failed to render chart preview: {e}"))?;

    let image = ImageBuffer::<Rgb<u8>, _>::from_raw(width, height, buffer)
        .ok_or_else(|| "Failed to create image buffer for chart preview".to_string())?;
    let dyn_img = DynamicImage::ImageRgb8(image);
    let clipboard_image = clipboard_image_from_dynamic(&dyn_img);
    encode_chart(
        key,
        token,
        picker,
        dyn_img,
        clipboard_image,
        data_bounds,
        data_preview,
    )
}

fn encode_cached_chart(
    key: &ChartPreviewKey,
    token: &ChartPreviewToken,
    picker: &Picker,
    clipboard_image: ClipboardImageData,
    data_bounds: PreviewChartViewport,
    data_preview: DatasetPlotingData,
) -> Result<Option<ChartPreviewLoadedResult>, String> {
    if token.is_cancelled() {
        return Ok(None);
    }
    let font_size = picker.font_size();
    let width = u32::from(key.width) * u32::from(font_size.width);
    let height = u32::from(key.height) * u32::from(font_size.height);
    if (width as usize, height as usize) != (clipboard_image.width, clipboard_image.height) {
        return Err("Cached chart bitmap dimensions do not match the render key".into());
    }
    let image = ImageBuffer::from_raw(width, height, clipboard_image.bytes.clone())
        .ok_or_else(|| "Invalid cached chart bitmap".to_string())?;
    encode_chart(
        key,
        token,
        picker,
        DynamicImage::ImageRgba8(image),
        clipboard_image,
        data_bounds,
        data_preview,
    )
}

fn encode_chart(
    key: &ChartPreviewKey,
    token: &ChartPreviewToken,
    picker: &Picker,
    image: DynamicImage,
    clipboard_image: ClipboardImageData,
    data_bounds: PreviewChartViewport,
    data_preview: DatasetPlotingData,
) -> Result<Option<ChartPreviewLoadedResult>, String> {
    if token.is_cancelled() {
        return Ok(None);
    }
    let mut protocol = picker.new_resize_protocol(image);
    if token.is_cancelled() {
        return Ok(None);
    }
    protocol.resize_encode(
        &Resize::Scale(Some(FilterType::Triangle)),
        Size::new(key.width, key.height),
    );
    if token.is_cancelled() {
        return Ok(None);
    }
    if let Some(Err(error)) = protocol.last_encoding_result() {
        return Err(format!("Failed to encode chart preview: {error}"));
    }
    Ok(Some(ChartPreviewLoadedResult::Success {
        protocol,
        clipboard_image,
        data_bounds,
        data_preview,
    }))
}

pub(crate) fn handle_imagefs_load(
    tx_events: Sender<AppEvent>,
    tx_worker: Sender<ResizeRequest>,
    picker: Picker,
) -> Sender<RawImageLoadRequest> {
    let (tx_load, rx_load) = channel::<RawImageLoadRequest>();

    thread::spawn(move || {
        while let Ok(mut req) = rx_load.recv() {
            // We drain to the latest
            while let Ok(queued) = rx_load.try_recv() {
                req = queued;
            }
            match bounded::decode_reader(req.reader) {
                Ok(dyn_img) => {
                    let clipboard_image = clipboard_image_from_dynamic(&dyn_img);
                    let stateful_protocol = picker.new_resize_protocol(dyn_img);
                    let thread_protocol =
                        ThreadProtocol::new(tx_worker.clone(), Some(stateful_protocol));
                    send_image_success(&tx_events, req.key, thread_protocol, clipboard_image);
                }
                Err(e) => {
                    send_image_failure(&tx_events, req.key, format!("Failed to decode image: {e}"))
                }
            }
        }
    });
    tx_load
}

pub(crate) fn handle_imagefsvlen_load(
    tx_events: Sender<AppEvent>,
    tx_worker: Sender<ResizeRequest>,
    picker: Picker,
) -> Sender<VarLenImageLoadRequest> {
    let (tx_load, rx_load) = channel::<VarLenImageLoadRequest>();

    thread::spawn(move || {
        while let Ok(mut req) = rx_load.recv() {
            // We drain to the latest
            while let Ok(queued) = rx_load.try_recv() {
                req = queued;
            }
            let data = match bounded::read_vlen_frame(&req.dataset, req.key.idx) {
                Ok(data) => data,
                Err(e) => {
                    send_image_failure(&tx_events, req.key, e.to_string());
                    continue;
                }
            };

            match bounded::decode_bytes(&data) {
                Ok(dyn_img) => {
                    let clipboard_image = clipboard_image_from_dynamic(&dyn_img);
                    let stateful_protocol = picker.new_resize_protocol(dyn_img);
                    let thread_protocol =
                        ThreadProtocol::new(tx_worker.clone(), Some(stateful_protocol));
                    send_image_success(&tx_events, req.key, thread_protocol, clipboard_image);
                }
                Err(e) => send_image_failure(
                    &tx_events,
                    req.key,
                    format!("Failed to decode varlen image: {e}"),
                ),
            }
        }
    });
    tx_load
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum ImageResizeResult {
    Success(ResizeResponse),
    Error(String),
}

enum BitDepth {
    Bit8,
    Bit12,
    Unknown,
}

trait PixelBitDepth {
    fn bit_depth(&self) -> BitDepth;
}

impl PixelBitDepth for Dataset {
    fn bit_depth(&self) -> BitDepth {
        match match self.dtype() {
            Ok(d) => match d.to_descriptor() {
                Ok(desc) => desc,
                Err(_) => return BitDepth::Unknown,
            },
            Err(_) => return BitDepth::Unknown,
        } {
            hdf5_metno::types::TypeDescriptor::Unsigned(IntSize::U1) => BitDepth::Bit8,
            hdf5_metno::types::TypeDescriptor::Unsigned(IntSize::U2) => BitDepth::Bit12,
            _ => BitDepth::Unknown,
        }
    }
}

pub(crate) fn handle_image_load(
    tx_events: Sender<AppEvent>,
    tx_worker: Sender<ResizeRequest>,
    picker: Picker,
) -> Sender<DatasetImageLoadRequest> {
    let (tx_load, rx_load) = channel::<DatasetImageLoadRequest>();
    thread::spawn(move || {
        while let Ok(mut req) = rx_load.recv() {
            while let Ok(queued) = rx_load.try_recv() {
                // We drain to the latest
                req = queued;
            }
            let key = req.key.clone();
            let window = req.window.as_ref();
            let dimensions = req
                .dataset
                .dtype()
                .map_err(|e| e.to_string())
                .and_then(|dtype| {
                    bounded::raw_selection_dimensions(
                        &req.dataset.shape(),
                        &req.image_type,
                        key.idx,
                        window,
                        dtype.size(),
                    )
                });
            let (image_width, image_height) = match dimensions {
                Ok(dimensions) => dimensions,
                Err(error) => {
                    send_image_failure(&tx_events, key, error);
                    continue;
                }
            };
            match req.image_type {
                ImageType::Grayscale => {
                    let shape = req.dataset.shape();
                    let bit_depth = req.dataset.bit_depth();

                    let dyn_img = match bit_depth {
                        BitDepth::Bit8 => {
                            let data: Array2<u8> = match shape.len() {
                                2 => match match window_bounds(window) {
                                    Some((start, end)) => match window.map(|w| w.axis) {
                                        Some(ImageWindowAxis::Cols) => {
                                            req.dataset.read_slice::<u8, _, _>(s![.., start..end])
                                        }
                                        Some(ImageWindowAxis::Rows) => {
                                            req.dataset.read_slice::<u8, _, _>(s![start..end, ..])
                                        }
                                        None => req.dataset.read_slice::<u8, _, _>(s![.., ..]),
                                    },
                                    None => req.dataset.read_slice::<u8, _, _>(s![.., ..]),
                                } {
                                    Ok(d) => d,
                                    Err(e) => {
                                        send_image_failure(&tx_events, key.clone(), e.to_string());
                                        continue;
                                    }
                                },
                                3 => match match window_bounds(window) {
                                    Some((start, end)) => match window.map(|w| w.axis) {
                                        Some(ImageWindowAxis::Cols) => req
                                            .dataset
                                            .read_slice::<u8, _, _>(s![key.idx, .., start..end]),
                                        Some(ImageWindowAxis::Rows) => req
                                            .dataset
                                            .read_slice::<u8, _, _>(s![key.idx, start..end, ..]),
                                        None => {
                                            req.dataset.read_slice::<u8, _, _>(s![key.idx, .., ..])
                                        }
                                    },
                                    None => req.dataset.read_slice::<u8, _, _>(s![key.idx, .., ..]),
                                } {
                                    Ok(d) => d,
                                    Err(e) => {
                                        send_image_failure(&tx_events, key.clone(), e.to_string());
                                        continue;
                                    }
                                },
                                4 => match match window_bounds(window) {
                                    Some((start, end)) => match window.map(|w| w.axis) {
                                        Some(ImageWindowAxis::Cols) => req
                                            .dataset
                                            .read_slice::<u8, _, _>(s![key.idx, .., start..end, 0]),
                                        Some(ImageWindowAxis::Rows) => req
                                            .dataset
                                            .read_slice::<u8, _, _>(s![key.idx, start..end, .., 0]),
                                        None => req.dataset.read_slice::<u8, _, _>(s![
                                            key.idx,
                                            ..,
                                            ..,
                                            0
                                        ]),
                                    },
                                    None => {
                                        req.dataset.read_slice::<u8, _, _>(s![key.idx, .., .., 0])
                                    }
                                } {
                                    Ok(d) => d,
                                    Err(e) => {
                                        send_image_failure(&tx_events, key.clone(), e.to_string());
                                        continue;
                                    }
                                },
                                _ => {
                                    send_image_failure(
                                        &tx_events,
                                        key.clone(),
                                        "Invalid shape for Grayscale image",
                                    );
                                    continue;
                                }
                            };
                            let shape = data.shape();
                            let mut image_buffer =
                                image::GrayImage::new(shape[1] as u32, shape[0] as u32);
                            for i in 0..shape[1] {
                                for j in 0..shape[0] {
                                    let pixel = image::Luma([data[[j, i]]]);
                                    image_buffer.put_pixel(i as u32, j as u32, pixel);
                                }
                            }
                            image::DynamicImage::ImageLuma8(image_buffer)
                        }
                        BitDepth::Bit12 => {
                            let data: Array2<u16> = match shape.len() {
                                2 => match match window_bounds(window) {
                                    Some((start, end)) => match window.map(|w| w.axis) {
                                        Some(ImageWindowAxis::Cols) => {
                                            req.dataset.read_slice::<u16, _, _>(s![.., start..end])
                                        }
                                        Some(ImageWindowAxis::Rows) => {
                                            req.dataset.read_slice::<u16, _, _>(s![start..end, ..])
                                        }
                                        None => req.dataset.read_slice::<u16, _, _>(s![.., ..]),
                                    },
                                    None => req.dataset.read_slice::<u16, _, _>(s![.., ..]),
                                } {
                                    Ok(d) => d,
                                    Err(e) => {
                                        send_image_failure(&tx_events, key.clone(), e.to_string());
                                        continue;
                                    }
                                },
                                3 => match match window_bounds(window) {
                                    Some((start, end)) => match window.map(|w| w.axis) {
                                        Some(ImageWindowAxis::Cols) => req
                                            .dataset
                                            .read_slice::<u16, _, _>(s![key.idx, .., start..end]),
                                        Some(ImageWindowAxis::Rows) => req
                                            .dataset
                                            .read_slice::<u16, _, _>(s![key.idx, start..end, ..]),
                                        None => {
                                            req.dataset.read_slice::<u16, _, _>(s![key.idx, .., ..])
                                        }
                                    },
                                    None => {
                                        req.dataset.read_slice::<u16, _, _>(s![key.idx, .., ..])
                                    }
                                } {
                                    Ok(d) => d,
                                    Err(e) => {
                                        send_image_failure(&tx_events, key.clone(), e.to_string());
                                        continue;
                                    }
                                },
                                4 => match match window_bounds(window) {
                                    Some((start, end)) => match window.map(|w| w.axis) {
                                        Some(ImageWindowAxis::Cols) => {
                                            req.dataset.read_slice::<u16, _, _>(s![
                                                key.idx,
                                                ..,
                                                start..end,
                                                0
                                            ])
                                        }
                                        Some(ImageWindowAxis::Rows) => {
                                            req.dataset.read_slice::<u16, _, _>(s![
                                                key.idx,
                                                start..end,
                                                ..,
                                                0
                                            ])
                                        }
                                        None => req.dataset.read_slice::<u16, _, _>(s![
                                            key.idx,
                                            ..,
                                            ..,
                                            0
                                        ]),
                                    },
                                    None => {
                                        req.dataset.read_slice::<u16, _, _>(s![key.idx, .., .., 0])
                                    }
                                } {
                                    Ok(d) => d,
                                    Err(e) => {
                                        send_image_failure(&tx_events, key.clone(), e.to_string());
                                        continue;
                                    }
                                },
                                _ => {
                                    send_image_failure(
                                        &tx_events,
                                        key.clone(),
                                        "Invalid shape for Grayscale image",
                                    );
                                    continue;
                                }
                            };
                            let data = data.mapv(|x| x.min(4095));
                            let data = data.mapv(|x| ((x as f32 / 4095.0) * 255.0) as u8);
                            let shape = data.shape();
                            let mut image_buffer =
                                image::GrayImage::new(shape[1] as u32, shape[0] as u32);
                            for i in 0..shape[1] {
                                for j in 0..shape[0] {
                                    let pixel = image::Luma([data[[j, i]]]);
                                    image_buffer.put_pixel(i as u32, j as u32, pixel);
                                }
                            }
                            image::DynamicImage::ImageLuma8(image_buffer)
                        }
                        BitDepth::Unknown => {
                            send_image_failure(
                                &tx_events,
                                key.clone(),
                                "Unsupported grayscale bit depth for image rendering",
                            );
                            continue;
                        }
                    };

                    let clipboard_image = clipboard_image_from_dynamic(&dyn_img);
                    let stateful_protocol = picker.new_resize_protocol(dyn_img);
                    let thread_protocol =
                        ThreadProtocol::new(tx_worker.clone(), Some(stateful_protocol));
                    send_image_success(&tx_events, key, thread_protocol, clipboard_image);
                }
                ImageType::Bitmap => {
                    let data: Array2<bool> = match req
                        .dataset
                        .dtype()
                        .ok()
                        .and_then(|dtype| dtype.to_descriptor().ok())
                    {
                        Some(hdf5_metno::types::TypeDescriptor::Boolean) => {
                            match match window_bounds(window) {
                                Some((start, end)) => match window.map(|w| w.axis) {
                                    Some(ImageWindowAxis::Cols) => {
                                        req.dataset.read_slice::<bool, _, _>(s![.., start..end])
                                    }
                                    Some(ImageWindowAxis::Rows) => {
                                        req.dataset.read_slice::<bool, _, _>(s![start..end, ..])
                                    }
                                    None => req.dataset.read_slice::<bool, _, _>(s![.., ..]),
                                },
                                None => req.dataset.read_slice::<bool, _, _>(s![.., ..]),
                            } {
                                Ok(d) => d,
                                Err(e) => {
                                    send_image_failure(&tx_events, key.clone(), e.to_string());
                                    continue;
                                }
                            }
                        }
                        Some(hdf5_metno::types::TypeDescriptor::Unsigned(IntSize::U1)) => {
                            match match window_bounds(window) {
                                Some((start, end)) => match window.map(|w| w.axis) {
                                    Some(ImageWindowAxis::Cols) => {
                                        req.dataset.read_slice::<u8, _, _>(s![.., start..end])
                                    }
                                    Some(ImageWindowAxis::Rows) => {
                                        req.dataset.read_slice::<u8, _, _>(s![start..end, ..])
                                    }
                                    None => req.dataset.read_slice::<u8, _, _>(s![.., ..]),
                                },
                                None => req.dataset.read_slice::<u8, _, _>(s![.., ..]),
                            } {
                                Ok(d) => d.mapv(|value| value != 0),
                                Err(e) => {
                                    send_image_failure(&tx_events, key.clone(), e.to_string());
                                    continue;
                                }
                            }
                        }
                        _ => {
                            send_image_failure(
                                &tx_events,
                                key.clone(),
                                "Unsupported bitmap storage type; expected bool or u8",
                            );
                            continue;
                        }
                    };
                    let shape = data.shape();
                    let mut image_buffer = image::GrayImage::new(shape[1] as u32, shape[0] as u32);
                    for i in 0..shape[1] {
                        for j in 0..shape[0] {
                            let pixel = if data[[j, i]] {
                                image::Luma([255])
                            } else {
                                image::Luma([0])
                            };
                            image_buffer.put_pixel(i as u32, j as u32, pixel);
                        }
                    }
                    let dyn_img = image::DynamicImage::ImageLuma8(image_buffer);
                    let clipboard_image = clipboard_image_from_dynamic(&dyn_img);
                    let stateful_protocol = picker.new_resize_protocol(dyn_img);
                    let thread_protocol =
                        ThreadProtocol::new(tx_worker.clone(), Some(stateful_protocol));
                    send_image_success(&tx_events, key, thread_protocol, clipboard_image);
                }
                ImageType::Truecolor(interlace) => {
                    let shape = req.dataset.shape();
                    let data: Array3<u8> = match shape.len() {
                        3 => match match interlace {
                            InterlaceMode::Pixel => match window_bounds(window) {
                                Some((start, end)) => match window.map(|w| w.axis) {
                                    Some(ImageWindowAxis::Cols) => {
                                        req.dataset.read_slice::<u8, _, _>(s![.., start..end, ..])
                                    }
                                    Some(ImageWindowAxis::Rows) => {
                                        req.dataset.read_slice::<u8, _, _>(s![start..end, .., ..])
                                    }
                                    None => req.dataset.read_slice::<u8, _, _>(s![.., .., ..]),
                                },
                                None => req.dataset.read_slice::<u8, _, _>(s![.., .., ..]),
                            },
                            InterlaceMode::Plane => match window_bounds(window) {
                                Some((start, end)) => match window.map(|w| w.axis) {
                                    Some(ImageWindowAxis::Cols) => {
                                        req.dataset.read_slice::<u8, _, _>(s![.., .., start..end])
                                    }
                                    Some(ImageWindowAxis::Rows) => {
                                        req.dataset.read_slice::<u8, _, _>(s![.., start..end, ..])
                                    }
                                    None => req.dataset.read_slice::<u8, _, _>(s![.., .., ..]),
                                },
                                None => req.dataset.read_slice::<u8, _, _>(s![.., .., ..]),
                            },
                        } {
                            Ok(d) => d,
                            Err(e) => {
                                send_image_failure(&tx_events, key.clone(), e.to_string());
                                continue;
                            }
                        },
                        4 => match match interlace {
                            InterlaceMode::Pixel => match window_bounds(window) {
                                Some((start, end)) => match window.map(|w| w.axis) {
                                    Some(ImageWindowAxis::Cols) => req
                                        .dataset
                                        .read_slice::<u8, _, _>(s![key.idx, .., start..end, ..]),
                                    Some(ImageWindowAxis::Rows) => req
                                        .dataset
                                        .read_slice::<u8, _, _>(s![key.idx, start..end, .., ..]),
                                    None => {
                                        req.dataset.read_slice::<u8, _, _>(s![key.idx, .., .., ..])
                                    }
                                },
                                None => req.dataset.read_slice::<u8, _, _>(s![key.idx, .., .., ..]),
                            },
                            InterlaceMode::Plane => match window_bounds(window) {
                                Some((start, end)) => match window.map(|w| w.axis) {
                                    Some(ImageWindowAxis::Cols) => req
                                        .dataset
                                        .read_slice::<u8, _, _>(s![key.idx, .., .., start..end]),
                                    Some(ImageWindowAxis::Rows) => req
                                        .dataset
                                        .read_slice::<u8, _, _>(s![key.idx, .., start..end, ..]),
                                    None => {
                                        req.dataset.read_slice::<u8, _, _>(s![key.idx, .., .., ..])
                                    }
                                },
                                None => req.dataset.read_slice::<u8, _, _>(s![key.idx, .., .., ..]),
                            },
                        } {
                            Ok(d) => d,
                            Err(e) => {
                                send_image_failure(&tx_events, key.clone(), e.to_string());
                                continue;
                            }
                        },
                        _ => {
                            send_image_failure(
                                &tx_events,
                                key.clone(),
                                "Invalid shape for Truecolor image",
                            );
                            continue;
                        }
                    };

                    let shape = data.shape();
                    let mut image_buffer = image::RgbaImage::new(image_width, image_height);
                    match interlace {
                        InterlaceMode::Pixel => {
                            for i in 0..shape[1] {
                                for j in 0..shape[0] {
                                    let pixel = image::Rgba([
                                        data[[j, i, 0]],
                                        data[[j, i, 1]],
                                        data[[j, i, 2]],
                                        255,
                                    ]);
                                    image_buffer.put_pixel(i as u32, j as u32, pixel);
                                }
                            }
                        }
                        InterlaceMode::Plane => {
                            for i in 0..shape[2] {
                                for j in 0..shape[1] {
                                    let pixel = image::Rgba([
                                        data[[0, j, i]],
                                        data[[1, j, i]],
                                        data[[2, j, i]],
                                        255,
                                    ]);
                                    image_buffer.put_pixel(i as u32, j as u32, pixel);
                                }
                            }
                        }
                    }
                    let dyn_img = image::DynamicImage::ImageRgba8(image_buffer);
                    let clipboard_image = clipboard_image_from_dynamic(&dyn_img);
                    let stateful_protocol = picker.new_resize_protocol(dyn_img);
                    let thread_protocol =
                        ThreadProtocol::new(tx_worker.clone(), Some(stateful_protocol));
                    send_image_success(&tx_events, key, thread_protocol, clipboard_image);
                }
                ImageType::Indexed(_interlace) => {
                    send_image_failure(&tx_events, key, "Unsupported image format");
                }
                _ => {
                    send_image_failure(&tx_events, key, "Unsupported image format");
                }
            }
        }
    });
    tx_load
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod chart_worker_tests {
    use super::*;
    use crate::{
        data::{PreviewSelection, SliceSelection},
        ui::{
            mchart::ChartAxisScale,
            state::{ChartPreviewLoadRequest, PreviewChartMode},
            test_support::renderer_state,
        },
    };
    use std::time::Duration;

    fn chart_key() -> ChartPreviewKey {
        ChartPreviewKey {
            ds_path: "stale".to_string(),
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
            width: 32,
            height: 14,
        }
    }

    #[test]
    fn chart_preview_superseded_during_read_never_enters_raster_stage() {
        let (tx_events, events) = channel();
        let (entered_read, wait_for_read) = channel();
        let (resume_read, wait_to_resume) = channel();
        let (entered_render, rendered) = channel();
        let timeout = Duration::from_secs(5);
        let mut state = renderer_state().chart_preview_state;
        state.tx_load_chartpreview = spawn_chart_preview_worker(
            tx_events,
            move |source| {
                let data = read_chart_source(source)?;
                if data.length == 2 {
                    entered_read.send(()).unwrap();
                    wait_to_resume.recv_timeout(timeout).unwrap();
                }
                Ok(data)
            },
            move |key, token, page, picker, data| {
                entered_render.send(key.ds_path.clone()).unwrap();
                render_chart_request(key, token, page, picker, data)
            },
        );
        let key = chart_key();
        let queue =
            |state: &mut crate::ui::state::ChartPreviwState, key: ChartPreviewKey, length| {
                let token = state.begin_loading(key.clone());
                let request = ChartPreviewLoadRequest {
                    token,
                    key,
                    source: ChartPreviewSource::Precomputed {
                        data_preview: DatasetPlotingData {
                            data: (0..length).map(|i| (i as f64, i as f64 + 1.0)).collect(),
                            length,
                            min: 1.0,
                            max: length as f64,
                        },
                    },
                    page_state: PageState {
                        idx: 0,
                        paged: PageType::Unpaged,
                        page_count: 0,
                    },
                    picker: Picker::halfblocks(),
                };
                assert!(state
                    .tx_load_chartpreview
                    .send(ChartPreviewWork::Load(request))
                    .is_ok());
            };
        queue(&mut state, key.clone(), 2);
        wait_for_read.recv_timeout(timeout).unwrap();
        queue(
            &mut state,
            ChartPreviewKey {
                ds_path: "live".to_string(),
                ..key
            },
            3,
        );
        resume_read.send(()).unwrap();

        assert_eq!(rendered.recv_timeout(timeout).unwrap(), "live");
        assert!(matches!(
            events.recv_timeout(timeout).unwrap(),
            AppEvent::PreviewChartLoad(_, ChartPreviewLoadedResult::Success { data_preview, .. })
                if data_preview.length == 3
        ));
        state.drain_loads();
        assert!(rendered.try_recv().is_err());
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn chart_preview_cached_bitmap_encodes_at_requested_size_without_read_or_raster() {
        let (tx_events, events) = channel();
        let mut state = renderer_state().chart_preview_state;
        state.tx_load_chartpreview = spawn_chart_preview_worker(
            tx_events,
            |_| panic!("cache hit must skip reading"),
            |_, _, _, _, _| panic!("cache hit must skip rasterization"),
        );
        let key = chart_key();
        let picker = Picker::halfblocks();
        let font_size = picker.font_size();
        let width = usize::from(key.width) * usize::from(font_size.width);
        let height = usize::from(key.height) * usize::from(font_size.height);
        let image = ClipboardImageData {
            width,
            height,
            bytes: [12, 34, 56, 255].repeat(width * height),
        };
        let token = state.begin_loading(key.clone());
        assert!(state
            .tx_load_chartpreview
            .send(ChartPreviewWork::Load(ChartPreviewLoadRequest {
                token,
                key: key.clone(),
                source: ChartPreviewSource::Cached {
                    clipboard_image: image.clone(),
                    data_bounds: PreviewChartViewport {
                        x_min: 0.0,
                        x_max: 1.0,
                        y_min: 0.0,
                        y_max: 1.0,
                    },
                    data_preview: DatasetPlotingData {
                        data: vec![(0.0, 1.0)],
                        length: 1,
                        min: 1.0,
                        max: 1.0,
                    },
                },
                page_state: PageState {
                    idx: 0,
                    paged: PageType::Unpaged,
                    page_count: 0
                },
                picker,
            }))
            .is_ok());

        let AppEvent::PreviewChartLoad(
            token,
            ChartPreviewLoadedResult::Success {
                protocol,
                clipboard_image,
                ..
            },
        ) = events.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected a tokenized cache-hit result");
        };
        assert_eq!(state.finish_loading(&token), Some(key.clone()));
        assert_eq!(clipboard_image, image);
        assert!(protocol
            .needs_resize(
                &Resize::Scale(Some(FilterType::Triangle)),
                Size::new(key.width, key.height)
            )
            .is_none());
    }
}
