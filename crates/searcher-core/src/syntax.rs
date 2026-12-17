//! 搜索框文本解析（GUI 搜索框使用的查询语法）。
//!
//! | 写法 | 含义 |
//! | --- | --- |
//! | `报告 2026` | 名称同时包含"报告"和"2026" |
//! | `"年度 报告"` | 引号内作为一个整体 |
//! | `-草稿`、`-"年度 报告"` | 名称不包含"草稿" |
//! | `*.log`、`IMG_????.jpg` | 含 `*` `?` `[` 时按通配符处理 |
//! | `re:^IMG_\d+\.heic$` | 正则表达式 |
//! | `path:src/*.rs`，或关键字中含 `/` | 匹配完整路径而不是名称 |
//! | `type:file` / `type:dir` / `type:link` | 类型 |
//! | `ext:pdf,docx` | 扩展名（多个 `ext:` 合并） |
//! | `size:>10MB`、`size:1KB..1MB` | 大小（多个取交集） |
//! | `modified:<7d`、`modified:2026-01-01..2026-06-30` | 修改时间（多个取交集） |
//! | `in:~/Documents`、`in:"D:\My Files"` | 搜索范围（可多个） |
//!
//! 筛选名不区分大小写；不认识的 `xxx:` 按普通关键字处理（例如 `C:`、`12:30`）。
//! 筛选值为空（如刚输入 `ext:`）时忽略，避免输入过程中报错。
//! 整个 token 用引号括起来时按字面处理，例如 `"ext:pdf"` 就是查找名称含 `ext:pdf` 的项。
//!
//! 正则模式下整段文本作为一个正则表达式，不解析筛选条件。

use std::path::PathBuf;

use crate::error::ParseError;
use crate::platform;
use crate::query::{KindFilter, SearchQuery, SizeRange, Term, TimeRange};

/// 从搜索框文本解析出的查询条件。没写的条件为空 / `None`。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedQuery {
    pub terms: Vec<Term>,
    pub kind: Option<KindFilter>,
    pub extensions: Vec<String>,
    pub size: Option<SizeRange>,
    pub modified: Option<TimeRange>,
    /// `in:` 指定的目录（已展开 `~`）。
    pub roots: Vec<PathBuf>,
}

impl ParsedQuery {
    /// 把解析结果合并进 `query`：关键字追加；搜索框里写了的筛选条件覆盖 `query` 中
    /// 原有的同类条件（界面控件的设置），没写的保持不变。
    pub fn apply_to(self, query: &mut SearchQuery) {
        query.terms.extend(self.terms);
        if let Some(kind) = self.kind {
            query.kind = kind;
        }
        if !self.extensions.is_empty() {
            query.extensions = self.extensions;
        }
        if self.size.is_some() {
            query.size = self.size;
        }
        if self.modified.is_some() {
            query.modified = self.modified;
        }
        if !self.roots.is_empty() {
            query.roots = self.roots;
        }
    }
}

/// 解析搜索框文本。
pub fn parse_query(text: &str, regex: bool) -> Result<ParsedQuery, ParseError> {
    let mut out = ParsedQuery::default();
    let text = text.trim();
    if text.is_empty() {
        return Ok(out);
    }
    if regex {
        out.terms.push(Term::regex(text));
        return Ok(out);
    }
    for token in tokenize(text) {
        let (negate, body) = match token.text.strip_prefix('-') {
            Some(rest) if !token.leading_quote && !rest.is_empty() => (true, rest),
            _ => (false, token.text.as_str()),
        };
        if body.is_empty() {
            continue;
        }
        let filter = if token.leading_quote { None } else { split_filter(body) };
        let Some((key, value)) = filter else {
            out.terms.push(plain_term(body, token.quoted, negate));
            continue;
        };
        if value.is_empty() {
            continue;
        }
        match key {
            Filter::Regex => {
                let term = Term::regex(value);
                out.terms.push(if negate { term.negated() } else { term });
            }
            Filter::Path => out.terms.push(plain_term(value, token.quoted, negate).on_path()),
            _ if negate => return Err(ParseError::NegatedFilter(body.to_string())),
            Filter::Type => out.kind = Some(parse_kind(value)?),
            Filter::Ext => out.extensions.extend(
                value
                    .split([',', '，', ';'])
                    .map(|e| e.trim().trim_start_matches('.'))
                    .filter(|e| !e.is_empty())
                    .map(str::to_string),
            ),
            Filter::Size => {
                let r = SizeRange::parse(value)?;
                out.size = Some(out.size.map_or(r, |old| old.intersect(r)));
            }
            Filter::Modified => {
                let r = TimeRange::parse(value)?;
                out.modified = Some(out.modified.map_or(r, |old| old.intersect(r)));
            }
            Filter::In => out.roots.push(platform::expand_tilde(value)),
        }
    }
    Ok(out)
}

