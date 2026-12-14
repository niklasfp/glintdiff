//! Pure-Rust RFC 4180 CSV/TSV parser and table preview model shared by both frontends.
//!
//! Parsing is strictly bounded by file size ([`MAX_TABLE_PREVIEW_BYTES`]), row count
//! ([`MAX_TABLE_ROWS`]), column count ([`MAX_TABLE_COLS`]), and per-cell length
//! ([`MAX_CELL_BYTES`]). Formulas (`=SUM(...)`, `+`, `-`, `@`) are never interpreted: every cell
//! is stored and shown as literal text.

use std::borrow::Cow;

use crate::preview::{MAX_TABLE_PREVIEW_BYTES, TableFormat, format_byte_size};

/// Most data rows kept in a table preview (excluding the header row).
pub const MAX_TABLE_ROWS: usize = 10_000;

/// Most columns kept in a table preview.
pub const MAX_TABLE_COLS: usize = 200;

/// Most bytes kept for a single cell value.
pub const MAX_CELL_BYTES: usize = 16 * 1024;

/// Narrowest column width reported in [`TablePreview::col_widths`], in characters.
pub const MIN_COL_CHARS: usize = 4;

/// Widest column width reported in [`TablePreview::col_widths`], in characters.
pub const MAX_COL_CHARS: usize = 40;

/// Sample wide CSV dataset used by the headless `preview-csv` scenes in both apps.
#[doc(hidden)]
pub const SAMPLE_CSV_PREVIEW: &str = "\
service,region,owner,status,requests_per_sec,p50_ms,p99_ms,error_rate,notes\n\
gateway,us-east-1,acme/edge,healthy,14250,4.2,14.8,0.02%,\"Primary ingress, TLS 1.3\"\n\
auth-api,us-east-1,acme/identity,healthy,8910,6.1,21.4,0.01%,\"Token issuer & JWKS cache\"\n\
ingest-worker,eu-west-1,acme/data,healthy,22400,9.5,38.2,0.04%,\"Batch size 500\nAuto-scaled\"\n\
billing-sync,us-west-2,acme/finance,degraded,1180,18.4,94.6,0.31%,\"Retry queue elevated (PROJ-1234)\"\n\
search-index,eu-central-1,acme/search,healthy,6340,11.0,42.0,0.03%,\"Quoted \"\"strict\"\" tokenizer\"\n\
notify-mail,us-east-1,acme/comms,healthy,3120,7.8,29.1,0.00%,SMTP relay pool\n\
audit-export,ap-south-1,acme/security,healthy,940,15.2,55.3,0.01%,\"=SUM(E2:E8) kept literal\"\n\
media-thumb,us-west-2,acme/media,healthy,4820,12.6,47.9,0.05%,Bounded decode pipeline\n\
webhooks,eu-west-1,acme/platform,healthy,5290,8.3,31.5,0.08%,Exponential backoff enabled\n\
scheduler,us-east-1,acme/platform,healthy,610,3.1,11.2,0.00%,Cron & delayed jobs\n\
feature-flags,eu-central-1,acme/core,healthy,19800,1.4,5.6,0.00%,In-memory rule snapshot\n\
metrics-agg,us-west-2,acme/observability,healthy,31500,5.9,19.7,0.02%,10s rollup window\n";

/// A parsed CSV or TSV table ready for either frontend to render.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TablePreview {
    pub format: TableFormat,
    /// First record of the file, padded with `""` to the widest kept row.
    pub headers: Vec<String>,
    /// Data rows after the header, each padded with `""` to `headers.len()`.
    pub rows: Vec<Vec<String>>,
    /// Suggested character width per column (clamped to [`MIN_COL_CHARS`]..=[`MAX_COL_CHARS`]).
    pub col_widths: Vec<usize>,
    /// Whether every non-empty sampled data cell in each column looks numeric.
    pub col_numeric: Vec<bool>,
    /// Whether the file had more data rows than [`MAX_TABLE_ROWS`].
    pub truncated_rows: bool,
    /// Whether at least one row had more columns than [`MAX_TABLE_COLS`].
    pub truncated_cols: bool,
    /// Whether at least one cell exceeded [`MAX_CELL_BYTES`].
    pub truncated_cells: bool,
}

