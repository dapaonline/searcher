//! 搜索服务：启动搜索会话、批量推送结果、汇报进度、支持取消。
//!
//! ```text
//! 扫描线程（多个） ──Hit/Warning──► 有界通道 ──► 聚合线程 ──SearchEvent──► 调用方
//! ```
//!
//! 聚合线程每隔 `batch_interval` 或攒满 `batch_size` 条就推送一次结果，避免逐条通知
//! 拖慢界面；调用方消费慢时，有界通道会反压扫描线程，内存不会无限增长。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::error::QueryError;
use crate::index::{Index, IndexManager, Route};
use crate::query::{EntryKind, SearchQuery};
use crate::scanner::{self, Counters, Plan, ScanMsg};

/// 一条搜索结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// 绝对路径。
    pub path: PathBuf,
    pub kind: EntryKind,
    /// 只对文件有值，且仅在需要元数据时读取。
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    /// 相关度分数，越大越相关，见 [`crate::matcher::Matcher::score`]。
    pub score: u32,
}

/// 单个路径的问题，不会中断搜索。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchWarning {
    pub path: Option<PathBuf>,
    pub kind: WarningKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningKind {
    PermissionDenied,
    NotFound,
    Loop,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub entries: u64,
    pub dirs: u64,
    pub hits: u64,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchStats {
    pub hits: u64,
    pub entries: u64,
    pub dirs: u64,
    pub warnings: u64,
    pub elapsed: Duration,
    /// 被调用方取消。
    pub cancelled: bool,
    /// 达到结果上限后提前停止。
    pub truncated: bool,
    /// 有多少个搜索目录是查索引完成的。
    pub indexed_roots: usize,
    /// 有多少个搜索目录被索引覆盖、但索引还没建好，这次改为实时遍历。
    pub pending_roots: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchEvent {
    Hits(Vec<SearchHit>),
    Progress(Progress),
    Warning(SearchWarning),
    /// 最后一个事件。
    Done(SearchStats),
}

#[derive(Debug, Clone, Copy)]
pub struct SearchOptions {
    /// 攒满多少条结果推送一次。
    pub batch_size: usize,
    /// 最长多久推送一次结果。
    pub batch_interval: Duration,
    /// 进度推送间隔；`None` 表示不推送进度。
    pub progress_interval: Option<Duration>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            batch_size: 500,
            batch_interval: Duration::from_millis(50),
            progress_interval: Some(Duration::from_millis(200)),
        }
    }
}

/// 取消标志，可以克隆后交给其他线程（例如 UI 的"取消"按钮）。
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// 正在进行的搜索。丢弃它会自动取消搜索。
#[derive(Debug)]
pub struct SearchHandle {
    events: Receiver<SearchEvent>,
    cancel: CancelToken,
    roots: Vec<PathBuf>,
}

impl SearchHandle {
    /// 事件流，最后一个事件一定是 [`SearchEvent::Done`]。
    pub fn events(&self) -> &Receiver<SearchEvent> {
        &self.events
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// 实际搜索的目录（绝对路径）。
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// 阻塞直到搜索结束，收集全部结果。
    pub fn collect(self) -> SearchOutcome {
        let mut out = SearchOutcome::default();
        for event in self.events.iter() {
            match event {
                SearchEvent::Hits(h) => out.hits.extend(h),
                SearchEvent::Warning(w) => out.warnings.push(w),
                SearchEvent::Progress(_) => {}
                SearchEvent::Done(s) => out.stats = Some(s),
            }
        }
        out
    }
}

impl Drop for SearchHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Debug, Default)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    pub warnings: Vec<SearchWarning>,
    pub stats: Option<SearchStats>,
}

/// 启动一次搜索。查询有误（如正则写错、目录不存在）时立即返回错误。
pub fn search(query: SearchQuery, options: SearchOptions) -> Result<SearchHandle, QueryError> {
    search_impl(query, options, None)
}

/// 与 [`search`] 相同，但被 `indexes` 中就绪索引覆盖的搜索目录直接查索引，
/// 其余目录照常实时遍历。两者的结果语义相同。
pub fn search_with_index(
    query: SearchQuery,
    options: SearchOptions,
    indexes: &IndexManager,
) -> Result<SearchHandle, QueryError> {
    search_impl(query, options, Some(indexes))
}

