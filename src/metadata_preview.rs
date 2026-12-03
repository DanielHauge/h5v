//! Best-effort text only: never reconstruct native Arrow types from untrusted IPC.

use arrow_ipc::{self as ipc, Field, KeyValue};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use flatbuffers::{ForwardsUOffset, Vector};
use std::fmt::{self, Write as _};

const MAX_ENCODED: usize = 4 * 1024 * 1024;
const MAX_DECODED: usize = 3 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_FIELDS: usize = 10_000;
const MAX_OUTPUT: usize = 1024 * 1024;
// Charge every occurrence, not every distinct address: flatbuffers may alias data.
const MAX_STRING_BYTES: usize = 1024 * 1024;
const MAX_METADATA_ENTRIES: usize = 10_000;
const MAX_VERIFIER_TABLES: usize = 60_000;
const MAX_APPARENT_SIZE: usize = 16 * 1024 * 1024;
const MAX_FEATURES: usize = 32;

type Fields<'a> = Vector<'a, ForwardsUOffset<Field<'a>>>;
type Metadata<'a> = Vector<'a, ForwardsUOffset<KeyValue<'a>>>;

/// `None` requests the original raw value, including on unsupported or excessive IPC.
pub(crate) fn arrow_schema_preview(value: &str) -> Option<String> {
    let decoded = decode(value)?;
    schema_summary(framed_metadata(&decoded)?)
}

fn decode(value: &str) -> Option<Vec<u8>> {
    if value.len() > MAX_ENCODED {
        return None;
    }
    // STANDARD's decoded allocation estimate is at most 3/4 of this encoded cap.
    let bytes = STANDARD.decode(value).ok()?;
    (bytes.len() <= MAX_DECODED).then_some(bytes)
}

fn framed_metadata(bytes: &[u8]) -> Option<&[u8]> {
    let first = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let (start, length) = if first == u32::MAX {
        (
            8usize,
            u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?),
        )
    } else {
        (4usize, first)
    };
    let length = usize::try_from(length).ok()?;
    if length == 0 {
        return None;
    }
    let end = start.checked_add(length)?;
    let payload = bytes.get(start..end)?;
    let suffix = bytes.get(end..)?;
    // An exact frame or just its zero padding to the next 8-byte boundary; never
    // accept another message, body bytes, or an arbitrarily long zero suffix.
    let padding = (8 - end % 8) % 8;
    if !suffix.is_empty() && (suffix.len() != padding || suffix.iter().any(|&byte| byte != 0)) {
        return None;
    }
    Some(payload)
}

fn schema_summary(bytes: &[u8]) -> Option<String> {
    let options = flatbuffers::VerifierOptions {
        // The message, schema, type/dictionary and metadata tables add a few
        // levels beyond the field nesting limit enforced separately below.
        max_depth: MAX_DEPTH + 4,
        max_tables: MAX_VERIFIER_TABLES,
        max_apparent_size: MAX_APPARENT_SIZE,
        ignore_missing_null_terminator: false,
    };
    let message = flatbuffers::root_with_opts::<ipc::Message<'_>>(&options, bytes).ok()?;
    if !matches!(
        message.version(),
        ipc::MetadataVersion::V1
            | ipc::MetadataVersion::V2
            | ipc::MetadataVersion::V3
            | ipc::MetadataVersion::V4
            | ipc::MetadataVersion::V5
    ) || message.header_type() != ipc::MessageHeader::Schema
        || message.bodyLength() != 0
    {
        return None;
    }
    let schema = message.header_as_schema()?;
    let endian = match schema.endianness() {
        ipc::Endianness::Little => "little-endian",
        ipc::Endianness::Big => "big-endian",
        _ => return None,
    };
    let mut summary = Summary::default();
    writeln!(summary, "Arrow schema ({endian})").ok()?;
    if let Some(features) = schema.features() {
        if features.len() > MAX_FEATURES {
            return None;
        }
        for feature in features {
            let name = match feature {
                ipc::Feature::UNUSED => "unused",
                ipc::Feature::DICTIONARY_REPLACEMENT => "dictionary-replacement",
                ipc::Feature::COMPRESSED_BODY => "compressed-body",
                _ => return None,
            };
            writeln!(summary, "  feature: {name}").ok()?;
        }
    }
    summary.metadata(message.custom_metadata(), 1, "message metadata")?;
    summary.metadata(schema.custom_metadata(), 1, "metadata")?;
    summary.fields(schema.fields()?, 1)?;
    Some(summary.text)
}

#[derive(Default)]
struct Summary {
    text: String,
    fields: usize,
    string_bytes: usize,
    metadata_entries: usize,
}

impl fmt::Write for Summary {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let length = self.text.len().checked_add(value.len()).ok_or(fmt::Error)?;
        if length > MAX_OUTPUT {
            return Err(fmt::Error);
        }
        if length > self.text.capacity() {
            let capacity = self
                .text
                .capacity()
                .max(256)
                .saturating_mul(2)
                .max(length)
                .min(MAX_OUTPUT);
            self.text
                .try_reserve_exact(capacity - self.text.len())
                .map_err(|_| fmt::Error)?;
        }
        self.text.push_str(value);
        Ok(())
    }
}

impl Summary {
    fn indent(&mut self, depth: usize) -> Option<()> {
        for _ in 0..depth {
            self.write_str("  ").ok()?;
        }
        Some(())
    }

