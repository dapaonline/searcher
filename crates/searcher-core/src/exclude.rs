//! 排除规则：在遍历阶段判断，命中的目录整棵子树直接跳过。

use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::error::QueryError;
use crate::matcher::anchor_path_glob;
use crate::platform;
use crate::query::SearchQuery;
use crate::text::{nfc, path_for_matching};

#[derive(Debug)]
pub struct Excluder {
    /// 不含 `/` 的规则，匹配名称。
    names: GlobSet,
    /// 含 `/` 的规则，匹配完整路径。
    paths: GlobSet,
    /// 平台默认排除的目录（绝对路径）。
    fixed: Vec<PathBuf>,
}

impl Excluder {
    pub fn new(query: &SearchQuery) -> Result<Self, QueryError> {
        // Windows 和 macOS 的默认文件系统都不区分大小写，排除规则也照此处理。
        let case_insensitive = cfg!(any(windows, target_os = "macos"));
        let mut names = GlobSetBuilder::new();
        let mut paths = GlobSetBuilder::new();
        for raw in &query.excludes {
            let pattern = raw.trim().trim_end_matches(['/', '\\']);
            if pattern.is_empty() {
                continue;
            }
            let is_path = pattern.contains('/') || (cfg!(windows) && pattern.contains('\\'));
            let glob = if is_path { anchor_path_glob(pattern) } else { nfc(pattern).into_owned() };
            let compiled = GlobBuilder::new(&glob)
                .case_insensitive(case_insensitive)
                .literal_separator(is_path)
                .backslash_escape(!cfg!(windows))
                .build()
                .map_err(|source| QueryError::Exclude { pattern: raw.clone(), source })?;
            if is_path {
                paths.add(compiled);
            } else {
                names.add(compiled);
            }
        }
        let build = |b: GlobSetBuilder| {
            b.build().map_err(|source| QueryError::Exclude { pattern: query.excludes.join(", "), source })
        };
        let fixed = if query.use_default_excludes { platform::default_excludes() } else { Vec::new() };
        Ok(Excluder { names: build(names)?, paths: build(paths)?, fixed })
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.paths.is_empty() && self.fixed.is_empty()
    }

    pub fn is_excluded(&self, name: &str, path: &Path, is_dir: bool) -> bool {
        if is_dir && self.fixed.iter().any(|p| platform::same_path(p, path)) {
            return true;
        }
        if !self.names.is_empty() && self.names.is_match(&*nfc(name)) {
            return true;
        }
        if !self.paths.is_empty() {
            let p = path_for_matching(path);
            if self.paths.is_match(&*nfc(&p)) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(patterns: &[&str]) -> Excluder {
        let q =
            SearchQuery { excludes: patterns.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        Excluder::new(&q).unwrap()
    }

    #[test]
    fn name_patterns_match_anywhere() {
        let e = ex(&["node_modules", "*.tmp", "build/"]);
        assert!(e.is_excluded("node_modules", Path::new("/a/b/node_modules"), true));
        assert!(e.is_excluded("x.tmp", Path::new("/a/x.tmp"), false));
        assert!(e.is_excluded("build", Path::new("/a/build"), true));
        assert!(!e.is_excluded("src", Path::new("/a/src"), true));
    }

    #[test]
    fn path_patterns_match_full_path() {
        let e = ex(&["docs/old"]);
        assert!(e.is_excluded("old", Path::new("/p/docs/old"), true));
        assert!(!e.is_excluded("old", Path::new("/p/src/old"), true));
    }

    #[test]
    fn invalid_exclude_is_error() {
        let q = SearchQuery { excludes: vec!["[".into()], ..Default::default() };
        assert!(matches!(Excluder::new(&q), Err(QueryError::Exclude { .. })));
    }
}
