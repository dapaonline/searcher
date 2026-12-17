use std::path::PathBuf;

/// 查询无法执行时返回的错误（在开始扫描之前就能发现的问题）。
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("无效的通配符 `{pattern}`：{source}")]
    Glob {
        pattern: String,
        #[source]
        source: globset::Error,
    },
    #[error("无效的正则表达式 `{pattern}`：{source}")]
    Regex {
        pattern: String,
        #[source]
        source: regex::Error,
    },
    #[error("无效的排除规则 `{pattern}`：{source}")]
    Exclude {
        pattern: String,
        #[source]
        source: globset::Error,
    },
    #[error("搜索目录不存在：{}", .0.display())]
    RootNotFound(PathBuf),
    #[error("不是目录：{}", .0.display())]
    RootNotDir(PathBuf),
    #[error("无法获取当前目录：{0}")]
    CurrentDir(#[source] std::io::Error),
    #[error(transparent)]
    Parse(#[from] ParseError),
}

/// 解析大小、时长、时间表达式时的错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("无法解析大小 `{0}`（示例：10M、+1G、-500k、>2MB、1K..1M）")]
    Size(String),
    #[error("无法解析时长 `{0}`（示例：30min、12h、7d、2w）")]
    Duration(String),
    #[error("无法解析时间 `{0}`（示例：7d、2026-01-01、2026-01-01 08:30）")]
    Time(String),
    #[error("无法识别类型 `{0}`（可用：file、dir、link）")]
    Kind(String),
    #[error("筛选条件 `{0}` 不能取反")]
    NegatedFilter(String),
}
