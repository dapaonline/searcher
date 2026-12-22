//! 索引引擎（DESIGN.md 5.6）：为常用目录预先建立内存索引并监听文件变化，
//! 搜索这些目录时直接查内存，不再遍历磁盘。
//!
//! 每个索引目录由一个后台线程负责：
//!
//! 1. 有快照就先加载，立即可以搜索（状态为"正在校验"）；
//! 2. 开始监听文件变化（macOS 的 FSEvents、Windows 的 ReadDirectoryChangesW，经 `notify`）；
//! 3. 完整扫描一遍，替换掉快照里可能过时的数据，并保存新快照；
//! 4. 之后把文件变化事件攒一小会儿（去抖）再批量更新；监听报告丢了事件时重新完整扫描；
//!    有变化时每隔一小时、以及退出时保存快照。
//!
//! 搜索时（见 [`crate::service::search_with_index`]），被就绪索引覆盖、且排除规则等设置
//! 与索引一致的搜索目录走索引，其余的照常实时遍历。

mod build;
mod data;
mod query;
mod snapshot;
mod update;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use notify::Watcher;

use self::data::IndexData;
use crate::error::QueryError;
use crate::exclude::Excluder;
use crate::query::{EntryKind, SearchQuery};
use crate::scanner::{Counters, Plan, ScanMsg, absolutize};
use crate::service::CancelToken;

/// 收到最后一个变化事件后等多久再更新（把连续的变化合并成一批）。
const DEBOUNCE: Duration = Duration::from_millis(200);
/// 变化持续不断时，最多攒多久也要更新一次。
const MAX_DELAY: Duration = Duration::from_secs(2);
/// 一批里变化的路径超过这个数，直接重新完整扫描更快。
const MAX_PENDING: usize = 50_000;
/// 有变化时，多久保存一次快照。每次都要重写整个文件（几十万条目约十几 MB），而启动时
/// 无论如何都会重新扫描核对，所以不必频繁：常驻时一直有零星变化，间隔太短只会白白写盘。
const SAVE_INTERVAL: Duration = Duration::from_secs(3600);

/// 一个索引目录的设置。排除规则、符号链接等设置与搜索时不一致的话，搜索不会使用这个索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexConfig {
    /// 绝对路径。
    pub root: PathBuf,
    pub excludes: Vec<String>,
    pub use_default_excludes: bool,
    pub follow_symlinks: bool,
    pub same_file_system: bool,
    /// 建立索引时的线程数，0 表示自动。
    pub threads: usize,
}

impl IndexConfig {
    /// 用 `settings` 里的排除规则、符号链接等设置为 `root` 建立索引。
    pub fn new(root: impl AsRef<Path>, settings: &SearchQuery) -> Result<Self, QueryError> {
        Ok(IndexConfig {
            root: absolutize(root.as_ref())?,
            excludes: settings.excludes.clone(),
            use_default_excludes: settings.use_default_excludes,
            follow_symlinks: settings.follow_symlinks,
            same_file_system: settings.same_file_system,
            threads: settings.threads,
        })
    }

    /// 影响索引内容的设置是否与查询一致。
    fn compatible(&self, q: &SearchQuery) -> bool {
        self.excludes == q.excludes
            && self.use_default_excludes == q.use_default_excludes
            && self.follow_symlinks == q.follow_symlinks
            && self.same_file_system == q.same_file_system
    }

    /// 影响索引内容的设置的指纹（FNV-1a），存在快照里，设置变了快照就作废。
    fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for &b in bytes.iter().chain(&[0xff]) {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        feed(self.root.to_string_lossy().as_bytes());
        for e in &self.excludes {
            feed(e.as_bytes());
        }
        feed(&[self.use_default_excludes as u8, self.follow_symlinks as u8, self.same_file_system as u8]);
        // 平台默认排除列表随版本变化时也应作废。
        for p in crate::platform::default_excludes() {
            feed(p.to_string_lossy().as_bytes());
        }
        h
    }

    fn excluder(&self) -> Result<Excluder, QueryError> {
        Excluder::new(&SearchQuery {
            excludes: self.excludes.clone(),
            use_default_excludes: self.use_default_excludes,
            ..Default::default()
        })
    }

    fn snapshot_name(&self) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.root.to_string_lossy().bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("{h:016x}.idx")
    }
}

