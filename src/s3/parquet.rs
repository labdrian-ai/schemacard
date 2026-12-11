//! Columns, row count and statistics of a Parquet file, from its footer.
//!
//! A Parquet file ends with its metadata, a 4-byte metadata length and the
//! magic `PAR1`. Only those bytes are read. Top-level fields become
//! columns; a nested field is one column typed `struct`, `list` or `map`.

use std::collections::HashMap;

use anyhow::{Result, anyhow, bail};
use parquet::basic::{ConvertedType, LogicalType, Repetition, TimeUnit, Type as Physical};
use parquet::file::metadata::{FooterTail, ParquetMetaData, ParquetMetaDataReader};
use parquet::file::statistics::Statistics;
use parquet::schema::types::Type;
use serde_json::{Value, json};

use crate::model::{Column, Properties};

/// The footer tail: metadata length and magic.
pub const TAIL: usize = 8;
/// The largest footer read.
pub const MAX_FOOTER: usize = 16 << 20;
/// How much of the end of a file the first request reads; most footers
/// fit, so most files take one request.
pub const FIRST_READ: usize = 64 << 10;
/// String statistics longer than this are left out.
const MAX_STAT_CHARS: usize = 200;

/// What the footer says about a file.
#[derive(Debug, PartialEq)]
pub struct FileSchema {
    pub columns: Vec<Column>,
    pub row_count: i64,
    pub row_groups: usize,
    pub created_by: Option<String>,
}

/// The length of the metadata before the tail, from the last 8 bytes.
pub fn metadata_len(tail: &[u8]) -> Result<usize> {
    let tail: [u8; TAIL] = tail
        .get(tail.len().saturating_sub(TAIL)..)
        .and_then(|t| t.try_into().ok())
        .ok_or_else(|| anyhow!("the file is shorter than a Parquet footer"))?;
    let footer = FooterTail::try_new(&tail)
        .map_err(|_| anyhow!("not a Parquet file: the last bytes are not the PAR1 footer"))?;
    if footer.is_encrypted_footer() {
        bail!("the Parquet footer is encrypted; it is not read");
    }
    let len = footer.metadata_length();
    if len > MAX_FOOTER {
        bail!(
            "the Parquet footer is {len} bytes, more than the {} MiB read",
            MAX_FOOTER >> 20
        );
    }
    Ok(len)
}

/// Reads the schema and statistics from the metadata bytes (without the
/// 8-byte tail). At most `max_columns` columns.
pub fn read_metadata(metadata: &[u8], max_columns: usize) -> Result<FileSchema> {
    let meta = ParquetMetaDataReader::decode_metadata(metadata)
        .map_err(|e| anyhow!("the Parquet footer cannot be read: {e}"))?;
    describe(&meta, max_columns)
}

fn describe(meta: &ParquetMetaData, max_columns: usize) -> Result<FileSchema> {
    let file = meta.file_metadata();
    let schema = file.schema_descr();
    let fields = schema.root_schema().get_fields();
    if fields.len() > max_columns {
        bail!(
            "the file has {} columns, more than the {max_columns} read",
            fields.len()
        );
    }
    // A top-level primitive field is the leaf whose path is its name alone.
    let leaves: HashMap<&str, usize> = schema
        .columns()
        .iter()
        .enumerate()
        .filter(|(_, c)| c.path().parts().len() == 1)
        .map(|(i, c)| (c.path().parts()[0].as_str(), i))
        .collect();
    let columns = fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            let info = field.get_basic_info();
            let repetition = info.has_repetition().then(|| info.repetition());
            let mut properties = Properties::new();
            if field.is_primitive()
                && repetition != Some(Repetition::REPEATED)
                && let Some(&leaf) = leaves.get(field.name())
            {
                column_stats(meta, leaf, field, &mut properties);
            }
            Column {
                name: field.name().to_string(),
                data_type: catalog_type(field),
                nullable: repetition != Some(Repetition::REQUIRED),
                default: None,
                ordinal: i as i64 + 1,
                properties,
            }
        })
        .collect();
    Ok(FileSchema {
        columns,
        row_count: file.num_rows(),
        row_groups: meta.num_row_groups(),
        created_by: file.created_by().map(String::from),
    })
}

