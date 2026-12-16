//! 匹配器：把 [`SearchQuery`] 编译成可以高效判断每个目录项的过滤器链。
//!
//! 过滤顺序按"便宜 → 昂贵"排列：类型 → 名称 / 扩展名 → 大小 / 时间（需要读元数据）。
//! 排除规则在遍历阶段做子树剪枝，见 [`crate::exclude`]。

use std::fs::Metadata;
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};
use memchr::memmem;
use regex::{Regex, RegexBuilder};

use crate::error::QueryError;
use crate::query::{
    CaseMode, EntryKind, KindFilter, MatchTarget, SearchQuery, SizeRange, Term, TermKind, TimeRange,
};
use crate::text::{fold, has_uppercase, nfc, path_for_matching, regex_has_uppercase};

#[derive(Debug)]
pub struct Matcher {
    terms: Vec<CompiledTerm>,
    target: MatchTarget,
    kind: KindFilter,
    /// 形如 `.pdf`、`.tar.gz`，已小写。
    extensions: Vec<String>,
    size: Option<SizeRange>,
    modified: Option<TimeRange>,
    /// 是否有关键字需要小写折叠后的文本。
    needs_fold: bool,
}

#[derive(Debug)]
struct CompiledTerm {
    negate: bool,
    inner: TermMatcher,
}

#[derive(Debug)]
enum TermMatcher {
    Substring { finder: memmem::Finder<'static>, fold: bool },
    Glob(GlobMatcher),
    Regex(Regex),
}

impl Matcher {
    pub fn new(query: &SearchQuery) -> Result<Self, QueryError> {
        let terms = query
            .terms
            .iter()
            .map(|t| compile_term(t, query.case, query.match_target))
            .collect::<Result<Vec<_>, _>>()?;
        let needs_fold = terms.iter().any(|t| matches!(t.inner, TermMatcher::Substring { fold: true, .. }));
        let extensions = query
            .extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.'))
            .filter(|e| !e.is_empty())
            .map(|e| format!(".{}", fold(e)))
            .collect();
        Ok(Matcher {
            terms,
            target: query.match_target,
            kind: query.kind,
            extensions,
            size: query.size,
            modified: query.modified,
            needs_fold,
        })
    }

    pub fn matches_kind(&self, kind: EntryKind) -> bool {
        match self.kind {
            KindFilter::Any => true,
            KindFilter::File => kind == EntryKind::File,
            KindFilter::Dir => kind == EntryKind::Dir,
            KindFilter::Symlink => kind == EntryKind::Symlink,
        }
    }

    /// 只用名称（和路径字符串）判断，不访问文件系统。
    pub fn matches_name(&self, name: &str, path: &Path) -> bool {
        if !self.terms.is_empty() {
            let raw = match self.target {
                MatchTarget::Name => std::borrow::Cow::Borrowed(name),
                MatchTarget::FullPath => path_for_matching(path),
            };
            let text = nfc(&raw);
            let folded = if self.needs_fold { Some(fold(&text)) } else { None };
            for term in &self.terms {
                let hit = match &term.inner {
                    TermMatcher::Substring { finder, fold } => {
                        let hay = if *fold { folded.as_deref().unwrap_or(&text) } else { &text };
                        finder.find(hay.as_bytes()).is_some()
                    }
                    TermMatcher::Glob(g) => g.is_match(&*text),
                    TermMatcher::Regex(r) => r.is_match(&text),
                };
                if hit == term.negate {
                    return false;
                }
            }
        }
        if !self.extensions.is_empty() {
            let n = fold(name);
            if !self.extensions.iter().any(|e| n.len() > e.len() && n.ends_with(e.as_str())) {
                return false;
            }
        }
        true
    }

    /// 是否需要读取元数据才能判断（大小 / 时间筛选）。
    pub fn needs_metadata(&self) -> bool {
        self.size.is_some() || self.modified.is_some()
    }

    pub fn matches_metadata(&self, kind: EntryKind, md: &Metadata) -> bool {
        if let Some(size) = &self.size {
            // 目录的"大小"没有统一含义，设置了大小筛选时只匹配文件。
            if kind != EntryKind::File || !size.contains(md.len()) {
                return false;
            }
        }
        if let Some(range) = &self.modified {
            match md.modified() {
                Ok(t) if range.contains(t) => {}
                _ => return false,
            }
        }
        true
    }
}

fn compile_term(term: &Term, case: CaseMode, target: MatchTarget) -> Result<CompiledTerm, QueryError> {
    let case_sensitive = match case {
        CaseMode::Sensitive => true,
        CaseMode::Insensitive => false,
        CaseMode::Smart => match term.kind {
            TermKind::Regex => regex_has_uppercase(&term.pattern),
            _ => has_uppercase(&term.pattern),
        },
    };
    let pattern = nfc(&term.pattern);
    let inner = match term.kind {
        TermKind::Substring => {
            let needle = if case_sensitive { pattern.into_owned() } else { fold(&pattern).into_owned() };
            TermMatcher::Substring {
                finder: memmem::Finder::new(needle.as_bytes()).into_owned(),
                fold: !case_sensitive,
            }
        }
        TermKind::Glob => {
            let glob = match target {
                MatchTarget::Name => pattern.into_owned(),
                MatchTarget::FullPath => anchor_path_glob(&pattern),
            };
            let matcher = GlobBuilder::new(&glob)
                .case_insensitive(!case_sensitive)
                .literal_separator(target == MatchTarget::FullPath)
                .backslash_escape(!cfg!(windows))
                .build()
                .map_err(|source| QueryError::Glob { pattern: term.pattern.clone(), source })?
                .compile_matcher();
            TermMatcher::Glob(matcher)
        }
        TermKind::Regex => {
            let re = RegexBuilder::new(&pattern)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|source| QueryError::Regex { pattern: term.pattern.clone(), source })?;
            TermMatcher::Regex(re)
        }
    };
    Ok(CompiledTerm { negate: term.negate, inner })
}