impl TablePreview {
    /// Whether the file held no records at all.
    pub fn is_empty(&self) -> bool {
        self.headers.is_empty() && self.rows.is_empty()
    }

    pub fn column_count(&self) -> usize {
        self.headers.len()
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// One-line summary shown above the table: `CSV · 42 rows × 6 columns`.
    pub fn summary(&self) -> String {
        if self.is_empty() {
            return format!("{} · empty", self.format.label());
        }
        let rows_num = format_count(self.rows.len());
        let rows_suffix = if self.truncated_rows { "+" } else { "" };
        let rows_word = if self.rows.len() == 1 && !self.truncated_rows {
            "row"
        } else {
            "rows"
        };
        let cols_num = format_count(self.headers.len());
        let cols_suffix = if self.truncated_cols { "+" } else { "" };
        let cols_word = if self.headers.len() == 1 && !self.truncated_cols {
            "column"
        } else {
            "columns"
        };
        format!(
            "{} · {rows_num}{rows_suffix} {rows_word} × {cols_num}{cols_suffix} {cols_word}",
            self.format.label()
        )
    }

    /// A sentence naming what was cut when any cap fired, or `None` when the whole file is shown.
    pub fn truncation_notice(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.truncated_rows {
            parts.push(format!("first {} rows", format_count(MAX_TABLE_ROWS)));
        }
        if self.truncated_cols {
            parts.push(format!("first {} columns", format_count(MAX_TABLE_COLS)));
        }
        if self.truncated_cells {
            parts.push("long cells trimmed".to_string());
        }
        if parts.is_empty() {
            return None;
        }
        Some(format!(
            "Showing {} (preview limit reached); press M for Source.",
            parts.join(", ")
        ))
    }
}

/// Validates that `source` parses as `format` within the preview caps, without allocating the
/// full table. Uses the exact same scanner as [`parse_table`].
pub fn validate_table(source: &str, format: TableFormat) -> Result<(), String> {
    scan_table(source, format, false).map(|_| ())
}

/// Parses `source` as a CSV or TSV table, padding ragged rows to a uniform column count and
/// enforcing [`MAX_TABLE_PREVIEW_BYTES`], [`MAX_TABLE_ROWS`], [`MAX_TABLE_COLS`], and
/// [`MAX_CELL_BYTES`].
pub fn parse_table(source: &str, format: TableFormat) -> Result<TablePreview, String> {
    scan_table(source, format, true)
}

fn scan_table(source: &str, format: TableFormat, collect: bool) -> Result<TablePreview, String> {
    if source.len() > MAX_TABLE_PREVIEW_BYTES {
        return Err(format!(
            "{} is {}; previews are limited to {}",
            format.label(),
            format_byte_size(source.len() as u64),
            format_byte_size(MAX_TABLE_PREVIEW_BYTES as u64)
        ));
    }

    // Strip an optional UTF-8 BOM so it does not stick to the first header cell.
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    if text.is_empty() {
        return Ok(TablePreview {
            format,
            headers: Vec::new(),
            rows: Vec::new(),
            col_widths: Vec::new(),
            col_numeric: Vec::new(),
            truncated_rows: false,
            truncated_cols: false,
            truncated_cells: false,
        });
    }

    let delim = format.delimiter();
    let strict_unquoted_quotes = format == TableFormat::Csv;
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut line: usize = 1;

    let mut headers: Vec<String> = Vec::new();
    let mut has_header = false;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut data_row_count: usize = 0;
    let mut max_cols: usize = 0;
    let mut truncated_rows = false;
    let mut truncated_cols = false;
    let mut truncated_cells = false;

    while i < bytes.len() {
        if has_header && data_row_count >= MAX_TABLE_ROWS {
            truncated_rows = true;
            break;
        }

        let mut record: Vec<String> = if collect {
            Vec::with_capacity(max_cols.min(MAX_TABLE_COLS))
        } else {
            Vec::new()
        };
        let mut col_idx: usize = 0;

        loop {
            let keep_field = collect && col_idx < MAX_TABLE_COLS;
            let mut field = String::new();
            let mut cell_full = false;

            if i < bytes.len() && bytes[i] == b'"' {
                // Quoted field: `""` is an escaped literal quote, newlines are preserved.
                let start_line = line;
                i += 1;
                let mut closed = false;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            if keep_field {
                                push_capped(&mut field, '"', &mut cell_full, &mut truncated_cells);
                            }
                            i += 2;
                        } else {
                            i += 1;
                            closed = true;
                            break;
                        }
                    } else if b == b'\r' {
                        if bytes.get(i + 1) == Some(&b'\n') {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        line += 1;
                        if keep_field {
                            push_capped(&mut field, '\n', &mut cell_full, &mut truncated_cells);
                        }
                    } else if b == b'\n' {
                        i += 1;
                        line += 1;
                        if keep_field {
                            push_capped(&mut field, '\n', &mut cell_full, &mut truncated_cells);
                        }
                    } else {
                        let ch = text[i..].chars().next().unwrap_or('\u{fffd}');
                        i += ch.len_utf8();
                        if keep_field {
                            push_capped(&mut field, ch, &mut cell_full, &mut truncated_cells);
                        }
                    }
                }
                if !closed {
                    return Err(format!(
                        "unclosed quoted field starting on line {start_line}"
                    ));
                }
                // After a closing quote, only the delimiter, a line break, or EOF may follow.
                if i < bytes.len() && bytes[i] != delim && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    return Err(format!(
                        "unexpected character after closing quote on line {line}"
                    ));
                }
            } else {
                // Unquoted field: read up to delimiter, newline, or EOF.
                let start = i;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == delim || b == b'\n' || b == b'\r' {
                        break;
                    }
                    if b == b'"' && strict_unquoted_quotes {
                        return Err(format!("unexpected quote in unquoted field on line {line}"));
                    }
                    i += 1;
                }
                if keep_field {
                    let slice = &text[start..i];
                    if slice.len() > MAX_CELL_BYTES {
                        let cut = floor_char_boundary(slice, MAX_CELL_BYTES);
                        field.push_str(&slice[..cut]);
                        truncated_cells = true;
                    } else {
                        field.push_str(slice);
                    }
                }
            }

            if col_idx < MAX_TABLE_COLS {
                if collect {
                    record.push(field);
                }
            } else {
                truncated_cols = true;
            }
            col_idx += 1;

            if i < bytes.len() && bytes[i] == delim {
                i += 1;
                continue;
            }
            if i < bytes.len() && bytes[i] == b'\r' {
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                line += 1;
            } else if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
                line += 1;
            }
            break;
        }

        let kept_cols = col_idx.min(MAX_TABLE_COLS);
        max_cols = max_cols.max(kept_cols);
        if !has_header {
            has_header = true;
            if collect {
                headers = record;
            }
        } else {
            data_row_count += 1;
            if collect {
                rows.push(record);
            }
        }
    }

    if !collect {
        return Ok(TablePreview {
            format,
            headers: Vec::new(),
            rows: Vec::new(),
            col_widths: Vec::new(),
            col_numeric: Vec::new(),
            truncated_rows,
            truncated_cols,
            truncated_cells,
        });
    }

    // Pad ragged header and data rows so every row has `max_cols` cells.
    if headers.len() < max_cols {
        headers.resize(max_cols, String::new());
    }
    for row in &mut rows {
        if row.len() < max_cols {
            row.resize(max_cols, String::new());
        }
    }

    let mut col_widths = vec![MIN_COL_CHARS; max_cols];
    for (c, head) in headers.iter().enumerate() {
        let len = display_cell(head).chars().count();
        col_widths[c] = col_widths[c].max(len).min(MAX_COL_CHARS);
    }

    let mut seen_non_empty = vec![false; max_cols];
    let mut all_numeric = vec![true; max_cols];
    for row in &rows {
        for (c, cell) in row.iter().enumerate() {
            let shown = display_cell(cell);
            let len = shown.chars().count();
            if len > col_widths[c] {
                col_widths[c] = len.min(MAX_COL_CHARS);
            }
            let trimmed = cell.trim();
            if !trimmed.is_empty() {
                seen_non_empty[c] = true;
                if all_numeric[c] && !looks_numeric(trimmed) {
                    all_numeric[c] = false;
                }
            }
        }
    }
    let col_numeric = seen_non_empty
        .into_iter()
        .zip(all_numeric)
        .map(|(seen, num)| seen && num)
        .collect();

    Ok(TablePreview {
        format,
        headers,
        rows,
        col_widths,
        col_numeric,
        truncated_rows,
        truncated_cols,
        truncated_cells,
    })
}

