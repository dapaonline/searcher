//! Searcher 核心引擎：跨平台的文件 / 文件夹查找。
//!
//! ```no_run
//! use searcher_core::{SearchQuery, Term, KindFilter, search_all};
//!
//! let mut query = SearchQuery::new(["/Users/me/Documents"]).term(Term::substring("report"));
//! query.kind = KindFilter::File;
//! query.extensions = vec!["pdf".into()];
//! let outcome = search_all(query).unwrap();
//! for hit in outcome.hits {
//!     println!("{}", hit.path.display());
//! }
//! ```
//!
//! 设计说明见仓库根目录的 `DESIGN.md`。

pub mod error;
pub mod exclude;
pub mod index;
pub mod matcher;
pub mod pinyin;
pub mod platform;
pub mod query;
mod scanner;
pub mod service;
pub mod syntax;
pub mod text;

pub use error::{ParseError, QueryError};
pub use index::{IndexConfig, IndexManager, IndexPhase, IndexStatus};
pub use query::{
    CaseMode, EntryKind, KindFilter, MatchTarget, SearchQuery, SizeRange, Term, TermKind, TimeRange,
    format_local_time, parse_duration, parse_size,
};
pub use scanner::absolutize;
pub use service::{
    CancelToken, Progress, SearchEvent, SearchHandle, SearchHit, SearchOptions, SearchOutcome, SearchStats,
    SearchWarning, WarningKind, search, search_all, search_with_index,
};
pub use syntax::{ParsedQuery, parse_query, parse_terms};
