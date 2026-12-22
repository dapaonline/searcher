//! 设置：保存在配置目录下的 `config.toml`。
//!
//! 只放"偏好"类设置；当前搜索范围、类型、筛选面板等界面状态由前端自己记住。
//! 文件里缺少的项取默认值，多余的项忽略，因此新旧版本可以共用同一个文件。

use std::path::{Path, PathBuf};

use searcher_core::exclude::Excluder;
use searcher_core::{IndexConfig, SearchQuery, platform};
use serde::{Deserialize, Serialize};
use tauri_plugin_global_shortcut::Shortcut;

pub const FILE_NAME: &str = "config.toml";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub general: GeneralSettings,
    pub search: SearchSettings,
    pub index: IndexSettings,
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
    /// 拼音匹配：`bg`、`baogao` 也能找到"报告"。
    pub pinyin: bool,
}

/// 索引：为常用文件夹建立索引并监听变化，搜索这些文件夹时不再遍历磁盘。
/// 默认为主目录（也是默认的搜索范围）开启。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct IndexSettings {
    pub enabled: bool,
    /// 要建立索引的文件夹，可以用 `~` 表示主目录。
    pub roots: Vec<String>,
}

impl Default for IndexSettings {
    fn default() -> Self {
        IndexSettings { enabled: true, roots: vec!["~".into()] }
    }
}

/// 常驻与快捷键。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct GeneralSettings {
    /// 关闭窗口后继续在菜单栏（Windows：通知区域）运行，索引保持最新。
    pub resident: bool,
    /// 呼出 / 隐藏窗口的全局快捷键，例如 `Alt+Space`、`Super+Shift+KeyF`；空字符串表示不用。
    pub shortcut: String,
    /// 登录系统时自动启动（在后台常驻，不弹出窗口）。
    pub launch_at_login: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        GeneralSettings { resident: true, shortcut: DEFAULT_SHORTCUT.into(), launch_at_login: false }
    }
}

/// 默认的全局快捷键：macOS 上是 ⌥Space，Windows 上是 Alt+Space（与 PowerToys Run 相同）。
pub const DEFAULT_SHORTCUT: &str = "Alt+Space";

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
            pinyin: true,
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
        let idx = &mut self.index;
        let mut roots: Vec<String> = Vec::new();
        for r in idx.roots.iter().map(|r| r.trim()).filter(|r| !r.is_empty()) {
            if !roots.iter().any(|x| x == r) {
                roots.push(r.to_string());
            }
        }
        idx.roots = roots;
        if idx.enabled && idx.roots.is_empty() {
            return Err("启用索引时至少需要一个文件夹".into());
        }
        let g = &mut self.general;
        g.shortcut = g.shortcut.trim().to_string();
        if !g.shortcut.is_empty() {
            parse_shortcut(&g.shortcut)?;
        }
        if g.launch_at_login && !g.resident {
            // 登录时启动意味着在后台常驻，否则启动后什么也看不到。
            return Err("“登录时自动启动”需要同时开启“关闭窗口后常驻”".into());
        }
        Ok(self)
    }

    /// 从界面保存时额外检查：索引文件夹必须存在。（启动时读取配置文件不做这个检查，
    /// 以免外接磁盘没插上时整个配置被当成无效；那种情况在索引状态里显示为出错。）
    pub fn check_index_roots(&self) -> Result<(), String> {
        if !self.index.enabled {
            return Ok(());
        }
        for r in &self.index.roots {
            if !platform::expand_tilde(r).is_dir() {
                return Err(format!("索引文件夹不存在：{r}"));
            }
        }
        Ok(())
    }

    /// 要建立索引的目录及其设置（排除规则等与搜索相同）。互相包含的只保留外层的。
    pub fn index_configs(&self) -> Vec<IndexConfig> {
        if !self.index.enabled {
            return Vec::new();
        }
        let mut q = SearchQuery::default();
        self.apply_to(&mut q);
        let mut configs: Vec<IndexConfig> = self
            .index
            .roots
            .iter()
            .filter_map(|r| IndexConfig::new(platform::expand_tilde(r), &q).ok())
            .collect();
        configs.sort_by_key(|c| c.root.components().count());
        let mut out: Vec<IndexConfig> = Vec::new();
        for c in configs {
            if !out.iter().any(|o| c.root.starts_with(&o.root)) {
                out.push(c);
            }
        }
        out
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
        q.pinyin = s.pinyin;
    }
}

