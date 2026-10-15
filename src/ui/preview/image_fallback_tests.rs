use std::{
    io::Cursor,
    sync::mpsc::{channel, Receiver},
    time::Duration,
};

use hdf5_metno::types::VarLenArray;
use ratatui::{backend::TestBackend, Terminal};

use super::{
    image::{
        apply_image_load_result, handle_image_load, handle_imagefs_load, handle_imagefsvlen_load,
    },
    render_preview,
};
use crate::{
    h5f::H5FNode,
    ui::{
        app::{AppEvent, ImageLoadedResult},
        state::{AppState, ClipboardImageData, ImageLoadKey, PageType},
        test_support::{dataset_node, renderer_state},
    },
};

fn draw(node: &mut H5FNode, state: &mut AppState<'_>) -> String {
    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal
        .draw(|frame| render_preview(frame, &frame.area(), node, state))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn result(events: &Receiver<AppEvent>) -> ImageLoadedResult {
    match events
        .recv_timeout(Duration::from_secs(3))
        .expect("image worker completion")
    {
        AppEvent::ImageLoad(result) => result,
        _ => panic!("unexpected worker event"),
    }
}

fn png() -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn corrupt_inferred_bytes_show_warning_and_normal_chart_without_retries() {
    let temp = tempfile::NamedTempFile::new().unwrap();
    let file = hdf5_metno::File::create(temp.path()).unwrap();
    let dataset = file
        .new_dataset_builder()
        .with_data(&[1_u8, 2, 3, 4])
        .create("corrupt.png")
        .unwrap();
    let mut node = dataset_node(&dataset);
    let mut state = renderer_state();
    let (request_tx, requests) = channel();
    state.img_state.tx_load_imgfs = request_tx;
    let (events_tx, events) = channel();
    let worker = handle_imagefs_load(events_tx, channel().0, state.multi_chart.picker.clone());

    draw(&mut node, &mut state);
    worker.send(requests.try_recv().unwrap()).unwrap();
    assert!(apply_image_load_result(
        &mut state.img_state,
        result(&events)
    ));
    let text = draw(&mut node, &mut state);
    assert!(text.contains("Image preview unavailable. Showing data instead."));
    let reason = state.img_state.error.as_deref().unwrap();
    assert!(reason.contains("decode"));
    assert!(
        text.contains(reason),
        "decode reason should be visible: {text}"
    );
    assert!(text.contains("X axis"), "normal numeric preview: {text}");
    assert!(state.img_state.clipboard_image.is_none());
    assert!(state.img_state.protocol.is_none());
    for _ in 0..3 {
        draw(&mut node, &mut state);
    }
    assert!(requests.try_recv().is_err());
    state.img_state.current_key = None; // Revisit the same selection.
    draw(&mut node, &mut state);
    assert!(requests.try_recv().is_err());

    state.invalidate_selected_navigation_data();
    draw(&mut node, &mut state);
    assert_eq!(requests.try_recv().unwrap().key.generation, 1);
}

#[test]
fn valid_corrupt_valid_vlen_frames_preserve_navigation_and_failed_prefetch() {
    let temp = tempfile::NamedTempFile::new().unwrap();
    let file = hdf5_metno::File::create(temp.path()).unwrap();
    let encoded = png();
    let frames = [
        VarLenArray::from_slice(&encoded),
        VarLenArray::from_slice(&[9_u8, 8, 7]),
        VarLenArray::from_slice(&encoded),
    ];
    let dataset = file
        .new_dataset_builder()
        .with_data(&frames)
        .create("frames.PNG")
        .unwrap();
    let mut node = dataset_node(&dataset);
    let mut state = renderer_state();
    let (request_tx, requests) = channel();
    state.img_state.tx_load_imgfsvlen = request_tx;
    let (events_tx, events) = channel();
    let worker = handle_imagefsvlen_load(events_tx, channel().0, state.multi_chart.picker.clone());

    draw(&mut node, &mut state);
    worker.send(requests.try_recv().unwrap()).unwrap();
    apply_image_load_result(&mut state.img_state, result(&events));
    assert!(state.img_state.clipboard_image.is_some());
    draw(&mut node, &mut state);
    let prefetch = requests.try_recv().unwrap();
    assert_eq!(prefetch.key.idx, 1);
    worker.send(prefetch).unwrap();
    assert!(!apply_image_load_result(
        &mut state.img_state,
        result(&events)
    ));
    draw(&mut node, &mut state);
    assert!(
        requests.try_recv().is_err(),
        "failed prefetch must not be retried"
    );

    state.img_state.idx_to_load = 1;
    let text = draw(&mut node, &mut state);
    assert!(text.contains("Image 2/3"));
    assert!(text.contains("Image preview unavailable"));
    let reason = state.img_state.error.as_deref().unwrap();
    assert!(reason.contains("decode"));
    assert!(text.contains("Failed to decode varlen image"));
    assert!(
        text.contains("Unsupported encoded image format"),
        "frame decode reason should be visible: {text}"
    );
    assert!(text.contains("Use Matrix mode"));
    assert!(matches!(state.page_state.paged, PageType::Image));
    assert_eq!(state.page_state.idx, 1);
    assert_eq!(state.page_state.page_count, 3);
    assert!(state.img_state.clipboard_image.is_none());
    assert!(state.img_state.protocol.is_none());
    assert!(requests.try_recv().is_err());

    state.img_state.idx_to_load = 2;
    draw(&mut node, &mut state);
    assert!(state.img_state.clipboard_image.is_none());
    worker.send(requests.try_recv().unwrap()).unwrap();
    apply_image_load_result(&mut state.img_state, result(&events));
    let text = draw(&mut node, &mut state);
    assert!(text.contains("Image 3/3"));
    assert!(!text.contains("unavailable"));
    assert!(state.img_state.clipboard_image.is_some());
    assert!(requests.try_recv().is_err());
    state.img_state.idx_to_load = 1;
    draw(&mut node, &mut state);
    assert!(requests.try_recv().is_err());
    assert!(state.img_state.clipboard_image.is_none());
}

#[test]
fn invalidation_rejects_old_success_and_failure_and_allows_retry() {
    let temp = tempfile::NamedTempFile::new().unwrap();
    let file = hdf5_metno::File::create(temp.path()).unwrap();
    let dataset = file
        .new_dataset_builder()
        .with_data(&png())
        .create("valid.png")
        .unwrap();
    let mut node = dataset_node(&dataset);
    let mut state = renderer_state();
    let (request_tx, requests) = channel();
    state.img_state.tx_load_imgfs = request_tx;
    let (events_tx, events) = channel();
    let worker = handle_imagefs_load(events_tx, channel().0, state.multi_chart.picker.clone());
    draw(&mut node, &mut state);
    let request = requests.try_recv().unwrap();
    let old_key = request.key.clone();
    worker.send(request).unwrap();
    let old_success = result(&events);
    state
        .img_state
        .cache_failure(old_key.clone(), "old failure".into());
    state.img_state.invalidate();
    draw(&mut node, &mut state);
    let retry = requests.try_recv().unwrap();
    assert_ne!(retry.key.generation, old_key.generation);
    assert!(!apply_image_load_result(&mut state.img_state, old_success));
    assert!(!apply_image_load_result(
        &mut state.img_state,
        ImageLoadedResult::Failure {
            key: old_key,
            message: "late failure".into()
        }
    ));
    assert!(state.img_state.failed_images.is_empty());
    assert!(state.img_state.cached_images.is_empty());
    assert!(state.img_state.error.is_none());
    assert!(state.img_state.clipboard_image.is_none());
    worker.send(retry).unwrap();
    assert!(apply_image_load_result(
        &mut state.img_state,
        result(&events)
    ));
    assert!(state.img_state.clipboard_image.is_some());
}

#[test]
fn failures_are_bounded_and_success_clears_a_failure() {
    let mut state = renderer_state();
    let key = ImageLoadKey {
        generation: 0,
        ds_path: "/frames.png".into(),
        idx: 0,
        window_axis: None,
        window_start: 0,
        window_len: 0,
    };
    for idx in 0..30 {
        state
            .img_state
            .cache_failure(ImageLoadKey { idx, ..key.clone() }, "bad frame".into());
    }
    assert!(state.img_state.failed_images.len() <= 12);
    let last = ImageLoadKey { idx: 29, ..key };
    assert!(state.img_state.cached_failure(&last).is_some());
    state.img_state.cache_image(
        last.clone(),
        ClipboardImageData {
            width: 1,
            height: 1,
            bytes: vec![0, 0, 0, 255],
        },
        6,
    );
    assert!(state.img_state.cached_failure(&last).is_none());
}

#[test]
fn explicit_dataset_images_keep_window_and_stack_navigation_on_failure() {
    use crate::h5f::{DatasetMetaState, ImageType, Node};
    let temp = tempfile::NamedTempFile::new().unwrap();
    let file = hdf5_metno::File::create(temp.path()).unwrap();
    let values = ndarray::Array3::<u8>::zeros((3, 4, 400));
    let dataset = file
        .new_dataset_builder()
        .with_data(values.view())
        .create("image")
        .unwrap();
    let mut node = dataset_node(&dataset);
    if let Node::Dataset(_, DatasetMetaState::Loaded(meta)) = &mut node.node {
        meta.image = Some(ImageType::Grayscale);
    }
    let mut state = renderer_state();
    let (request_tx, requests) = channel();
    state.img_state.tx_load_img = request_tx;
    draw(&mut node, &mut state);
    let first = requests.try_recv().unwrap();
    let window = first.window.clone().expect("wide image uses a viewport");
    assert!(window.len < 400);
    assert_eq!(first.key.idx, 0);
    let (events_tx, events) = channel();
    let worker = handle_image_load(events_tx, channel().0, state.multi_chart.picker.clone());
    worker.send(first).unwrap();
    assert!(apply_image_load_result(
        &mut state.img_state,
        result(&events)
    ));
    assert!(state.img_state.clipboard_image.is_some());
    draw(&mut node, &mut state);
    let prefetch = requests.try_recv().unwrap();
    assert_eq!(prefetch.key.idx, 1);
    let failure = "Image exceeds the 256 MiB native/RGBA8 output limit".to_string();
    apply_image_load_result(
        &mut state.img_state,
        ImageLoadedResult::Failure {
            key: prefetch.key,
            message: failure,
        },
    );
    state.img_state.idx_to_load = 1;
    let text = draw(&mut node, &mut state);
    assert!(text.contains("image 2/3"));
    assert!(text.contains("Image preview unavailable"));
    assert!(text.contains("256 MiB native/RGBA8 output limit"));
    assert_eq!(state.img_state.window.as_ref(), Some(&window));
    assert!(matches!(state.page_state.paged, PageType::Image));
    assert_eq!(state.page_state.page_count, 3);
    assert!(requests.try_recv().is_err());
    state.img_state.idx_to_load = 2;
    draw(&mut node, &mut state);
    let next = requests.try_recv().unwrap();
    assert_eq!(next.key.idx, 2);
    assert_eq!(next.window.as_ref(), Some(&window));
}