/// 用于匹配完整路径的通配符：统一分隔符为 `/`；相对写法（如 `src/*.rs`）
/// 前面补 `**/`，使其可以匹配任意位置。
pub(crate) fn anchor_path_glob(pattern: &str) -> String {
    let p = if cfg!(windows) { pattern.replace('\\', "/") } else { pattern.to_string() };
    let is_absolute = p.starts_with('/')
        || p.starts_with("**")
        || (p.len() >= 2 && p.as_bytes()[1] == b':' && p.as_bytes()[0].is_ascii_alphabetic());
    if is_absolute { p } else { format!("**/{p}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn m(terms: Vec<Term>) -> Matcher {
        Matcher::new(&SearchQuery { terms, ..Default::default() }).unwrap()
    }

    fn name_matches(matcher: &Matcher, name: &str) -> bool {
        matcher.matches_name(name, &PathBuf::from("/tmp").join(name))
    }

    #[test]
    fn substring_smart_case() {
        let lower = m(vec![Term::substring("report")]);
        assert!(name_matches(&lower, "Annual-REPORT.pdf"));
        let upper = m(vec![Term::substring("Report")]);
        assert!(name_matches(&upper, "Report.pdf"));
        assert!(!name_matches(&upper, "report.pdf"));
    }

    #[test]
    fn glob_is_anchored_regex_is_not() {
        let g = m(vec![Term::glob("*.log")]);
        assert!(name_matches(&g, "app.log"));
        assert!(name_matches(&g, "APP.LOG"));
        assert!(!name_matches(&g, "app.log.bak"));
        let r = m(vec![Term::regex(r"\.log")]);
        assert!(name_matches(&r, "app.log.bak"));
    }

    #[test]
    fn terms_are_anded_and_can_be_negated() {
        let matcher =
            m(vec![Term::substring("报告"), Term::substring("2026"), Term::substring("草稿").negated()]);
        assert!(name_matches(&matcher, "2026年度报告.docx"));
        assert!(!name_matches(&matcher, "2026年度报告-草稿.docx"));
        assert!(!name_matches(&matcher, "2025年度报告.docx"));
    }

    #[test]
    fn nfd_names_match_nfc_patterns() {
        let matcher = m(vec![Term::substring("café")]);
        assert!(name_matches(&matcher, "cafe\u{301}.txt"));
        let upper = m(vec![Term::substring("École")]);
        assert!(name_matches(&upper, "E\u{301}cole.txt"));
    }

    #[test]
    fn extensions_are_case_insensitive_and_multi_part() {
        let q = SearchQuery { extensions: vec!["pdf".into(), ".tar.gz".into()], ..Default::default() };
        let matcher = Matcher::new(&q).unwrap();
        assert!(name_matches(&matcher, "a.PDF"));
        assert!(name_matches(&matcher, "backup.tar.gz"));
        assert!(!name_matches(&matcher, "backup.gz"));
        assert!(!name_matches(&matcher, ".pdf"));
    }

    #[test]
    fn full_path_glob_is_anchored_anywhere() {
        assert_eq!(anchor_path_glob("src/*.rs"), "**/src/*.rs");
        assert_eq!(anchor_path_glob("/usr/*"), "/usr/*");
        assert_eq!(anchor_path_glob("**/x"), "**/x");
        let q = SearchQuery {
            terms: vec![Term::glob("src/*.rs")],
            match_target: MatchTarget::FullPath,
            ..Default::default()
        };
        let matcher = Matcher::new(&q).unwrap();
        assert!(matcher.matches_name("main.rs", Path::new("/p/src/main.rs")));
        assert!(!matcher.matches_name("x.rs", Path::new("/p/src/sub/x.rs")));
    }

    #[test]
    fn invalid_patterns_are_errors() {
        let q = SearchQuery { terms: vec![Term::regex("(")], ..Default::default() };
        assert!(matches!(Matcher::new(&q), Err(QueryError::Regex { .. })));
        let q = SearchQuery { terms: vec![Term::glob("[")], ..Default::default() };
        assert!(matches!(Matcher::new(&q), Err(QueryError::Glob { .. })));
    }
}