    fn quoted(&mut self, value: &str) -> Option<()> {
        self.string_bytes = self.string_bytes.checked_add(value.len())?;
        if self.string_bytes > MAX_STRING_BYTES {
            return None;
        }
        self.write_char('"').ok()?;
        for ch in value.chars() {
            match ch {
                '"' => self.write_str("\\\"").ok()?,
                '\\' => self.write_str("\\\\").ok()?,
                ch if ch.is_control() => write!(self, "\\u{{{:x}}}", u32::from(ch)).ok()?,
                // Preserve Unicode rather than Debug's ASCII/Unicode escaping.
                ch => self.write_char(ch).ok()?,
            }
        }
        self.write_char('"').ok()?;
        Some(())
    }

    fn metadata(
        &mut self,
        metadata: Option<Metadata<'_>>,
        depth: usize,
        label: &str,
    ) -> Option<()> {
        if let Some(metadata) = metadata {
            self.metadata_entries = self.metadata_entries.checked_add(metadata.len())?;
            if self.metadata_entries > MAX_METADATA_ENTRIES {
                return None;
            }
            for entry in metadata {
                self.indent(depth)?;
                write!(self, "{label} ").ok()?;
                self.quoted(entry.key()?)?;
                self.write_str(" = ").ok()?;
                match entry.value() {
                    Some(value) => self.quoted(value)?,
                    None => self.write_str("<absent>").ok()?,
                }
                self.write_char('\n').ok()?;
            }
        }
        Some(())
    }

    fn fields(&mut self, fields: Fields<'_>, depth: usize) -> Option<()> {
        if !fields.is_empty() && depth > MAX_DEPTH {
            return None;
        }
        if fields.len() > MAX_FIELDS.checked_sub(self.fields)? {
            return None;
        }
        for field in fields {
            self.fields = self.fields.checked_add(1)?;
            if self.fields > MAX_FIELDS {
                return None;
            }
            self.indent(depth)?;
            match field.name() {
                Some(name) => self.quoted(name)?,
                None => self.write_str("<unnamed>").ok()?,
            }
            self.write_str(": ").ok()?;
            let children = field.children();
            self.field_type(field, children.map_or(0, |children| children.len()))?;
            self.write_str(if field.nullable() {
                " (nullable)"
            } else {
                " (not null)"
            })
            .ok()?;
            if let Some(dictionary) = field.dictionary() {
                if dictionary.dictionaryKind() != ipc::DictionaryKind::DenseArray {
                    return None;
                }
                write!(self, " [dictionary id={}, index=", dictionary.id()).ok()?;
                match dictionary.indexType() {
                    Some(index) => self.integer(index)?,
                    None => self.write_str("int32").ok()?, // IPC's specified default.
                }
                write!(self, ", ordered={}]", dictionary.isOrdered()).ok()?;
            }
            self.write_char('\n').ok()?;
            self.metadata(field.custom_metadata(), depth + 1, "metadata")?;
            if let Some(children) = children {
                self.fields(children, depth + 1)?;
            }
        }
        Some(())
    }

    fn integer(&mut self, int: ipc::Int<'_>) -> Option<()> {
        let width = int.bitWidth();
        if !matches!(width, 8 | 16 | 32 | 64) {
            return None;
        }
        let prefix = if int.is_signed() { "int" } else { "uint" };
        write!(self, "{prefix}{width}").ok()
    }