/// 解析快捷键文本。至少要有一个修改键（单个字母做全局快捷键会抢走所有程序里的这个键），
/// 功能键 F1–F24 除外。
pub fn parse_shortcut(text: &str) -> Result<Shortcut, String> {
    let shortcut: Shortcut = text.parse().map_err(|_| format!("无法识别的快捷键：{text}"))?;
    let is_function_key =
        format!("{:?}", shortcut.key).strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok());
    if shortcut.mods.is_empty() && !is_function_key {
        return Err(format!("快捷键 {text} 至少要包含一个修改键（⌘ / Ctrl、⌥ / Alt、⇧、⌃）"));
    }
    Ok(shortcut)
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
        let bad = Settings {
            index: IndexSettings { enabled: true, roots: vec![" ".into()] },
            ..Default::default()
        };
        assert!(bad.normalized().unwrap_err().contains("至少"));
    }

    #[test]
    fn index_defaults_to_home_and_keeps_explicit_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        // 没有配置文件，或旧的配置文件里没有 [index]：为主目录建立索引。
        std::fs::write(&path, "[ui]\ntheme = \"dark\"\n").unwrap();
        for s in [Settings::default().normalized().unwrap(), load(&path).0] {
            let configs = s.index_configs();
            assert_eq!(configs.len(), 1);
            assert_eq!(configs[0].root, platform::expand_tilde("~"));
        }
        // 明确关掉的保持关闭。
        std::fs::write(&path, "[index]\nenabled = false\nroots = []\n").unwrap();
        let (s, err) = load(&path);
        assert_eq!(err, None);
        assert!(!s.index.enabled && s.index_configs().is_empty());
    }

    #[test]
    fn general_settings_default_and_validate() {
        let s = Settings::default();
        assert!(s.general.resident);
        assert_eq!(s.general.shortcut, DEFAULT_SHORTCUT);
        assert!(!s.general.launch_at_login);

        for ok in ["Alt+Space", " Super+Shift+KeyF ", "Ctrl+Alt+Digit1", "F12", ""] {
            let mut s = Settings::default();
            s.general.shortcut = ok.into();
            assert_eq!(s.normalized().unwrap().general.shortcut, ok.trim(), "{ok}");
        }
        for bad in ["KeyA", "Space", "Alt+Nope", "Alt+"] {
            let mut s = Settings::default();
            s.general.shortcut = bad.into();
            assert!(s.normalized().is_err(), "{bad}");
        }
        let mut s = Settings::default();
        s.general.resident = false;
        s.general.launch_at_login = true;
        assert!(s.normalized().unwrap_err().contains("常驻"));
    }

    #[test]
    fn index_configs_follow_search_settings_and_drop_nested_roots() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().to_string_lossy().into_owned();
        let inner = dir.path().join("inner").to_string_lossy().into_owned();
        std::fs::create_dir(&inner).unwrap();

        let mut s = Settings::default();
        s.index.roots = vec![inner.clone(), format!(" {outer} "), outer.clone()];
        s.index.enabled = false;
        assert!(s.index_configs().is_empty(), "未启用");
        s.index.enabled = true;
        s.search.excludes = vec!["target".into()];
        let s = s.normalized().unwrap();
        assert_eq!(s.index.roots, [inner, outer.clone()]);
        s.check_index_roots().unwrap();
        let configs = s.index_configs();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].root, dir.path());
        assert_eq!(configs[0].excludes, ["target"]);

        let mut missing = s.clone();
        missing.index.roots.push(format!("{outer}/nope"));
        assert!(missing.check_index_roots().unwrap_err().contains("nope"));
    }
}