/// The catalog type of a top-level field.
pub fn catalog_type(field: &Type) -> String {
    let info = field.get_basic_info();
    let logical = info.logical_type_ref();
    let converted = info.converted_type();
    if info.has_repetition() && info.repetition() == Repetition::REPEATED {
        return "list".into();
    }
    if field.is_group() {
        return match (logical, converted) {
            (Some(LogicalType::List), _) | (_, ConvertedType::LIST) => "list".into(),
            (Some(LogicalType::Map), _)
            | (_, ConvertedType::MAP | ConvertedType::MAP_KEY_VALUE) => "map".into(),
            (Some(LogicalType::Variant(_)), _) => "variant".into(),
            _ => "struct".into(),
        };
    }
    let decimal = || {
        format!(
            "decimal({},{})",
            field.get_precision().max(0),
            field.get_scale().max(0)
        )
    };
    match logical {
        Some(LogicalType::String | LogicalType::Enum) => return "text".into(),
        Some(LogicalType::Json) => return "json".into(),
        Some(LogicalType::Bson) => return "bson".into(),
        Some(LogicalType::Uuid) => return "uuid".into(),
        Some(LogicalType::Date) => return "date".into(),
        Some(LogicalType::Float16) => return "float16".into(),
        Some(LogicalType::Decimal(_)) => return decimal(),
        Some(LogicalType::Time(t)) => return format!("time({})", unit(&t.unit)),
        Some(LogicalType::Timestamp(t)) => {
            return if t.is_adjusted_to_u_t_c {
                format!("timestamp({}) with time zone", unit(&t.unit))
            } else {
                format!("timestamp({})", unit(&t.unit))
            };
        }
        Some(LogicalType::Integer(i)) => {
            let name = match i.bit_width {
                8 => "tinyint",
                16 => "smallint",
                32 => "integer",
                _ => "bigint",
            };
            return if i.is_signed {
                name.into()
            } else {
                format!("unsigned {name}")
            };
        }
        Some(LogicalType::Geometry(_)) => return "geometry".into(),
        Some(LogicalType::Geography(_)) => return "geography".into(),
        _ => {}
    }
    // Files from writers older than logical types carry converted types.
    match converted {
        ConvertedType::UTF8 | ConvertedType::ENUM => return "text".into(),
        ConvertedType::JSON => return "json".into(),
        ConvertedType::BSON => return "bson".into(),
        ConvertedType::DATE => return "date".into(),
        ConvertedType::DECIMAL => return decimal(),
        ConvertedType::TIME_MILLIS => return "time(ms)".into(),
        ConvertedType::TIME_MICROS => return "time(us)".into(),
        ConvertedType::TIMESTAMP_MILLIS => return "timestamp(ms) with time zone".into(),
        ConvertedType::TIMESTAMP_MICROS => return "timestamp(us) with time zone".into(),
        ConvertedType::INT_8 => return "tinyint".into(),
        ConvertedType::INT_16 => return "smallint".into(),
        ConvertedType::INT_32 => return "integer".into(),
        ConvertedType::INT_64 => return "bigint".into(),
        ConvertedType::UINT_8 => return "unsigned tinyint".into(),
        ConvertedType::UINT_16 => return "unsigned smallint".into(),
        ConvertedType::UINT_32 => return "unsigned integer".into(),
        ConvertedType::UINT_64 => return "unsigned bigint".into(),
        ConvertedType::INTERVAL => return "interval".into(),
        _ => {}
    }
    match field.get_physical_type() {
        Physical::BOOLEAN => "boolean".into(),
        Physical::INT32 => "integer".into(),
        Physical::INT64 => "bigint".into(),
        Physical::INT96 => "timestamp(ns)".into(),
        Physical::FLOAT => "real".into(),
        Physical::DOUBLE => "double".into(),
        Physical::BYTE_ARRAY => "binary".into(),
        Physical::FIXED_LEN_BYTE_ARRAY => match field {
            Type::PrimitiveType { type_length, .. } => format!("fixed_binary({type_length})"),
            Type::GroupType { .. } => "fixed_binary".into(),
        },
    }
}

fn unit(u: &TimeUnit) -> &'static str {
    match u {
        TimeUnit::MILLIS => "ms",
        TimeUnit::MICROS => "us",
        TimeUnit::NANOS => "ns",
    }
}