/// 只取关键字，忽略筛选条件（筛选条件有误时返回空列表）。
pub fn parse_terms(text: &str, regex: bool) -> Vec<Term> {
    parse_query(text, regex).map(|q| q.terms).unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    Type,
    Ext,
    Size,
    Modified,
    In,
    Regex,
    Path,
}

/// 识别 `key:value` 形式的筛选条件。
fn split_filter(token: &str) -> Option<(Filter, &str)> {
    let (key, value) = token.split_once(':')?;
    let filter = match key.to_ascii_lowercase().as_str() {
        "type" | "kind" => Filter::Type,
        "ext" => Filter::Ext,
        "size" => Filter::Size,
        "modified" | "mtime" => Filter::Modified,
        "in" => Filter::In,
        "re" | "regex" => Filter::Regex,
        "path" => Filter::Path,
        _ => return None,
    };
    Some((filter, value))
}

fn parse_kind(value: &str) -> Result<KindFilter, ParseError> {
    Ok(match value.to_lowercase().as_str() {
        "file" | "f" | "文件" => KindFilter::File,
        "dir" | "d" | "folder" | "directory" | "文件夹" | "目录" => KindFilter::Dir,
        "link" | "l" | "symlink" | "链接" => KindFilter::Symlink,
        "any" | "all" | "全部" => KindFilter::Any,
        _ => return Err(ParseError::Kind(value.to_string())),
    })
}

/// 普通关键字：含通配符时按通配符处理（带引号的除外）；含路径分隔符时匹配完整路径
/// （文件名里不可能有分隔符，按名称匹配永远不会命中）。
fn plain_term(body: &str, quoted: bool, negate: bool) -> Term {
    let mut term =
        if !quoted && body.contains(['*', '?', '[']) { Term::glob(body) } else { Term::substring(body) };
    if body.contains('/') || (cfg!(windows) && body.contains('\\')) {
        term = term.on_path();
    }
    if negate { term.negated() } else { term }
}

#[derive(Debug, PartialEq, Eq)]
struct Token {
    text: String,
    /// token 中有引号。
    quoted: bool,
    /// token 以引号开头（整个按字面处理，不识别 `-` 和筛选条件）。
    leading_quote: bool,
}

