//! 索引的核心要求：查索引与实时遍历的结果完全一致。

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::*;
use crate::query::{KindFilter, SizeRange, Term, TimeRange};
use crate::service::{SearchOptions, search_all, search_with_index};

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

/// 一棵覆盖各种情况的目录树。
fn make_tree(root: &Path) {
    write(&root.join("report.pdf"), 2000);
    write(&root.join("Report-final.PDF"), 10);
    write(&root.join("notes.txt"), 5);
    write(&root.join("docs/年度报告.docx"), 300);
    write(&root.join("docs/old/report-2019.pdf"), 50);
    write(&root.join("docs/old/deep/er/est.txt"), 1);
    write(&root.join("src/main.rs"), 100);
    write(&root.join("src/lib.rs"), 100);
    write(&root.join(".hidden/secret.txt"), 3);
    write(&root.join("src/.cache/report.tmp"), 3);
    write(&root.join("node_modules/pkg/report.js"), 3);
    write(&root.join("photos/IMG_0001.jpg"), 4000);
    write(&root.join("photos/IMG_0002.JPG"), 4000);
    fs::create_dir_all(root.join("empty/dir")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("docs"), root.join("docs-link")).unwrap();
}

fn base_query(root: &Path) -> SearchQuery {
    let mut q = SearchQuery::new([root]);
    q.excludes = vec!["node_modules".into()];
    q
}

fn config(root: &Path) -> IndexConfig {
    IndexConfig::new(root, &base_query(root)).unwrap()
}

/// 用索引和实时遍历分别搜索，返回排序后的 (路径, 类型)；同时断言走了索引。
fn both(manager: &IndexManager, q: &SearchQuery) -> (Vec<String>, Vec<String>) {
    let summarize = |o: crate::service::SearchOutcome| {
        let mut v: Vec<String> =
            o.hits.iter().map(|h| format!("{} {} {}", h.path.display(), h.kind.as_str(), h.score)).collect();
        v.sort();
        v
    };
    let live = summarize(search_all(q.clone()).unwrap());
    let options = SearchOptions { progress_interval: None, ..Default::default() };
    let outcome = search_with_index(q.clone(), options, manager).unwrap().collect();
    assert_eq!(outcome.stats.unwrap().indexed_roots, q.roots.len(), "应当走索引：{q:?}");
    (summarize(outcome), live)
}

fn assert_same(manager: &IndexManager, q: &SearchQuery) {
    let (indexed, live) = both(manager, q);
    assert_eq!(indexed, live, "查询：{q:?}");
}

fn queries(root: &Path) -> Vec<SearchQuery> {
    let mut out = Vec::new();
    let q = |f: &dyn Fn(&mut SearchQuery)| {
        let mut q = base_query(root);
        f(&mut q);
        q
    };
    out.push(q(&|_| {}));
    out.push(q(&|q| q.include_hidden = true));
    out.push(q(&|q| q.terms.push(Term::substring("report"))));
    out.push(q(&|q| q.terms.push(Term::substring("Report"))));
    out.push(q(&|q| q.terms.push(Term::substring("报告"))));
    out.push(q(&|q| {
        q.terms.push(Term::substring("ndbg"));
        q.pinyin = true;
    }));
    out.push(q(&|q| {
        q.terms.push(Term::substring("re"));
        q.terms.push(Term::substring("bg").negated());
        q.pinyin = true;
    }));
    out.push(q(&|q| q.terms.push(Term::glob("*.pdf"))));
    out.push(q(&|q| q.terms.push(Term::regex(r"^IMG_\d+"))));
    out.push(q(&|q| {
        q.terms.push(Term::substring("report"));
        q.terms.push(Term::substring("old").negated());
    }));
    out.push(q(&|q| q.terms.push(Term::glob("docs/**/*.pdf").on_path())));
    out.push(q(&|q| q.terms.push(Term::substring("src/").on_path())));
    out.push(q(&|q| q.kind = KindFilter::Dir));
    out.push(q(&|q| q.kind = KindFilter::File));
    out.push(q(&|q| q.kind = KindFilter::Symlink));
    out.push(q(&|q| q.max_depth = Some(1)));
    out.push(q(&|q| q.max_depth = Some(2)));
    out.push(q(&|q| {
        q.max_depth = Some(2);
        q.include_hidden = true;
    }));
    out.push(q(&|q| q.extensions = vec!["pdf".into(), "JPG".into()]));
    out.push(q(&|q| q.size = Some(SizeRange { min: Some(1000), max: None })));
    out.push(q(&|q| q.size = Some(SizeRange { min: None, max: Some(10) })));
    out.push(q(&|q| q.modified = Some(TimeRange::parse("<1d").unwrap())));
    out.push(q(&|q| q.modified = Some(TimeRange::parse(">1d").unwrap())));
    out.push(q(&|q| q.roots = vec![root.join("docs")]));
    out.push(q(&|q| {
        q.roots = vec![root.join("docs/old")];
        q.max_depth = Some(1);
    }));
    out.push(q(&|q| q.roots = vec![root.join(".hidden")]));
    out.push(q(&|q| {
        q.roots = vec![root.join("src"), root.join("photos")];
        q.include_hidden = true;
    }));
    out
}

