use std::{
    sync::mpsc::{channel, Sender},
    thread,
};

use crate::{
    h5f::{read_opaque_dataset_preview, read_string_dataset_preview},
    ui::{
        app::{AppEvent, ContentPreviewLoadedResult},
        state::{ContentPreviewKey, ContentPreviewRequest, ContentPreviewWork},
    },
};

fn should_preview_arrow_schema(request: &ContentPreviewRequest) -> bool {
    !request.key.opaque
        && request.key.value_start == 0
        && request.key.value_count == 0
        // DatasetMeta normalizes scalar shapes to [1, 1] for the matrix view.
        && request.dataset.is_scalar()
        && request.meta.hl.as_deref() == Some("arrow-schema")
        && matches!(
            request.meta.encoding,
            crate::h5f::Encoding::Ascii
                | crate::h5f::Encoding::UTF8
                | crate::h5f::Encoding::AsciiFixed
                | crate::h5f::Encoding::UTF8Fixed
        )
}

/// One bounded latest-request worker for text-only direct dataset content.
pub(crate) fn handle_content_preview_load(
    tx_events: Sender<AppEvent>,
) -> Sender<ContentPreviewWork> {
    let (tx_worker, rx_worker) = channel::<ContentPreviewWork>();
    thread::spawn(move || {
        while let Ok(work) = rx_worker.recv() {
            let ContentPreviewWork::Load(mut request) = work else {
                let ContentPreviewWork::Drain(done) = work else {
                    unreachable!()
                };
                let _ = done.send(());
                continue;
            };
            let mut pending_drains = Vec::new();
            while let Ok(queued) = rx_worker.try_recv() {
                match queued {
                    ContentPreviewWork::Load(next) => request = next,
                    // A drain is acknowledged below, after the active read.
                    ContentPreviewWork::Drain(done) => pending_drains.push(done),
                }
            }
            let key = request.key.clone();
            let result = if key.opaque {
                read_opaque_dataset_preview(
                    &request.dataset,
                    &request.meta,
                    key.value_start,
                    key.value_count,
                )
            } else {
                read_string_dataset_preview(
                    &request.dataset,
                    &request.meta.encoding,
                    key.value_start,
                    key.value_count,
                )
            };
            let event = match result {
                Ok(text) => {
                    let text = if should_preview_arrow_schema(&request) {
                        crate::metadata_preview::arrow_schema_preview(&text).unwrap_or(text)
                    } else {
                        text
                    };
                    ContentPreviewLoadedResult::Success { key, text }
                }
                Err(error) => ContentPreviewLoadedResult::Failure {
                    key,
                    message: error.to_string(),
                },
            };
            if tx_events.send(AppEvent::ContentPreview(event)).is_err() {
                return;
            }
            for done in pending_drains {
                let _ = done.send(());
            }
        }
    });
    tx_worker
}