fn search_impl(
    query: SearchQuery,
    options: SearchOptions,
    indexes: Option<&IndexManager>,
) -> Result<SearchHandle, QueryError> {
    let mut plan = Plan::new(query.clone())?;
    let roots = plan.roots.clone();

    // 分流：哪些目录走索引，哪些实时遍历。
    let mut indexed: Vec<(PathBuf, Arc<Index>)> = Vec::new();
    let mut live: Vec<PathBuf> = Vec::new();
    let mut pending = 0;
    for root in &roots {
        match indexes.and_then(|m| m.covering(root)) {
            Some(index) => match index.route(root, &query) {
                Route::Indexed => indexed.push((root.clone(), index)),
                Route::Pending => {
                    pending += 1;
                    live.push(root.clone());
                }
                Route::Live => live.push(root.clone()),
            },
            None => live.push(root.clone()),
        }
    }
    plan.roots = live;
    let plan = Arc::new(plan);
    let routing = Routing { indexed: indexed.len(), pending };

    let cancel = CancelToken::new();
    let counters = Arc::new(Counters::default());
    let (scan_tx, scan_rx) = mpsc::sync_channel(4096);
    let (event_tx, event_rx) = mpsc::sync_channel(64);
    let start = Instant::now();

    {
        let cancel = cancel.clone();
        let counters = Arc::clone(&counters);
        thread::Builder::new()
            .name("searcher-scan".into())
            .spawn(move || {
                // 索引很快，先查索引，结果先到。
                for (root, index) in &indexed {
                    if cancel.is_cancelled() || counters.truncated.load(Ordering::Relaxed) {
                        return;
                    }
                    index.search(root, &plan, &cancel, &counters, &scan_tx);
                }
                if !plan.roots.is_empty() && !counters.truncated.load(Ordering::Relaxed) {
                    scanner::run(plan, cancel, counters, scan_tx);
                }
            })
            .expect("无法创建扫描线程");
    }
    {
        let cancel = cancel.clone();
        thread::Builder::new()
            .name("searcher-aggregate".into())
            .spawn(move || aggregate(scan_rx, event_tx, cancel, counters, options, start, routing))
            .expect("无法创建聚合线程");
    }
    Ok(SearchHandle { events: event_rx, cancel, roots })
}

#[derive(Debug, Clone, Copy)]
struct Routing {
    indexed: usize,
    pending: usize,
}

/// 阻塞式搜索，返回全部结果。适合测试和脚本。
pub fn search_all(query: SearchQuery) -> Result<SearchOutcome, QueryError> {
    let options = SearchOptions { progress_interval: None, ..Default::default() };
    Ok(search(query, options)?.collect())
}

fn aggregate(
    scan_rx: Receiver<ScanMsg>,
    event_tx: SyncSender<SearchEvent>,
    cancel: CancelToken,
    counters: Arc<Counters>,
    options: SearchOptions,
    start: Instant,
    routing: Routing,
) {
    let batch_size = options.batch_size.max(1);
    let mut batch: Vec<SearchHit> = Vec::new();
    let mut consumer_alive = true;
    let mut last_flush = Instant::now() - options.batch_interval;
    let mut last_progress = Instant::now();

    let send = |event: SearchEvent, alive: &mut bool| {
        if *alive && event_tx.send(event).is_err() {
            // 调用方已经不再接收：停止扫描，但继续清空通道，避免扫描线程阻塞。
            *alive = false;
            cancel.cancel();
        }
    };

    loop {
        let wait = options.batch_interval.saturating_sub(last_flush.elapsed()).max(Duration::from_millis(1));
        match scan_rx.recv_timeout(wait) {
            Ok(ScanMsg::Hit(hit)) => batch.push(hit),
            Ok(ScanMsg::Warning(w)) => send(SearchEvent::Warning(w), &mut consumer_alive),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if !batch.is_empty() && (batch.len() >= batch_size || last_flush.elapsed() >= options.batch_interval)
        {
            send(SearchEvent::Hits(std::mem::take(&mut batch)), &mut consumer_alive);
            last_flush = Instant::now();
        }
        if let Some(interval) = options.progress_interval
            && last_progress.elapsed() >= interval
        {
            let progress = Progress {
                entries: counters.entries.load(Ordering::Relaxed),
                dirs: counters.dirs.load(Ordering::Relaxed),
                hits: counters.hits.load(Ordering::Relaxed),
                elapsed: start.elapsed(),
            };
            send(SearchEvent::Progress(progress), &mut consumer_alive);
            last_progress = Instant::now();
        }
    }

    if !batch.is_empty() {
        send(SearchEvent::Hits(batch), &mut consumer_alive);
    }
    let stats = SearchStats {
        hits: counters.hits.load(Ordering::Relaxed),
        entries: counters.entries.load(Ordering::Relaxed),
        dirs: counters.dirs.load(Ordering::Relaxed),
        warnings: counters.warnings.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
        cancelled: cancel.is_cancelled() && consumer_alive,
        truncated: counters.truncated.load(Ordering::Relaxed),
        indexed_roots: routing.indexed,
        pending_roots: routing.pending,
    };
    send(SearchEvent::Done(stats), &mut consumer_alive);
}