fn manager_for(root: &Path, snapshots: Option<&Path>) -> IndexManager {
    let m = IndexManager::new(snapshots.map(Path::to_path_buf));
    m.configure(vec![config(root)]);
    assert!(m.wait_ready(Duration::from_secs(20)), "索引没有在规定时间内建好");
    m
}

#[test]
fn index_matches_live_search() {
    let dir = tempfile::tempdir().unwrap();
    make_tree(dir.path());
    let m = manager_for(dir.path(), None);
    let st = &m.status()[0];
    assert_eq!(st.phase, IndexPhase::Ready);
    // 符号链接 docs-link 只在 Unix 上创建。
    assert_eq!(st.entries, if cfg!(unix) { 23 } else { 22 }, "{st:?}");
    for q in queries(dir.path()) {
        assert_same(&m, &q);
    }
    // 拼音查询确实找到了中文名称（而不是两边都为空）。
    let mut q = base_query(dir.path());
    q.terms.push(Term::substring("ndbg"));
    q.pinyin = true;
    let (indexed, _) = both(&m, &q);
    assert_eq!(indexed.len(), 1);
    assert!(indexed[0].contains("年度报告.docx"), "{indexed:?}");
}

#[test]
fn incompatible_settings_and_excluded_roots_fall_back_to_live() {
    let dir = tempfile::tempdir().unwrap();
    make_tree(dir.path());
    let m = manager_for(dir.path(), None);
    let options = SearchOptions { progress_interval: None, ..Default::default() };

    // 排除规则与索引不同。
    let mut q = base_query(dir.path());
    q.excludes.clear();
    let stats = search_with_index(q, options, &m).unwrap().collect().stats.unwrap();
    assert_eq!(stats.indexed_roots, 0);
    assert!(stats.hits > 0);

    // 搜索目录本身被排除（不在索引里）：实时遍历，结果与没有索引时相同。
    let mut q = base_query(dir.path());
    q.roots = vec![dir.path().join("node_modules")];
    let outcome = search_with_index(q.clone(), options, &m).unwrap().collect();
    assert_eq!(outcome.stats.unwrap().indexed_roots, 0);
    assert_eq!(outcome.hits.len(), search_all(q).unwrap().hits.len());
}

#[test]
fn limit_is_respected() {
    let dir = tempfile::tempdir().unwrap();
    make_tree(dir.path());
    let m = manager_for(dir.path(), None);
    let mut q = base_query(dir.path());
    q.limit = Some(3);
    let options = SearchOptions { progress_interval: None, ..Default::default() };
    let outcome = search_with_index(q, options, &m).unwrap().collect();
    assert_eq!(outcome.hits.len(), 3);
    assert!(outcome.stats.unwrap().truncated);

    // 超过上限时留下的是最相关的：report.pdf（去掉扩展名后完全相同）、
    // Report-final.PDF（开头相同、在第一层），而不是更深的 docs/old/report-2019.pdf。
    let mut q = base_query(dir.path());
    q.terms = vec![Term::substring("report")];
    q.limit = Some(2);
    let outcome = search_with_index(q, options, &m).unwrap().collect();
    let mut names: Vec<String> =
        outcome.hits.iter().map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["Report-final.PDF", "report.pdf"]);
    assert!(outcome.stats.unwrap().truncated);
}

