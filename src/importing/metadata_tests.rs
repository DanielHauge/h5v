use hdf5_metno::{types::VarLenUnicode, Dataset, File, Group};
use parquet::file::metadata::KeyValue;
use tempfile::tempdir;

use crate::h5f::{
    read_string_dataset_preview, DatasetHandle, Node, ReadOpenMode, RequestedOpenMode, H5F,
};

use super::{
    readers::read_parquet_file, resolve_cli_inputs_with_cache_root,
    tests::write_test_parquet_with_metadata, IMPORT_SCHEMA_ATTR, IMPORT_SCHEMA_VERSION,
    METADATA_ENCODING_ATTR, METADATA_VALUE_PRESENT_ATTR, ORIGINAL_NAME_ATTR,
    ORIGINAL_NAME_ENCODING_ATTR,
};

fn text_attribute(dataset: &Dataset, name: &str) -> String {
    dataset
        .attr(name)
        .expect("attribute")
        .read_scalar::<VarLenUnicode>()
        .expect("scalar Unicode attribute")
        .to_string()
}

fn metadata_datasets(group: &Group) -> Vec<Dataset> {
    let mut datasets = group.datasets().expect("metadata datasets");
    for child in group.groups().expect("metadata groups") {
        datasets.extend(metadata_datasets(&child));
    }
    datasets
}

#[test]
fn parquet_metadata_documents_are_verbatim_scalar_text_with_preview_hints() {
    let _guard = crate::test_support::hdf5_test_guard();
    let temp = tempdir().expect("tempdir");
    let source = temp.path().join("documents.parquet");
    let documents = [
        (
            "config.toml",
            "  # retained comment\n[run]\nlabel = 'Δ'\n\n",
            Some("toml"),
        ),
        (
            "pandas",
            "{\"columns\": [], \"index_columns\": []}\n",
            Some("json"),
        ),
        (
            "ARROW:schema",
            "opaque, not valid base64 or IPC\n",
            Some("arrow-schema"),
        ),
        ("custom.json", " {\"unchanged\":true} \n", Some("json")),
        ("unknown", "unrecognized content\n", None),
        ("nested/pandas", "not the exact pandas key", None),
        ("nested/ARROW:schema", "not the exact Arrow key", None),
    ];
    let entries = documents
        .iter()
        .map(|(key, value, _)| KeyValue::new((*key).to_string(), Some((*value).to_string())))
        .collect::<Vec<_>>();
    write_test_parquet_with_metadata(&source, entries.clone());
    assert_eq!(
        read_parquet_file(&source).expect("read metadata").metadata,
        entries
    );

    let resolved = resolve_cli_inputs_with_cache_root(
        &[source.to_string_lossy().into_owned()],
        Some(temp.path()),
    )
    .expect("import");
    {
        let imported = File::open(&resolved[0].hdf5_path).expect("open import");
        let metadata = imported.group("metadata").expect("metadata group");
        assert!(imported.link_exists("columns/id"));
        assert_eq!(metadata_datasets(&metadata).len(), documents.len());
        for (key, original, highlight) in documents {
            let dataset = metadata.dataset(key).expect("document");
            assert!(dataset.is_scalar(), "{key} must be scalar");
            assert_eq!(
                dataset
                    .read_scalar::<VarLenUnicode>()
                    .expect("text")
                    .to_string(),
                original
            );
            assert_eq!(text_attribute(&dataset, ORIGINAL_NAME_ATTR), key);
            assert_eq!(
                dataset
                    .attr(METADATA_VALUE_PRESENT_ATTR)
                    .expect("presence")
                    .read_scalar::<u8>()
                    .expect("presence value"),
                1
            );
            if let Some(highlight) = highlight {
                assert_eq!(text_attribute(&dataset, "HIGHLIGHT"), highlight);
            } else {
                assert!(!dataset
                    .attr_names()
                    .expect("attribute names")
                    .iter()
                    .any(|name| name == "HIGHLIGHT"));
            }
        }
    }

    let viewer = H5F::open(
        resolved[0].hdf5_path.clone(),
        false,
        RequestedOpenMode::Read(ReadOpenMode::Standard),
    )
    .expect("open imported artifact in viewer");
    for (key, original, highlight) in documents {
        let mut node = viewer.root.clone();
        for component in std::iter::once("metadata").chain(key.split('/')) {
            let child = {
                let mut parent = node.borrow_mut();
                parent.ensure_expanded().expect("enumerate viewer tree");
                parent
                    .children
                    .iter()
                    .find(|child| child.borrow().name() == component)
                    .cloned()
                    .expect("metadata path component in viewer tree")
            };
            node = child;
        }
        let mut node = node.borrow_mut();
        let meta = node.ensure_dataset_meta().expect("viewer metadata").clone();
        assert_eq!(meta.hl.as_deref(), highlight, "viewer hint for {key}");
        let Node::Dataset(DatasetHandle::Loaded(dataset), _) = &node.node else {
            panic!("expected loaded metadata dataset for {key}");
        };
        assert!(dataset.is_scalar(), "viewer physical scalar for {key}");
        let preview = read_string_dataset_preview(dataset, &meta.encoding, 0, 1)
            .expect("scalar document preview");
        assert_eq!(preview, original, "verbatim viewer text for {key}");
        if highlight == Some("toml") {
            assert!(crate::ui::std_comp_render::highlighted_lines(&preview, "toml").is_some());
        }
    }
}

