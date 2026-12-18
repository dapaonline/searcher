//! 建立索引：用与实时搜索相同的遍历器（`ignore`）扫描一棵目录树。
//!
//! 遍历是多线程的，结果经通道交给调用线程插入 [`IndexData`]。目录项总是在它的
//! 子条目之前发出（子条目要等目录被读取后才会产生），所以按接收顺序插入就满足
//! "父目录下标小于子条目"的不变式；万一乱序，先暂存，最后再补插。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;

use ignore::{WalkBuilder, WalkState};

use super::IndexConfig;
use super::data::{Attrs, IndexData};
use crate::exclude::Excluder;
use crate::query::EntryKind;
use crate::scanner::to_warning;
use crate::service::SearchWarning;

enum Item {
    Entry { path: PathBuf, depth: usize, name: String, attrs: Attrs },
    Unreadable(SearchWarning),
}

/// 扫描 `start`（含它自己，作为结果里的条目 0）。被 `stop` 中止时返回 `None`。
/// `progress` 累加已扫描的条目数。
pub(crate) fn scan(
    start: &Path,
    config: &IndexConfig,
    excluder: &Excluder,
    stop: &AtomicBool,
    progress: &AtomicU64,
) -> Option<IndexData> {
    let mut builder = WalkBuilder::new(start);
    builder
        .standard_filters(false)
        // 索引包含隐藏条目，搜索时再按需过滤。
        .hidden(false)
        .follow_links(config.follow_symlinks)
        .same_file_system(config.same_file_system)
        .threads(if config.threads == 0 { crate::platform::default_threads() } else { config.threads });

    let (tx, rx) = mpsc::sync_channel::<Item>(16 * 1024);
    let mut data = IndexData::new(start.to_path_buf());

    std::thread::scope(|s| {
        let walker = builder.build_parallel();
        s.spawn(move || {
            walker.run(|| {
                let tx = tx.clone();
                Box::new(move |res| {
                    if stop.load(Relaxed) {
                        return WalkState::Quit;
                    }
                    let item = match res {
                        Ok(entry) => {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            let kind = EntryKind::from_file_type(entry.file_type());
                            if entry.depth() > 0
                                && excluder.is_excluded(&name, entry.path(), kind == EntryKind::Dir)
                            {
                                return WalkState::Skip;
                            }
                            let md = entry.metadata().ok();
                            let attrs = Attrs::from_metadata(kind, &name, md.as_ref());
                            Item::Entry { depth: entry.depth(), name, attrs, path: entry.into_path() }
                        }
                        Err(err) => Item::Unreadable(to_warning(&err)),
                    };
                    match tx.send(item) {
                        Ok(()) => WalkState::Continue,
                        Err(_) => WalkState::Quit,
                    }
                })
            });
        });

        // 目录路径 → 下标；只在建立期间使用。
        let mut dirs: HashMap<PathBuf, u32> = HashMap::new();
        dirs.insert(start.to_path_buf(), 0);
        let mut orphans: Vec<(PathBuf, String, Attrs)> = Vec::new();
        for item in rx {
            match item {
                Item::Entry { path, depth: 0, attrs, .. } => {
                    // 起点自身：只记录属性（不会出现在搜索结果里）。
                    let _ = path;
                    data.set_attrs(0, Attrs { hidden: false, ..attrs });
                }
                Item::Entry { path, name, attrs, .. } => {
                    progress.fetch_add(1, Relaxed);
                    match path.parent().and_then(|p| dirs.get(p)) {
                        Some(&parent) => insert(&mut data, &mut dirs, parent, path, &name, attrs),
                        None => orphans.push((path, name, attrs)),
                    }
                }
                Item::Unreadable(w) => data.add_unreadable(w),
            }
        }
        // 正常情况下不会有乱序的条目；有的话反复尝试，直到不再有进展。
        while !orphans.is_empty() {
            let before = orphans.len();
            orphans.retain(|(path, name, attrs)| match path.parent().and_then(|p| dirs.get(p)).copied() {
                Some(parent) => {
                    insert(&mut data, &mut dirs, parent, path.clone(), name, *attrs);
                    false
                }
                None => true,
            });
            if orphans.len() == before {
                break;
            }
        }
    });

    (!stop.load(Relaxed)).then_some(data)
}

fn insert(
    data: &mut IndexData,
    dirs: &mut HashMap<PathBuf, u32>,
    parent: u32,
    path: PathBuf,
    name: &str,
    attrs: Attrs,
) {
    let idx = data.push(parent, name, attrs);
    if attrs.kind == EntryKind::Dir {
        dirs.insert(path, idx);
    }
}

/// 把 `sub`（[`scan`] 的结果）作为 `parent` 的一个子条目 `name` 合并进 `data`。
/// 返回新条目的下标。
pub(crate) fn graft(data: &mut IndexData, parent: u32, name: &str, attrs: Attrs, sub: &IndexData) -> u32 {
    let top = data.push(parent, name, attrs);
    let mut map = vec![0u32; sub.capacity()];
    map[0] = top;
    for (i, e) in sub.entries().iter().enumerate().skip(1) {
        if e.is_deleted() {
            continue;
        }
        let attrs = Attrs { kind: e.kind(), hidden: e.is_hidden(), size: e.size, mtime: e.mtime };
        map[i] = data.push(map[e.parent as usize], sub.name(i as u32), attrs);
    }
    for w in &sub.unreadable {
        data.add_unreadable(w.clone());
    }
    top
}
