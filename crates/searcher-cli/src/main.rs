//! `searcher` 命令行工具。

use std::collections::HashMap;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use searcher_core::{
    CaseMode, KindFilter, MatchTarget, QueryError, SearchEvent, SearchHit, SearchOptions, SearchQuery,
    SearchStats, SizeRange, Term, TermKind, TimeRange, WarningKind, absolutize, format_local_time, platform,
};

const EXAMPLES: &str = "\
示例:
  searcher report                         在当前目录查找名称包含 report 的文件和文件夹
  searcher -t f -e pdf --size +1M --changed-within 7d report ~/Documents ~/Desktop
                                          在两个目录中找 7 天内修改过、至少 1MB 的 PDF
  searcher -g '*.log' /var/log            通配符（整个名称匹配）
  searcher -r '^IMG_\\d{4}\\.(jpe?g|heic)$' ~/Pictures
                                          正则表达式
  searcher -t d -H --json node_modules ~/projects
                                          只找文件夹，包含隐藏项，输出 JSON

退出码: 0 找到结果，1 没有结果，2 出错";

/// 跨平台的文件 / 文件夹查找工具。
#[derive(Debug, Parser)]
#[command(name = "searcher", version, about, after_help = EXAMPLES, max_term_width = 100)]
struct Cli {
    /// 名称关键字（默认子串匹配）；省略则列出所有条目
    pattern: Option<String>,

    /// 搜索目录，可以有多个 [默认: 当前目录]
    paths: Vec<PathBuf>,

    /// 只找某一类：f 文件、d 文件夹、l 符号链接
    #[arg(short = 't', long = "type", value_name = "TYPE")]
    kind: Option<KindArg>,

    /// 关键字按通配符处理（* ? [abc] **），需匹配整个名称
    #[arg(short, long, conflicts_with = "regex")]
    glob: bool,

    /// 关键字按正则表达式处理
    #[arg(short, long)]
    regex: bool,

    /// 追加一个必须同时匹配的关键字，可多次使用
    #[arg(short = 'a', long = "and", value_name = "PATTERN")]
    and: Vec<String>,

    /// 名称不能匹配的关键字，可多次使用
    #[arg(short = 'n', long = "not", value_name = "PATTERN")]
    not: Vec<String>,

    /// 不区分大小写 [默认: 智能大小写，关键字含大写字母时区分]
    #[arg(short, long, conflicts_with = "case_sensitive")]
    ignore_case: bool,

    /// 区分大小写
    #[arg(short = 's', long)]
    case_sensitive: bool,

    /// 匹配完整路径而不是文件名
    #[arg(short = 'p', long)]
    full_path: bool,

    /// 关键字同时按拼音匹配中文名称，如 bg、baogao 找到“报告”（只对不区分大小写、
    /// 全是字母数字且至少两个字符的关键字生效）
    #[arg(long, conflicts_with_all = ["glob", "regex"])]
    pinyin: bool,

    /// 扩展名，逗号分隔或多次使用，如 -e pdf,docx
    #[arg(short = 'e', long = "ext", value_name = "EXT", value_delimiter = ',')]
    ext: Vec<String>,

    /// 包含隐藏文件和文件夹
    #[arg(short = 'H', long)]
    hidden: bool,

    /// 排除规则（通配符），可多次使用。不含 / 的匹配名称，含 / 的匹配路径
    #[arg(short = 'E', long = "exclude", value_name = "GLOB")]
    exclude: Vec<String>,

    /// 不使用内置的默认排除目录（回收站、系统卷等）
    #[arg(long)]
    no_default_excludes: bool,

    /// 最大深度，1 表示只看搜索目录的直接子项
    #[arg(short = 'd', long, value_name = "N")]
    max_depth: Option<usize>,

    /// 跟随符号链接
    #[arg(short = 'L', long)]
    follow: bool,

    /// 不跨越文件系统 / 挂载点
    #[arg(short = 'x', long)]
    one_file_system: bool,

    /// 文件大小：+10M 至少、-1k 至多、1K..1M 区间（1024 进制），可多次使用
    #[arg(long, value_name = "SIZE", allow_hyphen_values = true)]
    size: Vec<String>,

