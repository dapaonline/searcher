//! 索引的内存结构（DESIGN.md 5.6）。
//!
//! 所有名称首尾相接存放在一个大字符串里，每个条目只记录名称的位置、父目录下标、
//! 类型和大小 / 修改时间，百万条目约占 50 MB。条目 0 是索引根目录本身。
//!
//! 不变式：父目录的下标总是小于子条目的下标。建立索引时父目录先于子条目插入，
//! 增量更新只在末尾追加，压缩时保持原有顺序，所以查询可以按下标顺序一次算出
//! 每个条目的深度和"路径上是否有隐藏目录"。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::platform;
use crate::query::EntryKind;
use crate::service::SearchWarning;

/// 没有父目录（只有根条目）。
pub(crate) const NO_PARENT: u32 = u32::MAX;
/// 修改时间未知。
pub(crate) const NO_TIME: i64 = i64::MIN;

const KIND_MASK: u8 = 0b11;
pub(crate) const HIDDEN: u8 = 1 << 2;
const DELETED: u8 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Entry {
    pub parent: u32,
    pub name_off: u32,
    /// 只对文件有意义。
    pub size: u64,
    /// 自 1970 年起的纳秒数；[`NO_TIME`] 表示未知。
    pub mtime: i64,
    pub name_len: u16,
    pub flags: u8,
}

impl Entry {
    pub fn kind(&self) -> EntryKind {
        kind_from_bits(self.flags & KIND_MASK)
    }
    pub fn is_dir(&self) -> bool {
        self.kind() == EntryKind::Dir
    }
    pub fn is_hidden(&self) -> bool {
        self.flags & HIDDEN != 0
    }
    pub fn is_deleted(&self) -> bool {
        self.flags & DELETED != 0
    }
    pub fn modified(&self) -> Option<SystemTime> {
        time_from_nanos(self.mtime)
    }
}

/// 写入索引的一个条目的属性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Attrs {
    pub kind: EntryKind,
    pub hidden: bool,
    pub size: u64,
    pub mtime: i64,
}

impl Attrs {
    pub fn from_metadata(kind: EntryKind, name: &str, md: Option<&std::fs::Metadata>) -> Attrs {
        Attrs {
            kind,
            hidden: platform::is_hidden(name, md),
            size: match md {
                Some(md) if kind == EntryKind::File => md.len(),
                _ => 0,
            },
            mtime: md.and_then(|m| m.modified().ok()).map_or(NO_TIME, nanos_from_time),
        }
    }

    fn flags(&self) -> u8 {
        kind_bits(self.kind) | if self.hidden { HIDDEN } else { 0 }
    }
}

pub(crate) fn kind_bits(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::File => 0,
        EntryKind::Dir => 1,
        EntryKind::Symlink => 2,
        EntryKind::Other => 3,
    }
}

fn kind_from_bits(bits: u8) -> EntryKind {
    match bits {
        0 => EntryKind::File,
        1 => EntryKind::Dir,
        2 => EntryKind::Symlink,
        _ => EntryKind::Other,
    }
}

pub(crate) fn nanos_from_time(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos()).map_or(NO_TIME + 1, |n| -n),
    }
}

