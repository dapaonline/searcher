//! 增量更新：根据文件变化事件里的路径，按磁盘的**当前**状态修正索引。
//!
//! 事件只用来知道"哪里可能变了"，不依赖事件类型（创建 / 删除 / 改名在不同平台上
//! 报告方式不同，还可能合并），所以同一路径处理多次也没关系：
//!
//! - 路径已在索引中：不存在了就删除（连同子树）；类型变了就删除后重新加入；
//!   否则更新大小和修改时间；
//! - 路径不在索引中：找到最近的、已在索引中的上级目录，把它下面通往该路径的那一级
//!   整个加入（是目录就扫描整棵子树）。这样"移进来一个目录"也只需要一个事件。
//!
//! 磁盘读取不持有锁，只在修改内存结构时短暂持有写锁，搜索几乎不受影响。

use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64};

use super::IndexConfig;
use super::build::{graft, scan};
use super::data::{Attrs, IndexData};
use crate::exclude::Excluder;
use crate::query::EntryKind;

enum Change {
    Remove(u32),
    Update(u32, Attrs),
    Add { parent: u32, path: PathBuf, name: String, attrs: Attrs, sub: Option<Box<IndexData>> },
}

/// 处理一批路径，返回索引是否有变化。`stop` 置位时尽快返回。
pub(crate) fn apply(
    lock: &RwLock<Option<IndexData>>,
    config: &IndexConfig,
    excluder: &Excluder,
    paths: &[PathBuf],
    stop: &AtomicBool,
) -> bool {
    let mut changed = false;
    for path in paths {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let Some(change) = plan_for(lock, config, excluder, path, stop) else { continue };
        let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
        let Some(data) = guard.as_mut() else { return changed };
        changed |= execute(data, change);
    }
    changed
}

fn plan_for(
    lock: &RwLock<Option<IndexData>>,
    config: &IndexConfig,
    excluder: &Excluder,
    path: &Path,
    stop: &AtomicBool,
) -> Option<Change> {
    if !path.starts_with(&config.root) || path == config.root {
        return None;
    }
    // 只有本线程会修改索引，所以读锁下查到的下标在稍后加写锁时仍然有效。
    let (existing, anchor) = {
        let guard = lock.read().unwrap_or_else(|e| e.into_inner());
        let data = guard.as_ref()?;
        match data.lookup(path) {
            Some(i) => (Some((i, data.entry(i).kind(), data.entry(i).parent)), None),
            None => {
                let anchor = path
                    .ancestors()
                    .skip(1)
                    .take_while(|a| a.starts_with(&config.root))
                    .find_map(|a| data.lookup(a).map(|i| (i, a.to_path_buf(), data.entry(i).kind())))?;
                (None, Some(anchor))
            }
        }
    };

    if let Some((i, old_kind, parent)) = existing {
        let Some((kind, attrs)) = stat(path, config) else { return Some(Change::Remove(i)) };
        let name = file_name(path);
        if excluder.is_excluded(&name, path, kind == EntryKind::Dir) {
            return Some(Change::Remove(i));
        }
        if kind == old_kind {
            return Some(Change::Update(i, attrs));
        }
        // 类型变了（例如文件被同名目录替换）：Add 会先删掉同名的旧条目。
        return add_plan(parent, path.to_path_buf(), name, kind, attrs, config, excluder, stop);
    }

    // 不在索引中：加入最近的已索引上级目录下面通往该路径的那一级。
    let (anchor_idx, anchor_path, anchor_kind) = anchor?;
    if anchor_kind != EntryKind::Dir {
        return None;
    }
    let first = path.strip_prefix(&anchor_path).ok()?.components().next()?;
    let target = anchor_path.join(first);
    let (kind, attrs) = stat(&target, config)?;
    // 只改了大小写的改名：事件里的写法不一定是磁盘上现在的名称。
    let name = disk_name(&target);
    let target = anchor_path.join(&name);
    if excluder.is_excluded(&name, &target, kind == EntryKind::Dir) {
        return None;
    }
    add_plan(anchor_idx, target, name, kind, attrs, config, excluder, stop)
}

#[allow(clippy::too_many_arguments)]
fn add_plan(
    parent: u32,
    path: PathBuf,
    name: String,
    kind: EntryKind,
    attrs: Attrs,
    config: &IndexConfig,
    excluder: &Excluder,
    stop: &AtomicBool,
) -> Option<Change> {
    let sub = if kind == EntryKind::Dir {
        Some(Box::new(scan(&path, config, excluder, stop, &AtomicU64::new(0))?))
    } else {
        None
    };
    Some(Change::Add { parent, path, name, attrs, sub })
}

fn execute(data: &mut IndexData, change: Change) -> bool {
    match change {
        Change::Remove(i) => {
            let was = data.entry(i).is_deleted();
            data.remove(i);
            !was
        }
        Change::Update(i, attrs) => {
            let e = *data.entry(i);
            let unchanged = e.size == attrs.size && e.mtime == attrs.mtime && e.is_hidden() == attrs.hidden;
            if !unchanged {
                data.set_attrs(i, attrs);
            }
            !unchanged
        }
        Change::Add { parent, path, name, attrs, sub } => {
            if data.entry(parent).is_deleted() {
                return false;
            }
            // 同名（不区分大小写的文件系统上包括只差大小写的）旧条目不可能还在磁盘上。
            let olds: Vec<u32> = data
                .children(parent)
                .iter()
                .copied()
                .filter(|&c| names_conflict(data.name(c), &name))
                .collect();
            for old in olds {
                data.remove(old);
            }
            // 扫描期间可能记下了无法读取的目录；同一目录可能被重复扫描，先去掉旧的记录。
            data.unreadable.retain(|w| !w.path.as_deref().is_some_and(|p| p.starts_with(&path)));
            match sub {
                Some(sub) => graft(data, parent, &name, attrs, &sub),
                None => data.push(parent, &name, attrs),
            };
            true
        }
    }
}

/// 读取路径的类型和属性；不存在（或无法读取）时返回 `None`。
fn stat(path: &Path, config: &IndexConfig) -> Option<(EntryKind, Attrs)> {
    let md = if config.follow_symlinks {
        std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path))
    } else {
        std::fs::symlink_metadata(path)
    }
    .ok()?;
    let kind = EntryKind::from_file_type(Some(md.file_type()));
    Some((kind, Attrs::from_metadata(kind, &file_name(path), Some(&md))))
}

/// macOS 和 Windows 的默认文件系统不区分大小写：同一目录下只差大小写的两个名称指同一个条目。
const CASE_INSENSITIVE_FS: bool = cfg!(any(windows, target_os = "macos"));

fn names_conflict(a: &str, b: &str) -> bool {
    a == b || (CASE_INSENSITIVE_FS && a.to_lowercase() == b.to_lowercase())
}

/// 路径最后一级在磁盘上的实际名称（不区分大小写的文件系统上可能与 `path` 的写法不同）。
fn disk_name(path: &Path) -> String {
    let name = file_name(path);
    if !CASE_INSENSITIVE_FS {
        return name;
    }
    let Some(Ok(entries)) = path.parent().map(std::fs::read_dir) else { return name };
    let mut similar = None;
    for entry in entries.flatten() {
        let n = entry.file_name().to_string_lossy().into_owned();
        if n == name {
            return n;
        }
        if similar.is_none() && names_conflict(&n, &name) {
            similar = Some(n);
        }
    }
    similar.unwrap_or(name)
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}