    /// 在此时间之后修改过：时长（7d、12h）或日期（2026-01-01）
    #[arg(long, value_name = "TIME")]
    changed_within: Option<String>,

    /// 在此时间之前修改：时长（30d）或日期（2026-01-01）
    #[arg(long, value_name = "TIME")]
    changed_before: Option<String>,

    /// 最多输出多少条结果
    #[arg(long, value_name = "N")]
    limit: Option<usize>,

    /// 每行输出一个 JSON 对象（含类型、大小、修改时间）
    #[arg(long, conflicts_with = "print0")]
    json: bool,

    /// 用 NUL 字符分隔结果（配合 xargs -0）
    #[arg(short = '0', long)]
    print0: bool,

    /// 输出绝对路径
    #[arg(short = 'A', long)]
    absolute_path: bool,

    /// 搜索所有本地磁盘（Windows: 所有固定磁盘；macOS: /）
    #[arg(long, conflicts_with = "paths")]
    all_drives: bool,

    /// 扫描线程数 [默认: 自动]
    #[arg(short = 'j', long, value_name = "N")]
    threads: Option<usize>,

    /// 逐条显示无法访问的路径
    #[arg(long)]
    show_errors: bool,

    /// 结束后显示统计信息
    #[arg(long)]
    stats: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum KindArg {
    #[value(name = "f", alias = "file")]
    File,
    #[value(name = "d", alias = "dir", alias = "directory")]
    Dir,
    #[value(name = "l", alias = "symlink")]
    Symlink,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("searcher: 错误：{err}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, QueryError> {
    let roots = output_roots(&cli)?;
    let query = build_query(&cli, &roots)?;
    let handle =
        searcher_core::search(query, SearchOptions { progress_interval: None, ..Default::default() })?;

    let stdout = io::stdout();
    let interactive = stdout.is_terminal();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut warnings: HashMap<WarningKind, u64> = HashMap::new();
    let mut stats: Option<SearchStats> = None;
    let mut hits = 0u64;

    'events: for event in handle.events().iter() {
        match event {
            SearchEvent::Hits(batch) => {
                for hit in &batch {
                    hits += 1;
                    if let Err(e) = write_hit(&mut out, &cli, &roots, hit) {
                        if e.kind() == io::ErrorKind::BrokenPipe {
                            // 下游（如 `| head`）已关闭，安静地结束。
                            handle.cancel();
                            break 'events;
                        }
                        eprintln!("searcher: 输出失败：{e}");
                        return Ok(ExitCode::from(2));
                    }
                }
                if interactive {
                    let _ = out.flush();
                }
            }
            SearchEvent::Warning(w) => {
                *warnings.entry(w.kind).or_default() += 1;
                if cli.show_errors {
                    match &w.path {
                        Some(p) => eprintln!("searcher: {}: {}", p.display(), w.message),
                        None => eprintln!("searcher: {}", w.message),
                    }
                }
            }
            SearchEvent::Progress(_) => {}
            SearchEvent::Done(s) => stats = Some(s),
        }
    }
    let _ = out.flush();
    drop(out);

    report_warnings(&cli, &warnings);
    if cli.stats
        && let Some(s) = stats
    {
        let mut line = format!(
            "找到 {} 项 · 扫描 {} 项（{} 个文件夹）· 用时 {:.2} 秒",
            s.hits,
            s.entries,
            s.dirs,
            s.elapsed.as_secs_f64()
        );
        if s.truncated {
            line.push_str(" · 已达到 --limit 上限");
        }
        eprintln!("{line}");
    }
    Ok(if hits > 0 { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

/// 一个搜索目录：绝对路径，以及输出时用来替换它的前缀。
struct OutputRoot {
    abs: PathBuf,
    /// `None` 表示输出绝对路径；`Some("")` 表示输出相对路径（当前目录）。
    display: Option<PathBuf>,
}

fn output_roots(cli: &Cli) -> Result<Vec<OutputRoot>, QueryError> {
    let given: Vec<PathBuf> = if cli.all_drives {
        platform::local_roots()
    } else if cli.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        cli.paths.clone()
    };
    let mut roots = Vec::with_capacity(given.len());
    for p in given {
        let abs = absolutize(&p)?;
        let display = if cli.absolute_path || p.is_absolute() {
            None
        } else if p.components().all(|c| matches!(c, std::path::Component::CurDir)) {
            Some(PathBuf::new())
        } else {
            Some(p)
        };
        roots.push(OutputRoot { abs, display });
    }
    // 嵌套目录时优先匹配最长的前缀。
    roots.sort_by_key(|r| std::cmp::Reverse(r.abs.as_os_str().len()));
    Ok(roots)
}

fn build_query(cli: &Cli, roots: &[OutputRoot]) -> Result<SearchQuery, QueryError> {
    let term_kind = if cli.regex {
        TermKind::Regex
    } else if cli.glob {
        TermKind::Glob
    } else {
        TermKind::Substring
    };
    let mut query = SearchQuery::new(roots.iter().map(|r| r.abs.clone()));
    query.terms = cli
        .pattern
        .iter()
        .chain(&cli.and)
        .map(|p| Term::new(p, term_kind))
        .chain(cli.not.iter().map(|p| Term::new(p, term_kind).negated()))
        .collect();
    query.case = if cli.case_sensitive {
        CaseMode::Sensitive
    } else if cli.ignore_case {
        CaseMode::Insensitive
    } else {
        CaseMode::Smart
    };
    query.match_target = if cli.full_path { MatchTarget::FullPath } else { MatchTarget::Name };
    query.pinyin = cli.pinyin;
    query.kind = match cli.kind {
        None => KindFilter::Any,
        Some(KindArg::File) => KindFilter::File,
        Some(KindArg::Dir) => KindFilter::Dir,
        Some(KindArg::Symlink) => KindFilter::Symlink,
    };
    query.excludes = cli.exclude.clone();
    query.use_default_excludes = !cli.no_default_excludes;
    query.include_hidden = cli.hidden;
    query.follow_symlinks = cli.follow;
    query.same_file_system = cli.one_file_system;
    query.max_depth = cli.max_depth;
    query.extensions = cli.ext.clone();
    for s in &cli.size {
        let r = SizeRange::parse(s)?;
        query.size = Some(query.size.map_or(r, |q| q.intersect(r)));
    }
    let mut modified: Option<TimeRange> = None;
    if let Some(s) = &cli.changed_within {
        modified = Some(TimeRange::since(s)?);
    }
    if let Some(s) = &cli.changed_before {
        let r = TimeRange::until(s)?;
        modified = Some(modified.map_or(r, |m| m.intersect(r)));
    }
    query.modified = modified;
    query.limit = cli.limit;
    query.with_metadata = cli.json;
    query.threads = cli.threads.unwrap_or(0);
    Ok(query)
}

fn display_path(roots: &[OutputRoot], path: &Path) -> PathBuf {
    for root in roots {
        if let Ok(rel) = path.strip_prefix(&root.abs) {
            return match &root.display {
                None => path.to_path_buf(),
                Some(base) => base.join(rel),
            };
        }
    }
    path.to_path_buf()
}

fn write_hit(out: &mut impl Write, cli: &Cli, roots: &[OutputRoot], hit: &SearchHit) -> io::Result<()> {
    let path = display_path(roots, &hit.path);
    if cli.json {
        let obj = serde_json::json!({
            "path": path.to_string_lossy(),
            "type": hit.kind.as_str(),
            "size": hit.size,
            "modified": hit.modified.and_then(format_local_time),
        });
        writeln!(out, "{obj}")
    } else if cli.print0 {
        out.write_all(path.as_os_str().as_encoded_bytes())?;
        out.write_all(b"\0")
    } else {
        writeln!(out, "{}", path.display())
    }
}

fn report_warnings(cli: &Cli, warnings: &HashMap<WarningKind, u64>) {
    let total: u64 = warnings.values().sum();
    if total == 0 {
        return;
    }
    if !cli.show_errors {
        eprintln!("searcher: 跳过了 {total} 个无法访问的路径（加 --show-errors 查看详情）");
    }
    if warnings.contains_key(&WarningKind::PermissionDenied)
        && let Some(hint) = platform::permission_hint()
    {
        eprintln!("searcher: 提示：{hint}");
    }
}
