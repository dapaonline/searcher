//! 匹配器：把 [`SearchQuery`] 编译成可以高效判断每个目录项的过滤器链。
//!
//! 过滤顺序按"便宜 → 昂贵"排列：类型 → 名称 / 扩展名 → 大小 / 时间（需要读元数据）。
//! 排除规则在遍历阶段做子树剪枝，见 [`crate::exclude`]。

use std::borrow::Cow;
use std::fs::Metadata;
use std::path::Path;
use std::time::SystemTime;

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
    /// 这个关键字匹配名称还是完整路径。
    target: MatchTarget,
    inner: TermMatcher,
}

#[derive(Debug)]
enum TermMatcher {
    /// `pinyin`：同时按拼音匹配（此时关键字一定是小写 ASCII）。
    Substring {
        finder: memmem::Finder<'static>,
        fold: bool,
        pinyin: bool,
    },
    Glob(GlobMatcher),
    Regex(Regex),
}

impl Matcher {
    pub fn new(query: &SearchQuery) -> Result<Self, QueryError> {
        let terms = query
            .terms
            .iter()
            .map(|t| {
                let target = if t.path { MatchTarget::FullPath } else { query.match_target };
                compile_term(t, query.case, target, query.pinyin)
            })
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
            // 名称和路径的匹配文本都按需计算，且只算一次。
            let mut texts: [Option<Prepared<'_>>; 2] = [None, None];
            for term in &self.terms {
                let slot = &mut texts[(term.target == MatchTarget::FullPath) as usize];
                let Prepared { text, folded } =
                    slot.get_or_insert_with(|| Prepared::new(term.target, name, path, self.needs_fold));
                let hit = match &term.inner {
                    TermMatcher::Substring { finder, fold, pinyin } => {
                        let hay: &str = if *fold { folded.as_deref().unwrap_or(text) } else { text };
                        finder.find(hay.as_bytes()).is_some()
                            || (*pinyin && crate::pinyin::find(text, needle_str(finder)).is_some())
                    }
                    TermMatcher::Glob(g) => g.is_match(&**text),
                    TermMatcher::Regex(r) => r.is_match(text),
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
        self.matches_attrs(kind, md.len(), md.modified().ok())
    }

    /// 与 [`Matcher::matches_metadata`] 相同，但直接给出大小和修改时间（索引里存的值）。
    pub fn matches_attrs(&self, kind: EntryKind, size: u64, modified: Option<SystemTime>) -> bool {
        if let Some(range) = &self.size {
            // 目录的"大小"没有统一含义，设置了大小筛选时只匹配文件。
            if kind != EntryKind::File || !range.contains(size) {
                return false;
            }
        }
        if let Some(range) = &self.modified {
            match modified {
                Some(t) if range.contains(t) => {}
                _ => return false,
            }
        }
        true
    }

    /// 是否有关键字匹配完整路径（为 false 时 [`Matcher::matches_name`] 不会用到路径参数）。
    pub fn needs_path(&self) -> bool {
        self.terms.iter().any(|t| t.target == MatchTarget::FullPath)
    }

    /// 相关度分数，越大越相关。只取决于名称和相对搜索目录的深度，
    /// 因此查索引和实时遍历对同一条目算出的分数相同。
    ///
    /// 依次比较：
    /// 1. 名称关键字的匹配质量（多个关键字相加）：名称完全相同 5，去掉扩展名后相同 4，
    ///    开头相同 3，从词的开头匹配 2，其他位置 1；通配符、正则、路径关键字不计分；
    /// 2. 深度：越浅越靠前；
    /// 3. 名称长度：越短越靠前。
    pub fn score(&self, name: &str, depth: usize) -> u32 {
        let mut quality = 0;
        let mut prepared: Option<Prepared<'_>> = None;
        for term in &self.terms {
            if term.negate || term.target != MatchTarget::Name {
                continue;
            }
            let TermMatcher::Substring { finder, fold, pinyin } = &term.inner else { continue };
            let Prepared { text, folded } = prepared.get_or_insert_with(|| {
                Prepared::new(MatchTarget::Name, name, Path::new(""), self.needs_fold)
            });
            let hay: &str = if *fold { folded.as_deref().unwrap_or(text) } else { text };
            let mut q = substring_quality(hay, text, finder.needle());
            if q == 0 && *pinyin {
                q = pinyin_quality(text, needle_str(finder));
            }
            quality += q;
        }
        let quality = quality.min(SCORE_MAX_QUALITY);
        let shallow = 255 - depth.min(255) as u32;
        let short = 255 - name.chars().count().min(255) as u32;
        (quality << 16) | (shallow << 8) | short
    }
}

/// 拼音匹配的质量：覆盖整个名称（或去掉扩展名的部分）4，从开头匹配 3，其他位置 1。
fn pinyin_quality(text: &str, needle: &str) -> u32 {
    let Some(m) = crate::pinyin::find(text, needle) else { return 0 };
    let stem = text.rfind('.').filter(|&d| d > 0).map_or(m.len, |d| text[..d].chars().count());
    match m.start {
        0 if m.end == m.len || m.end == stem => 4,
        0 => 3,
        _ => 1,
    }
}

/// 子串关键字的文本（拼音匹配时一定是 ASCII）。
fn needle_str<'a>(finder: &'a memmem::Finder<'_>) -> &'a str {
    std::str::from_utf8(finder.needle()).unwrap_or_default()
}

/// 匹配质量合计的上限（占分数的高位）。
const SCORE_MAX_QUALITY: u32 = 0xff;

/// 单个子串关键字的匹配质量。`hay` 是用来匹配的文本（可能已小写折叠），
/// `original` 是折叠前的文本，用来识别 `camelCase` 这样的词边界。
fn substring_quality(hay: &str, original: &str, needle: &[u8]) -> u32 {
    let h = hay.as_bytes();
    if needle.is_empty() {
        return 0;
    }
    if h == needle || (h.first() == Some(&b'.') && &h[1..] == needle) {
        return 5;
    }
    if let Some(dot) = hay.rfind('.')
        && dot > 0
        && &h[..dot] == needle
    {
        return 4;
    }
    if h.starts_with(needle) {
        return 3;
    }
    // 折叠没有改变字节偏移时，才能拿原文判断大小写边界。
    let same_layout = original.len() == hay.len();
    let mut found = false;
    for pos in memmem::find_iter(h, needle) {
        found = true;
        let prev = hay[..pos].chars().next_back();
        if prev.is_some_and(|c| !c.is_alphanumeric()) {
            return 2;
        }
        if same_layout {
            let o = original.as_bytes();
            if o[pos].is_ascii_uppercase() && o[pos - 1].is_ascii_lowercase() {
                return 2;
            }
        }
    }
    found as u32
}

/// 用于匹配的文本：NFC 规范化后的名称或路径，以及（需要时）小写折叠后的版本。
/// 纯 ASCII 且无需改动时不分配内存。
struct Prepared<'a> {
    text: Cow<'a, str>,
    /// 为 `None` 时表示不需要折叠，或折叠结果与 `text` 相同。
    folded: Option<String>,
}

impl<'a> Prepared<'a> {
    fn new(target: MatchTarget, name: &'a str, path: &'a Path, needs_fold: bool) -> Self {
        let text = match target {
            MatchTarget::Name => nfc(name),
            MatchTarget::FullPath => match path_for_matching(path) {
                Cow::Borrowed(p) => nfc(p),
                Cow::Owned(p) => Cow::Owned(nfc(&p).into_owned()),
            },
        };
        let folded = if needs_fold {
            match fold(&text) {
                Cow::Borrowed(_) => None,
                Cow::Owned(f) => Some(f),
            }
        } else {
            None
        };
        Prepared { text, folded }
    }
}

fn compile_term(
    term: &Term,
    case: CaseMode,
    target: MatchTarget,
    pinyin: bool,
) -> Result<CompiledTerm, QueryError> {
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
            // 拼音只用于名称、不区分大小写的关键字（智能大小写下写了大写字母就不用拼音）。
            let pinyin =
                pinyin && !case_sensitive && target == MatchTarget::Name && crate::pinyin::eligible(&needle);
            TermMatcher::Substring {
                finder: memmem::Finder::new(needle.as_bytes()).into_owned(),
                fold: !case_sensitive,
                pinyin,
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
    Ok(CompiledTerm { negate: term.negate, target, inner })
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
    fn path_terms_match_full_path_while_others_match_name() {
        let matcher = m(vec![Term::substring("report"), Term::glob("src/*").on_path()]);
        assert!(matcher.matches_name("report.rs", Path::new("/p/src/report.rs")));
        assert!(!matcher.matches_name("report.rs", Path::new("/p/lib/report.rs")));
        // "src" 出现在路径里但不在名称里：名称关键字不会去匹配路径。
        let matcher = m(vec![Term::substring("src")]);
        assert!(!matcher.matches_name("report.rs", Path::new("/p/src/report.rs")));
        let matcher = m(vec![Term::substring("src").on_path().negated()]);
        assert!(!matcher.matches_name("a", Path::new("/p/src/a")));
        assert!(matcher.matches_name("a", Path::new("/p/lib/a")));
    }

    #[test]
    fn score_prefers_better_matches_then_shallower_then_shorter() {
        let matcher = m(vec![Term::substring("report")]);
        let s = |name: &str, depth: usize| matcher.score(name, depth);
        // 匹配质量：完全相同 > 去掉扩展名相同 > 开头 > 词首 > 中间。
        assert!(s("report", 3) > s("report.pdf", 3));
        assert!(s("report.pdf", 3) > s("reports.pdf", 3));
        assert!(s("reports.pdf", 3) > s("annual-report.pdf", 3));
        assert!(s("annual-report.pdf", 3) > s("annualreport.pdf", 3));
        assert_eq!(s(".report", 3) >> 16, s("report", 3) >> 16, "隐藏文件的点不影响匹配质量");
        // 质量优先于深度，深度优先于名称长度。
        assert!(s("report.pdf", 9) > s("reports.pdf", 1));
        assert!(s("report-final-v2.pdf", 1) > s("report-x.pdf", 2));
        assert!(s("report-x.pdf", 2) > s("report-final.pdf", 2));
        // 大小写不敏感时照样识别 camelCase 词边界和"开头相同"。
        assert_eq!(s("Report.PDF", 1), s("report.pdf", 1));
        assert!(s("AnnualReport.pdf", 1) > s("annualreport.pdf", 1));
        // 多个关键字的质量相加；取反、通配符、路径关键字不计分。
        let two = m(vec![Term::substring("2026"), Term::substring("报告"), Term::glob("*.docx")]);
        assert!(two.score("2026 报告.docx", 1) > two.score("2026年度报告.docx", 1));
        let negated = m(vec![Term::substring("draft").negated()]);
        assert_eq!(negated.score("a.txt", 1), negated.score("b.txt", 1));
        // 没有关键字时只按深度和名称长度。
        let none = m(vec![]);
        assert!(none.score("zzzz", 1) > none.score("a", 2));
        assert!(none.score("a", 1) > none.score("ab", 1));
    }

    #[test]
    fn pinyin_matching_is_opt_in_and_scored() {
        let q = |terms: Vec<Term>, pinyin: bool| {
            Matcher::new(&SearchQuery { terms, pinyin, ..Default::default() }).unwrap()
        };
        let off = q(vec![Term::substring("bg")], false);
        assert!(!name_matches(&off, "年度报告.docx"));
        let on = q(vec![Term::substring("bg")], true);
        assert!(name_matches(&on, "年度报告.docx"));
        assert!(name_matches(&on, "bg.txt"), "原样包含仍然匹配");
        assert!(!name_matches(&on, "年度总结.docx"));
        // 大写（智能大小写变成区分大小写）、单个字母、通配符、路径关键字都不用拼音。
        assert!(!name_matches(&q(vec![Term::substring("BG")], true), "年度报告.docx"));
        assert!(!name_matches(&q(vec![Term::substring("b")], true), "报告.docx"));
        assert!(!name_matches(&q(vec![Term::glob("bg*")], true), "报告.docx"));
        assert!(!on_path_matches(&q(vec![Term::substring("bg").on_path()], true), "/p/报告/a.txt"));
        // 取反同样按拼音：排除"草稿"。
        let neg = q(vec![Term::substring("bg"), Term::substring("cg").negated()], true);
        assert!(name_matches(&neg, "报告.docx"));
        assert!(!name_matches(&neg, "报告草稿.docx"));
        // 分数：去扩展名后全部匹配 > 从开头 > 中间；原样匹配照常计分。
        assert!(on.score("报告.docx", 1) > on.score("报告汇总.docx", 1));
        assert!(on.score("报告汇总.docx", 1) > on.score("年度报告.docx", 1));
        assert!(on.score("年度报告.docx", 1) >> 16 > 0);
        assert!(on.score("bg.txt", 1) > on.score("报告.docx", 1), "原样完全相同的最靠前");
    }

    fn on_path_matches(matcher: &Matcher, path: &str) -> bool {
        let p = Path::new(path);
        matcher.matches_name(&p.file_name().unwrap().to_string_lossy(), p)
    }

    #[test]
    fn invalid_patterns_are_errors() {
        let q = SearchQuery { terms: vec![Term::regex("(")], ..Default::default() };
        assert!(matches!(Matcher::new(&q), Err(QueryError::Regex { .. })));
        let q = SearchQuery { terms: vec![Term::glob("[")], ..Default::default() };
        assert!(matches!(Matcher::new(&q), Err(QueryError::Glob { .. })));
    }
}