/// A min or max value the catalog can show.
#[derive(Clone, PartialEq, PartialOrd)]
enum Stat {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl Stat {
    fn json(&self, field: &Type) -> Value {
        let logical = field.get_basic_info().logical_type_ref();
        match (self, logical) {
            (Stat::Int(days), Some(LogicalType::Date)) => json!(date_from_days(*days)),
            (Stat::Int(v), Some(LogicalType::Timestamp(t))) => json!(timestamp(*v, &t.unit)),
            (Stat::Bool(b), _) => json!(b),
            (Stat::Int(i), _) => json!(i),
            (Stat::Float(f), _) => json!(f),
            (Stat::Text(s), _) => json!(s),
        }
    }
}

/// Null count, min and max folded over every row group, set only when
/// every row group has them.
fn column_stats(meta: &ParquetMetaData, leaf: usize, field: &Type, out: &mut Properties) {
    let logical = field.get_basic_info().logical_type_ref();
    let converted = field.get_basic_info().converted_type();
    // Min/max that read wrongly as plain numbers or text are left out:
    // unsigned integers, decimals, intervals and raw binary.
    let min_max_ok = match logical {
        Some(LogicalType::Integer(i)) => i.is_signed,
        Some(LogicalType::Decimal(_)) | Some(LogicalType::Float16) => false,
        Some(LogicalType::String | LogicalType::Enum | LogicalType::Json) => true,
        Some(_) => matches!(
            logical,
            Some(LogicalType::Date | LogicalType::Timestamp(_) | LogicalType::Time(_))
        ),
        None => match field.get_physical_type() {
            Physical::BYTE_ARRAY => matches!(converted, ConvertedType::UTF8 | ConvertedType::ENUM),
            Physical::FIXED_LEN_BYTE_ARRAY | Physical::INT96 => false,
            _ => !matches!(
                converted,
                ConvertedType::DECIMAL
                    | ConvertedType::UINT_8
                    | ConvertedType::UINT_16
                    | ConvertedType::UINT_32
                    | ConvertedType::UINT_64
                    | ConvertedType::INTERVAL
            ),
        },
    };
    let groups = meta.row_groups();
    if groups.is_empty() {
        return;
    }
    let mut nulls: Option<u64> = Some(0);
    let mut range: Option<(Stat, Stat)> = None;
    let mut ranges_complete = min_max_ok;
    for group in groups {
        let stats = group.column(leaf).statistics();
        nulls = match (nulls, stats.and_then(Statistics::null_count_opt)) {
            (Some(total), Some(n)) => Some(total + n),
            _ => None,
        };
        if !ranges_complete {
            continue;
        }
        match stats.and_then(min_max) {
            Some((lo, hi)) => {
                range = Some(match range.take() {
                    None => (lo, hi),
                    Some((a, b)) => (if lo < a { lo } else { a }, if hi > b { hi } else { b }),
                });
            }
            None => ranges_complete = false,
        }
    }
    if let Some(n) = nulls {
        out.insert("null_count".into(), json!(n));
    }
    if ranges_complete && let Some((lo, hi)) = range {
        out.insert("min".into(), lo.json(field));
        out.insert("max".into(), hi.json(field));
    }
}

fn min_max(stats: &Statistics) -> Option<(Stat, Stat)> {
    if stats.is_min_max_deprecated() && !stats.is_min_max_backwards_compatible() {
        return None;
    }
    let text = |b: &[u8]| {
        let s = std::str::from_utf8(b).ok()?;
        (s.chars().count() <= MAX_STAT_CHARS).then(|| Stat::Text(s.to_string()))
    };
    Some(match stats {
        Statistics::Boolean(s) => (Stat::Bool(*s.min_opt()?), Stat::Bool(*s.max_opt()?)),
        Statistics::Int32(s) => (
            Stat::Int(i64::from(*s.min_opt()?)),
            Stat::Int(i64::from(*s.max_opt()?)),
        ),
        Statistics::Int64(s) => (Stat::Int(*s.min_opt()?), Stat::Int(*s.max_opt()?)),
        Statistics::Float(s) => float_pair(f64::from(*s.min_opt()?), f64::from(*s.max_opt()?))?,
        Statistics::Double(s) => float_pair(*s.min_opt()?, *s.max_opt()?)?,
        // Writers may truncate text bounds (a prefix as min, an incremented
        // prefix as max); only bounds marked exact are real values. Files
        // older than that flag read as inexact, so they show none.
        Statistics::ByteArray(s) if s.min_is_exact() && s.max_is_exact() => {
            (text(s.min_opt()?.data())?, text(s.max_opt()?.data())?)
        }
        _ => return None,
    })
}

fn float_pair(lo: f64, hi: f64) -> Option<(Stat, Stat)> {
    (lo.is_finite() && hi.is_finite()).then_some((Stat::Float(lo), Stat::Float(hi)))
}

/// `YYYY-MM-DD` for days since 1970-01-01.
fn date_from_days(days: i64) -> String {
    let (y, m, d) = super::sigv4::civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn timestamp(value: i64, unit: &TimeUnit) -> String {
    let per_second: i64 = match unit {
        TimeUnit::MILLIS => 1_000,
        TimeUnit::MICROS => 1_000_000,
        TimeUnit::NANOS => 1_000_000_000,
    };
    let secs = value.div_euclid(per_second);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    format!(
        "{}T{:02}:{:02}:{:02}",
        date_from_days(days),
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
pub mod tests {
    use std::sync::Arc;

    use parquet::data_type::{
        BoolType, ByteArray, ByteArrayType, DoubleType, Int32Type, Int64Type,
    };
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;

    use super::*;

    const SCHEMA: &str = "
        message order_items {
            required int64 id;
            optional binary sku (STRING);
            optional int32 ordered_on (DATE);
            optional int64 price (DECIMAL(10,2));
            required int64 shipped_at (TIMESTAMP(MICROS,true));
            optional boolean gift;
            optional double weight;
            optional int32 qty (INTEGER(16,true));
            optional int32 code (INTEGER(32,false));
            optional binary raw;
            optional group address { optional binary city (STRING); }
            optional group tags (LIST) { repeated group list { optional binary element (STRING); } }
        }";

    /// A small Parquet file of order items in two row groups.
    pub fn order_items() -> Vec<u8> {
        let schema = Arc::new(parse_message_type(SCHEMA).unwrap());
        let mut out = Vec::new();
        let mut writer = SerializedFileWriter::new(
            &mut out,
            schema,
            Arc::new(WriterProperties::builder().build()),
        )
        .unwrap();
        for (ids, skus, day) in [
            (vec![1i64, 2], vec![Some("A-1"), None], 20_000),
            (vec![3i64], vec![Some("Z-9")], 20_400),
        ] {
            let n = ids.len();
            let mut rg = writer.next_row_group().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&ids, None, None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            let defs: Vec<i16> = skus.iter().map(|s| i16::from(s.is_some())).collect();
            let vals: Vec<ByteArray> = skus.iter().flatten().map(|s| ByteArray::from(*s)).collect();
            col.typed::<ByteArrayType>()
                .write_batch(&vals, Some(&defs), None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int32Type>()
                .write_batch(&vec![day; n], Some(&vec![1; n]), None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&vec![1999; n], Some(&vec![1; n]), None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&vec![1_765_000_000_000_000; n], None, None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<BoolType>()
                .write_batch(&vec![true; n], Some(&vec![1; n]), None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<DoubleType>()
                .write_batch(&vec![1.5; n], Some(&vec![1; n]), None)
                .unwrap();
            col.close().unwrap();
            for _ in 0..2 {
                let mut col = rg.next_column().unwrap().unwrap();
                col.typed::<Int32Type>()
                    .write_batch(&vec![7; n], Some(&vec![1; n]), None)
                    .unwrap();
                col.close().unwrap();
            }
            // raw, address.city and tags.list.element: all null.
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&[], Some(&vec![0; n]), None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&[], Some(&vec![0; n]), None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&[], Some(&vec![0; n]), Some(&vec![0; n]))
                .unwrap();
            col.close().unwrap();
            rg.close().unwrap();
        }
        writer.close().unwrap();
        out
    }

    /// The schema of a whole file, read as the driver reads it.
    pub fn read_file(bytes: &[u8]) -> Result<FileSchema> {
        let len = metadata_len(bytes)?;
        let end = bytes.len() - TAIL;
        read_metadata(&bytes[end - len..end], 1000)
    }

    #[test]
    fn maps_types_nullability_and_counts() {
        let schema = read_file(&order_items()).unwrap();
        assert_eq!((schema.row_count, schema.row_groups), (3, 2));
        assert!(schema.created_by.unwrap().starts_with("parquet-rs"));
        let types: Vec<(&str, &str, bool)> = schema
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable))
            .collect();
        assert_eq!(
            types,
            [
                ("id", "bigint", false),
                ("sku", "text", true),
                ("ordered_on", "date", true),
                ("price", "decimal(10,2)", true),
                ("shipped_at", "timestamp(us) with time zone", false),
                ("gift", "boolean", true),
                ("weight", "double", true),
                ("qty", "smallint", true),
                ("code", "unsigned integer", true),
                ("raw", "binary", true),
                ("address", "struct", true),
                ("tags", "list", true),
            ]
        );
        assert_eq!(schema.columns[11].ordinal, 12);
    }

    #[test]
    fn folds_statistics_over_row_groups() {
        let schema = read_file(&order_items()).unwrap();
        let props = |name: &str| {
            schema
                .columns
                .iter()
                .find(|c| c.name == name)
                .unwrap()
                .properties
                .clone()
        };
        let id = props("id");
        assert_eq!((id["min"].clone(), id["max"].clone()), (json!(1), json!(3)));
        assert_eq!(id["null_count"], json!(0));
        let sku = props("sku");
        assert_eq!(
            (sku["min"].clone(), sku["max"].clone()),
            (json!("A-1"), json!("Z-9"))
        );
        assert_eq!(sku["null_count"], json!(1));
        let day = props("ordered_on");
        assert_eq!(day["min"], json!("2024-10-04"));
        assert_eq!(day["max"], json!("2025-11-08"));
        assert_eq!(props("shipped_at")["min"], json!("2025-12-06T05:46:40"));
        // Decimals and unsigned integers would read wrongly: no min/max.
        assert!(!props("price").contains_key("min"));
        assert!(!props("code").contains_key("min"));
        assert_eq!(props("price")["null_count"], json!(0));
        // Nested fields carry no statistics.
        assert!(props("address").is_empty());
    }

    /// One text column with `values`, statistics truncated to `truncate`.
    fn names(values: &[&str], truncate: Option<usize>) -> Vec<u8> {
        let schema = parse_message_type("message t { required binary name (STRING); }").unwrap();
        let props = WriterProperties::builder()
            .set_statistics_truncate_length(truncate)
            .build();
        let mut out = Vec::new();
        let mut writer =
            SerializedFileWriter::new(&mut out, Arc::new(schema), Arc::new(props)).unwrap();
        let mut rg = writer.next_row_group().unwrap();
        let mut col = rg.next_column().unwrap().unwrap();
        let vals: Vec<ByteArray> = values.iter().map(|v| ByteArray::from(*v)).collect();
        col.typed::<ByteArrayType>()
            .write_batch(&vals, None, None)
            .unwrap();
        col.close().unwrap();
        rg.close().unwrap();
        writer.close().unwrap();
        out
    }

    #[test]
    fn truncated_text_bounds_are_not_shown_as_values() {
        let values = ["acme anvil deluxe", "acme rocket skates"];
        let exact = read_file(&names(&values, None)).unwrap();
        assert_eq!(
            exact.columns[0].properties["min"],
            json!("acme anvil deluxe")
        );
        // Truncated to 4 bytes the writer stores "acme" and "acmf": bounds, not values.
        let cut = read_file(&names(&values, Some(4))).unwrap();
        let props = &cut.columns[0].properties;
        assert!(
            !props.contains_key("min") && !props.contains_key("max"),
            "{props:?}"
        );
        assert_eq!(props["null_count"], json!(0));
    }

    #[test]
    fn refuses_what_is_not_a_readable_footer() {
        assert!(
            metadata_len(b"PAR")
                .unwrap_err()
                .to_string()
                .contains("shorter")
        );
        let err = metadata_len(b"\0\0\0\0PAR2").unwrap_err().to_string();
        assert!(err.contains("not a Parquet file"), "{err}");
        let err = metadata_len(b"\0\x02\0\0PARE").unwrap_err().to_string();
        assert!(err.contains("encrypted"), "{err}");
        let err = metadata_len(b"\0\0\0\x7fPAR1").unwrap_err().to_string();
        assert!(err.contains("MiB"), "{err}");
        let err = read_metadata(b"garbage", 10).unwrap_err().to_string();
        assert!(err.contains("cannot be read"), "{err}");
        let bytes = order_items();
        let len = metadata_len(&bytes).unwrap();
        let end = bytes.len() - TAIL;
        let err = read_metadata(&bytes[end - len..end], 5)
            .unwrap_err()
            .to_string();
        assert!(err.contains("more than the 5"), "{err}");
    }
}
