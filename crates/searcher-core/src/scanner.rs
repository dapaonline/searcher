//! 实时遍历器：基于 `ignore` crate 的多线程目录遍历。

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::SyncSender;

use ignore::{DirEntry, WalkBuilder, WalkState};

use crate::error::QueryError;
use crate::exclude::Excluder;
use crate::matcher::Matcher;
use crate::query::{EntryKind, SearchQuery};
use crate::service::{CancelToken, SearchHit, SearchWarning, WarningKind};

/// 编译好、校验过的搜索计划。
#[derive(Debug)]
pub(crate) struct Plan {
    pub roots: Vec<PathBuf>,
    pub matcher: Matcher,
    pub excluder: Excluder,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    pub same_file_system: bool,
    pub max_depth: Option<usize>,
    pub limit: Option<usize>,
    pub with_metadata: bool,
    pub threads: usize,
}

impl Plan {
    pub fn new(query: SearchQuery) -> Result<Self, QueryError> {
        let matcher = Matcher::new(&query)?;
        let excluder = Excluder::new(&query)?;
        let roots = resolve_roots(&query.roots)?;
        Ok(Plan {
            roots,
            matcher,
            excluder,
            include_hidden: query.include_hidden,
            follow_symlinks: query.follow_symlinks,
            same_file_system: query.same_file_system,
            max_depth: query.max_depth,
            limit: query.limit,
            with_metadata: query.with_metadata,
            threads: query.threads,
        })
    }
}

/// 把搜索目录转换为绝对路径并校验；为空时使用当前目录。
pub(crate) fn resolve_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>, QueryError> {
    let cwd;
    let roots: &[PathBuf] = if roots.is_empty() {
        cwd = [PathBuf::from(".")];
        &cwd
    } else {
        roots
    };
    let mut out: Vec<PathBuf> = Vec::with_capacity(roots.len());
    for root in roots {
        let abs = absolutize(root)?;
        match std::fs::metadata(&abs) {
            Ok(md) if md.is_dir() => {}
            Ok(_) => return Err(QueryError::RootNotDir(root.clone())),
            Err(_) => return Err(QueryError::RootNotFound(root.clone())),
        }
        if !out.contains(&abs) {
            out.push(abs);
        }
    }
    Ok(out)
}

/// 转为绝对路径并去掉 `.` 组成部分（不解析符号链接，不访问文件系统）。
pub fn absolutize(path: &std::path::Path) -> Result<PathBuf, QueryError> {
    let abs = std::path::absolute(path).map_err(QueryError::CurrentDir)?;
    Ok(abs.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect())
}

#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub entries: AtomicU64,
    pub dirs: AtomicU64,
    pub hits: AtomicU64,
    pub warnings: AtomicU64,
    pub truncated: AtomicBool,
}

pub(crate) enum ScanMsg {
    Hit(SearchHit),
    Warning(SearchWarning),
}

/// 执行遍历，阻塞直到完成、被取消或达到结果上限。
pub(crate) fn run(plan: Arc<Plan>, cancel: CancelToken, counters: Arc<Counters>, tx: SyncSender<ScanMsg>) {
    let mut builder = WalkBuilder::new(&plan.roots[0]);
    for root in &plan.roots[1..] {
        builder.add(root);
    }
    builder
        // 通用文件搜索不应受 .gitignore 等规则影响。
        .standard_filters(false)
        .hidden(!plan.include_hidden)
        .follow_links(plan.follow_symlinks)
        .same_file_system(plan.same_file_system)
        .max_depth(plan.max_depth)
        .threads(if plan.threads == 0 { crate::platform::default_threads() } else { plan.threads });
    if !plan.excluder.is_empty() {
        let p = Arc::clone(&plan);
        builder.filter_entry(move |e| {
            e.depth() == 0
                || !p.excluder.is_excluded(
                    &e.file_name().to_string_lossy(),
                    e.path(),
                    e.file_type().is_some_and(|t| t.is_dir()),
                )
        });
    }

    builder.build_parallel().run(|| {
        let plan = Arc::clone(&plan);
        let cancel = cancel.clone();
        let counters = Arc::clone(&counters);
        let tx = tx.clone();
        Box::new(move |res| visit(&plan, &cancel, &counters, &tx, res))
    });
}

