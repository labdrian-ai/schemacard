//! Columns of a CSV file, inferred from a bounded head of it.
//!
//! Only the first [`MAX_HEAD`] bytes (and at most [`MAX_ROWS`] rows) are
//! read, so every statistic comes from that sample and says so. Types are
//! inferred conservatively: a column is text unless every non-empty value
//! of the sample fits a narrower type.

use std::collections::HashSet;
use std::io::Read;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::model::{Column, Properties};

/// The most bytes read from the start of a file (compressed bytes for
/// gzip), and the most kept once inflated.
pub const MAX_HEAD: usize = 1 << 20;
/// The most data rows sampled.
pub const MAX_ROWS: usize = 10_000;
const DELIMITERS: [u8; 4] = *b",;\t|";
/// Lines looked at to choose the delimiter.
const PROBE_LINES: usize = 50;
const MAX_STAT_CHARS: usize = 200;

#[derive(Debug, PartialEq)]
pub struct CsvSchema {
    pub columns: Vec<Column>,
    pub delimiter: char,
    pub header: bool,
    /// Data rows in the sample.
    pub sampled_rows: usize,
    /// Whether the sample is the whole file.
    pub whole_file: bool,
}

/// Infers the columns of a file from `head`, its first bytes. `cut` says
/// the head stops before the end of the file; `gzip` that it is gzip
/// compressed; `tab` that the delimiter is a tab (`.tsv`).
pub fn infer(
    head: &[u8],
    cut: bool,
    gzip: bool,
    tab: bool,
    max_columns: usize,
) -> Result<CsvSchema> {
    let (text, cut) = if gzip {
        inflate(head, cut)?
    } else {
        (head.to_vec(), cut)
    };
    let text = complete_lines(text, cut)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

    let delimiter = if tab { b'\t' } else { pick_delimiter(text) };
    let mut reader = ::csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut more_rows = false;
    for record in reader.records() {
        let record = record.map_err(|e| anyhow!("the CSV cannot be parsed: {e}"))?;
        // One more than the sample: the header may take one.
        if rows.len() > MAX_ROWS {
            more_rows = true;
            break;
        }
        rows.push(record.iter().map(String::from).collect());
    }
    rows.retain(|r| !(r.len() == 1 && r[0].is_empty()));
    if rows.is_empty() {
        bail!("the CSV has no rows");
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width > max_columns {
        bail!("the CSV has {width} columns, more than the {max_columns} read");
    }

    let header = has_header(&rows, width);
    let data: &[Vec<String>] = if header { &rows[1..] } else { &rows };
    // Without a header the extra row read is data left out of the sample.
    let more_rows = more_rows || data.len() > MAX_ROWS;
    let data = &data[..data.len().min(MAX_ROWS)];
    let names = column_names(header.then(|| rows[0].as_slice()), width);
    let columns = names
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let values: Vec<&str> = data
                .iter()
                .map(|r| r.get(i).map(String::as_str).unwrap_or(""))
                .collect();
            let kind = column_kind(&values);
            Column {
                name,
                data_type: kind.name().to_string(),
                // A CSV declares nothing; a value may be empty anywhere.
                nullable: true,
                default: None,
                ordinal: i as i64 + 1,
                properties: sample_stats(&values, kind),
            }
        })
        .collect();
    Ok(CsvSchema {
        columns,
        delimiter: delimiter as char,
        header,
        sampled_rows: data.len(),
        whole_file: !cut && !more_rows,
    })
}

