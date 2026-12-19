//! 查询模型：描述"要找什么、在哪找、怎么筛选"。CLI 和 GUI 共用。

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

use crate::error::ParseError;

/// 一个名称关键字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub pattern: String,
    pub kind: TermKind,
    /// 为 true 时表示"名称不能匹配这个关键字"。
    pub negate: bool,
    /// 为 true 时这个关键字总是匹配完整路径（查询语法 `path:`），不受
    /// [`SearchQuery::match_target`] 影响。
    pub path: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TermKind {
    /// 子串匹配（默认）。
    #[default]
    Substring,
    /// 通配符：`*`、`?`、`[abc]`、`**`；整个名称（或路径）都要匹配。
    Glob,
    /// 正则表达式，不自动加锚点。
    Regex,
}

impl Term {
    pub fn new(pattern: impl Into<String>, kind: TermKind) -> Self {
        Term { pattern: pattern.into(), kind, negate: false, path: false }
    }
    pub fn substring(pattern: impl Into<String>) -> Self {
        Self::new(pattern, TermKind::Substring)
    }
    pub fn glob(pattern: impl Into<String>) -> Self {
        Self::new(pattern, TermKind::Glob)
    }
    pub fn regex(pattern: impl Into<String>) -> Self {
        Self::new(pattern, TermKind::Regex)
    }
    pub fn negated(mut self) -> Self {
        self.negate = true;
        self
    }
    /// 改为匹配完整路径。
    pub fn on_path(mut self) -> Self {
        self.path = true;
        self
    }
}

/// 大小写规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaseMode {
    /// 关键字全小写则不区分大小写，含大写字母则区分。
    #[default]
    Smart,
    Sensitive,
    Insensitive,
}

/// 关键字匹配的对象。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchTarget {
    /// 只匹配文件名（默认）。
    #[default]
    Name,
    /// 匹配完整路径（分隔符统一为 `/`）。
    FullPath,
}

/// 条目类型筛选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindFilter {
    #[default]
    Any,
    File,
    Dir,
    Symlink,
}

/// 条目类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    /// 设备文件、管道、套接字等。
    Other,
}

impl EntryKind {
    pub fn from_file_type(ft: Option<std::fs::FileType>) -> Self {
        match ft {
            Some(ft) if ft.is_symlink() => EntryKind::Symlink,
            Some(ft) if ft.is_dir() => EntryKind::Dir,
            Some(ft) if ft.is_file() => EntryKind::File,
            _ => EntryKind::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::File => "file",
            EntryKind::Dir => "dir",
            EntryKind::Symlink => "symlink",
            EntryKind::Other => "other",
        }
    }
}

/// 一次搜索的完整描述。
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    /// 名称关键字，全部满足才算命中；为空表示匹配所有条目。
    pub terms: Vec<Term>,
    pub case: CaseMode,
    pub match_target: MatchTarget,
    pub kind: KindFilter,
    /// 搜索目录；为空时使用当前目录。
    pub roots: Vec<PathBuf>,
    /// 用户排除规则（通配符）。不含 `/` 的规则匹配名称，含 `/` 的匹配完整路径。
    pub excludes: Vec<String>,
    /// 是否启用平台内置的默认排除目录（回收站、系统卷等）。
    pub use_default_excludes: bool,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    /// 不跨越挂载点 / 文件系统。
    pub same_file_system: bool,
    pub max_depth: Option<usize>,
    /// 扩展名（不含点，不区分大小写），支持 `tar.gz` 这样的多段扩展名。
    pub extensions: Vec<String>,
    /// 大小筛选；设置后目录不会命中。
    pub size: Option<SizeRange>,
    pub modified: Option<TimeRange>,
    /// 最多返回多少条结果。
    pub limit: Option<usize>,
    /// 是否为每个结果读取大小和修改时间（用于显示）。
    pub with_metadata: bool,
    /// 扫描线程数，0 表示按平台默认值（见 [`crate::platform::default_threads`]）。
    pub threads: usize,
    /// 名称关键字同时按拼音匹配中文名称（`bg` 找到"报告"），见 [`crate::pinyin`]。
    /// 只对不区分大小写、全是字母数字且至少两个字符的子串关键字生效。
    pub pinyin: bool,
}

impl SearchQuery {
    /// 在给定目录中搜索的查询，其余选项为默认值（启用默认排除列表）。
    pub fn new<I, P>(roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        SearchQuery {
            roots: roots.into_iter().map(Into::into).collect(),
            use_default_excludes: true,
            ..Default::default()
        }
    }