/// Formats a raw cell value for single-line table display: embedded newlines become ` ↵ ` and
/// tabs become spaces. Other control characters are removed. Never evaluates formulas.
pub fn display_cell(raw: &str) -> Cow<'_, str> {
    if !raw.chars().any(char::is_control) {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len() + 4);
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(" ↵ ");
            }
            '\n' => out.push_str(" ↵ "),
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Whether `trimmed` looks like a numeric value (integer, decimal, signed, currency, or percent),
/// used only for column alignment.
pub fn looks_numeric(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.len() > 32 {
        return false;
    }
    let s = trimmed
        .strip_prefix(['+', '-'])
        .unwrap_or(trimmed)
        .trim_start_matches(['$', '€', '£', '¥']);
    let s = s.strip_suffix('%').unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let mut digits = 0usize;
    let mut dots = 0usize;
    for b in s.bytes() {
        match b {
            b'0'..=b'9' => digits += 1,
            b'.' => {
                dots += 1;
                if dots > 1 {
                    return false;
                }
            }
            b',' | b'_' => {}
            _ => return false,
        }
    }
    digits > 0
}

fn push_capped(buf: &mut String, ch: char, cell_full: &mut bool, truncated: &mut bool) {
    if *cell_full {
        return;
    }
    if buf.len() + ch.len_utf8() <= MAX_CELL_BYTES {
        buf.push(ch);
    } else {
        *cell_full = true;
        *truncated = true;
    }
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_fields_embedded_newlines_and_escaped_quotes() {
        let csv = "name,notes,score\r\n\"Ada, Lovelace\",\"Line 1\nLine 2\",98.5\r\n\"Bob \"\"The Builder\"\"\",\"Quoted \"\"text\"\"\r\nnext\",42\r\n";
        let table = parse_table(csv, TableFormat::Csv).expect("valid CSV");
        assert_eq!(table.headers, vec!["name", "notes", "score"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(
            table.rows[0],
            vec!["Ada, Lovelace", "Line 1\nLine 2", "98.5"]
        );
        assert_eq!(
            table.rows[1],
            vec!["Bob \"The Builder\"", "Quoted \"text\"\nnext", "42"]
        );
        assert_eq!(table.col_numeric, vec![false, false, true]);
        assert_eq!(display_cell(&table.rows[0][1]), "Line 1 ↵ Line 2");
        assert_eq!(table.truncation_notice(), None);
    }

    #[test]
    fn pads_ragged_rows_to_widest_row() {
        let csv = "a,b\n1,2,3,4\n5\n";
        let table = parse_table(csv, TableFormat::Csv).expect("ragged CSV");
        assert_eq!(table.column_count(), 4);
        assert_eq!(table.headers, vec!["a", "b", "", ""]);
        assert_eq!(table.rows[0], vec!["1", "2", "3", "4"]);
        assert_eq!(table.rows[1], vec!["5", "", "", ""]);
    }

    #[test]
    fn parses_empty_and_bom_files() {
        let empty = parse_table("", TableFormat::Csv).expect("empty CSV");
        assert!(empty.is_empty());
        assert_eq!(empty.summary(), "CSV · empty");

        let bom = parse_table("\u{feff}id\tstatus\n1\topen\n", TableFormat::Tsv).expect("BOM TSV");
        assert_eq!(bom.headers, vec!["id", "status"]);
        assert_eq!(bom.rows, vec![vec!["1", "open"]]);
    }

    #[test]
    fn keeps_formulas_literal_without_interpretation() {
        let csv = "expr,other\n=SUM(A1:A2),+1-2\n@cmd,-cmd\n";
        let table = parse_table(csv, TableFormat::Csv).expect("formula CSV");
        assert_eq!(table.rows[0], vec!["=SUM(A1:A2)", "+1-2"]);
        assert_eq!(table.rows[1], vec!["@cmd", "-cmd"]);
    }

    #[test]
    fn parses_tsv_with_tabs_and_literal_quotes_in_unquoted_fields() {
        let tsv =
            "service\tmessage\tlatency_ms\napi\tHe said \"ok\"\t12\nworker\t\"quoted\tcell\"\t45\n";
        let table = parse_table(tsv, TableFormat::Tsv).expect("valid TSV");
        assert_eq!(table.headers, vec!["service", "message", "latency_ms"]);
        assert_eq!(table.rows[0], vec!["api", "He said \"ok\"", "12"]);
        assert_eq!(table.rows[1], vec!["worker", "quoted\tcell", "45"]);
        assert_eq!(table.col_numeric, vec![false, false, true]);
    }

    #[test]
    fn rejects_malformed_csv_with_reason_sentence() {
        let unclosed = parse_table("a,b\n\"unterminated,2\n", TableFormat::Csv).unwrap_err();
        assert!(
            unclosed.contains("unclosed quoted field") && unclosed.contains("line 2"),
            "unexpected error: {unclosed}"
        );
        assert_eq!(
            validate_table("a,b\n\"unterminated,2\n", TableFormat::Csv).unwrap_err(),
            unclosed
        );

        let trailing = parse_table("a,b\n\"ok\"extra,2\n", TableFormat::Csv).unwrap_err();
        assert!(
            trailing.contains("unexpected character after closing quote"),
            "unexpected error: {trailing}"
        );

        let bare_quote = parse_table("a,b\nfoo\"bar,2\n", TableFormat::Csv).unwrap_err();
        assert!(
            bare_quote.contains("unexpected quote in unquoted field"),
            "unexpected error: {bare_quote}"
        );
    }

    #[test]
    fn enforces_row_and_column_caps_with_notice() {
        let mut many_rows = String::from("k,v\n");
        for i in 0..=MAX_TABLE_ROWS {
            many_rows.push_str(&format!("{i},x\n"));
        }
        let table = parse_table(&many_rows, TableFormat::Csv).expect("row-capped CSV");
        assert_eq!(table.row_count(), MAX_TABLE_ROWS);
        assert!(table.truncated_rows);
        assert!(!table.truncated_cols);
        let notice = table.truncation_notice().expect("row cap notice");
        assert!(notice.contains("10,000 rows"), "notice: {notice}");
        assert!(table.summary().contains("10,000+ rows"));

        let wide_header = (0..MAX_TABLE_COLS + 5)
            .map(|c| format!("c{c}"))
            .collect::<Vec<_>>()
            .join(",");
        let wide = format!("{wide_header}\n");
        let wide_table = parse_table(&wide, TableFormat::Csv).expect("col-capped CSV");
        assert_eq!(wide_table.column_count(), MAX_TABLE_COLS);
        assert!(wide_table.truncated_cols);
        let notice = wide_table.truncation_notice().expect("col cap notice");
        assert!(notice.contains("200 columns"), "notice: {notice}");
    }

    #[test]
    fn enforces_byte_cap() {
        let huge = "a".repeat(MAX_TABLE_PREVIEW_BYTES + 1);
        let err = parse_table(&huge, TableFormat::Csv).unwrap_err();
        assert!(err.contains("limited to 1.0 MiB"), "err: {err}");
    }

    #[test]
    fn strips_c1_controls_and_stops_appending_after_cell_cap() {
        assert_eq!(display_cell("ok\u{009b}text"), "oktext");

        let mut quoted = String::from("h\n\"");
        quoted.push_str(&"a".repeat(MAX_CELL_BYTES - 1));
        quoted.push('é'); // 2-byte UTF-8 char hits MAX_CELL_BYTES
        quoted.push('Z'); // must not be appended after truncation
        quoted.push_str("\"\n");
        let table = parse_table(&quoted, TableFormat::Csv).expect("cell-capped CSV");
        assert!(table.truncated_cells);
        assert_eq!(table.rows[0][0].len(), MAX_CELL_BYTES - 1);
        assert!(!table.rows[0][0].ends_with('Z'));
    }
}
