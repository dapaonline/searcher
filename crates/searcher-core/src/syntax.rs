//! 搜索框文本解析（M2 基础版）。完整的筛选语法（`ext:`、`size:` 等）在 M3 实现。
//!
//! | 写法 | 含义 |
//! | --- | --- |
//! | `报告 2026` | 名称同时包含"报告"和"2026" |
//! | `"年度 报告"` | 引号内作为一个整体 |
//! | `-草稿` | 名称不包含"草稿" |
//! | `*.log`、`IMG_????.jpg` | 含 `*` `?` `[` 时按通配符处理 |
//!
//! 正则模式下整段文本作为一个正则表达式。

use crate::query::Term;

/// 把搜索框文本解析成关键字列表。
pub fn parse_terms(text: &str, regex: bool) -> Vec<Term> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    if regex {
        return vec![Term::regex(text)];
    }
    tokenize(text)
        .into_iter()
        .filter_map(|(token, quoted)| {
            let (negate, body) = match token.strip_prefix('-') {
                Some(rest) if !quoted && !rest.is_empty() => (true, rest.to_string()),
                _ => (false, token),
            };
            if body.is_empty() {
                return None;
            }
            let term = if !quoted && body.contains(['*', '?', '[']) {
                Term::glob(body)
            } else {
                Term::substring(body)
            };
            Some(if negate { term.negated() } else { term })
        })
        .collect()
}

/// 按空白拆分，双引号内的内容（含空格）作为一个整体。返回 (内容, 是否带引号)。
fn tokenize(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' | '“' | '”' => {
                in_quote = !in_quote;
                quoted = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if !cur.is_empty() {
                    out.push((std::mem::take(&mut cur), quoted));
                }
                quoted = false;
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push((cur, quoted));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::TermKind;

    #[test]
    fn splits_words_and_handles_negation_quotes_and_globs() {
        let terms = parse_terms(r#"  报告 2026 -草稿 "年度 总结" *.pdf "-x" - "#, false);
        let simple: Vec<(&str, TermKind, bool)> =
            terms.iter().map(|t| (t.pattern.as_str(), t.kind, t.negate)).collect();
        assert_eq!(
            simple,
            [
                ("报告", TermKind::Substring, false),
                ("2026", TermKind::Substring, false),
                ("草稿", TermKind::Substring, true),
                ("年度 总结", TermKind::Substring, false),
                ("*.pdf", TermKind::Glob, false),
                ("-x", TermKind::Substring, false),
                ("-", TermKind::Substring, false),
            ]
        );
    }

    #[test]
    fn regex_mode_keeps_whole_text() {
        let terms = parse_terms(r"^IMG_\d+ (copy)", true);
        assert_eq!(terms, [Term::regex(r"^IMG_\d+ (copy)")]);
        assert!(parse_terms("   ", false).is_empty());
    }
}