    pub fn term(mut self, term: Term) -> Self {
        self.terms.push(term);
        self
    }
}

// ---------------------------------------------------------------------------
// 大小
// ---------------------------------------------------------------------------

/// 大小范围（字节，两端都包含）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SizeRange {
    pub min: Option<u64>,
    pub max: Option<u64>,
}

impl SizeRange {
    pub fn contains(&self, size: u64) -> bool {
        self.min.is_none_or(|min| size >= min) && self.max.is_none_or(|max| size <= max)
    }

    /// 与另一个范围取交集（用于多次指定 `--size`）。
    pub fn intersect(self, other: SizeRange) -> SizeRange {
        SizeRange { min: max_opt(self.min, other.min), max: min_opt(self.max, other.max) }
    }

    /// 解析大小表达式。单位按 1024 进制，不区分大小写：
    ///
    /// | 写法 | 含义 |
    /// | --- | --- |
    /// | `+10M`、`>=10M` | 至少 10 MiB |
    /// | `-1k`、`<=1k` | 至多 1 KiB |
    /// | `>10M` / `<10M` | 严格大于 / 小于 |
    /// | `1K..1M` | 区间，两端可省略其一 |
    /// | `4096` | 恰好 4096 字节 |
    pub fn parse(s: &str) -> Result<SizeRange, ParseError> {
        let err = || ParseError::Size(s.to_string());
        let t = s.trim();
        if let Some((lo, hi)) = t.split_once("..") {
            let min = if lo.trim().is_empty() { None } else { Some(parse_size(lo).map_err(|_| err())?) };
            let max = if hi.trim().is_empty() { None } else { Some(parse_size(hi).map_err(|_| err())?) };
            if min.is_none() && max.is_none() {
                return Err(err());
            }
            return Ok(SizeRange { min, max });
        }
        let (op, rest) = split_operator(t);
        let n = parse_size(rest).map_err(|_| err())?;
        Ok(match op {
            ">=" | "+" => SizeRange { min: Some(n), max: None },
            ">" => SizeRange { min: Some(n.saturating_add(1)), max: None },
            "<=" | "-" => SizeRange { min: None, max: Some(n) },
            "<" => SizeRange { min: None, max: Some(n.saturating_sub(1)) },
            _ => SizeRange { min: Some(n), max: Some(n) },
        })
    }
}

/// 解析单个大小值，如 `10`、`1.5k`、`10MB`、`2GiB`。
pub fn parse_size(s: &str) -> Result<u64, ParseError> {
    let t = s.trim();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let value: f64 = num.parse().map_err(|_| ParseError::Size(s.to_string()))?;
    let mult: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return Err(ParseError::Size(s.to_string())),
    };
    let bytes = value * mult as f64;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return Err(ParseError::Size(s.to_string()));
    }
    Ok(bytes.round() as u64)
}

// ---------------------------------------------------------------------------
// 时间
// ---------------------------------------------------------------------------

/// 时间范围：`after <= t < before`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimeRange {
    pub after: Option<SystemTime>,
    pub before: Option<SystemTime>,
}

impl TimeRange {
    pub fn contains(&self, t: SystemTime) -> bool {
        self.after.is_none_or(|a| t >= a) && self.before.is_none_or(|b| t < b)
    }

    pub fn intersect(self, other: TimeRange) -> TimeRange {
        TimeRange { after: max_opt(self.after, other.after), before: min_opt(self.before, other.before) }
    }

    /// 在此时间之后（含）。`s` 可以是时长（`7d` 表示 7 天前）或日期时间。
    pub fn since(s: &str) -> Result<TimeRange, ParseError> {
        Ok(TimeRange { after: Some(TimePoint::parse(s)?.start()), before: None })
    }

    /// 在此时间之前（不含）。`s` 可以是时长（`30d` 表示 30 天前）或日期时间。
    pub fn until(s: &str) -> Result<TimeRange, ParseError> {
        Ok(TimeRange { after: None, before: Some(TimePoint::parse(s)?.start()) })
    }