/// 索引的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexPhase {
    /// 正在读取快照。
    Loading,
    /// 第一次建立索引，还不能用于搜索。
    Building,
    /// 已加载快照，可以搜索；后台正在重新扫描以校验。
    Verifying,
    Ready,
    /// 无法建立（例如目录不存在）。
    Failed,
}

impl IndexPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            IndexPhase::Loading => "loading",
            IndexPhase::Building => "building",
            IndexPhase::Verifying => "verifying",
            IndexPhase::Ready => "ready",
            IndexPhase::Failed => "failed",
        }
    }

    fn searchable(self) -> bool {
        matches!(self, IndexPhase::Verifying | IndexPhase::Ready)
    }
}

/// 一个索引目录的状态，供界面显示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStatus {
    pub root: PathBuf,
    pub phase: IndexPhase,
    /// 索引里的条目数。
    pub entries: u64,
    /// 正在扫描时已扫描的条目数。
    pub scanned: u64,
    /// 最近一次完整扫描（或所加载快照）的时间。
    pub updated: Option<SystemTime>,
    /// 无法读取的目录数。
    pub unreadable: u64,
    /// 建立失败的原因。
    pub error: Option<String>,
    /// 无法监听文件变化时的原因（索引仍可用，但不会自动更新）。
    pub watch_error: Option<String>,
}

#[derive(Debug)]
struct Shared {
    phase: IndexPhase,
    updated: Option<SystemTime>,
    error: Option<String>,
    watch_error: Option<String>,
}

/// 一个索引目录：数据 + 状态。由后台线程维护，搜索线程只读。
#[derive(Debug)]
pub(crate) struct Index {
    config: IndexConfig,
    data: RwLock<Option<IndexData>>,
    shared: Mutex<Shared>,
    scanned: AtomicU64,
    stop: AtomicBool,
}

impl Index {
    fn new(config: IndexConfig) -> Self {
        Index {
            config,
            data: RwLock::new(None),
            shared: Mutex::new(Shared {
                phase: IndexPhase::Building,
                updated: None,
                error: None,
                watch_error: None,
            }),
            scanned: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        }
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn status(&self) -> IndexStatus {
        let s = self.shared();
        let data = self.data.read().unwrap_or_else(|e| e.into_inner());
        IndexStatus {
            root: self.config.root.clone(),
            phase: s.phase,
            entries: data.as_ref().map_or(0, |d| d.len() as u64),
            scanned: self.scanned.load(Relaxed),
            updated: s.updated,
            unreadable: data.as_ref().map_or(0, |d| d.unreadable_total),
            error: s.error.clone(),
            watch_error: s.watch_error.clone(),
        }
    }

    /// 这个索引能否用于在 `root` 中执行 `query`。
    pub(crate) fn route(&self, root: &Path, query: &SearchQuery) -> Route {
        if !root.starts_with(&self.config.root) || !self.config.compatible(query) {
            return Route::Live;
        }
        if !self.shared().phase.searchable() {
            return Route::Pending;
        }
        let data = self.data.read().unwrap_or_else(|e| e.into_inner());
        // 搜索目录本身被排除时不在索引里，交给实时遍历（与没有索引时的行为一致）。
        match data.as_ref().and_then(|d| d.lookup(root).map(|i| d.entry(i).kind())) {
            Some(EntryKind::Dir) => Route::Indexed,
            _ => Route::Live,
        }
    }

    /// 在索引里搜索 `root`。
    pub(crate) fn search(
        &self,
        root: &Path,
        plan: &Plan,
        cancel: &CancelToken,
        counters: &Counters,
        tx: &SyncSender<ScanMsg>,
    ) {
        let data = self.data.read().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = data.as_ref()
            && let Some(scope) = d.lookup(root)
        {
            query::run(d, scope, plan, cancel, counters, tx);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// 走索引。
    Indexed,
    /// 被索引覆盖，但索引还没建好：这次实时遍历。
    Pending,
    /// 不归这个索引管。
    Live,
}

enum Msg {
    Fs(notify::Result<notify::Event>),
    Rebuild,
    Stop,
}

struct Worker {
    index: Arc<Index>,
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn stop(&mut self) {
        self.index.stop.store(true, Relaxed);
        let _ = self.tx.send(Msg::Stop);
    }
}

/// 管理所有索引目录。
pub struct IndexManager {
    /// 快照目录；为 `None` 时不保存快照。
    snapshot_dir: Option<PathBuf>,
    workers: Mutex<Vec<Worker>>,
}

impl std::fmt::Debug for IndexManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexManager").field("snapshot_dir", &self.snapshot_dir).finish_non_exhaustive()
    }
}

impl IndexManager {
    /// `snapshot_dir` 用来存放索引快照（例如应用的缓存目录）。
    pub fn new(snapshot_dir: Option<PathBuf>) -> Self {
        IndexManager { snapshot_dir, workers: Mutex::new(Vec::new()) }
    }

