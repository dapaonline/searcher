//! 索引性能测试：为给定目录建立索引，再比较索引查询与实时遍历的耗时。
//!
//! ```text
//! cargo run --release -p searcher-core --example index_bench -- /System /usr
//! ```

use std::time::{Duration, Instant};

use searcher_core::{
    IndexConfig, IndexManager, SearchOptions, SearchQuery, Term, search_all, search_with_index,
};

/// 一个测试用例：名称和对查询的修改。
type Case = (&'static str, Box<dyn Fn(&mut SearchQuery)>);

fn main() {
    let roots: Vec<String> = std::env::args().skip(1).collect();
    assert!(!roots.is_empty(), "用法：index_bench <目录>...");
    let settings = SearchQuery::new(roots.iter());
    let manager = IndexManager::new(None);
    let t = Instant::now();
    manager.configure(roots.iter().map(|r| IndexConfig::new(r, &settings).unwrap()).collect());
    manager.wait_ready(Duration::from_secs(3600));
    let entries: u64 = manager.status().iter().map(|s| s.entries).sum();
    println!("建立索引：{entries} 项，{:.2} 秒", t.elapsed().as_secs_f64());

    let cases: Vec<Case> = vec![
        ("全部（上限 10 万）", Box::new(|q| q.limit = Some(100_000))),
        ("子串 info", Box::new(|q| q.terms.push(Term::substring("info")))),
        ("子串 Info（区分大小写）", Box::new(|q| q.terms.push(Term::substring("Info")))),
        ("通配符 *.plist", Box::new(|q| q.terms.push(Term::glob("*.plist")))),
        ("正则 ^lib.*\\.dylib$", Box::new(|q| q.terms.push(Term::regex(r"^lib.*\.dylib$")))),
        (
            "路径 resources/ + 名称 en",
            Box::new(|q| {
                q.terms.push(Term::substring("resources/").on_path());
                q.terms.push(Term::substring("en"));
            }),
        ),
        ("大于 1MB", Box::new(|q| q.size = Some(searcher_core::SizeRange::parse(">1M").unwrap()))),
        ("不存在的名称", Box::new(|q| q.terms.push(Term::substring("zzzqqqxxx")))),
        (
            "拼音 bg",
            Box::new(|q| {
                q.terms.push(Term::substring("bg"));
                q.pinyin = true;
            }),
        ),
        (
            "拼音 不存在 zzqx",
            Box::new(|q| {
                q.terms.push(Term::substring("zzqx"));
                q.pinyin = true;
            }),
        ),
    ];
    let options = SearchOptions { progress_interval: None, ..Default::default() };
    for (label, f) in &cases {
        let mut q = settings.clone();
        f(&mut q);
        let mut times = Vec::new();
        let mut hits = 0;
        for _ in 0..5 {
            let t = Instant::now();
            let o = search_with_index(q.clone(), options, &manager).unwrap().collect();
            times.push(t.elapsed());
            hits = o.hits.len();
            assert_eq!(o.stats.unwrap().indexed_roots, roots.len());
        }
        times.sort();
        let t = Instant::now();
        let live = search_all(q.clone()).unwrap().hits.len();
        let live_t = t.elapsed();
        println!(
            "{label:<28} 命中 {hits:>7}  索引 {:>6.1} ms（中位数）  实时 {:>7.0} ms{}",
            times[2].as_secs_f64() * 1000.0,
            live_t.as_secs_f64() * 1000.0,
            if live == hits { "" } else { "  ⚠ 命中数不同" },
        );
    }
}