    /// 解析时间表达式（查询语法 `modified:` 使用）：
    ///
    /// | 写法 | 含义 |
    /// | --- | --- |
    /// | `7d`、`<7d` | 最近 7 天内 |
    /// | `>7d` | 7 天以前 |
    /// | `2026-01-01` | 当天 |
    /// | `>2026-01-01` / `<2026-01-01` | 该日之后 / 之前 |
    /// | `2026-01-01..2026-06-30` | 区间（含结束当天），两端可省略其一 |
    pub fn parse(s: &str) -> Result<TimeRange, ParseError> {
        let err = || ParseError::Time(s.to_string());
        let t = s.trim();
        if let Some((lo, hi)) = t.split_once("..") {
            let after = if lo.trim().is_empty() { None } else { Some(TimePoint::parse(lo)?.start()) };
            let before = if hi.trim().is_empty() { None } else { Some(TimePoint::parse(hi)?.end()) };
            if after.is_none() && before.is_none() {
                return Err(err());
            }
            return Ok(TimeRange { after, before });
        }
        let (op, rest) = split_operator(t);
        let point = TimePoint::parse(rest)?;
        let relative = matches!(point, TimePoint::Ago(_));
        Ok(match (op, relative) {
            // 时长表示"距今多久"：< 7d 表示更新，> 7d 表示更旧。
            ("" | "<" | "<=" | "-", true) => TimeRange { after: Some(point.start()), before: None },
            (">" | ">=" | "+", true) => TimeRange { after: None, before: Some(point.start()) },
            // 绝对时间：< 表示更早，> 表示更晚。
            ("<" | "<=" | "-", false) => TimeRange { after: None, before: Some(point.start()) },
            (">" | ">=" | "+", false) => TimeRange { after: Some(point.end()), before: None },
            ("", false) => TimeRange { after: Some(point.start()), before: Some(point.end()) },
            _ => return Err(err()),
        })
    }
}

/// 一个时间点。日期表示一整天，因此有起止两个时刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimePoint {
    Ago(SystemTime),
    Instant(SystemTime),
    Day { start: SystemTime, end: SystemTime },
}

impl TimePoint {
    fn start(self) -> SystemTime {
        match self {
            TimePoint::Ago(t) | TimePoint::Instant(t) => t,
            TimePoint::Day { start, .. } => start,
        }
    }

    fn end(self) -> SystemTime {
        match self {
            TimePoint::Ago(t) | TimePoint::Instant(t) => t,
            TimePoint::Day { end, .. } => end,
        }
    }

    /// 解析时长（距今）或本地时区的日期 / 日期时间，或带时区的 RFC 3339 时间戳。
    fn parse(s: &str) -> Result<TimePoint, ParseError> {
        let t = s.trim();
        if let Ok(d) = parse_duration(t) {
            let now = SystemTime::now();
            return Ok(TimePoint::Ago(now.checked_sub(d).unwrap_or(SystemTime::UNIX_EPOCH)));
        }
        let err = || ParseError::Time(s.to_string());
        let tz = TimeZone::system();
        let local = |dt: DateTime| -> Result<SystemTime, ParseError> {
            let ts = tz.to_timestamp(dt).map_err(|_| err())?;
            SystemTime::try_from(ts).map_err(|_| err())
        };
        if let Ok(date) = t.parse::<Date>() {
            let next = date.tomorrow().map_err(|_| err())?;
            return Ok(TimePoint::Day { start: local(date.into())?, end: local(next.into())? });
        }
        if let Ok(ts) = t.parse::<jiff::Timestamp>() {
            return Ok(TimePoint::Instant(SystemTime::try_from(ts).map_err(|_| err())?));
        }
        if let Ok(dt) = t.parse::<DateTime>() {
            return Ok(TimePoint::Instant(local(dt)?));
        }
        Err(err())
    }
}

/// 把时间格式化为本地时区的 RFC 3339 字符串，如 `2026-12-16T09:30:00+08:00`。
pub fn format_local_time(t: SystemTime) -> Option<String> {
    let ts = jiff::Timestamp::try_from(t).ok()?;
    Some(ts.to_zoned_datetime(TimeZone::system()).strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
}

/// 解析时长：`30s`、`15min`、`12h`、`7d`、`2w`、`3mo`、`1y`（也接受英文全称）。
pub fn parse_duration(s: &str) -> Result<Duration, ParseError> {
    let err = || ParseError::Duration(s.to_string());
    let t = s.trim();
    let split = t.find(|c: char| !c.is_ascii_digit()).ok_or_else(err)?;
    let (num, unit) = t.split_at(split);
    let n: u64 = num.parse().map_err(|_| err())?;
    let secs: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86_400,
        "w" | "week" | "weeks" => 7 * 86_400,
        "mo" | "month" | "months" => 30 * 86_400,
        "y" | "year" | "years" => 365 * 86_400,
        _ => return Err(err()),
    };
    n.checked_mul(secs).map(Duration::from_secs).ok_or_else(err)
}