/// Inflates a gzip head, keeping at most [`MAX_HEAD`] bytes. A stream cut
/// by the byte range ends where its data ends.
fn inflate(head: &[u8], cut: bool) -> Result<(Vec<u8>, bool)> {
    let mut decoder = flate2::read::MultiGzDecoder::new(head);
    let mut out = Vec::new();
    let mut buf = [0u8; 16 << 10];
    loop {
        match decoder.read(&mut buf) {
            Ok(0) => return Ok((out, cut)),
            Ok(n) => {
                let room = MAX_HEAD - out.len();
                if n >= room {
                    out.extend_from_slice(&buf[..room]);
                    return Ok((out, true));
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if cut && e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok((out, true));
            }
            Err(_) if out.is_empty() => bail!("the file is not gzip data"),
            Err(_) => bail!("the gzip data is corrupt"),
        }
    }
}

/// The head as text, without the last line when the head was cut.
fn complete_lines(mut bytes: Vec<u8>, cut: bool) -> Result<String> {
    if cut {
        match bytes.iter().rposition(|&b| b == b'\n') {
            Some(end) => bytes.truncate(end + 1),
            None => bail!(
                "the first line is longer than the {} KiB read",
                MAX_HEAD >> 10
            ),
        }
    }
    String::from_utf8(bytes).map_err(|_| anyhow!("the file is not UTF-8 text"))
}

/// The delimiter that splits the first lines into the same number of
/// fields, more than one, most often; `,` when none does.
fn pick_delimiter(text: &str) -> u8 {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(PROBE_LINES)
        .collect();
    let joined = lines.join("\n");
    let mut best = (0usize, 0usize, b',');
    for d in DELIMITERS {
        let mut reader = ::csv::ReaderBuilder::new()
            .delimiter(d)
            .has_headers(false)
            .flexible(true)
            .from_reader(joined.as_bytes());
        let counts: Vec<usize> = reader
            .records()
            .map_while(|r| r.ok())
            .map(|r| r.len())
            .collect();
        let Some(&first) = counts.first() else {
            continue;
        };
        if first < 2 {
            continue;
        }
        let agreeing = counts.iter().filter(|&&c| c == first).count();
        if (agreeing, first) > (best.0, best.1) {
            best = (agreeing, first, d);
        }
    }
    best.2
}

/// A header is a first row of distinct, non-empty texts, when some column
/// below it is not text, or when every column is text.
fn has_header(rows: &[Vec<String>], width: usize) -> bool {
    let first = &rows[0];
    let mut seen = HashSet::new();
    if first.len() != width
        || first
            .iter()
            .any(|f| f.trim().is_empty() || !seen.insert(f.trim().to_lowercase()))
    {
        return false;
    }
    if first.iter().any(|f| Kind::of(f.trim()) != Kind::Text) {
        return false;
    }
    let below = &rows[1..];
    if below.is_empty() {
        return true;
    }
    let kinds: Vec<Kind> = (0..width)
        .map(|i| {
            let values: Vec<&str> = below
                .iter()
                .map(|r| r.get(i).map(String::as_str).unwrap_or(""))
                .collect();
            column_kind(&values)
        })
        .collect();
    kinds.iter().any(|k| *k != Kind::Text) || kinds.iter().all(|k| *k == Kind::Text)
}

fn column_names(header: Option<&[String]>, width: usize) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(width);
    for i in 0..width {
        let base = header
            .and_then(|h| h.get(i))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("column_{}", i + 1));
        let mut name = base.clone();
        let mut n = 2;
        while names.iter().any(|seen| seen.eq_ignore_ascii_case(&name)) {
            name = format!("{base}_{n}");
            n += 1;
        }
        names.push(name);
    }
    names
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Empty,
    Boolean,
    Integer,
    Float,
    Date,
    Timestamp,
    Text,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Boolean => "boolean",
            Kind::Integer => "integer",
            Kind::Float => "float",
            Kind::Date => "date",
            Kind::Timestamp => "timestamp",
            Kind::Empty | Kind::Text => "text",
        }
    }

    /// The narrowest type of one trimmed value.
    fn of(v: &str) -> Kind {
        if v.is_empty() {
            return Kind::Empty;
        }
        if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
            return Kind::Boolean;
        }
        let digits = v.strip_prefix('-').unwrap_or(v);
        // A leading zero (zip codes, ids) keeps the value text.
        let leading_zero = digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.");
        if !leading_zero && digits.bytes().all(|b| b.is_ascii_digit()) && v.parse::<i64>().is_ok() {
            return Kind::Integer;
        }
        // A float has a point or an exponent: digits alone too long for an
        // integer stay text rather than lose precision.
        if !leading_zero
            && digits.contains(['.', 'e', 'E'])
            && digits
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_digit() || b == b'.')
            && digits
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'-' | b'+'))
            && v.parse::<f64>().is_ok_and(f64::is_finite)
        {
            return Kind::Float;
        }
        if is_date(v) {
            return Kind::Date;
        }
        if is_timestamp(v) {
            return Kind::Timestamp;
        }
        Kind::Text
    }

    fn merge(self, other: Kind) -> Kind {
        use Kind::*;
        match (self, other) {
            (a, b) if a == b => a,
            (Empty, k) | (k, Empty) => k,
            (Integer, Float) | (Float, Integer) => Float,
            (Date, Timestamp) | (Timestamp, Date) => Timestamp,
            _ => Text,
        }
    }
}