pub(crate) fn content_preview_is_current(
    pending: Option<&ContentPreviewKey>,
    key: &ContentPreviewKey,
) -> bool {
    pending == Some(key)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::{str::FromStr, sync::mpsc::channel, time::Duration};

    use hdf5_metno::{types::VarLenUnicode, File};

    use super::{
        content_preview_is_current, handle_content_preview_load, should_preview_arrow_schema,
    };
    use crate::{
        h5f::Encoding,
        ui::{
            app::{AppEvent, ContentPreviewLoadedResult},
            state::{ContentPreviewKey, ContentPreviewRequest, ContentPreviewWork},
            test_support::dataset_node,
        },
    };

    fn key(n: u64) -> ContentPreviewKey {
        ContentPreviewKey {
            file_generation: n,
            metadata_revision: 1,
            ds_path: "/d".into(),
            opaque: false,
            value_start: 0,
            value_count: 0,
        }
    }
    #[test]
    fn stale_content_result_is_rejected() {
        assert!(!content_preview_is_current(Some(&key(2)), &key(1)));
    }

    fn scalar_request(
        file: &File,
        name: &str,
        value: &str,
        hint: Option<&str>,
    ) -> ContentPreviewRequest {
        let dataset = file
            .new_dataset::<VarLenUnicode>()
            .shape(())
            .create(name)
            .unwrap();
        dataset
            .write_scalar(&VarLenUnicode::from_str(value).unwrap())
            .unwrap();
        if let Some(hint) = hint {
            dataset
                .new_attr::<VarLenUnicode>()
                .create("HIGHLIGHT")
                .unwrap()
                .write_scalar(&VarLenUnicode::from_str(hint).unwrap())
                .unwrap();
        }
        let meta = dataset_node(&dataset)
            .ensure_dataset_meta()
            .unwrap()
            .clone();
        let mut key = key(1);
        key.ds_path = dataset.name();
        ContentPreviewRequest { key, dataset, meta }
    }

    #[test]
    fn arrow_preview_requires_exact_hint_scalar_and_text_request() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = File::create(temp.path()).unwrap();
        let mut request = scalar_request(&file, "schema", "raw", Some("arrow-schema"));
        assert!(should_preview_arrow_schema(&request));

        for hint in [
            None,
            Some("json"),
            Some("ARROW:schema"),
            Some("Arrow-Schema"),
            Some(" arrow-schema "),
        ] {
            request.meta.hl = hint.map(str::to_owned);
            assert!(!should_preview_arrow_schema(&request), "hint {hint:?}");
        }
        request.meta.hl = Some("arrow-schema".into());
        let scalar = request.dataset.clone();
        for (index, shape) in [vec![1], vec![2], vec![1, 1]].into_iter().enumerate() {
            request.dataset = file
                .new_dataset::<VarLenUnicode>()
                .shape(shape.clone())
                .create(format!("array_{index}").as_str())
                .unwrap();
            request.meta.shape = shape;
            assert!(!should_preview_arrow_schema(&request));
        }
        request.dataset = scalar;
        request.meta.shape = vec![1, 1];
        assert!(should_preview_arrow_schema(&request));
        request.key.opaque = true;
        assert!(!should_preview_arrow_schema(&request));
        request.key.opaque = false;
        request.key.value_start = 1;
        assert!(!should_preview_arrow_schema(&request));
        request.key.value_start = 0;
        request.key.value_count = 1;
        assert!(!should_preview_arrow_schema(&request));
        request.key.value_count = 0;
        request.meta.encoding = Encoding::Unknown;
        assert!(!should_preview_arrow_schema(&request));
    }

    #[test]
    fn content_worker_retains_raw_fallback_and_json_toml_values() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = File::create(temp.path()).unwrap();
        let (events_tx, events) = channel();
        let worker = handle_content_preview_load(events_tx);

        for (name, raw, hint, resolved_hint) in [
            (
                "ARROW:schema",
                "  not base64\n",
                Some("arrow-schema"),
                "arrow-schema",
            ),
            (
                "pandas",
                "{\"pandas_version\":\"2.0\"}",
                Some("json"),
                "json",
            ),
            ("invalid-pandas", "  {not json}\n", Some("json"), "json"),
            (
                "config.toml",
                "# keep comment\nname = 'Ada'\n",
                None,
                "toml",
            ),
            ("explicit.toml", "{\"name\":\"Ada\"}", Some("json"), "json"),
        ] {
            let request = scalar_request(&file, name, raw, hint);
            assert_eq!(request.meta.hl.as_deref(), Some(resolved_hint));
            let expected_key = request.key.clone();
            let dataset = request.dataset.clone();
            worker.send(ContentPreviewWork::Load(request)).unwrap();
            let AppEvent::ContentPreview(ContentPreviewLoadedResult::Success { key, text }) =
                events
                    .recv_timeout(Duration::from_secs(3))
                    .expect("content worker completion")
            else {
                panic!("expected successful text preview");
            };
            assert_eq!(key, expected_key);
            assert_eq!(text, raw, "{name} retains its original worker value");
            assert_eq!(
                dataset.read_scalar::<VarLenUnicode>().unwrap().as_str(),
                raw
            );
        }

        let (done_tx, done) = channel();
        worker.send(ContentPreviewWork::Drain(done_tx)).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    #[test]
    fn content_worker_previews_nested_arrow_schema_without_changing_stored_value() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = File::create(temp.path()).unwrap();
        let encoded = crate::metadata_preview::tests::nested_schema_fixture();
        let request = scalar_request(&file, "ARROW:schema", &encoded, Some("arrow-schema"));
        assert_eq!(request.meta.hl.as_deref(), Some("arrow-schema"));
        let expected_key = request.key.clone();
        let dataset = request.dataset.clone();
        let (events_tx, events) = channel();
        let worker = handle_content_preview_load(events_tx);
        worker.send(ContentPreviewWork::Load(request)).unwrap();
        let AppEvent::ContentPreview(ContentPreviewLoadedResult::Success { key, text }) = events
            .recv_timeout(Duration::from_secs(3))
            .expect("nested Arrow schema worker completion")
        else {
            panic!("expected successful Arrow schema preview");
        };
        assert_eq!(key, expected_key);
        assert!(text.starts_with("Arrow schema"));
        assert!(text.contains("  \"nested\": struct (not null)\n    \"value\": int32 (not null)\n"));
        assert_eq!(
            dataset.read_scalar::<VarLenUnicode>().unwrap().as_str(),
            encoded
        );
        let (done_tx, done) = channel();
        worker.send(ContentPreviewWork::Drain(done_tx)).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(worker);
    }

    #[test]
    fn arrow_hint_does_not_decode_string_array() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = File::create(temp.path()).unwrap();
        let dataset = file
            .new_dataset_builder()
            .with_data(&[VarLenUnicode::from_str("raw schema").unwrap()])
            .create("schemas")
            .unwrap();
        dataset
            .new_attr::<VarLenUnicode>()
            .create("HIGHLIGHT")
            .unwrap()
            .write_scalar(&VarLenUnicode::from_str("arrow-schema").unwrap())
            .unwrap();
        let meta = dataset_node(&dataset)
            .ensure_dataset_meta()
            .unwrap()
            .clone();
        let request = ContentPreviewRequest {
            key: key(1),
            dataset,
            meta,
        };
        assert!(!should_preview_arrow_schema(&request));
        let (events_tx, events) = channel();
        let worker = handle_content_preview_load(events_tx);
        worker.send(ContentPreviewWork::Load(request)).unwrap();
        let AppEvent::ContentPreview(ContentPreviewLoadedResult::Success { text, .. }) =
            events.recv_timeout(Duration::from_secs(3)).unwrap()
        else {
            panic!("expected array text preview");
        };
        assert_eq!(text, "shape [1]\n\n[0] raw schema");
    }
}