fn split_operator(s: &str) -> (&str, &str) {
    for op in [">=", "<=", ">", "<", "+", "-", "="] {
        if let Some(rest) = s.strip_prefix(op) {
            let op = if op == "=" { "" } else { op };
            return (op, rest.trim());
        }
    }
    ("", s)
}

fn max_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn min_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("4096").unwrap(), 4096);
        assert_eq!(parse_size("1k").unwrap(), 1024);
        assert_eq!(parse_size("1.5K").unwrap(), 1536);
        assert_eq!(parse_size("10MB").unwrap(), 10 << 20);
        assert_eq!(parse_size("2GiB").unwrap(), 2 << 30);
        assert!(parse_size("10x").is_err());
        assert!(parse_size("").is_err());
        assert!(parse_size("abc").is_err());
    }

    #[test]
    fn parses_size_ranges() {
        let mb = 1 << 20;
        assert_eq!(SizeRange::parse("+10M").unwrap(), SizeRange { min: Some(10 * mb), max: None });
        assert_eq!(SizeRange::parse(">10M").unwrap(), SizeRange { min: Some(10 * mb + 1), max: None });
        assert_eq!(SizeRange::parse("-1k").unwrap(), SizeRange { min: None, max: Some(1024) });
        assert_eq!(SizeRange::parse("<1k").unwrap(), SizeRange { min: None, max: Some(1023) });
        assert_eq!(SizeRange::parse("1K..1M").unwrap(), SizeRange { min: Some(1024), max: Some(mb) });
        assert_eq!(SizeRange::parse("..1M").unwrap(), SizeRange { min: None, max: Some(mb) });
        assert_eq!(SizeRange::parse("100").unwrap(), SizeRange { min: Some(100), max: Some(100) });
        assert!(SizeRange::parse("..").is_err());
        assert!(SizeRange::parse(">").is_err());
    }

    #[test]
    fn size_range_contains_and_intersects() {
        let r = SizeRange::parse("+1k").unwrap().intersect(SizeRange::parse("-1M").unwrap());
        assert!(!r.contains(1023));
        assert!(r.contains(1024));
        assert!(r.contains(1 << 20));
        assert!(!r.contains((1 << 20) + 1));
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("15min").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_duration("12h").unwrap(), Duration::from_secs(12 * 3600));
        assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(7 * 86_400));
        assert_eq!(parse_duration("2 weeks").unwrap(), Duration::from_secs(14 * 86_400));
        assert!(parse_duration("7").is_err());
        assert!(parse_duration("d").is_err());
        assert!(parse_duration("7x").is_err());
    }

    #[test]
    fn parses_relative_time_ranges() {
        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);

        let within = TimeRange::parse("7d").unwrap();
        assert!(within.contains(now - day));
        assert!(!within.contains(now - 8 * day));
        assert!(TimeRange::parse("<7d").unwrap().contains(now - day));

        let older = TimeRange::parse(">7d").unwrap();
        assert!(older.contains(now - 8 * day));
        assert!(!older.contains(now - day));
    }

    #[test]
    fn parses_absolute_time_ranges() {
        let tz = TimeZone::system();
        let at = |s: &str| {
            let dt: DateTime = s.parse().unwrap();
            SystemTime::try_from(tz.to_timestamp(dt).unwrap()).unwrap()
        };

        let day = TimeRange::parse("2026-03-15").unwrap();
        assert!(day.contains(at("2026-03-15 00:00")));
        assert!(day.contains(at("2026-03-15 23:59")));
        assert!(!day.contains(at("2026-03-16 00:00")));
        assert!(!day.contains(at("2026-03-14 23:59")));

        let range = TimeRange::parse("2026-01-01..2026-06-30").unwrap();
        assert!(range.contains(at("2026-06-30 18:00")));
        assert!(!range.contains(at("2026-07-01 00:00")));

        let after = TimeRange::parse(">2026-01-01").unwrap();
        assert!(!after.contains(at("2026-01-01 12:00")));
        assert!(after.contains(at("2026-01-02 00:00")));

        let before = TimeRange::parse("<2026-01-01").unwrap();
        assert!(before.contains(at("2025-12-31 23:59")));
        assert!(!before.contains(at("2026-01-01 00:00")));

        assert!(TimeRange::since("2026-01-01 08:30").is_ok());
        assert!(TimeRange::since("2026-01-01T08:30:00+08:00").is_ok());
        assert!(TimeRange::parse("yesterday").is_err());
    }
}
