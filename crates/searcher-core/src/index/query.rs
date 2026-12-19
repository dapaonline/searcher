//! 在索引里执行搜索：语义与实时遍历完全一致（同一个匹配器、同样的隐藏 / 深度规则），
//! 只是数据来自内存。
//!
//! 1. 按下标顺序走一遍，算出每个条目相对搜索目录的深度；不在搜索目录下、
//!    被隐藏目录挡住或超过最大深度的记为 0；
//! 2. 用 rayon 并行匹配剩下的条目；
//! 3. 只为命中的条目还原完整路径（同样并行）。

use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::SyncSender;

use rayon::prelude::*;

use super::data::IndexData;
use crate::query::EntryKind;
use crate::scanner::{Counters, Plan, ScanMsg};
use crate::service::{CancelToken, SearchHit};

/// 在 `data` 中搜索 `scope`（一个目录条目）之下的条目。
pub(crate) fn run(
    data: &IndexData,
    scope: u32,
    plan: &Plan,
    cancel: &CancelToken,
    counters: &Counters,
    tx: &SyncSender<ScanMsg>,
) {
    let entries = data.entries();
    let start = scope as usize + 1;
    let n = entries.len();
    if cancel.is_cancelled() || start >= n {
        return;
    }

    // 相对 scope 的深度；0 表示不参与匹配。
    let mut depth = vec![0u16; n - start];
    let (mut in_scope, mut dirs) = (0u64, 0u64);
    for i in start..n {
        let e = &entries[i];
        if e.is_deleted() {
            continue;
        }
        let p = e.parent as usize;
        let parent_depth = if p == scope as usize {
            0
        } else if p >= start && depth[p - start] != 0 {
            depth[p - start]
        } else {
            continue;
        };
        let d = parent_depth.saturating_add(1);
        // 和遍历器一样：隐藏条目连同其子树一起跳过；超过深度的不再往下。
        if (!plan.include_hidden && e.is_hidden()) || plan.max_depth.is_some_and(|m| d as usize > m) {
            continue;
        }
        depth[i - start] = d;
        in_scope += 1;
        dirs += e.is_dir() as u64;
    }
    counters.entries.fetch_add(in_scope, Relaxed);
    counters.dirs.fetch_add(dirs, Relaxed);

    // 建立索引时无法读取的目录，只转告实时遍历也会碰到的那些。
    let visible = |i: u32| i == scope || (i as usize >= start && depth[i as usize - start] != 0);
    for w in &data.unreadable {
        let Some(p) = w.path.as_deref() else { continue };
        let shown = match data.lookup(p) {
            Some(i) => i != scope && visible(i),
            None => p.parent().and_then(|pp| data.lookup(pp)).is_some_and(visible),
        };
        if shown {
            counters.warnings.fetch_add(1, Relaxed);
            if tx.send(ScanMsg::Warning(w.clone())).is_err() {
                return;
            }
        }
    }
    if cancel.is_cancelled() {
        return;
    }

    let m = &plan.matcher;
    let needs_path = m.needs_path();
    let needs_md = m.needs_metadata();
    let empty = Path::new("");
    let mut matched: Vec<u32> = (start..n)
        .into_par_iter()
        .with_min_len(4096)
        .filter(|&i| {
            if depth[i - start] == 0 {
                return false;
            }
            let e = &entries[i];
            let kind = e.kind();
            if !m.matches_kind(kind) {
                return false;
            }
            let i = i as u32;
            let name = data.name(i);
            let ok =
                if needs_path { m.matches_name(name, &data.path(i)) } else { m.matches_name(name, empty) };
            ok && (!needs_md || m.matches_attrs(kind, e.size, e.modified()))
        })
        .map(|i| i as u32)
        .collect();
    if cancel.is_cancelled() {
        return;
    }

    let mut scores: Vec<u32> = matched
        .par_iter()
        .with_min_len(4096)
        .map(|&i| m.score(data.name(i), depth[i as usize - start] as usize))
        .collect();

    // 结果上限与实时遍历共用同一个计数器（多个搜索目录时合计）。
    // 实时遍历只能留下最先找到的 N 条；索引已经拿到全部匹配，留下分数最高的 N 条。
    if let Some(limit) = plan.limit {
        let already = counters.hits.load(Relaxed) as usize;
        let room = limit.saturating_sub(already);
        if matched.len() > room {
            keep_best(&mut matched, &mut scores, room);
            counters.truncated.store(true, Relaxed);
        }
    }
    counters.hits.fetch_add(matched.len() as u64, Relaxed);

    let with_md = plan.with_metadata || needs_md;
    let batches: Vec<Vec<SearchHit>> = matched
        .par_chunks(1024)
        .zip(scores.par_chunks(1024))
        .map(|(chunk, chunk_scores)| {
            chunk
                .iter()
                .zip(chunk_scores)
                .map(|(&i, &score)| {
                    let e = data.entry(i);
                    let kind = e.kind();
                    let (size, modified) = if with_md {
                        ((kind == EntryKind::File).then_some(e.size), e.modified())
                    } else {
                        (None, None)
                    };
                    SearchHit { path: data.path(i), kind, size, modified, score }
                })
                .collect()
        })
        .collect();
    for hit in batches.into_iter().flatten() {
        if cancel.is_cancelled() || tx.send(ScanMsg::Hit(hit)).is_err() {
            return;
        }
    }
}

/// 只留下分数最高的 `n` 条（分数相同时留下标在前的），保持原来的先后顺序。
fn keep_best(matched: &mut Vec<u32>, scores: &mut Vec<u32>, n: usize) {
    if n == 0 {
        matched.clear();
        scores.clear();
        return;
    }
    let mut order: Vec<usize> = (0..matched.len()).collect();
    order.select_nth_unstable_by(n - 1, |&a, &b| scores[b].cmp(&scores[a]).then(a.cmp(&b)));
    order.truncate(n);
    order.sort_unstable();
    *matched = order.iter().map(|&k| matched[k]).collect();
    *scores = order.iter().map(|&k| scores[k]).collect();
}