fn column_kind(values: &[&str]) -> Kind {
    values
        .iter()
        .map(|v| Kind::of(v.trim()))
        .fold(Kind::Empty, Kind::merge)
}

/// `YYYY-MM-DD` with a real month and day.
fn is_date(v: &str) -> bool {
    let b = v.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !(digits(0..4) && digits(5..7) && digits(8..10))
    {
        return false;
    }
    let num = |r: std::ops::Range<usize>| v.get(r).and_then(|s| s.parse::<u32>().ok());
    let (Some(y), Some(m), Some(d)) = (num(0..4), num(5..7), num(8..10)) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&d)
}

/// A date, `T` or a space, `HH:MM[:SS[.fraction]]`, and an optional `Z` or
/// `±HH:MM` offset.
fn is_timestamp(v: &str) -> bool {
    // `get` and not `[..10]`: byte 10 may fall inside a character.
    if v.len() < 16 || !v.get(..10).is_some_and(is_date) || !matches!(v.as_bytes()[10], b'T' | b' ')
    {
        return false;
    }
    let rest = &v[11..];
    let (time, zone) = match rest.find(['Z', '+', '-']) {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let zone_ok = zone.is_empty()
        || zone == "Z"
        || (zone.len() == 6
            && zone.as_bytes()[3] == b':'
            && zone[1..3].parse::<u32>().is_ok_and(|h| h <= 14)
            && zone[4..].parse::<u32>().is_ok_and(|m| m < 60));
    let (hms, fraction) = time.split_once('.').unwrap_or((time, ""));
    let parts: Vec<&str> = hms.split(':').collect();
    let two = |s: &str, max: u32| s.len() == 2 && s.parse::<u32>().is_ok_and(|n| n <= max);
    let time_ok = match parts.as_slice() {
        [h, m] => two(h, 23) && two(m, 59) && fraction.is_empty(),
        [h, m, s] => two(h, 23) && two(m, 59) && two(s, 60),
        _ => false,
    };
    zone_ok && time_ok && fraction.bytes().all(|b| b.is_ascii_digit())
}

/// Null count, distinct count and min/max of a column's sample.
fn sample_stats(values: &[&str], kind: Kind) -> Properties {
    let mut out = Properties::new();
    let present: Vec<&str> = values
        .iter()
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .collect();
    out.insert("null_count".into(), json!(values.len() - present.len()));
    let distinct: HashSet<&str> = present.iter().copied().collect();
    out.insert("distinct_count".into(), json!(distinct.len()));
    let range: Option<(Value, Value)> = match kind {
        Kind::Integer => {
            let nums = present.iter().filter_map(|v| v.parse::<i64>().ok());
            nums.clone()
                .min()
                .zip(nums.max())
                .map(|(a, b)| (json!(a), json!(b)))
        }
        Kind::Float => {
            let nums: Vec<f64> = present.iter().filter_map(|v| v.parse().ok()).collect();
            let lo = nums.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            (!nums.is_empty()).then(|| (json!(lo), json!(hi)))
        }
        // ISO dates sort as text; timestamps only when none has an offset.
        Kind::Date => text_range(&present),
        Kind::Timestamp
            if present
                .iter()
                .all(|v| !v.get(11..).unwrap_or("").contains(['Z', '+', '-'])) =>
        {
            text_range(&present)
        }
        _ => None,
    };
    if let Some((lo, hi)) = range {
        out.insert("min".into(), lo);
        out.insert("max".into(), hi);
    }
    out
}

fn text_range(values: &[&str]) -> Option<(Value, Value)> {
    let lo = values.iter().min()?;
    let hi = values.iter().max()?;
    (lo.len() <= MAX_STAT_CHARS && hi.len() <= MAX_STAT_CHARS).then(|| (json!(lo), json!(hi)))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const CUSTOMERS: &str = "id,email,signed_up,vip,balance,zip,last_seen\n\
        1,ana@acme.test,2026-01-05,true,10.5,02134,2026-02-01 10:00:00\n\
        2,ben@acme.test,2026-03-09,false,0,10001,2026-02-01T11:30\n\
        3,,2026-03-09,FALSE,-3.25,94105,\n";

    fn schema(text: &str) -> CsvSchema {
        infer(text.as_bytes(), false, false, false, 100).unwrap()
    }

    fn types(s: &CsvSchema) -> Vec<(&str, &str)> {
        s.columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect()
    }

    #[test]
    fn infers_types_conservatively() {
        let s = schema(CUSTOMERS);
        assert!(s.header);
        assert_eq!(s.delimiter, ',');
        assert_eq!((s.sampled_rows, s.whole_file), (3, true));
        assert_eq!(
            types(&s),
            [
                ("id", "integer"),
                ("email", "text"),
                ("signed_up", "date"),
                ("vip", "boolean"),
                ("balance", "float"),
                ("zip", "text"),
                ("last_seen", "timestamp"),
            ]
        );
        assert!(s.columns.iter().all(|c| c.nullable));
    }

    #[test]
    fn reports_sample_stats() {
        let s = schema(CUSTOMERS);
        let p = |i: usize| s.columns[i].properties.clone();
        assert_eq!(p(0)["min"], json!(1));
        assert_eq!(p(0)["max"], json!(3));
        assert_eq!(p(0)["distinct_count"], json!(3));
        assert_eq!(p(1)["null_count"], json!(1));
        assert!(!p(1).contains_key("min"));
        assert_eq!(p(2)["distinct_count"], json!(2));
        assert_eq!(p(2)["min"], json!("2026-01-05"));
        assert_eq!(p(4)["min"], json!(-3.25));
        assert_eq!(p(4)["max"], json!(10.5));
        assert_eq!(p(6)["max"], json!("2026-02-01T11:30"));
    }

    #[test]
    fn detects_delimiters_and_missing_headers() {
        let s = schema("1;2.5;x\n2;3;y\n");
        assert_eq!(s.delimiter, ';');
        assert!(!s.header);
        assert_eq!(
            types(&s),
            [
                ("column_1", "integer"),
                ("column_2", "float"),
                ("column_3", "text")
            ]
        );
        let s = schema("a|b\n1|2\n");
        assert_eq!((s.delimiter, s.header), ('|', true));
        // All text: a first row of distinct names is a header.
        let s = schema("name,city\nana,rome\nben,oslo\n");
        assert!(s.header);
        // A repeated or empty name is not a header.
        assert!(!schema("x,x\n1,2\n").header);
        let tsv = infer(b"sku\tqty\nA,1\t2\n", false, false, true, 10).unwrap();
        assert_eq!(types(&tsv), [("sku", "text"), ("qty", "integer")]);
    }

    #[test]
    fn names_are_unique_and_short_rows_are_null() {
        let s = schema("id,Id,\n1,2,3\n4\n");
        let names: Vec<&str> = s.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["column_1", "column_2", "column_3"]);
        // Names repeated in another case are not a header either.
        assert!(!schema("id,ID,note\n1,2,x\n").header);
        let s = schema("id,code,note\n1,2,x\n4\n");
        assert_eq!(s.columns[2].properties["null_count"], json!(1));
        assert_eq!(s.columns[1].properties["null_count"], json!(1));
    }

    #[test]
    fn a_cut_head_drops_its_last_line() {
        let s = infer(b"id,name\n1,ana\n2,be", true, false, false, 10).unwrap();
        assert_eq!((s.sampled_rows, s.whole_file), (1, false));
        let err = infer(b"id,name,1,2,3", true, false, false, 10).unwrap_err();
        assert!(err.to_string().contains("first line"), "{err}");
    }

    #[test]
    fn reads_gzip_even_when_cut() {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut text = String::from("id,total\n");
        for i in 0..2000 {
            text.push_str(&format!("{i},{}.5\n", i * 3));
        }
        gz.write_all(text.as_bytes()).unwrap();
        let bytes = gz.finish().unwrap();
        let whole = infer(&bytes, false, true, false, 10).unwrap();
        assert_eq!((whole.sampled_rows, whole.whole_file), (2000, true));
        let cut = infer(&bytes[..bytes.len() / 2], true, true, false, 10).unwrap();
        assert!(!cut.whole_file && cut.sampled_rows > 0 && cut.sampled_rows < 2000);
        assert_eq!(types(&cut), [("id", "integer"), ("total", "float")]);
        let err = infer(b"plain,text\n", false, true, false, 10).unwrap_err();
        assert!(err.to_string().contains("gzip"), "{err}");
    }

    #[test]
    fn a_headerless_file_one_row_over_the_sample_is_not_whole() {
        let mut text = String::new();
        for i in 0..=MAX_ROWS {
            text.push_str(&format!("{i}\n"));
        }
        let s = schema(&text);
        assert!(!s.header);
        assert_eq!((s.sampled_rows, s.whole_file), (MAX_ROWS, false));
        // Exactly the sample: the whole file.
        let s = schema(&text[..text.rfind(&format!("{MAX_ROWS}\n")).unwrap()]);
        assert_eq!((s.sampled_rows, s.whole_file), (MAX_ROWS, true));
    }

    #[test]
    fn refusals() {
        assert!(infer(b"\xff\xfe,x\n", false, false, false, 10).is_err());
        assert!(
            infer(b"\n\n", false, false, false, 10)
                .unwrap_err()
                .to_string()
                .contains("no rows")
        );
        let err = infer(b"a,b,c\n", false, false, false, 2)
            .unwrap_err()
            .to_string();
        assert!(err.contains("more than the 2"), "{err}");
    }

    #[test]
    fn value_kinds() {
        for (v, k) in [
            ("42", Kind::Integer),
            ("-7", Kind::Integer),
            ("007", Kind::Text),
            ("0", Kind::Integer),
            ("0.5", Kind::Float),
            ("1e3", Kind::Float),
            ("NaN", Kind::Text),
            ("inf", Kind::Text),
            ("2024-02-29", Kind::Date),
            ("2023-02-29", Kind::Text),
            ("2024-13-01", Kind::Text),
            ("2024-01-01T23:59:59.123Z", Kind::Timestamp),
            ("2024-01-01 08:00+02:00", Kind::Timestamp),
            ("2024-01-01 25:00", Kind::Text),
            ("99999999999999999999", Kind::Text),
            ("True", Kind::Boolean),
            ("2024-+1-+5", Kind::Text),
            ("+024-01-05", Kind::Text),
            // Byte 10 inside 'ó': must not panic.
            ("Descripción larga", Kind::Text),
            ("2024-01-0ó 10:00", Kind::Text),
        ] {
            assert_eq!(Kind::of(v), k, "{v}");
        }
    }
}