#[test]
fn incremental_updates_match_live_search() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    make_tree(root);
    let cfg = config(root);
    let excluder = cfg.excluder().unwrap();
    let stop = AtomicBool::new(false);
    let data = build::scan(&cfg.root, &cfg, &excluder, &stop, &AtomicU64::new(0)).unwrap();
    let lock = RwLock::new(Some(data));

    // 各种变化：新建文件 / 嵌套目录、删除、改名目录、文件换成目录、修改大小、被排除的新目录。
    write(&root.join("new.txt"), 7);
    write(&root.join("a/b/c/deep-new.md"), 7);
    fs::remove_file(root.join("notes.txt")).unwrap();
    fs::rename(root.join("docs/old"), root.join("docs/archive")).unwrap();
    fs::remove_file(root.join("src/lib.rs")).unwrap();
    write(&root.join("src/lib.rs/inner.rs"), 1);
    write(&root.join("report.pdf"), 5);
    write(&root.join("x/node_modules/y.js"), 1);
    fs::remove_dir_all(root.join("photos")).unwrap();

    let events = [
        "new.txt",
        "a/b/c/deep-new.md",
        "a/b",
        "notes.txt",
        "docs/old",
        "docs/archive",
        "src/lib.rs",
        "src/lib.rs/inner.rs",
        "report.pdf",
        "x/node_modules/y.js",
        "photos/IMG_0001.jpg",
        "photos",
        "does/not/exist",
    ];
    let paths: Vec<PathBuf> = events.iter().map(|e| root.join(e)).collect();
    assert!(update::apply(&lock, &cfg, &excluder, &paths, &stop));
    // 同样的事件再处理一遍不应有变化。
    assert!(!update::apply(&lock, &cfg, &excluder, &paths, &stop));

    let fresh = build::scan(&cfg.root, &cfg, &excluder, &stop, &AtomicU64::new(0)).unwrap();
    let updated = lock.read().unwrap().clone().unwrap();
    assert_eq!(paths_of(&updated), paths_of(&fresh));
    assert_eq!(updated.entry(updated.lookup(&root.join("report.pdf")).unwrap()).size, 5);

    // 压缩后内容不变。
    let mut compacted = updated.clone();
    compacted.compact();
    assert_eq!(compacted.deleted(), 0);
    assert_eq!(paths_of(&compacted), paths_of(&fresh));
}

#[test]
fn case_only_rename_does_not_leave_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("Foo/a.txt"), 1);
    let cfg = config(root);
    let excluder = cfg.excluder().unwrap();
    let stop = AtomicBool::new(false);
    let lock = RwLock::new(build::scan(&cfg.root, &cfg, &excluder, &stop, &AtomicU64::new(0)));

    fs::rename(root.join("Foo"), root.join("foo")).unwrap();
    // 两种事件顺序都要得到同样的结果。
    for order in [["Foo", "foo"], ["foo", "Foo"]] {
        let paths: Vec<PathBuf> = order.iter().map(|p| root.join(p)).collect();
        update::apply(&lock, &cfg, &excluder, &paths, &stop);
        let fresh = build::scan(&cfg.root, &cfg, &excluder, &stop, &AtomicU64::new(0)).unwrap();
        assert_eq!(paths_of(lock.read().unwrap().as_ref().unwrap()), paths_of(&fresh), "{order:?}");
    }
}

/// 子条目很多的目录在一批更新里改用名称表查找，结果要与逐个比较时一样。
#[test]
fn large_directory_batches_match_live_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // 从少于名称表的下限开始，让目录在一批里跨过它。
    for i in 0..40 {
        write(&root.join(format!("big/old-{i}.txt")), 1);
    }
    let cfg = config(root);
    let excluder = cfg.excluder().unwrap();
    let stop = AtomicBool::new(false);
    let lock = RwLock::new(build::scan(&cfg.root, &cfg, &excluder, &stop, &AtomicU64::new(0)));
    let check = |paths: &[PathBuf], step: &str| {
        assert!(update::apply(&lock, &cfg, &excluder, paths, &stop), "{step}");
        let fresh = build::scan(&cfg.root, &cfg, &excluder, &stop, &AtomicU64::new(0)).unwrap();
        assert_eq!(paths_of(lock.read().unwrap().as_ref().unwrap()), paths_of(&fresh), "{step}");
        // 同样的事件再处理一遍，内容不变。
        update::apply(&lock, &cfg, &excluder, paths, &stop);
        assert_eq!(paths_of(lock.read().unwrap().as_ref().unwrap()), paths_of(&fresh), "{step}：重复");
    };

    let mut paths: Vec<PathBuf> = (0..300).map(|i| root.join(format!("big/新文件-{i}.TXT"))).collect();
    paths.iter().for_each(|p| write(p, 1));
    write(&root.join("big/sub/inner.txt"), 1);
    paths.push(root.join("big/sub/inner.txt"));
    paths.push(root.join("big/sub"));
    check(&paths, "新建");

    // 同一批里：只改大小写的改名、删除、文件换成目录、删除后重建。
    let big = |n: &str| root.join("big").join(n);
    fs::rename(big("old-1.txt"), big("OLD-1.txt")).unwrap();
    fs::rename(big("sub"), big("Sub")).unwrap();
    fs::remove_file(big("old-2.txt")).unwrap();
    fs::remove_file(big("old-3.txt")).unwrap();
    write(&big("old-3.txt/inside.txt"), 1);
    fs::remove_file(big("新文件-7.TXT")).unwrap();
    write(&big("新文件-7.TXT"), 9);
    let names = [
        "old-1.txt",
        "OLD-1.txt",
        "Sub/inner.txt",
        "sub",
        "Sub",
        "old-2.txt",
        "old-3.txt/inside.txt",
        "old-3.txt",
        "新文件-7.TXT",
    ];
    check(&names.map(big), "混合变化");

    fs::remove_dir_all(root.join("big")).unwrap();
    let mut gone = paths;
    gone.insert(0, root.join("big"));
    check(&gone, "全部删除");
}