    fn field_type(&mut self, field: Field<'_>, children: usize) -> Option<()> {
        // Match the discriminant before any union accessor. Generated verifiers
        // permit unknown discriminants, whose payload must never be followed.
        let child_count_ok = match field.type_type() {
            ipc::Type::Struct_ => true,
            ipc::Type::List
            | ipc::Type::LargeList
            | ipc::Type::ListView
            | ipc::Type::LargeListView
            | ipc::Type::FixedSizeList
            | ipc::Type::Map => children == 1,
            _ => children == 0,
        };
        if !child_count_ok {
            return None;
        }
        let simple = match field.type_type() {
            ipc::Type::Null => {
                field.type_as_null()?;
                "null"
            }
            ipc::Type::Bool => {
                field.type_as_bool()?;
                "bool"
            }
            ipc::Type::Binary => {
                field.type_as_binary()?;
                "binary"
            }
            ipc::Type::LargeBinary => {
                field.type_as_large_binary()?;
                "large-binary"
            }
            ipc::Type::BinaryView => {
                field.type_as_binary_view()?;
                "binary-view"
            }
            ipc::Type::Utf8 => {
                field.type_as_utf_8()?;
                "utf8"
            }
            ipc::Type::LargeUtf8 => {
                field.type_as_large_utf_8()?;
                "large-utf8"
            }
            ipc::Type::Utf8View => {
                field.type_as_utf_8_view()?;
                "utf8-view"
            }
            ipc::Type::Int => return self.integer(field.type_as_int()?),
            ipc::Type::FloatingPoint => match field.type_as_floating_point()?.precision() {
                ipc::Precision::HALF => "float16",
                ipc::Precision::SINGLE => "float32",
                ipc::Precision::DOUBLE => "float64",
                _ => return None,
            },
            ipc::Type::Decimal => {
                let decimal = field.type_as_decimal()?;
                let max_precision = match decimal.bitWidth() {
                    32 => 9,
                    64 => 18,
                    128 => 38,
                    256 => 76,
                    _ => return None,
                };
                if !(1..=max_precision).contains(&decimal.precision())
                    || decimal.scale() > decimal.precision()
                    || decimal.scale() < -max_precision
                {
                    return None;
                }
                return write!(
                    self,
                    "decimal{}(precision={}, scale={})",
                    decimal.bitWidth(),
                    decimal.precision(),
                    decimal.scale()
                )
                .ok();
            }
            ipc::Type::Date => match field.type_as_date()?.unit() {
                ipc::DateUnit::DAY => "date32(day)",
                ipc::DateUnit::MILLISECOND => "date64(ms)",
                _ => return None,
            },
            ipc::Type::Time => {
                let time = field.type_as_time()?;
                if !matches!(
                    (time.unit(), time.bitWidth()),
                    (ipc::TimeUnit::SECOND | ipc::TimeUnit::MILLISECOND, 32)
                        | (ipc::TimeUnit::MICROSECOND | ipc::TimeUnit::NANOSECOND, 64)
                ) {
                    return None;
                }
                return write!(self, "time{}({})", time.bitWidth(), time_unit(time.unit())?).ok();
            }
            ipc::Type::Timestamp => {
                let timestamp = field.type_as_timestamp()?;
                write!(
                    self,
                    "timestamp({}, timezone=",
                    time_unit(timestamp.unit())?
                )
                .ok()?;
                match timestamp.timezone() {
                    Some(timezone) => self.quoted(timezone)?,
                    None => self.write_str("none").ok()?,
                }
                return self.write_char(')').ok();
            }
            ipc::Type::Duration => {
                let duration = field.type_as_duration()?;
                return write!(self, "duration({})", time_unit(duration.unit())?).ok();
            }
            ipc::Type::Interval => match field.type_as_interval()?.unit() {
                ipc::IntervalUnit::YEAR_MONTH => "interval(year-month)",
                ipc::IntervalUnit::DAY_TIME => "interval(day-time)",
                ipc::IntervalUnit::MONTH_DAY_NANO => "interval(month-day-nano)",
                _ => return None,
            },
            ipc::Type::FixedSizeBinary => {
                let width = field.type_as_fixed_size_binary()?.byteWidth();
                if width < 0 {
                    return None;
                }
                return write!(self, "fixed-size-binary(bytes={width})").ok();
            }
            ipc::Type::FixedSizeList => {
                let size = field.type_as_fixed_size_list()?.listSize();
                if size < 0 {
                    return None;
                }
                return write!(self, "fixed-size-list(size={size})").ok();
            }
            ipc::Type::List => {
                field.type_as_list()?;
                "list"
            }
            ipc::Type::LargeList => {
                field.type_as_large_list()?;
                "large-list"
            }
            ipc::Type::ListView => {
                field.type_as_list_view()?;
                "list-view"
            }
            ipc::Type::LargeListView => {
                field.type_as_large_list_view()?;
                "large-list-view"
            }
            ipc::Type::Struct_ => {
                field.type_as_struct_()?;
                "struct"
            }
            ipc::Type::Map => {
                let map = field.type_as_map()?;
                return write!(self, "map(keys-sorted={})", map.keysSorted()).ok();
            }
            // Union, run-end encoding, absent types and future variants: raw fallback.
            _ => return None,
        };
        self.write_str(simple).ok()
    }
}

