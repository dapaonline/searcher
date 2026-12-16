//! 端到端测试：在临时目录里构造文件树，验证搜索结果。

use std::fs;
use std::time::{Duration, SystemTime};

use searcher_core::{
    CaseMode, KindFilter, MatchTarget, QueryError, SearchEvent, SearchOptions, SearchQuery, SizeRange, Term,
    TimeRange, search, search_all,
};
use tempfile::TempDir;

/// 按描述创建文件树：以 `/` 结尾的是目录，其余是空文件。
fn tree(spec: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for item in spec {
        let p = dir.path().join(item.trim_end_matches('/'));
        if item.ends_with('/') {
            fs::create_dir_all(&p).unwrap();
        } else {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"").unwrap();
        }
    }
    dir
}

fn query(dir: &TempDir) -> SearchQuery {
    SearchQuery::new([dir.path()])
}

/// 执行搜索，返回相对路径（分隔符统一为 `/`），已排序。
fn run(dir: &TempDir, q: SearchQuery) -> Vec<String> {
    let outcome = search_all(q).unwrap();
    let root = searcher_core::absolutize(dir.path()).unwrap();
    let mut v: Vec<String> = outcome
        .hits
        .iter()
        .map(|h| h.path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    v.sort();
    v
}

#[test]
fn substring_finds_files_and_folders() {
    let d = tree(&["report.pdf", "docs/Annual Report/", "docs/annual-report.docx", "notes.txt"]);
    let q = query(&d).term(Term::substring("report"));
    assert_eq!(run(&d, q), ["docs/Annual Report", "docs/annual-report.docx", "report.pdf"]);
}

#[test]
fn empty_query_lists_everything_except_root() {
    let d = tree(&["a/b/c.txt"]);
    assert_eq!(run(&d, query(&d)), ["a", "a/b", "a/b/c.txt"]);
}

#[test]
fn smart_case_and_explicit_case_modes() {
    let d = tree(&["Report.txt", "report.md"]);
    assert_eq!(run(&d, query(&d).term(Term::substring("report"))), ["Report.txt", "report.md"]);
    assert_eq!(run(&d, query(&d).term(Term::substring("Report"))), ["Report.txt"]);

    let mut q = query(&d).term(Term::substring("report"));
    q.case = CaseMode::Sensitive;
    assert_eq!(run(&d, q), ["report.md"]);

    let mut q = query(&d).term(Term::substring("REPORT"));
    q.case = CaseMode::Insensitive;
    assert_eq!(run(&d, q), ["Report.txt", "report.md"]);
}

#[test]
fn glob_and_regex() {
    let d = tree(&["app.log", "app.log.1", "IMG_0001.jpg", "IMG_12.jpg", "img_0002.heic"]);
    assert_eq!(run(&d, query(&d).term(Term::glob("*.log"))), ["app.log"]);
    assert_eq!(run(&d, query(&d).term(Term::glob("IMG_????.*"))), ["IMG_0001.jpg"]);
    assert_eq!(
        run(&d, query(&d).term(Term::regex(r"^img_\d{4}\.(jpe?g|heic)$"))),
        ["IMG_0001.jpg", "img_0002.heic"]
    );
}

#[test]
fn kind_filter() {
    let d = tree(&["data/", "data.csv", "sub/data/"]);
    let mut q = query(&d).term(Term::substring("data"));
    q.kind = KindFilter::Dir;
    assert_eq!(run(&d, q), ["data", "sub/data"]);
    let mut q = query(&d).term(Term::substring("data"));
    q.kind = KindFilter::File;
    assert_eq!(run(&d, q), ["data.csv"]);
}

#[test]
fn and_terms_and_negation() {
    let d = tree(&["2026年度报告.docx", "2026年度报告-草稿.docx", "2025年度报告.docx"]);
    let q = query(&d)
        .term(Term::substring("报告"))
        .term(Term::substring("2026"))
        .term(Term::substring("草稿").negated());
    assert_eq!(run(&d, q), ["2026年度报告.docx"]);
}

#[test]
fn extension_filter() {
    let d = tree(&["a.PDF", "b.pdf.bak", "c.tar.gz", "d.gz", "e.docx"]);
    let mut q = query(&d);
    q.extensions = vec!["pdf".into(), "tar.gz".into(), "docx".into()];
    assert_eq!(run(&d, q), ["a.PDF", "c.tar.gz", "e.docx"]);
}

#[test]
fn hidden_entries_are_skipped_by_default() {
    let d = tree(&[".git/config", ".env", "visible.txt", "src/.cache/x.txt"]);
    assert_eq!(run(&d, query(&d)), ["src", "visible.txt"]);
    let mut q = query(&d);
    q.include_hidden = true;
    assert_eq!(
        run(&d, q),
        [".env", ".git", ".git/config", "src", "src/.cache", "src/.cache/x.txt", "visible.txt"]
    );
}

#[test]
fn excludes_prune_whole_subtrees() {
    let d = tree(&["app/node_modules/lib/index.js", "app/index.js", "docs/old/index.js", "docs/index.js"]);
    let mut q = query(&d).term(Term::substring("index"));
    q.excludes = vec!["node_modules".into(), "docs/old".into()];
    assert_eq!(run(&d, q), ["app/index.js", "docs/index.js"]);
}

#[test]
fn full_path_matching() {
    let d = tree(&["src/main.rs", "tests/main.rs", "src/lib.rs"]);
    let mut q = query(&d).term(Term::substring("src/main"));
    q.match_target = MatchTarget::FullPath;
    assert_eq!(run(&d, q), ["src/main.rs"]);

    let mut q = query(&d).term(Term::glob("src/*.rs"));
    q.match_target = MatchTarget::FullPath;
    assert_eq!(run(&d, q), ["src/lib.rs", "src/main.rs"]);
}

#[test]
fn max_depth() {
    let d = tree(&["a/b/c/d.txt"]);
    let mut q = query(&d);
    q.max_depth = Some(1);
    assert_eq!(run(&d, q), ["a"]);
    let mut q = query(&d);
    q.max_depth = Some(2);
    assert_eq!(run(&d, q), ["a", "a/b"]);
}

#[test]
fn size_filter_only_matches_files() {
    let d = tree(&["dir/"]);
    fs::write(d.path().join("small.bin"), vec![0u8; 100]).unwrap();
    fs::write(d.path().join("big.bin"), vec![0u8; 5000]).unwrap();
    let mut q = query(&d);
    q.size = Some(SizeRange::parse("+1k").unwrap());
    assert_eq!(run(&d, q), ["big.bin"]);
    let mut q = query(&d);
    q.size = Some(SizeRange::parse("-1k").unwrap());
    assert_eq!(run(&d, q), ["small.bin"]);
}

#[test]
fn modified_time_filter() {
    let d = tree(&["new.txt", "old.txt"]);
    let old = SystemTime::now() - Duration::from_secs(30 * 86_400);
    fs::File::options().write(true).open(d.path().join("old.txt")).unwrap().set_modified(old).unwrap();

    let mut q = query(&d);
    q.modified = Some(TimeRange::since("7d").unwrap());
    assert_eq!(run(&d, q), ["new.txt"]);
    let mut q = query(&d);
    q.modified = Some(TimeRange::until("7d").unwrap());
    assert_eq!(run(&d, q), ["old.txt"]);
}

#[test]
fn metadata_is_filled_on_request() {
    let d = tree(&["dir/"]);
    fs::write(d.path().join("f.txt"), b"hello").unwrap();
    let mut q = query(&d).term(Term::substring("f.txt"));
    q.with_metadata = true;
    let hits = search_all(q).unwrap().hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].size, Some(5));
    assert!(hits[0].modified.is_some());
}

