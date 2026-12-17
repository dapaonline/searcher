//! 设置：保存在配置目录下的 `config.toml`。
//!
//! 只放"偏好"类设置；当前搜索范围、类型、筛选面板等界面状态由前端自己记住。
//! 文件里缺少的项取默认值，多余的项忽略，因此新旧版本可以共用同一个文件。

use std::path::{Path, PathBuf};

use searcher_core::SearchQuery;
use searcher_core::exclude::Excluder;
use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "config.toml";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub search: SearchSettings,
    pub ui: UiSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct SearchSettings {
    /// 跟随符号链接进入目录。
    pub follow_symlinks: bool,
    /// 不进入其他文件系统（挂载的磁盘、网络盘）。
    pub same_file_system: bool,
    /// 使用平台默认排除列表（macOS 的 /System/Volumes/Data、Windows 的回收站等）。
    pub use_default_excludes: bool,
    /// 额外的排除规则：不含 `/` 的匹配名称，含 `/` 的匹配完整路径。
    pub excludes: Vec<String>,
    /// 界面里最多保留的结果数。
    pub max_results: usize,
    /// 扫描线程数；0 表示自动。
    pub threads: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct UiSettings {
    /// `system` | `light` | `dark`
    pub theme: String,
}

impl Default for SearchSettings {
    fn default() -> Self {
        SearchSettings {
            follow_symlinks: false,
            same_file_system: false,
            use_default_excludes: true,
            excludes: Vec::new(),
            max_results: 100_000,
            threads: 0,
        }
    }
}

impl Default for UiSettings {
    fn default() -> Self {
        UiSettings { theme: "system".into() }
    }
}

pub const MAX_RESULTS_RANGE: (usize, usize) = (100, 1_000_000);

impl Settings {
    /// 检查取值并去掉空白的排除规则。返回给用户看的错误信息。
    pub fn normalized(mut self) -> Result<Settings, String> {
        let s = &mut self.search;
        s.excludes = s.excludes.iter().map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect();
        let (lo, hi) = MAX_RESULTS_RANGE;
        if !(lo..=hi).contains(&s.max_results) {
            return Err(format!("最多结果数应在 {lo} 到 {hi} 之间"));
        }
        if s.threads > 256 {
            return Err("线程数应在 0 到 256 之间（0 表示自动）".into());
        }
        if !matches!(self.ui.theme.as_str(), "system" | "light" | "dark") {
            self.ui.theme = "system".into();
        }
        let probe = SearchQuery { excludes: self.search.excludes.clone(), ..Default::default() };
        Excluder::new(&probe).map_err(|e| e.to_string())?;
        Ok(self)
    }

    /// 把设置应用到查询上。
    pub fn apply_to(&self, q: &mut SearchQuery) {
        let s = &self.search;
        q.follow_symlinks = s.follow_symlinks;
        q.same_file_system = s.same_file_system;
        q.use_default_excludes = s.use_default_excludes;
        q.excludes = s.excludes.clone();
        q.threads = s.threads;
        q.limit = Some(s.max_results);
    }
}

/// 读取设置。文件不存在时返回默认值；文件有误时返回默认值和错误信息（不覆盖原文件）。
pub fn load(path: &Path) -> (Settings, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            match toml::from_str::<Settings>(&text).map_err(|e| e.to_string()).and_then(Settings::normalized)
            {
                Ok(s) => (s, None),
                Err(e) => (Settings::default(), Some(format!("配置文件有误，已使用默认设置：{e}"))),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
        Err(e) => (Settings::default(), Some(format!("无法读取配置文件：{e}"))),
    }
}

/// 保存设置（先写临时文件再改名，避免写到一半时损坏原文件）。
pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let text = format!(
        "# Searcher 设置。可以直接编辑，重新打开 Searcher 后生效。\n\n{}",
        toml::to_string_pretty(settings).map_err(|e| e.to_string())?
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法创建配置目录：{e}"))?;
    }
    let tmp: PathBuf = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("无法保存设置：{e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("无法保存设置：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_fills_missing_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join(FILE_NAME);
        assert_eq!(load(&path), (Settings::default(), None));

        let mut s = Settings::default();
        s.search.excludes = vec!["node_modules".into(), "**/.git".into()];
        s.ui.theme = "dark".into();
        save(&path, &s).unwrap();
        assert_eq!(load(&path), (s, None));

        std::fs::write(&path, "[search]\nthreads = 2\nunknown = 1\n").unwrap();
        let (loaded, err) = load(&path);
        assert_eq!(err, None);
        assert_eq!(loaded.search.threads, 2);
        assert_eq!(loaded.search.max_results, 100_000);
        assert_eq!(loaded.ui.theme, "system");
    }

    #[test]
    fn invalid_files_fall_back_to_defaults_with_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "[search\n").unwrap();
        let (loaded, err) = load(&path);
        assert_eq!(loaded, Settings::default());
        assert!(err.unwrap().contains("配置文件有误"));
    }

    #[test]
    fn normalizes_and_validates() {
        let mut s = Settings::default();
        s.search.excludes = vec!["  a ".into(), " ".into()];
        s.ui.theme = "purple".into();
        let s = s.normalized().unwrap();
        assert_eq!(s.search.excludes, ["a"]);
        assert_eq!(s.ui.theme, "system");

        let mut bad = Settings::default();
        bad.search.excludes = vec!["a[".into()];
        assert!(bad.normalized().unwrap_err().contains("a["));
        let mut bad = Settings::default();
        bad.search.max_results = 5;
        assert!(bad.normalized().is_err());
    }
}