fn time_unit(unit: ipc::TimeUnit) -> Option<&'static str> {
    match unit {
        ipc::TimeUnit::SECOND => Some("s"),
        ipc::TimeUnit::MILLISECOND => Some("ms"),
        ipc::TimeUnit::MICROSECOND => Some("us"),
        ipc::TimeUnit::NANOSECOND => Some("ns"),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use flatbuffers::{FlatBufferBuilder, WIPOffset};

    fn field<'a>(
        b: &mut FlatBufferBuilder<'a>,
        name: &str,
        kind: ipc::Type,
        value: WIPOffset<flatbuffers::UnionWIPOffset>,
        children: &[WIPOffset<Field<'a>>],
    ) -> WIPOffset<Field<'a>> {
        let name = b.create_string(name);
        let children = b.create_vector(children);
        Field::create(
            b,
            &ipc::FieldArgs {
                name: Some(name),
                type_type: kind,
                type_: Some(value),
                children: Some(children),
                ..Default::default()
            },
        )
    }

    fn int_field<'a>(b: &mut FlatBufferBuilder<'a>, name: &str) -> WIPOffset<Field<'a>> {
        let int = ipc::Int::create(
            b,
            &ipc::IntArgs {
                bitWidth: 32,
                is_signed: true,
            },
        );
        field(b, name, ipc::Type::Int, int.as_union_value(), &[])
    }

    fn finish_schema<'a>(
        b: &mut FlatBufferBuilder<'a>,
        schema: WIPOffset<ipc::Schema<'a>>,
    ) -> Vec<u8> {
        let message = ipc::Message::create(
            b,
            &ipc::MessageArgs {
                version: ipc::MetadataVersion::V5,
                header_type: ipc::MessageHeader::Schema,
                header: Some(schema.as_union_value()),
                ..Default::default()
            },
        );
        b.finish(message, None);
        b.finished_data().to_vec()
    }

    fn finish<'a>(b: &mut FlatBufferBuilder<'a>, fields: &[WIPOffset<Field<'a>>]) -> Vec<u8> {
        let fields = b.create_vector(fields);
        let schema = ipc::Schema::create(
            b,
            &ipc::SchemaArgs {
                fields: Some(fields),
                ..Default::default()
            },
        );
        finish_schema(b, schema)
    }

    fn single(
        build: impl for<'a> FnOnce(&mut FlatBufferBuilder<'a>) -> WIPOffset<Field<'a>>,
    ) -> Vec<u8> {
        let mut b = FlatBufferBuilder::new();
        let field = build(&mut b);
        finish(&mut b, &[field])
    }

    fn frame(payload: &[u8], modern: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        if modern {
            bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        }
        bytes.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn preview(payload: &[u8]) -> Option<String> {
        arrow_schema_preview(&STANDARD.encode(frame(payload, true)))
    }

    pub(crate) fn nested_schema_fixture() -> String {
        let mut b = FlatBufferBuilder::new();
        let value = int_field(&mut b, "value");
        let structure = ipc::Struct_::create(&mut b, &ipc::Struct_Args {});
        let nested = field(
            &mut b,
            "nested",
            ipc::Type::Struct_,
            structure.as_union_value(),
            &[value],
        );
        STANDARD.encode(frame(&finish(&mut b, &[nested]), true))
    }

    #[test]
    fn flat_schema_both_frames_and_padding() {
        let bytes = single(|b| int_field(b, "日本語 🦀"));
        let expected = "Arrow schema (little-endian)\n  \"日本語 🦀\": int32 (not null)\n";
        for modern in [false, true] {
            let mut framed = frame(&bytes, modern);
            assert_eq!(
                arrow_schema_preview(&STANDARD.encode(&framed)).as_deref(),
                Some(expected)
            );
            framed.resize(framed.len().next_multiple_of(8), 0);
            assert_eq!(
                arrow_schema_preview(&STANDARD.encode(&framed)).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn nested_schema_parameters_metadata_dictionary_and_escaping() {
        let mut b = FlatBufferBuilder::new();
        let timezone = b.create_string("欧州/Paris\n\u{1b}");
        let timestamp = ipc::Timestamp::create(
            &mut b,
            &ipc::TimestampArgs {
                unit: ipc::TimeUnit::NANOSECOND,
                timezone: Some(timezone),
            },
        );
        let time = field(
            &mut b,
            "時刻\n\0\"\\\u{85}",
            ipc::Type::Timestamp,
            timestamp.as_union_value(),
            &[],
        );
        let list = ipc::List::create(&mut b, &ipc::ListArgs {});
        let list = field(
            &mut b,
            "items",
            ipc::Type::List,
            list.as_union_value(),
            &[time],
        );
        let structure = ipc::Struct_::create(&mut b, &ipc::Struct_Args {});
        let nested = field(
            &mut b,
            "nested",
            ipc::Type::Struct_,
            structure.as_union_value(),
            &[list],
        );
        let decimal = ipc::Decimal::create(
            &mut b,
            &ipc::DecimalArgs {
                precision: 20,
                scale: -2,
                bitWidth: 128,
            },
        );
        let decimal = field(
            &mut b,
            "price",
            ipc::Type::Decimal,
            decimal.as_union_value(),
            &[],
        );
        let utf8 = ipc::Utf8::create(&mut b, &ipc::Utf8Args {});
        let dictionary = ipc::DictionaryEncoding::create(
            &mut b,
            &ipc::DictionaryEncodingArgs {
                id: 42,
                isOrdered: true,
                ..Default::default()
            },
        );
        let key = b.create_string("ARROW:extension:name");
        let value = b.create_string("not executed\n🦀\u{1b}");
        let metadata = ipc::KeyValue::create(
            &mut b,
            &ipc::KeyValueArgs {
                key: Some(key),
                value: Some(value),
            },
        );
        let absent = ipc::KeyValue::create(
            &mut b,
            &ipc::KeyValueArgs {
                key: Some(key),
                value: None,
            },
        );
        let metadata = b.create_vector(&[metadata, absent]);
        let name = b.create_string("category");
        let category = Field::create(
            &mut b,
            &ipc::FieldArgs {
                name: Some(name),
                nullable: true,
                type_type: ipc::Type::Utf8,
                type_: Some(utf8.as_union_value()),
                dictionary: Some(dictionary),
                custom_metadata: Some(metadata),
                ..Default::default()
            },
        );
        let fields = b.create_vector(&[nested, decimal, category]);
        let features = b.create_vector(&[ipc::Feature::DICTIONARY_REPLACEMENT]);
        let schema = ipc::Schema::create(
            &mut b,
            &ipc::SchemaArgs {
                endianness: ipc::Endianness::Big,
                fields: Some(fields),
                custom_metadata: Some(metadata),
                features: Some(features),
            },
        );
        let payload = finish_schema(&mut b, schema);
        let text = preview(&payload).unwrap();
        assert!(text.starts_with("Arrow schema (big-endian)\n  feature: dictionary-replacement\n"));
        assert!(text.contains("  \"nested\": struct (not null)\n    \"items\": list (not null)\n      \"時刻\\u{a}\\u{0}\\\"\\\\\\u{85}\": timestamp(ns, timezone=\"欧州/Paris\\u{a}\\u{1b}\") (not null)\n"));
        assert!(text.contains("\"price\": decimal128(precision=20, scale=-2) (not null)"));
        assert!(text.contains(
            "\"category\": utf8 (nullable) [dictionary id=42, index=int32, ordered=true]"
        ));
        assert!(
            text.contains("metadata \"ARROW:extension:name\" = \"not executed\\u{a}🦀\\u{1b}\"")
        );
        assert!(text.contains("metadata \"ARROW:extension:name\" = <absent>"));
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'));
    }

    #[test]
    fn meaningful_primitive_parameters() {
        let mut b = FlatBufferBuilder::new();
        let mut fields = Vec::new();
        macro_rules! add {
            ($name:literal, $kind:ident, $args:expr) => {{
                let value = ipc::$kind::create(&mut b, &$args);
                fields.push(field(
                    &mut b,
                    $name,
                    ipc::Type::$kind,
                    value.as_union_value(),
                    &[],
                ));
            }};
        }
        add!(
            "unsigned",
            Int,
            ipc::IntArgs {
                bitWidth: 64,
                is_signed: false
            }
        );
        add!(
            "float",
            FloatingPoint,
            ipc::FloatingPointArgs {
                precision: ipc::Precision::HALF
            }
        );
        add!(
            "date",
            Date,
            ipc::DateArgs {
                unit: ipc::DateUnit::DAY
            }
        );
        add!(
            "time",
            Time,
            ipc::TimeArgs {
                unit: ipc::TimeUnit::MICROSECOND,
                bitWidth: 64
            }
        );
        add!(
            "duration",
            Duration,
            ipc::DurationArgs {
                unit: ipc::TimeUnit::MILLISECOND
            }
        );
        add!(
            "interval",
            Interval,
            ipc::IntervalArgs {
                unit: ipc::IntervalUnit::MONTH_DAY_NANO
            }
        );
        add!(
            "fixed",
            FixedSizeBinary,
            ipc::FixedSizeBinaryArgs { byteWidth: 12 }
        );
        add!(
            "decimal",
            Decimal,
            ipc::DecimalArgs {
                precision: 9,
                scale: 3,
                bitWidth: 32
            }
        );
        add!("bool", Bool, ipc::BoolArgs {});
        add!("null", Null, ipc::NullArgs {});
        add!("binary", LargeBinary, ipc::LargeBinaryArgs {});
        add!("utf8", LargeUtf8, ipc::LargeUtf8Args {});
        add!("view", Utf8View, ipc::Utf8ViewArgs {});
        add!("binary-view", BinaryView, ipc::BinaryViewArgs {});
        let child = int_field(&mut b, "item");
        let list = ipc::FixedSizeList::create(&mut b, &ipc::FixedSizeListArgs { listSize: 3 });
        fields.push(field(
            &mut b,
            "list",
            ipc::Type::FixedSizeList,
            list.as_union_value(),
            &[child],
        ));
        let payload = finish(&mut b, &fields);
        let text = preview(&payload).unwrap();
        for expected in [
            "uint64",
            "float16",
            "date32(day)",
            "time64(us)",
            "duration(ms)",
            "interval(month-day-nano)",
            "fixed-size-binary(bytes=12)",
            "decimal32(precision=9, scale=3)",
            "bool",
            "null",
            "large-binary",
            "large-utf8",
            "utf8-view",
            "binary-view",
            "fixed-size-list(size=3)",
        ] {
            assert!(text.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn missing_and_invalid_field_parts_fall_back_or_summarize_without_conversion() {
        for width in [i32::MIN, -1, 0, 7, 33, 128, i32::MAX] {
            assert!(preview(&single(|b| {
                let int = ipc::Int::create(
                    b,
                    &ipc::IntArgs {
                        bitWidth: width,
                        is_signed: true,
                    },
                );
                field(b, "bad", ipc::Type::Int, int.as_union_value(), &[])
            }))
            .is_none());
        }
        for args in [
            ipc::DecimalArgs {
                precision: 20,
                scale: 0,
                bitWidth: 100,
            },
            ipc::DecimalArgs {
                precision: i32::MAX,
                scale: 0,
                bitWidth: 128,
            },
            ipc::DecimalArgs {
                precision: 0,
                scale: 0,
                bitWidth: 128,
            },
            ipc::DecimalArgs {
                precision: 10,
                scale: i32::MIN,
                bitWidth: 128,
            },
            ipc::DecimalArgs {
                precision: 10,
                scale: 11,
                bitWidth: 128,
            },
        ] {
            assert!(preview(&single(|b| {
                let decimal = ipc::Decimal::create(b, &args);
                field(b, "bad", ipc::Type::Decimal, decimal.as_union_value(), &[])
            }))
            .is_none());
        }
        for (kind, payload) in [
            (ipc::Type::NONE, false),
            (ipc::Type::Int, false),
            (ipc::Type::NONE, true),
        ] {
            assert!(preview(&single(|b| {
                let int = ipc::Int::create(
                    b,
                    &ipc::IntArgs {
                        bitWidth: 32,
                        is_signed: true,
                    },
                );
                Field::create(
                    b,
                    &ipc::FieldArgs {
                        type_type: kind,
                        type_: payload.then_some(int.as_union_value()),
                        ..Default::default()
                    },
                )
            }))
            .is_none());
        }
        // An absent name is allowed by IPC; do not unwrap it as native converters do.
        let unnamed = single(|b| {
            let int = ipc::Int::create(
                b,
                &ipc::IntArgs {
                    bitWidth: 32,
                    is_signed: true,
                },
            );
            Field::create(
                b,
                &ipc::FieldArgs {
                    type_type: ipc::Type::Int,
                    type_: Some(int.as_union_value()),
                    ..Default::default()
                },
            )
        });
        assert!(preview(&unnamed).unwrap().contains("<unnamed>: int32"));
        let missing_children = single(|b| {
            let list = ipc::List::create(b, &ipc::ListArgs {});
            field(b, "bad", ipc::Type::List, list.as_union_value(), &[])
        });
        assert!(preview(&missing_children).is_none());
        let extra_children = single(|b| {
            let child = int_field(b, "child");
            let int = ipc::Int::create(
                b,
                &ipc::IntArgs {
                    bitWidth: 32,
                    is_signed: true,
                },
            );
            field(b, "bad", ipc::Type::Int, int.as_union_value(), &[child])
        });
        assert!(preview(&extra_children).is_none());
        let mut b = FlatBufferBuilder::new();
        let schema = ipc::Schema::create(&mut b, &ipc::SchemaArgs::default());
        assert!(preview(&finish_schema(&mut b, schema)).is_none());
    }

    #[test]
    fn unknown_enums_and_unsupported_types_fall_back() {
        let unknown_type = single(|b| {
            let int = ipc::Int::create(b, &ipc::IntArgs::default());
            field(b, "bad", ipc::Type(127), int.as_union_value(), &[])
        });
        assert!(preview(&unknown_type).is_none());
        // Unknown unions aren't verified by generated code. Even an invalid
        // offset in such a union must not be dereferenced by our formatter.
        let mut bad_offset = unknown_type.clone();
        let message = flatbuffers::root::<ipc::Message<'_>>(&bad_offset).unwrap();
        let f = message.header_as_schema().unwrap().fields().unwrap().get(0);
        let slot = f._tab.loc() + usize::from(f._tab.vtable().get(Field::VT_TYPE_));
        bad_offset[slot..slot + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(preview(&bad_offset).is_none());
        let unknown_precision = single(|b| {
            let value = ipc::FloatingPoint::create(
                b,
                &ipc::FloatingPointArgs {
                    precision: ipc::Precision(127),
                },
            );
            field(
                b,
                "bad",
                ipc::Type::FloatingPoint,
                value.as_union_value(),
                &[],
            )
        });
        assert!(preview(&unknown_precision).is_none());
        let unsupported = single(|b| {
            let value = ipc::Union::create(b, &ipc::UnionArgs::default());
            field(b, "bad", ipc::Type::Union, value.as_union_value(), &[])
        });
        assert!(preview(&unsupported).is_none());
        let bad_time = single(|b| {
            let value = ipc::Time::create(
                b,
                &ipc::TimeArgs {
                    unit: ipc::TimeUnit::SECOND,
                    bitWidth: 64,
                },
            );
            field(b, "bad", ipc::Type::Time, value.as_union_value(), &[])
        });
        assert!(preview(&bad_time).is_none());
        let bad_unit = single(|b| {
            let value = ipc::Duration::create(
                b,
                &ipc::DurationArgs {
                    unit: ipc::TimeUnit(127),
                },
            );
            field(b, "bad", ipc::Type::Duration, value.as_union_value(), &[])
        });
        assert!(preview(&bad_unit).is_none());
    }

    #[test]
    fn other_invalid_parameters_and_dictionary_parts() {
        macro_rules! invalid {
            ($kind:ident, $args:expr) => {
                assert!(preview(&single(|b| {
                    let value = ipc::$kind::create(b, &$args);
                    field(b, "bad", ipc::Type::$kind, value.as_union_value(), &[])
                }))
                .is_none());
            };
        }
        invalid!(
            Date,
            ipc::DateArgs {
                unit: ipc::DateUnit(127)
            }
        );
        invalid!(
            Interval,
            ipc::IntervalArgs {
                unit: ipc::IntervalUnit(127)
            }
        );
        invalid!(
            Timestamp,
            ipc::TimestampArgs {
                unit: ipc::TimeUnit(127),
                timezone: None
            }
        );
        invalid!(FixedSizeBinary, ipc::FixedSizeBinaryArgs { byteWidth: -1 });
        for (width, kind) in [
            (7, ipc::DictionaryKind::DenseArray),
            (32, ipc::DictionaryKind(127)),
        ] {
            let payload = single(|b| {
                let index = ipc::Int::create(
                    b,
                    &ipc::IntArgs {
                        bitWidth: width,
                        is_signed: true,
                    },
                );
                let dictionary = ipc::DictionaryEncoding::create(
                    b,
                    &ipc::DictionaryEncodingArgs {
                        indexType: Some(index),
                        dictionaryKind: kind,
                        ..Default::default()
                    },
                );
                let utf8 = ipc::Utf8::create(b, &ipc::Utf8Args {});
                Field::create(
                    b,
                    &ipc::FieldArgs {
                        type_type: ipc::Type::Utf8,
                        type_: Some(utf8.as_union_value()),
                        dictionary: Some(dictionary),
                        ..Default::default()
                    },
                )
            });
            assert!(preview(&payload).is_none());
        }
    }

    #[test]
    fn schema_feature_boundaries_and_unknown_endianness() {
        for (endian, feature, count, supported) in [
            (
                ipc::Endianness::Little,
                ipc::Feature::COMPRESSED_BODY,
                MAX_FEATURES,
                true,
            ),
            (
                ipc::Endianness::Little,
                ipc::Feature::COMPRESSED_BODY,
                MAX_FEATURES + 1,
                false,
            ),
            (ipc::Endianness(127), ipc::Feature::UNUSED, 0, false),
            (ipc::Endianness::Little, ipc::Feature(127), 1, false),
        ] {
            let mut b = FlatBufferBuilder::new();
            let fields = b.create_vector::<WIPOffset<Field<'_>>>(&[]);
            let features = b.create_vector(&vec![feature; count]);
            let schema = ipc::Schema::create(
                &mut b,
                &ipc::SchemaArgs {
                    endianness: endian,
                    fields: Some(fields),
                    features: Some(features),
                    ..Default::default()
                },
            );
            assert_eq!(preview(&finish_schema(&mut b, schema)).is_some(), supported);
        }
    }

    #[test]
    fn malformed_encoding_framing_and_flatbuffers() {
        for value in ["", "!", "A", "AAAA=", "____", "AAAA\n", "🦀"] {
            assert!(arrow_schema_preview(value).is_none());
        }
        let payload = single(|b| int_field(b, "x"));
        for modern in [false, true] {
            let valid = frame(&payload, modern);
            for end in 0..valid.len() {
                assert!(arrow_schema_preview(&STANDARD.encode(&valid[..end])).is_none());
            }
            let length_at = if modern { 4 } else { 0 };
            for length in [
                0,
                1,
                u32::MAX - 1,
                u32::try_from(payload.len() + 1).unwrap(),
            ] {
                let mut bad = valid.clone();
                bad[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
                assert!(arrow_schema_preview(&STANDARD.encode(bad)).is_none());
            }
            for suffix in [&[1][..], &[0; 8][..], valid.as_slice()] {
                let mut bad = valid.clone();
                bad.extend_from_slice(suffix);
                assert!(arrow_schema_preview(&STANDARD.encode(bad)).is_none());
            }
            if !modern && !valid.len().is_multiple_of(8) {
                let mut bad_padding = valid.clone();
                bad_padding.resize(bad_padding.len().next_multiple_of(8), 1);
                assert!(arrow_schema_preview(&STANDARD.encode(bad_padding)).is_none());
            }
        }
        assert!(preview(&[0; 8]).is_none());
        assert!(preview(&[255; 8]).is_none());
        let mut invalid_root = payload.clone();
        invalid_root[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(preview(&invalid_root).is_none());
        let mut invalid_utf8 = payload;
        let at = invalid_utf8
            .windows(6)
            .position(|w| w == [1, 0, 0, 0, b'x', 0])
            .unwrap();
        invalid_utf8[at + 4] = 255;
        assert!(preview(&invalid_utf8).is_none());
    }

    #[test]
    fn non_schema_unknown_headers_versions_and_bodies_fall_back() {
        for (kind, version, body) in [
            (ipc::MessageHeader::NONE, ipc::MetadataVersion::V5, 0),
            (ipc::MessageHeader(127), ipc::MetadataVersion::V5, 0),
            (ipc::MessageHeader::Schema, ipc::MetadataVersion(127), 0),
            (ipc::MessageHeader::Schema, ipc::MetadataVersion::V5, 1),
            (ipc::MessageHeader::Schema, ipc::MetadataVersion::V5, -1),
        ] {
            let mut b = FlatBufferBuilder::new();
            let fields = b.create_vector::<WIPOffset<Field<'_>>>(&[]);
            let schema = ipc::Schema::create(
                &mut b,
                &ipc::SchemaArgs {
                    fields: Some(fields),
                    ..Default::default()
                },
            );
            let message = ipc::Message::create(
                &mut b,
                &ipc::MessageArgs {
                    version,
                    header_type: kind,
                    header: Some(schema.as_union_value()),
                    bodyLength: body,
                    ..Default::default()
                },
            );
            b.finish(message, None);
            assert!(preview(b.finished_data()).is_none());
        }
        let mut b = FlatBufferBuilder::new();
        let batch = ipc::RecordBatch::create(&mut b, &ipc::RecordBatchArgs::default());
        let message = ipc::Message::create(
            &mut b,
            &ipc::MessageArgs {
                header_type: ipc::MessageHeader::RecordBatch,
                header: Some(batch.as_union_value()),
                ..Default::default()
            },
        );
        b.finish(message, None);
        assert!(preview(b.finished_data()).is_none());
        let mut b = FlatBufferBuilder::new();
        let message = ipc::Message::create(
            &mut b,
            &ipc::MessageArgs {
                header_type: ipc::MessageHeader::Schema,
                ..Default::default()
            },
        );
        b.finish(message, None);
        assert!(preview(b.finished_data()).is_none());
    }

    #[test]
    fn input_boundaries() {
        assert_eq!(MAX_ENCODED / 4 * 3, MAX_DECODED);
        let encoded = "A".repeat(MAX_ENCODED);
        assert_eq!(decode(&encoded).unwrap().len(), MAX_DECODED);
        assert!(arrow_schema_preview(&encoded).is_none());
        assert!(decode(&(encoded + "A")).is_none());
        let too_big = STANDARD.encode(vec![0; MAX_DECODED + 1]);
        assert!(decode(&too_big).is_none());
    }

    #[test]
    fn exact_field_and_depth_boundaries_including_aliases() {
        for count in [MAX_FIELDS, MAX_FIELDS + 1] {
            let mut b = FlatBufferBuilder::new();
            let field = int_field(&mut b, "");
            let payload = finish(&mut b, &vec![field; count]);
            assert_eq!(preview(&payload).is_some(), count == MAX_FIELDS);
        }
        for depth in [MAX_DEPTH, MAX_DEPTH + 1, MAX_DEPTH * 4] {
            let mut b = FlatBufferBuilder::new();
            let mut nested = int_field(&mut b, "");
            for _ in 1..depth {
                let structure = ipc::Struct_::create(&mut b, &ipc::Struct_Args {});
                nested = field(
                    &mut b,
                    "",
                    ipc::Type::Struct_,
                    structure.as_union_value(),
                    &[nested],
                );
            }
            let payload = finish(&mut b, &[nested]);
            assert_eq!(preview(&payload).is_some(), depth == MAX_DEPTH);
        }
    }

    #[test]
    fn exact_output_boundary_and_control_expansion() {
        let overhead = "Arrow schema (little-endian)\n  \"\": int32 (not null)\n".len();
        for length in [MAX_OUTPUT - overhead, MAX_OUTPUT - overhead + 1] {
            let payload = single(|b| int_field(b, &"x".repeat(length)));
            let result = preview(&payload);
            assert_eq!(result.is_some(), length == MAX_OUTPUT - overhead);
            if let Some(result) = result {
                assert_eq!(result.len(), MAX_OUTPUT);
            }
        }
        let payload = single(|b| int_field(b, &"\0".repeat(MAX_OUTPUT / 5 + 1)));
        assert!(preview(&payload).is_none());
        let mut summary = Summary::default();
        summary.write_str(&"x".repeat(MAX_OUTPUT)).unwrap();
        assert!(summary.write_char('x').is_err());
        assert_eq!(summary.text.len(), MAX_OUTPUT);
    }

    #[test]
    fn cumulative_string_and_metadata_budgets() {
        // A tiny fixture can exercise exact cumulative limits without allocating
        // a separate megabyte for each occurrence of an aliased string.
        let mut summary = Summary {
            string_bytes: MAX_STRING_BYTES - 1,
            ..Default::default()
        };
        assert!(summary.quoted("é").is_none());
        let mut summary = Summary {
            string_bytes: MAX_STRING_BYTES - 1,
            ..Default::default()
        };
        assert!(summary.quoted("x").is_some());
        assert!(summary.quoted("x").is_none());

        for count in [MAX_METADATA_ENTRIES, MAX_METADATA_ENTRIES + 1] {
            let mut b = FlatBufferBuilder::new();
            let key = b.create_string("");
            let entry = ipc::KeyValue::create(
                &mut b,
                &ipc::KeyValueArgs {
                    key: Some(key),
                    value: None,
                },
            );
            let metadata = b.create_vector(&vec![entry; count]);
            let fields = b.create_vector::<WIPOffset<Field<'_>>>(&[]);
            let schema = ipc::Schema::create(
                &mut b,
                &ipc::SchemaArgs {
                    fields: Some(fields),
                    custom_metadata: Some(metadata),
                    ..Default::default()
                },
            );
            assert_eq!(
                preview(&finish_schema(&mut b, schema)).is_some(),
                count == MAX_METADATA_ENTRIES
            );
        }
        let mut b = FlatBufferBuilder::new();
        let entry = ipc::KeyValue::create(&mut b, &ipc::KeyValueArgs::default());
        let metadata = b.create_vector(&[entry]);
        let fields = b.create_vector::<WIPOffset<Field<'_>>>(&[]);
        let schema = ipc::Schema::create(
            &mut b,
            &ipc::SchemaArgs {
                fields: Some(fields),
                custom_metadata: Some(metadata),
                ..Default::default()
            },
        );
        assert!(preview(&finish_schema(&mut b, schema)).is_none());
    }

    #[test]
    fn verifier_limits_alias_amplification() {
        let options = flatbuffers::VerifierOptions {
            max_depth: MAX_DEPTH + 4,
            max_tables: MAX_VERIFIER_TABLES,
            max_apparent_size: MAX_APPARENT_SIZE,
            ignore_missing_null_terminator: false,
        };
        for count in [MAX_VERIFIER_TABLES - 2, MAX_VERIFIER_TABLES - 1] {
            let mut b = FlatBufferBuilder::new();
            let key = b.create_string("");
            let entry = ipc::KeyValue::create(
                &mut b,
                &ipc::KeyValueArgs {
                    key: Some(key),
                    value: None,
                },
            );
            let metadata = b.create_vector(&vec![entry; count]);
            let fields = b.create_vector::<WIPOffset<Field<'_>>>(&[]);
            let schema = ipc::Schema::create(
                &mut b,
                &ipc::SchemaArgs {
                    fields: Some(fields),
                    custom_metadata: Some(metadata),
                    ..Default::default()
                },
            );
            let payload = finish_schema(&mut b, schema);
            let verified = flatbuffers::root_with_opts::<ipc::Message<'_>>(&options, &payload);
            if count == MAX_VERIFIER_TABLES - 2 {
                assert!(verified.is_ok());
            } else {
                assert!(matches!(
                    verified,
                    Err(flatbuffers::InvalidFlatbuffer::TooManyTables)
                ));
            }
            assert!(preview(&payload).is_none());
        }
        let mut b = FlatBufferBuilder::new();
        let key = b.create_string("k");
        let value = b.create_string(&"x".repeat(MAX_STRING_BYTES));
        let entry = ipc::KeyValue::create(
            &mut b,
            &ipc::KeyValueArgs {
                key: Some(key),
                value: Some(value),
            },
        );
        let metadata = b.create_vector(&[entry; 17]);
        let fields = b.create_vector::<WIPOffset<Field<'_>>>(&[]);
        let schema = ipc::Schema::create(
            &mut b,
            &ipc::SchemaArgs {
                fields: Some(fields),
                custom_metadata: Some(metadata),
                ..Default::default()
            },
        );
        let payload = finish_schema(&mut b, schema);
        assert!(matches!(
            flatbuffers::root_with_opts::<ipc::Message<'_>>(&options, &payload),
            Err(flatbuffers::InvalidFlatbuffer::ApparentSizeTooLarge)
        ));
        assert!(preview(&payload).is_none());
    }

    #[test]
    fn deterministic_malformed_corpus_never_panics() {
        let valid = single(|b| int_field(b, "🦀"));
        for index in 0..valid.len() {
            for byte in [0, 0x80, 0xff] {
                let mut mutated = valid.clone();
                mutated[index] = byte;
                if let Some(text) = preview(&mutated) {
                    assert!(text.len() <= MAX_OUTPUT);
                    assert!(!text.chars().any(|c| c.is_control() && c != '\n'));
                }
            }
        }
        let mut seed = 0x1979_0527u32;
        for length in 0..192 {
            let bytes: Vec<u8> = (0..length)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            assert!(preview(&bytes).is_none());
            assert!(arrow_schema_preview(&STANDARD.encode(bytes)).is_none());
        }
    }
}