#[test]
fn parquet_metadata_distinguishes_missing_empty_and_lossless_nul_values_and_keys() {
    let _guard = crate::test_support::hdf5_test_guard();
    let temp = tempdir().expect("tempdir");
    let source = temp.path().join("values.parquet");
    let nul_value = "before\0after Δ\n";
    let nul_key = "nul\0key";
    let entries = vec![
        KeyValue::new("missing".to_string(), None::<String>),
        KeyValue::new("empty".to_string(), Some(String::new())),
        KeyValue::new("bytes".to_string(), Some(nul_value.to_string())),
        KeyValue::new(
            nul_key.to_string(),
            Some("original key retained".to_string()),
        ),
        KeyValue::new("pandas".to_string(), Some(nul_value.to_string())),
    ];
    write_test_parquet_with_metadata(&source, entries.clone());
    assert_eq!(
        read_parquet_file(&source).expect("read metadata").metadata,
        entries
    );

    let resolved = resolve_cli_inputs_with_cache_root(
        &[source.to_string_lossy().into_owned()],
        Some(temp.path()),
    )
    .expect("import");
    let imported = File::open(&resolved[0].hdf5_path).expect("open import");
    let metadata = imported.group("metadata").expect("metadata group");
    assert_eq!(metadata_datasets(&metadata).len(), entries.len());
    for (name, present) in [("missing", 0), ("empty", 1)] {
        let dataset = metadata.dataset(name).expect("empty scalar");
        assert!(dataset.shape().is_empty());
        assert_eq!(
            dataset
                .read_scalar::<VarLenUnicode>()
                .expect("text")
                .to_string(),
            ""
        );
        assert_eq!(
            dataset
                .attr(METADATA_VALUE_PRESENT_ATTR)
                .expect("presence")
                .read_scalar::<u8>()
                .expect("presence value"),
            present
        );
    }
    for key in ["bytes", "pandas"] {
        let bytes = metadata.dataset(key).expect("byte dataset");
        assert_eq!(bytes.shape(), vec![nul_value.len()]);
        assert_eq!(
            bytes.read_1d::<u8>().expect("bytes").to_vec(),
            nul_value.as_bytes()
        );
        assert_eq!(
            text_attribute(&bytes, METADATA_ENCODING_ATTR),
            "utf-8-bytes"
        );
        assert_eq!(text_attribute(&bytes, ORIGINAL_NAME_ATTR), key);
        assert!(!bytes
            .attr_names()
            .expect("attributes")
            .iter()
            .any(|name| name == "HIGHLIGHT"));
    }
    let nul_name = metadata.dataset("nul%00key").expect("escaped NUL key");
    assert_eq!(
        nul_name
            .attr(ORIGINAL_NAME_ATTR)
            .expect("original key bytes")
            .read_1d::<u8>()
            .expect("read key bytes")
            .to_vec(),
        nul_key.as_bytes()
    );
    assert_eq!(
        text_attribute(&nul_name, ORIGINAL_NAME_ENCODING_ATTR),
        "utf-8-bytes"
    );
    assert_eq!(
        nul_name
            .read_scalar::<VarLenUnicode>()
            .expect("value")
            .to_string(),
        "original key retained"
    );
}