    fn workers(&self) -> std::sync::MutexGuard<'_, Vec<Worker>> {
        self.workers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 设置要索引的目录。设置没变的索引保留，其余的停止或新建。
    pub fn configure(&self, configs: Vec<IndexConfig>) {
        let mut workers = self.workers();
        let mut stopped = Vec::new();
        let mut kept = Vec::new();
        for mut w in workers.drain(..) {
            if configs.contains(&w.index.config) {
                kept.push(w);
            } else {
                w.stop();
                stopped.push(w);
            }
        }
        for config in configs {
            if kept.iter().any(|w| w.index.config == config) {
                continue;
            }
            kept.push(self.spawn(config));
        }
        *workers = kept;
        drop(workers);
        // 等旧线程退出（它们会保存快照）放到后台，不阻塞调用方。
        if !stopped.is_empty() {
            std::thread::spawn(move || {
                for mut w in stopped {
                    if let Some(t) = w.thread.take() {
                        let _ = t.join();
                    }
                }
            });
        }
    }

    fn spawn(&self, config: IndexConfig) -> Worker {
        let index = Arc::new(Index::new(config));
        let (tx, rx) = mpsc::channel();
        let snapshot = self.snapshot_dir.as_ref().map(|d| d.join(index.config.snapshot_name()));
        let thread = {
            let index = Arc::clone(&index);
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("searcher-index".into())
                .spawn(move || run_worker(&index, rx, tx, snapshot))
                .expect("无法创建索引线程")
        };
        Worker { index, tx, thread: Some(thread) }
    }

    pub fn status(&self) -> Vec<IndexStatus> {
        self.workers().iter().map(|w| w.index.status()).collect()
    }

    /// 重新完整扫描所有索引目录。
    pub fn rebuild(&self) {
        for w in self.workers().iter() {
            let _ = w.tx.send(Msg::Rebuild);
        }
    }