/// 按空白拆分，双引号内的内容（含空格）作为一个整体。
fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut quoted = false;
    let mut leading_quote = false;
    let mut started = false;
    for c in text.chars() {
        match c {
            '"' | '“' | '”' => {
                in_quote = !in_quote;
                leading_quote |= !started;
                quoted = true;
                started = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if !cur.is_empty() {
                    out.push(Token { text: std::mem::take(&mut cur), quoted, leading_quote });
                }
                quoted = false;
                leading_quote = false;
                started = false;
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if !cur.is_empty() {
        out.push(Token { text: cur, quoted, leading_quote });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::TermKind;

    fn simple(terms: &[Term]) -> Vec<(&str, TermKind, bool, bool)> {
        terms.iter().map(|t| (t.pattern.as_str(), t.kind, t.negate, t.path)).collect()
    }

    #[test]
    fn splits_words_and_handles_negation_quotes_and_globs() {
        let terms = parse_terms(r#"  报告 2026 -草稿 "年度 总结" *.pdf "-x" - -"a b" "#, false);
        assert_eq!(
            simple(&terms),
            [
                ("报告", TermKind::Substring, false, false),
                ("2026", TermKind::Substring, false, false),
                ("草稿", TermKind::Substring, true, false),
                ("年度 总结", TermKind::Substring, false, false),
                ("*.pdf", TermKind::Glob, false, false),
                ("-x", TermKind::Substring, false, false),
                ("-", TermKind::Substring, false, false),
                ("a b", TermKind::Substring, true, false),
            ]
        );
    }

    #[test]
    fn regex_mode_keeps_whole_text() {
        let terms = parse_terms(r"^IMG_\d+ (copy) ext:pdf", true);
        assert_eq!(terms, [Term::regex(r"^IMG_\d+ (copy) ext:pdf")]);
        assert!(parse_terms("   ", false).is_empty());
    }

    #[test]
    fn parses_filters() {
        let q = parse_query("报告 ext:pdf,.DOCX EXT:md type:file size:>1KB size:<1MB modified:<7d", false)
            .unwrap();
        assert_eq!(simple(&q.terms), [("报告", TermKind::Substring, false, false)]);
        assert_eq!(q.kind, Some(KindFilter::File));
        assert_eq!(q.extensions, ["pdf", "DOCX", "md"]);
        let expected = SizeRange::parse(">1KB").unwrap().intersect(SizeRange::parse("<1MB").unwrap());
        assert_eq!(q.size, Some(expected));
        let m = q.modified.unwrap();
        assert!(m.after.is_some() && m.before.is_none());
        assert!(q.roots.is_empty());

        let q = parse_query("type:文件夹", false).unwrap();
        assert_eq!(q.kind, Some(KindFilter::Dir));
    }

    #[test]
    fn regex_and_path_terms() {
        let q =
            parse_query(r#"re:^IMG_\d+$ -re:copy path:src/*.rs -path:target docs/readme"#, false).unwrap();
        assert_eq!(
            simple(&q.terms),
            [
                (r"^IMG_\d+$", TermKind::Regex, false, false),
                ("copy", TermKind::Regex, true, false),
                ("src/*.rs", TermKind::Glob, false, true),
                ("target", TermKind::Substring, true, true),
                ("docs/readme", TermKind::Substring, false, true),
            ]
        );
    }

    #[test]
    fn in_expands_tilde_and_accepts_quotes() {
        let home = platform::home_dir().unwrap();
        let q = parse_query(r#"in:~ in:~/Documents in:"/tmp/My Files" x"#, false).unwrap();
        assert_eq!(q.roots, [home.clone(), home.join("Documents"), PathBuf::from("/tmp/My Files")]);
        assert_eq!(simple(&q.terms), [("x", TermKind::Substring, false, false)]);
    }

    #[test]
    fn unknown_keys_quoted_filters_and_empty_values_are_harmless() {
        let q = parse_query(r#"C: 12:30 "ext:pdf" ext: size:"#, false).unwrap();
        assert_eq!(
            simple(&q.terms),
            [
                ("C:", TermKind::Substring, false, false),
                ("12:30", TermKind::Substring, false, false),
                ("ext:pdf", TermKind::Substring, false, false),
            ]
        );
        assert!(q.extensions.is_empty() && q.size.is_none());
    }

    #[test]
    fn invalid_filters_are_errors() {
        assert_eq!(parse_query("size:huge", false), Err(ParseError::Size("huge".into())));
        assert_eq!(parse_query("type:pdf", false), Err(ParseError::Kind("pdf".into())));
        assert_eq!(parse_query("-ext:pdf", false), Err(ParseError::NegatedFilter("ext:pdf".into())));
        assert!(matches!(parse_query("modified:yesterday", false), Err(ParseError::Time(_))));
    }

    #[test]
    fn apply_overrides_only_given_filters() {
        let mut query = SearchQuery::new(["/a"]);
        query.kind = KindFilter::Dir;
        query.extensions = vec!["txt".into()];
        query.size = Some(SizeRange { min: Some(1), max: None });
        parse_query("x ext:pdf in:/b", false).unwrap().apply_to(&mut query);
        assert_eq!(query.kind, KindFilter::Dir);
        assert_eq!(query.extensions, ["pdf"]);
        assert_eq!(query.size, Some(SizeRange { min: Some(1), max: None }));
        assert_eq!(query.roots, [PathBuf::from("/b")]);
        assert_eq!(query.terms, [Term::substring("x")]);
    }
}