#[test]
fn parquet_metadata_paths_escape_unsafe_keys_and_disambiguate_all_collisions() {
    let _guard = crate::test_support::hdf5_test_guard();
    let temp = tempdir().expect("tempdir");
    let source = temp.path().join("keys.parquet");
    let keys = [
        "",
        ".",
        "..",
        "/absolute.toml",
        "a//b.toml",
        "../escape",
        "日本語/文書.toml",
        "%",
        "%2E",
        "%EMPTY",
        "config.toml",
        "config.toml",
        "config_2.toml",
        "run",
        "run/config.toml",
        "run/next.json",
        "run_2/other.toml",
        "nested/config.toml",
        "nested",
        "nested/next.toml",
        ".toml",
        ".toml",
        "trailing/",
        "a/./b",
        "a/../b",
        "a/\0/b",
        "nul%00key",
        "nul\0key",
    ];
    let entries = keys
        .iter()
        .enumerate()
        .map(|(index, key)| KeyValue::new((*key).to_string(), Some(format!("entry {index}"))))
        .collect::<Vec<_>>();
    write_test_parquet_with_metadata(&source, entries.clone());
    assert_eq!(
        read_parquet_file(&source).expect("read metadata").metadata,
        entries
    );

    let resolved = resolve_cli_inputs_with_cache_root(
        &[source.to_string_lossy().into_owned()],
        Some(temp.path()),
    )
    .expect("import");
    let imported = File::open(&resolved[0].hdf5_path).expect("open import");
    let mut root_names = imported.member_names().expect("root names");
    root_names.sort();
    assert_eq!(root_names, vec!["columns", "metadata"]);
    let metadata = imported.group("metadata").expect("metadata group");
    let datasets = metadata_datasets(&metadata);
    assert_eq!(datasets.len(), entries.len());
    let mut actual = datasets
        .iter()
        .map(|dataset| {
            assert!(dataset.name().starts_with("/metadata/"));
            let key = if dataset
                .attr_names()
                .expect("attributes")
                .iter()
                .any(|name| name == ORIGINAL_NAME_ENCODING_ATTR)
            {
                String::from_utf8(
                    dataset
                        .attr(ORIGINAL_NAME_ATTR)
                        .expect("key bytes")
                        .read_1d::<u8>()
                        .expect("key bytes")
                        .to_vec(),
                )
                .expect("UTF-8 key")
            } else {
                text_attribute(dataset, ORIGINAL_NAME_ATTR)
            };
            (
                key,
                dataset
                    .read_scalar::<VarLenUnicode>()
                    .expect("value")
                    .to_string(),
            )
        })
        .collect::<Vec<_>>();
    let mut expected = entries
        .iter()
        .map(|entry| (entry.key.clone(), entry.value.clone().expect("value")))
        .collect::<Vec<_>>();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    for path in [
        "%EMPTY",
        "%2E",
        "%2E%2E",
        "%EMPTY_2/absolute.toml",
        "%2E%2E_2/escape",
        "a/%EMPTY/b.toml",
        "日本語/文書.toml",
        "%25",
        "%252E",
        "%25EMPTY",
        "config.toml",
        "config_2.toml",
        "config_2_2.toml",
        "run",
        "run_2/config.toml",
        "run_2/next.json",
        "run_2_2/other.toml",
        "nested/config.toml",
        "nested_2",
        "nested/next.toml",
        ".toml",
        "_2.toml",
        "trailing/%EMPTY",
        "a/%2E/b",
        "a/%2E%2E/b",
        "a/%00/b",
        "nul%2500key",
        "nul%00key",
    ] {
        assert!(
            metadata.dataset(path).is_ok(),
            "missing safely mapped dataset {path}"
        );
    }
    assert_eq!(
        text_attribute(
            &metadata.dataset("config_2.toml").expect("duplicate TOML"),
            "HIGHLIGHT"
        ),
        "toml"
    );
}

#[test]
fn linked_parquet_sources_keep_metadata_inside_each_source_group() {
    let _guard = crate::test_support::hdf5_test_guard();
    let temp = tempdir().expect("tempdir");
    let mut inputs = Vec::new();
    for name in ["first", "second"] {
        let source = temp.path().join(format!("{name}.parquet"));
        write_test_parquet_with_metadata(
            &source,
            vec![KeyValue::new(
                "config.toml".to_string(),
                Some(format!("source = '{name}'\n")),
            )],
        );
        inputs.push(source.to_string_lossy().into_owned());
    }
    let resolved =
        resolve_cli_inputs_with_cache_root(&inputs, Some(temp.path())).expect("resolve sources");
    let linked_path = crate::linking::link_resolved_with_tmp_dir(&resolved, Some(temp.path()))
        .expect("link sources");
    assert!(std::path::Path::new(&linked_path).starts_with(temp.path()));
    let linked = File::open(&linked_path).expect("linked file");
    assert!(!linked.link_exists("metadata"));
    for name in ["first", "second"] {
        let source = linked
            .group(&format!("{name}.parquet"))
            .expect("source group");
        assert!(source.link_exists("columns/id"));
        assert_eq!(
            source
                .dataset("metadata/config.toml")
                .expect("source metadata")
                .read_scalar::<VarLenUnicode>()
                .expect("text")
                .to_string(),
            format!("source = '{name}'\n")
        );
        assert_eq!(
            source
                .attr(IMPORT_SCHEMA_ATTR)
                .expect("schema attr")
                .read_scalar::<VarLenUnicode>()
                .expect("schema value")
                .to_string(),
            IMPORT_SCHEMA_VERSION
        );
    }
}
