# Parquet import

h5v imports Parquet values into cached HDF5 snapshots under `/columns` and preserves file-level key/value metadata beside them. Existing column paths, value-column transformations, and `H5V_*` provenance attributes remain in place.

## Layout and scope

When a Parquet file has file-level `KeyValue` entries, its imported snapshot includes a sibling `/metadata` group. For example:

```text
/
├── columns/
│   ├── time
│   └── value
└── metadata/
    ├── config.toml    # original TOML document
    ├── pandas         # original pandas JSON
    └── ARROW:schema   # original encoded Arrow schema
```

Every entry exposed by the Rust Parquet reader is retained, including custom documents, `pandas`, `ARROW:schema`, and duplicate keys. A file without entries does not gain an empty `/metadata` group. Duplicate entries are preserved, but the original metadata vector order is not encoded as a round-trip guarantee. The reader exposes UTF-8 strings; this path does not guarantee import of invalid-UTF-8 Parquet metadata.

This is not an export of Parquet's structural schema, statistics, or row groups. The only schema-specific preview is a readable interpretation of the embedded `ARROW:schema` value.

For multiple input files, metadata stays inside each linked source group, beside that source's `columns` group; entries from different sources are not merged. The current import schema is `tabular-v2`, so older tabular cached snapshots are regenerated. CSV, TSV, and XLSX data layouts are unchanged, as is native HDF5 data.

## Stored values and keys

- Normal values are scalar Unicode text datasets (`TEXT`), preserved verbatim, including whitespace, comments, and newlines. TOML is not parsed and reserialized for storage.
- An omitted value and an empty string remain distinct. `H5V_METADATA_VALUE_PRESENT` is a scalar `u8` attribute: `0` for an omitted value, stored as an empty text scalar, and `1` for a present value, including an empty string.
- Values containing embedded NUL characters are stored losslessly as one-dimensional `u8` datasets of UTF-8 bytes, marked with `H5V_METADATA_ENCODING="utf-8-bytes"`, rather than truncated or rejected as HDF5 strings.
- Each entry's `H5V_ORIGINAL_NAME` attribute preserves the original key, even when the HDF5 path differs. Normally this is a Unicode text scalar; NUL-containing keys use a one-dimensional `u8` attribute with `H5V_ORIGINAL_NAME_ENCODING="utf-8-bytes"`.

Scalar Unicode `HIGHLIGHT` attributes select preview formats: `json` for the exact original key `pandas`, `arrow-schema` for the exact original key `ARROW:schema`, and `toml` or `json` for keys ending in `.toml` or `.json`. Nested keys such as `nested/pandas` and `nested/ARROW:schema` do not receive the reserved-key hints. Byte datasets do not receive text-highlighting hints.

Slash-separated keys can form nested groups below `/metadata`: for example, `run/config.toml` can appear under `metadata/run/config.toml`. Empty components, `.`, `..`, NUL, and the escape marker are escaped so absolute-looking names and special components stay below `/metadata`.

Duplicate names and collisions are disambiguated, including a dataset key `run` colliding with a group needed for `run/config.toml`. Suffixes preserve filename extensions, as in `config_2.toml`. Entries are not silently overwritten or dropped because their keys need escaping or disambiguation.

## Previews

Previews are derived views, not replacements for stored values. Terminal and directional control characters are made inert on screen without changing storage.

| Entry | Preview |
| --- | --- |
| `.toml` document | Syntax highlighting using an actual TOML grammar in the existing Syntect pipeline; original formatting and comments retained |
| JSON-hinted document, including the exact key `pandas` | Pretty-printed JSON; invalid JSON falls back to the raw value |
| Exact key `ARROW:schema` | Best-effort Arrow IPC schema summary showing field names, types, nullability, and nesting |
| Other entries | Raw values or existing extension-based highlighting |

The Arrow preview uses bounded base64 decoding, checked IPC framing, FlatBuffers structural verification, and a fallible direct formatter. It is a best-effort summary, not full Arrow schema validation, native Arrow reconstruction, or data loading. Native-schema converters are not called. Union and run-end-encoded variants deliberately retain the raw view, as do other unsupported, malformed, or over-limit values. No helper process or new CLI options are required, and there is no generic content sniffing or recursive decoding of arbitrary entries.

### Arrow preview limits

These limits apply to interpreting one `ARROW:schema` value, not to preserving the file's top-level key/value entries:

| Resource | Limit |
| --- | --- |
| Base64-encoded input | 4 MiB |
| Decoded IPC bytes | 3 MiB |
| Field nesting | 64 levels |
| Fields | 10,000 |
| Summary output | 1 MiB |
| Cumulative string bytes, counting repeated occurrences | 1 MiB |
| Embedded IPC metadata entries across message, schema, and fields | 10,000 |

Additional structural caps cover verification depth (68), tables (60,000), apparent size (16 MiB), and schema feature entries (32). These can also force raw fallback. Preview limits do not prevent storage of the original value; they are not a sandbox or a hard limit on overall process memory.

## Design rationale

Storage and preview are separate: the snapshot keeps the producer's original document, while the preview can make known formats easier to read. This preserves TOML comments and formatting, pandas metadata, and the original encoded Arrow schema even when a preview cannot interpret them.

The metadata path is a browsing convenience, not the authoritative key. Original-key attributes and explicit value-presence markers avoid losing information through HDF5 naming rules or the difference between an absent value and an empty string. Bounded, checked Arrow inspection treats embedded schemas as untrusted input rather than assuming every producer emits valid IPC.

Implementation touchpoints are `src/importing/readers.rs`, `src/importing/writer.rs`, `src/h5f/tree.rs`, `src/metadata_preview.rs`, and `src/ui/std_comp_render.rs`.

## Automated coverage

- [x] Real Parquet import through H5F tree hints and exact scalar text reads, including TOML comments, whitespace, and newlines.
- [x] TOML grammar, styling, and multiline display without reserialization.
- [x] JSON formatting for the exact `pandas` key and raw fallback for invalid JSON.
- [x] Nested Arrow schema summaries, malformed base64 and IPC, unsupported variants, and preview budget boundaries.
- [x] Missing versus empty values, embedded-NUL values, and NUL-containing keys.
- [x] Unsafe, slash-separated, duplicate, and colliding keys, including dataset-versus-group conflicts and extension preservation.
- [x] Metadata-free Parquet and existing CSV, XLSX, and native HDF5 behavior.
- [x] Metadata retained inside each source group when linking multiple inputs.
- [x] Cache-key invalidation from the import schema version change.

To reproduce the automated checks from the repository root:

```bash
cargo fmt --all -- --check
cargo check --workspace --locked --offline
cargo test --workspace --locked --offline -- --test-threads=1
```

## References

- [Parquet file-level key/value metadata](https://docs.rs/parquet/58.3.0/parquet/file/metadata/struct.FileMetaData.html#method.key_value_metadata) and the [`KeyValue` representation](https://docs.rs/parquet/58.3.0/parquet/file/metadata/struct.KeyValue.html), including its optional value.
- [Arrow schema serialization in Parquet](https://arrow.apache.org/docs/cpp/parquet.html#serialization-details).
- [pandas metadata on an Arrow schema](https://arrow.apache.org/docs/python/generated/pyarrow.Schema.html#pyarrow.Schema.pandas_metadata).
- [Arrow IPC security considerations](https://arrow.apache.org/docs/format/Security.html#ipc-format).
- [HDF5 group and object names](https://support.hdfgroup.org/documentation/hdf5/latest/_l_b_grp_create_names.html).