fn paths_of(data: &IndexData) -> Vec<String> {
    let mut v: Vec<String> = (1..data.capacity() as u32)
        .filter(|&i| !data.entry(i).is_deleted())
        .map(|i| format!("{} {}", data.path(i).display(), data.entry(i).kind().as_str()))
        .collect();
    v.sort();
    v
}

#[test]
fn snapshot_round_trip_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tree");
    make_tree(&root);
    let cfg = config(&root);
    let excluder = cfg.excluder().unwrap();
    let mut data =
        build::scan(&cfg.root, &cfg, &excluder, &AtomicBool::new(false), &AtomicU64::new(0)).unwrap();
    data.add_unreadable(crate::service::SearchWarning {
        path: Some(root.join("locked")),
        kind: crate::service::WarningKind::PermissionDenied,
        message: "没有访问权限".into(),
    });
    data.remove(data.lookup(&root.join("docs")).unwrap());

    let file = dir.path().join("snap.idx");
    snapshot::save(&file, &data, 42).unwrap();
    let (loaded, saved) = snapshot::load(&file, &root, 42).unwrap();
    assert!(saved.is_some_and(|t| t <= SystemTime::now()));
    assert_eq!(paths_of(&loaded), paths_of(&data));
    assert_eq!(loaded.unreadable, data.unreadable);
    assert_eq!(loaded.deleted(), 0);

    assert!(snapshot::load(&file, &root, 43).is_err(), "指纹不符");
    assert!(snapshot::load(&file, &dir.path().join("other"), 42).is_err(), "根目录不符");
    let bytes = fs::read(&file).unwrap();
    fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    assert!(snapshot::load(&file, &root, 42).is_err(), "文件不完整");
}

#[test]
fn manager_loads_snapshot_and_keeps_unchanged_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tree");
    let snaps = dir.path().join("snaps");
    make_tree(&root);
    {
        let m = manager_for(&root, Some(&snaps));
        m.shutdown();
    }
    assert_eq!(fs::read_dir(&snaps).unwrap().count(), 1, "应当保存了快照");

    // 下次启动先用快照，之后校验完成。
    let m = manager_for(&root, Some(&snaps));
    let before = m.status()[0].clone();
    assert_eq!(before.phase, IndexPhase::Ready);
    for q in queries(&root).into_iter().take(5) {
        assert_same(&m, &q);
    }

    // 同样的设置再配置一次：索引保留，不重新扫描。
    m.configure(vec![config(&root)]);
    assert_eq!(m.status()[0].updated, before.updated);

    // 设置变了：重新建立。
    let mut q = base_query(&root);
    q.excludes = vec!["src".into()];
    m.configure(vec![IndexConfig::new(&root, &q).unwrap()]);
    assert!(m.wait_ready(Duration::from_secs(20)));
    q.terms.push(Term::substring("main"));
    let (indexed, live) = both(&m, &q);
    assert!(indexed.is_empty());
    assert_eq!(indexed, live);

    // 目录不存在：失败状态，搜索照常实时遍历。
    m.configure(vec![config(&dir.path().join("missing"))]);
    assert!(m.wait_ready(Duration::from_secs(5)));
    assert_eq!(m.status()[0].phase, IndexPhase::Failed);
}

#[test]
fn watcher_picks_up_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    make_tree(root);
    let m = manager_for(root, None);
    let mut q = base_query(root);
    q.terms.push(Term::substring("watched-file"));
    let options = SearchOptions { progress_interval: None, ..Default::default() };
    let hits = || -> Vec<PathBuf> {
        search_with_index(q.clone(), options, &m)
            .unwrap()
            .collect()
            .hits
            .into_iter()
            .map(|h| h.path)
            .collect()
    };
    let wait_for = |want: &[PathBuf]| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if hits() == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    };

    let created = root.join("sub/dir/watched-file.txt");
    write(&created, 1);
    assert!(wait_for(std::slice::from_ref(&created)), "新文件应当出现在索引里：{:?}", hits());
    fs::rename(root.join("sub"), root.join("moved")).unwrap();
    assert!(wait_for(&[root.join("moved/dir/watched-file.txt")]), "改名后的路径：{:?}", hits());
    fs::remove_dir_all(root.join("moved")).unwrap();
    assert!(wait_for(&[]), "删除的文件应当从索引里消失：{:?}", hits());
}
