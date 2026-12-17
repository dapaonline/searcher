//! 把结果导出为 CSV 或 JSON。
//!
//! - CSV 带 UTF-8 BOM，Windows 上的 Excel 直接打开不会乱码；
//! - JSON 是一个数组，每项字段与命令行 `--json` 的输出一致：`path`、`type`、`size`、`modified`。

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use searcher_core::format_local_time;
use serde::Deserialize;

/// 前端传来的一行结果（按当前排序）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRow {
    pub path: String,
    pub kind: String,
    pub size: Option<u64>,
    /// 毫秒时间戳。
    pub modified: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s {
            "csv" => Some(Format::Csv),
            "json" => Some(Format::Json),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
        }
    }
}

fn local_time(ms: Option<i64>) -> Option<String> {
    let ms = u64::try_from(ms?).ok()?;
    format_local_time(UNIX_EPOCH + Duration::from_millis(ms))
}

fn kind_label(kind: &str) -> &str {
    match kind {
        "file" => "文件",
        "dir" => "文件夹",
        "symlink" => "链接",
        other => other,
    }
}

pub fn render(rows: &[ExportRow], format: Format) -> String {
    match format {
        Format::Csv => {
            let mut out = String::from("\u{feff}名称,所在位置,类型,大小（字节）,修改时间,完整路径\r\n");
            for r in rows {
                let p = Path::new(&r.path);
                let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                let parent = p.parent().map(|n| n.to_string_lossy()).unwrap_or_default();
                let fields = [
                    csv_field(&name),
                    csv_field(&parent),
                    csv_field(kind_label(&r.kind)),
                    r.size.map(|s| s.to_string()).unwrap_or_default(),
                    csv_field(&local_time(r.modified).unwrap_or_default()),
                    csv_field(&r.path),
                ];
                out.push_str(&fields.join(","));
                out.push_str("\r\n");
            }
            out
        }
        Format::Json => {
            let items: Vec<_> = rows
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "path": r.path,
                        "type": r.kind,
                        "size": r.size,
                        "modified": local_time(r.modified),
                    })
                })
                .collect();
            let mut s = serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into());
            s.push('\n');
            s
        }
    }
}

/// CSV 字段：含逗号、引号、换行时加引号；以 `= + - @` 开头时前面加 `'`，
/// 防止 Excel 把文件名当成公式执行。
fn csv_field(s: &str) -> String {
    let guarded = if s.starts_with(['=', '+', '-', '@']) { format!("'{s}") } else { s.to_string() };
    if guarded.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str, kind: &str, size: Option<u64>) -> ExportRow {
        ExportRow { path: path.into(), kind: kind.into(), size, modified: None }
    }

    #[test]
    fn csv_quotes_and_guards_fields() {
        let rows = [row("/a/b,c.txt", "file", Some(12)), row("/a/=cmd\"x\"", "dir", None)];
        let csv = render(&rows, Format::Csv);
        let lines: Vec<&str> = csv.split("\r\n").collect();
        assert!(lines[0].starts_with('\u{feff}'));
        assert_eq!(lines[1], "\"b,c.txt\",/a,文件,12,,\"/a/b,c.txt\"");
        assert_eq!(lines[2], "\"'=cmd\"\"x\"\"\",/a,文件夹,,,\"/a/=cmd\"\"x\"\"\"");
        assert_eq!(lines[3], "");
    }

    #[test]
    fn json_matches_cli_fields() {
        let mut r = row("/a/b", "file", Some(1));
        r.modified = Some(0);
        let v: serde_json::Value = serde_json::from_str(&render(&[r], Format::Json)).unwrap();
        assert_eq!(v[0]["path"], "/a/b");
        assert_eq!(v[0]["type"], "file");
        assert_eq!(v[0]["size"], 1);
        assert!(v[0]["modified"].as_str().unwrap().contains(':'));
    }
}