pub(crate) fn time_from_nanos(n: i64) -> Option<SystemTime> {
    if n == NO_TIME {
        None
    } else if n >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_nanos(n as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_nanos(n.unsigned_abs()))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct IndexData {
    root: PathBuf,
    names: String,
    entries: Vec<Entry>,
    /// 目录 → 子条目下标（不含已删除的）。只在内存里，加载快照时重建。
    children: HashMap<u32, Vec<u32>>,
    deleted: usize,
    /// 建立索引时无法读取的目录（最多保留 [`MAX_UNREADABLE`] 个），搜索时作为警告转告。
    pub unreadable: Vec<SearchWarning>,
    /// 无法读取的目录总数。
    pub unreadable_total: u64,
}

pub(crate) const MAX_UNREADABLE: usize = 1000;

impl IndexData {
    pub fn new(root: PathBuf) -> Self {
        let root_entry = Entry {
            parent: NO_PARENT,
            name_off: 0,
            size: 0,
            mtime: NO_TIME,
            name_len: 0,
            flags: kind_bits(EntryKind::Dir),
        };
        IndexData {
            root,
            names: String::new(),
            entries: vec![root_entry],
            children: HashMap::new(),
            deleted: 0,
            unreadable: Vec::new(),
            unreadable_total: 0,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 包括已删除条目在内的条目数（下标上限）。
    pub fn capacity(&self) -> usize {
        self.entries.len()
    }

    /// 有效条目数（不含根目录）。
    pub fn len(&self) -> usize {
        self.entries.len() - 1 - self.deleted
    }

    #[cfg(test)]
    pub fn deleted(&self) -> usize {
        self.deleted
    }

    pub fn entry(&self, i: u32) -> &Entry {
        &self.entries[i as usize]
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    #[cfg(test)]
    pub fn names_buffer(&self) -> &str {
        &self.names
    }

    /// 还原完整路径。
    pub fn path(&self, i: u32) -> PathBuf {
        let mut parts: Vec<&str> = Vec::new();
        let mut cur = i;
        while cur != 0 && cur != NO_PARENT {
            parts.push(self.name(cur));
            cur = self.entries[cur as usize].parent;
        }
        let mut path = self.root.clone();
        for part in parts.iter().rev() {
            path.push(part);
        }
        path
    }

    /// 追加一个条目，返回它的下标。
    pub fn push(&mut self, parent: u32, name: &str, attrs: Attrs) -> u32 {
        let idx = u32::try_from(self.entries.len()).expect("索引条目数超过上限");
        let name_len = u16::try_from(name.len()).unwrap_or(u16::MAX);
        // 超长名称（实际上不会出现）截断到字符边界。
        let mut end = name_len as usize;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        let name_off = u32::try_from(self.names.len()).expect("索引名称总长度超过上限");
        self.names.push_str(&name[..end]);
        self.entries.push(Entry {
            parent,
            name_off,
            size: attrs.size,
            mtime: attrs.mtime,
            name_len: end as u16,
            flags: attrs.flags(),
        });
        self.children.entry(parent).or_default().push(idx);
        idx
    }

    pub fn set_attrs(&mut self, i: u32, attrs: Attrs) {
        let e = &mut self.entries[i as usize];
        e.size = attrs.size;
        e.mtime = attrs.mtime;
        e.flags = (e.flags & DELETED) | attrs.flags();
    }

    pub fn children(&self, dir: u32) -> &[u32] {
        self.children.get(&dir).map_or(&[], Vec::as_slice)
    }

    pub fn child(&self, dir: u32, name: &str) -> Option<u32> {
        self.children(dir).iter().copied().find(|&c| platform::same_name(self.name(c), name))
    }

    /// 按路径查找条目。路径必须位于索引根目录之下（或就是根目录）。
    pub fn lookup(&self, path: &Path) -> Option<u32> {
        self.lookup_with(path, |dir, name| self.child(dir, name))
    }

    /// 同 [`IndexData::lookup`]，但由调用方决定怎样在目录里按名称找子条目。
    pub fn lookup_with(&self, path: &Path, mut child: impl FnMut(u32, &str) -> Option<u32>) -> Option<u32> {
        let rel = path.strip_prefix(&self.root).ok()?;
        let mut cur = 0;
        for comp in rel.components() {
            match comp {
                Component::Normal(name) => cur = child(cur, &name.to_string_lossy())?,
                Component::CurDir => {}
                _ => return None,
            }
        }
        Some(cur)
    }

    /// 删除一个条目及其所有子孙（只做标记，之后由 [`IndexData::compact`] 回收）。
    pub fn remove(&mut self, i: u32) {
        if i == 0 || self.entries[i as usize].is_deleted() {
            return;
        }
        let parent = self.entries[i as usize].parent;
        if let Some(siblings) = self.children.get_mut(&parent) {
            siblings.retain(|&c| c != i);
        }
        let mut stack = vec![i];
        while let Some(cur) = stack.pop() {
            let e = &mut self.entries[cur as usize];
            if e.is_deleted() {
                continue;
            }
            e.flags |= DELETED;
            self.deleted += 1;
            if let Some(kids) = self.children.remove(&cur) {
                stack.extend(kids);
            }
        }
    }

    /// 删除的条目够多时值得压缩。
    pub fn should_compact(&self) -> bool {
        self.deleted >= 50_000 && self.deleted * 4 >= self.entries.len()
    }

    /// 去掉已删除的条目和它们的名称，保持条目顺序。
    pub fn compact(&mut self) {
        if self.deleted == 0 {
            return;
        }
        let (names, entries) = self.compacted();
        *self = IndexData::from_parts(
            std::mem::take(&mut self.root),
            names,
            entries,
            std::mem::take(&mut self.unreadable),
            self.unreadable_total,
        );
    }

    /// 压缩后的名称缓冲区和条目（不修改自身，供保存快照使用）。
    pub fn compacted(&self) -> (String, Vec<Entry>) {
        let mut remap = vec![NO_PARENT; self.entries.len()];
        let mut names = String::with_capacity(self.names.len());
        let mut entries = Vec::with_capacity(self.entries.len() - self.deleted);
        for (i, e) in self.entries.iter().enumerate() {
            if e.is_deleted() {
                continue;
            }
            let parent = if e.parent == NO_PARENT { NO_PARENT } else { remap[e.parent as usize] };
            if i != 0 && parent == NO_PARENT {
                // 父目录已删除（正常情况下删除是整棵子树一起标记的，不会出现）。
                continue;
            }
            remap[i] = entries.len() as u32;
            let name_off = names.len() as u32;
            names.push_str(self.name(i as u32));
            entries.push(Entry { parent, name_off, ..*e });
        }
        (names, entries)
    }

    /// 由快照或压缩结果重建（会重建子条目表）。调用方保证父目录下标小于子条目下标。
    pub fn from_parts(
        root: PathBuf,
        names: String,
        entries: Vec<Entry>,
        unreadable: Vec<SearchWarning>,
        unreadable_total: u64,
    ) -> Self {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut deleted = 0;
        for (i, e) in entries.iter().enumerate().skip(1) {
            if e.is_deleted() {
                deleted += 1;
            } else {
                children.entry(e.parent).or_default().push(i as u32);
            }
        }
        IndexData { root, names, entries, children, deleted, unreadable, unreadable_total }
    }

    pub fn add_unreadable(&mut self, warning: SearchWarning) {
        self.unreadable_total += 1;
        if self.unreadable.len() < MAX_UNREADABLE {
            self.unreadable.push(warning);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(kind: EntryKind) -> Attrs {
        Attrs { kind, hidden: false, size: 1, mtime: 0 }
    }

    #[test]
    fn push_lookup_remove_compact() {
        let root = PathBuf::from("/r");
        let mut d = IndexData::new(root.clone());
        let a = d.push(0, "a", attrs(EntryKind::Dir));
        let b = d.push(a, "b.txt", attrs(EntryKind::File));
        let c = d.push(0, "c", attrs(EntryKind::File));
        assert_eq!(d.len(), 3);
        assert_eq!(d.path(b), root.join("a").join("b.txt"));
        assert_eq!(d.lookup(&root.join("a/b.txt")), Some(b));
        assert_eq!(d.lookup(&root), Some(0));
        assert_eq!(d.lookup(Path::new("/other/a")), None);

        d.remove(a);
        assert_eq!(d.len(), 1);
        assert_eq!(d.lookup(&root.join("a/b.txt")), None);
        assert_eq!(d.lookup(&root.join("c")), Some(c));

        d.compact();
        assert_eq!(d.capacity(), 2);
        assert_eq!(d.deleted(), 0);
        let c = d.lookup(&root.join("c")).unwrap();
        assert_eq!(d.name(c), "c");
        assert_eq!(d.names_buffer(), "c");
    }

    #[test]
    fn time_round_trip() {
        let t = UNIX_EPOCH + Duration::new(1_700_000_000, 123);
        assert_eq!(time_from_nanos(nanos_from_time(t)), Some(t));
        let before = UNIX_EPOCH - Duration::from_secs(10);
        assert_eq!(time_from_nanos(nanos_from_time(before)), Some(before));
        assert_eq!(time_from_nanos(NO_TIME), None);
    }
}