#[test]
fn limit_truncates_results() {
    let names: Vec<String> = (0..50).map(|i| format!("file{i}.txt")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let d = tree(&refs);
    let mut q = query(&d);
    q.limit = Some(10);
    let outcome = search_all(q).unwrap();
    assert_eq!(outcome.hits.len(), 10);
    let stats = outcome.stats.unwrap();
    assert!(stats.truncated);
    assert_eq!(stats.hits, 10);
}

#[test]
fn decomposed_unicode_names_match_composed_patterns() {
    // macOS 上常见的 NFD 文件名（e + 组合重音符）。
    let d = tree(&["cafe\u{301}-menu.txt", "中文报告.txt"]);
    assert_eq!(run(&d, query(&d).term(Term::substring("café"))).len(), 1);
    assert_eq!(run(&d, query(&d).term(Term::substring("报告"))), ["中文报告.txt"]);
}

#[test]
fn multiple_roots_and_stats() {
    let a = tree(&["x/target.txt"]);
    let b = tree(&["target/", "other.txt"]);
    let q = SearchQuery::new([a.path(), b.path()]).term(Term::substring("target"));
    let outcome = search_all(q).unwrap();
    assert_eq!(outcome.hits.len(), 2);
    let stats = outcome.stats.unwrap();
    assert_eq!(stats.hits, 2);
    assert_eq!(stats.entries, 4);
    assert!(!stats.cancelled && !stats.truncated);
}

#[test]
fn invalid_roots_are_errors() {
    let d = tree(&["file.txt"]);
    let missing = SearchQuery::new([d.path().join("nope")]);
    assert!(matches!(search_all(missing), Err(QueryError::RootNotFound(_))));
    let file = SearchQuery::new([d.path().join("file.txt")]);
    assert!(matches!(search_all(file), Err(QueryError::RootNotDir(_))));
}

#[test]
fn cancel_ends_the_stream_with_done() {
    let names: Vec<String> = (0..2000).map(|i| format!("d{}/f{i}.txt", i % 40)).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let d = tree(&refs);
    let handle = search(query(&d), SearchOptions::default()).unwrap();
    handle.cancel();
    let mut done = None;
    while let Ok(event) = handle.events().recv_timeout(Duration::from_secs(10)) {
        if let SearchEvent::Done(s) = event {
            done = Some(s);
            break;
        }
    }
    let stats = done.expect("取消后应收到 Done 事件");
    assert!(stats.cancelled);
}

#[test]
fn dropping_the_handle_stops_the_search() {
    let d = tree(&["a.txt", "b.txt"]);
    let handle = search(query(&d), SearchOptions::default()).unwrap();
    drop(handle); // 不应死锁或 panic
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    #[test]
    fn symlinks_are_not_followed_by_default() {
        let d = tree(&["real/inner.txt"]);
        symlink(d.path().join("real"), d.path().join("link")).unwrap();
        assert_eq!(run(&d, query(&d)), ["link", "real", "real/inner.txt"]);

        let mut q = query(&d);
        q.kind = KindFilter::Symlink;
        assert_eq!(run(&d, q), ["link"]);

        let mut q = query(&d);
        q.follow_symlinks = true;
        assert_eq!(run(&d, q), ["link", "link/inner.txt", "real", "real/inner.txt"]);
    }

    #[test]
    fn symlink_loops_are_reported_not_followed_forever() {
        let d = tree(&["a/file.txt"]);
        symlink(d.path().join("a"), d.path().join("a/loop")).unwrap();
        let mut q = query(&d);
        q.follow_symlinks = true;
        let outcome = search_all(q).unwrap();
        assert!(outcome.warnings.iter().any(|w| w.kind == searcher_core::WarningKind::Loop));
    }

    #[test]
    fn unreadable_directories_become_warnings() {
        let d = tree(&["locked/secret.txt", "open/file.txt"]);
        let locked = d.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // root 用户不受权限限制，此时跳过断言。
        let readable = fs::read_dir(&locked).is_ok();
        let outcome = search_all(query(&d)).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }
        assert!(outcome.warnings.iter().any(|w| w.kind == searcher_core::WarningKind::PermissionDenied));
        assert!(outcome.hits.iter().any(|h| h.path.ends_with(Path::new("open/file.txt"))));
    }
}