    /// 停止所有索引线程并保存快照（阻塞直到完成）。
    pub fn shutdown(&self) {
        let mut workers = std::mem::take(&mut *self.workers());
        for w in &mut workers {
            w.stop();
        }
        for w in &mut workers {
            if let Some(t) = w.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// 等所有索引都可以搜索（或失败）。主要用于测试。
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let all = self.status().iter().all(|s| matches!(s.phase, IndexPhase::Ready | IndexPhase::Failed));
            if all {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 覆盖 `root` 的索引（最深的那个）。
    pub(crate) fn covering(&self, root: &Path) -> Option<Arc<Index>> {
        self.workers()
            .iter()
            .filter(|w| root.starts_with(&w.index.config.root))
            .max_by_key(|w| w.index.config.root.components().count())
            .map(|w| Arc::clone(&w.index))
    }
}

impl Drop for IndexManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(index: &Index, rx: Receiver<Msg>, tx: Sender<Msg>, snapshot: Option<PathBuf>) {
    let config = &index.config;
    let fingerprint = config.fingerprint();
    let set_phase = |phase| index.shared().phase = phase;

    let excluder = match config.excluder() {
        Ok(e) => e,
        Err(e) => return fail(index, e.to_string()),
    };
    match std::fs::metadata(&config.root) {
        Ok(md) if md.is_dir() => {}
        Ok(_) => return fail(index, "不是文件夹".into()),
        Err(e) => return fail(index, format!("无法访问：{e}")),
    }

    if let Some(path) = &snapshot {
        set_phase(IndexPhase::Loading);
        if let Ok((data, saved)) = snapshot::load(path, &config.root, fingerprint) {
            *index.data.write().unwrap_or_else(|e| e.into_inner()) = Some(data);
            let mut s = index.shared();
            s.updated = saved;
            s.phase = IndexPhase::Verifying;
        } else {
            set_phase(IndexPhase::Building);
        }
    }

    // 先开始监听再扫描：扫描期间的变化会在扫描完成后补上。
    let watch = start_watcher(&config.root, tx);
    let canonical_root = std::fs::canonicalize(&config.root).ok().filter(|c| c != &config.root);
    let _watcher = match watch {
        Ok(w) => Some(w),
        Err(e) => {
            index.shared().watch_error = Some(e.to_string());
            None
        }
    };

    let mut dirty = !full_scan(index, &excluder);
    let mut last_save = Instant::now();
    if !dirty {
        save(index, snapshot.as_deref(), fingerprint);
    }

    let mut pending: BTreeSet<PathBuf> = BTreeSet::new();
    let mut first_pending = Instant::now();
    let mut last_event = Instant::now();
    loop {
        let timeout = if pending.is_empty() { Duration::from_secs(30) } else { DEBOUNCE };
        let mut rescan = false;
        match rx.recv_timeout(timeout) {
            Ok(Msg::Fs(Ok(event))) => {
                if event.need_rescan() {
                    rescan = true;
                } else {
                    if pending.is_empty() {
                        first_pending = Instant::now();
                    }
                    last_event = Instant::now();
                    for p in event.paths {
                        pending.insert(map_event_path(p, &config.root, canonical_root.as_deref()));
                    }
                    rescan = pending.len() > MAX_PENDING;
                }
            }
            // 单个事件出错（例如某个子目录暂时无法监听）不影响其余部分。
            Ok(Msg::Fs(Err(_))) => {}
            Ok(Msg::Rebuild) => rescan = true,
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if index.stop.load(Relaxed) {
            break;
        }
        if rescan {
            pending.clear();
            if full_scan(index, &excluder) {
                save(index, snapshot.as_deref(), fingerprint);
                dirty = false;
                last_save = Instant::now();
            }
            continue;
        }
        if !pending.is_empty() && (last_event.elapsed() >= DEBOUNCE || first_pending.elapsed() >= MAX_DELAY) {
            let paths: Vec<PathBuf> = std::mem::take(&mut pending).into_iter().collect();
            if update::apply(&index.data, config, &excluder, &paths, &index.stop) {
                dirty = true;
                let mut guard = index.data.write().unwrap_or_else(|e| e.into_inner());
                if let Some(d) = guard.as_mut()
                    && d.should_compact()
                {
                    d.compact();
                }
            }
        }
        if dirty && last_save.elapsed() >= SAVE_INTERVAL {
            save(index, snapshot.as_deref(), fingerprint);
            dirty = false;
            last_save = Instant::now();
        }
    }
    if dirty {
        save(index, snapshot.as_deref(), fingerprint);
    }
}

fn fail(index: &Index, error: String) {
    let mut s = index.shared();
    s.phase = IndexPhase::Failed;
    s.error = Some(error);
}

/// 完整扫描并替换数据。被中止时返回 false。
fn full_scan(index: &Index, excluder: &Excluder) -> bool {
    index.scanned.store(0, Relaxed);
    {
        let mut s = index.shared();
        s.error = None;
        if s.phase != IndexPhase::Ready && s.phase != IndexPhase::Verifying {
            s.phase = IndexPhase::Building;
        } else {
            s.phase = IndexPhase::Verifying;
        }
    }
    let started = SystemTime::now();
    let Some(data) = build::scan(&index.config.root, &index.config, excluder, &index.stop, &index.scanned)
    else {
        return false;
    };
    *index.data.write().unwrap_or_else(|e| e.into_inner()) = Some(data);
    let mut s = index.shared();
    s.phase = IndexPhase::Ready;
    s.updated = Some(started);
    true
}

fn save(index: &Index, path: Option<&Path>, fingerprint: u64) {
    let Some(path) = path else { return };
    let guard = index.data.read().unwrap_or_else(|e| e.into_inner());
    if let Some(data) = guard.as_ref() {
        // 保存失败（例如磁盘满）只是下次启动要重新扫描，不影响使用。
        let _ = snapshot::save(path, data, fingerprint);
    }
}

fn start_watcher(root: &Path, tx: Sender<Msg>) -> notify::Result<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(Msg::Fs(res));
    })?;
    watcher.watch(root, notify::RecursiveMode::Recursive)?;
    Ok(watcher)
}

/// macOS 的 FSEvents 报告的是解析过符号链接的真实路径（例如 `/private/tmp/...`），
/// 换回以索引根目录开头的写法。
fn map_event_path(path: PathBuf, root: &Path, canonical_root: Option<&Path>) -> PathBuf {
    if let Some(canon) = canonical_root
        && !path.starts_with(root)
        && let Ok(rel) = path.strip_prefix(canon)
    {
        return root.join(rel);
    }
    path
}

#[cfg(test)]
mod tests;