fn visit(
    plan: &Plan,
    cancel: &CancelToken,
    counters: &Counters,
    tx: &SyncSender<ScanMsg>,
    res: Result<DirEntry, ignore::Error>,
) -> WalkState {
    if cancel.is_cancelled() || counters.truncated.load(Relaxed) {
        return WalkState::Quit;
    }
    let entry = match res {
        Ok(e) => e,
        Err(err) => {
            counters.warnings.fetch_add(1, Relaxed);
            return match tx.send(ScanMsg::Warning(to_warning(&err))) {
                Ok(()) => WalkState::Continue,
                Err(_) => WalkState::Quit,
            };
        }
    };
    // 搜索目录本身不作为结果。
    if entry.depth() == 0 {
        return WalkState::Continue;
    }
    counters.entries.fetch_add(1, Relaxed);
    let kind = EntryKind::from_file_type(entry.file_type());
    if kind == EntryKind::Dir {
        counters.dirs.fetch_add(1, Relaxed);
    }

    let m = &plan.matcher;
    if !m.matches_kind(kind) {
        return WalkState::Continue;
    }
    let name = entry.file_name().to_string_lossy();
    if !m.matches_name(&name, entry.path()) {
        return WalkState::Continue;
    }
    let score = m.score(&name, entry.depth());
    let metadata = if m.needs_metadata() || plan.with_metadata { entry.metadata().ok() } else { None };
    if m.needs_metadata() && !metadata.as_ref().is_some_and(|md| m.matches_metadata(kind, md)) {
        return WalkState::Continue;
    }

    let n = counters.hits.fetch_add(1, Relaxed);
    if plan.limit.is_some_and(|limit| n as usize >= limit) {
        counters.hits.fetch_sub(1, Relaxed);
        counters.truncated.store(true, Relaxed);
        return WalkState::Quit;
    }
    let (size, modified) = match &metadata {
        Some(md) => (if md.is_file() { Some(md.len()) } else { None }, md.modified().ok()),
        None => (None, None),
    };
    let hit = SearchHit { path: entry.into_path(), kind, size, modified, score };
    match tx.send(ScanMsg::Hit(hit)) {
        Ok(()) => WalkState::Continue,
        Err(_) => WalkState::Quit,
    }
}

pub(crate) fn to_warning(err: &ignore::Error) -> SearchWarning {
    fn path_of(e: &ignore::Error) -> Option<PathBuf> {
        match e {
            ignore::Error::WithPath { path, .. } => Some(path.clone()),
            ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => path_of(err),
            ignore::Error::Loop { child, .. } => Some(child.clone()),
            _ => None,
        }
    }
    fn loop_of(e: &ignore::Error) -> Option<&PathBuf> {
        match e {
            ignore::Error::Loop { ancestor, .. } => Some(ancestor),
            ignore::Error::WithPath { err, .. }
            | ignore::Error::WithDepth { err, .. }
            | ignore::Error::WithLineNumber { err, .. } => loop_of(err),
            _ => None,
        }
    }

    let (kind, message) = if let Some(ancestor) = loop_of(err) {
        (WarningKind::Loop, format!("符号链接循环，指向上级目录 {}", ancestor.display()))
    } else if let Some(io) = err.io_error() {
        let kind = match io.kind() {
            ErrorKind::PermissionDenied => WarningKind::PermissionDenied,
            ErrorKind::NotFound => WarningKind::NotFound,
            _ => WarningKind::Other,
        };
        let message = match kind {
            WarningKind::PermissionDenied => format!("没有访问权限（{io}）"),
            WarningKind::NotFound => format!("路径不存在或链接已失效（{io}）"),
            _ => io.to_string(),
        };
        (kind, message)
    } else {
        (WarningKind::Other, err.to_string())
    };
    SearchWarning { path: path_of(err), kind, message }
}
