//! Searcher 图形界面（Tauri 2）。
//!
//! 前端通过 [`start_search`] 发起搜索，结果经 `Channel` 分批推回前端；新搜索会自动
//! 取消上一次搜索。打开文件、定位、复制等操作也都在 Rust 侧完成，前端没有直接访问
//! 文件系统或插件的权限（见 `capabilities/default.json`）。

// 发布版在 Windows 上不弹出控制台窗口。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod export;
mod settings;
mod shell;

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use searcher_core::{
    CancelToken, CaseMode, IndexManager, KindFilter, SearchEvent, SearchHit, SearchOptions, SearchQuery,
    SizeRange, TimeRange, WarningKind, parse_query, platform,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, RunEvent, State, WebviewWindow, WindowEvent};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::ShortcutState;
use tauri_plugin_opener::OpenerExt;

use crate::settings::Settings;

#[derive(Default)]
struct AppState {
    /// 当前搜索的取消标志。
    current: Mutex<Option<CancelToken>>,
}

impl AppState {
    fn replace(&self, token: Option<CancelToken>) {
        let mut cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = cur.take() {
            old.cancel();
        }
        *cur = token;
    }
}

/// 设置及配置文件位置。
struct SettingsState {
    path: PathBuf,
    current: Mutex<Settings>,
    /// 启动时读取配置文件遇到的问题（显示给用户一次）。
    load_error: Option<String>,
}

impl SettingsState {
    fn get(&self) -> Settings {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchRequest {
    text: String,
    roots: Vec<String>,
    /// `any` | `file` | `dir`
    kind: String,
    case_sensitive: bool,
    regex: bool,
    include_hidden: bool,
    /// 筛选面板：扩展名（逗号分隔）、大小、修改时间（与查询语法 `size:` / `modified:` 写法相同）。
    #[serde(default)]
    extensions: String,
    #[serde(default)]
    size: String,
    #[serde(default)]
    modified: String,
    #[serde(default)]
    max_depth: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UiHit {
    path: String,
    name: String,
    parent: String,
    kind: &'static str,
    size: Option<u64>,
    /// 毫秒时间戳。
    modified: Option<i64>,
    /// 相关度分数，越大越相关。
    score: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum UiEvent {
    Hits {
        search_id: u64,
        hits: Vec<UiHit>,
    },
    Progress {
        search_id: u64,
        entries: u64,
        dirs: u64,
        hits: u64,
        elapsed_ms: u64,
    },
    Warning {
        search_id: u64,
        path: Option<String>,
        message: String,
        permission: bool,
    },
    Done {
        search_id: u64,
        hits: u64,
        entries: u64,
        warnings: u64,
        elapsed_ms: u64,
        cancelled: bool,
        truncated: bool,
        /// 查索引完成的搜索目录数。
        indexed_roots: usize,
        /// 索引还没建好、这次改为实时遍历的搜索目录数。
        pending_roots: usize,
    },
}

impl From<SearchHit> for UiHit {
    fn from(h: SearchHit) -> Self {
        let name = h.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let parent = h.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        UiHit {
            path: h.path.to_string_lossy().into_owned(),
            name,
            parent,
            kind: h.kind.as_str(),
            size: h.size,
            modified: h
                .modified
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64),
            score: h.score,
        }
    }
}

fn millis(t: SystemTime) -> Option<i64> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as i64)
}

/// 把界面请求转换成查询。顺序：设置 → 界面控件（类型、筛选面板）→ 搜索框里的筛选条件
/// （写了的覆盖前面的同类条件）。
fn build_query(req: &SearchRequest, settings: &Settings) -> Result<SearchQuery, String> {
    let mut q = SearchQuery::new(req.roots.iter().map(PathBuf::from));
    settings.apply_to(&mut q);
    q.case = if req.case_sensitive { CaseMode::Sensitive } else { CaseMode::Smart };
    q.kind = match req.kind.as_str() {
        "file" => KindFilter::File,
        "dir" => KindFilter::Dir,
        _ => KindFilter::Any,
    };
    q.include_hidden = req.include_hidden;
    q.with_metadata = true;
    q.max_depth = req.max_depth;
    q.extensions = req
        .extensions
        .split([',', '，', ';', ' '])
        .map(|e| e.trim().trim_start_matches('.'))
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect();
    if !req.size.trim().is_empty() {
        q.size = Some(SizeRange::parse(&req.size).map_err(|e| format!("筛选面板：{e}"))?);
    }
    if !req.modified.trim().is_empty() {
        q.modified = Some(TimeRange::parse(&req.modified).map_err(|e| format!("筛选面板：{e}"))?);
    }
    parse_query(&req.text, req.regex).map_err(|e| e.to_string())?.apply_to(&mut q);
    Ok(q)
}

/// 开始一次搜索；会先取消正在进行的搜索。查询有误时返回错误文本。
#[tauri::command]
fn start_search(
    state: State<'_, AppState>,
    settings: State<'_, SettingsState>,
    index: State<'_, IndexManager>,
    request: SearchRequest,
    search_id: u64,
    on_event: Channel<UiEvent>,
) -> Result<(), String> {
    state.replace(None);
    let options = SearchOptions { batch_size: 1000, ..Default::default() };
    let query = build_query(&request, &settings.get())?;
    let handle = searcher_core::search_with_index(query, options, &index).map_err(|e| e.to_string())?;
    state.replace(Some(handle.cancel_token()));

    std::thread::spawn(move || {
        for event in handle.events().iter() {
            let ui = match event {
                SearchEvent::Hits(hits) => {
                    UiEvent::Hits { search_id, hits: hits.into_iter().map(UiHit::from).collect() }
                }
                SearchEvent::Progress(p) => UiEvent::Progress {
                    search_id,
                    entries: p.entries,
                    dirs: p.dirs,
                    hits: p.hits,
                    elapsed_ms: p.elapsed.as_millis() as u64,
                },
                SearchEvent::Warning(w) => UiEvent::Warning {
                    search_id,
                    path: w.path.map(|p| p.to_string_lossy().into_owned()),
                    message: w.message,
                    permission: w.kind == WarningKind::PermissionDenied,
                },
                SearchEvent::Done(s) => UiEvent::Done {
                    search_id,
                    hits: s.hits,
                    entries: s.entries,
                    warnings: s.warnings,
                    elapsed_ms: s.elapsed.as_millis() as u64,
                    cancelled: s.cancelled,
                    truncated: s.truncated,
                    indexed_roots: s.indexed_roots,
                    pending_roots: s.pending_roots,
                },
            };
            if on_event.send(ui).is_err() {
                // 窗口已关闭或页面已刷新。
                handle.cancel();
                break;
            }
        }
    });
    Ok(())
}

#[tauri::command]
fn cancel_search(state: State<'_, AppState>) {
    state.replace(None);
}

#[tauri::command]
fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    app.opener().open_path(path, None::<&str>).map_err(|e| format!("无法打开：{e}"))
}

#[tauri::command]
fn reveal_path(app: AppHandle, path: String) -> Result<(), String> {
    app.opener().reveal_item_in_dir(path).map_err(|e| format!("无法定位：{e}"))
}

#[tauri::command]
fn copy_text(app: AppHandle, text: String) -> Result<(), String> {
    app.clipboard().write_text(text).map_err(|e| format!("无法复制：{e}"))
}

/// 弹出系统的"选择文件夹"对话框。
#[tauri::command]
async fn pick_folder(window: WebviewWindow) -> Option<String> {
    // 明确挂到发起调用的窗口上。不指定时 rfd 会自己猜 mainWindow / 第一个窗口，
    // 而 tao 还有几个隐藏的辅助窗口，猜错时选择器挂在看不见的窗口上。
    let picked =
        window.dialog().file().set_parent(&window).set_title("选择搜索目录").blocking_pick_folder()?;
    picked.into_path().ok().map(|p| p.to_string_lossy().into_owned())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    /// `macos` | `windows` | `linux`
    platform: &'static str,
    home: Option<String>,
    local_roots: Vec<String>,
    /// 仅 macOS：是否有完全磁盘访问权限；无法判断时为 null。
    full_disk_access: Option<bool>,
    version: &'static str,
}

#[tauri::command]
fn app_info() -> AppInfo {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(|h| PathBuf::from(h).to_string_lossy().into_owned());
    AppInfo {
        platform: if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(windows) {
            "windows"
        } else {
            "linux"
        },
        home,
        local_roots: platform::local_roots().iter().map(|p| p.to_string_lossy().into_owned()).collect(),
        full_disk_access: platform::has_full_disk_access(),
        version: env!("CARGO_PKG_VERSION"),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsInfo {
    settings: Settings,
    /// 配置文件路径。
    path: String,
    /// 启动时读取配置文件遇到的问题。
    error: Option<String>,
}

#[tauri::command]
fn get_settings(state: State<'_, SettingsState>) -> SettingsInfo {
    SettingsInfo {
        settings: state.get(),
        path: state.path.to_string_lossy().into_owned(),
        error: state.load_error.clone(),
    }
}

/// 检查并保存设置，返回规范化后的设置。之后开始的搜索立即使用新设置；
/// 索引目录或影响索引内容的设置变了的话，相应的索引会重新建立。
/// 常驻、快捷键、登录启动立即生效；其中有无法生效的（例如快捷键被占用）时不保存。
#[tauri::command]
fn save_settings(
    app: AppHandle,
    state: State<'_, SettingsState>,
    index: State<'_, IndexManager>,
    settings: Settings,
) -> Result<Settings, String> {
    let settings = settings.normalized()?;
    settings.check_index_roots()?;
    if let Err(e) = shell::apply(&app, &settings.general) {
        let _ = shell::apply(&app, &state.get().general);
        return Err(e);
    }
    settings::save(&state.path, &settings)?;
    *state.current.lock().unwrap_or_else(|e| e.into_inner()) = settings.clone();
    index.configure(settings.index_configs());
    Ok(settings)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UiIndexStatus {
    root: String,
    /// `loading` | `building` | `verifying` | `ready` | `failed`
    phase: &'static str,
    entries: u64,
    scanned: u64,
    /// 毫秒时间戳。
    updated: Option<i64>,
    unreadable: u64,
    error: Option<String>,
    watch_error: Option<String>,
}

#[tauri::command]
fn index_status(index: State<'_, IndexManager>) -> Vec<UiIndexStatus> {
    index
        .status()
        .into_iter()
        .map(|s| UiIndexStatus {
            root: s.root.to_string_lossy().into_owned(),
            phase: s.phase.as_str(),
            entries: s.entries,
            scanned: s.scanned,
            updated: s.updated.and_then(millis),
            unreadable: s.unreadable,
            error: s.error,
            watch_error: s.watch_error,
        })
        .collect()
}

/// 重新完整扫描所有索引目录。
#[tauri::command]
fn rebuild_index(index: State<'_, IndexManager>) {
    index.rebuild();
}

/// 弹出"保存"对话框并导出结果。用户取消时返回 `None`，否则返回保存的路径。
#[tauri::command]
async fn export_results(
    window: WebviewWindow,
    format: String,
    rows: Vec<export::ExportRow>,
) -> Result<Option<String>, String> {
    let format = export::Format::parse(&format).ok_or("不支持的导出格式")?;
    let ext = format.extension();
    let stamp = searcher_core::format_local_time(std::time::SystemTime::now())
        .unwrap_or_default()
        .replace(['-', ':'], "")
        .replace(' ', "-");
    let Some(picked) = window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("导出搜索结果")
        .set_file_name(format!("searcher-{stamp}.{ext}"))
        .add_filter(ext.to_uppercase(), &[ext])
        .blocking_save_file()
    else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, export::render(&rows, format)).map_err(|e| format!("无法写入文件：{e}"))?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// 隐藏窗口（常驻时在搜索框里按 Esc）。
#[tauri::command]
fn hide_window(app: AppHandle) {
    shell::hide_main(&app);
}

#[tauri::command]
fn open_privacy_settings(app: AppHandle) -> Result<(), String> {
    let url = platform::privacy_settings_url().ok_or("当前系统没有这个设置页面")?;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

fn main() {
    let app = tauri::Builder::default()
        // 必须最先注册：已经在运行时，再次启动只是把已有的窗口叫出来。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| shell::show_main(app)))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        shell::toggle_main(app);
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_autostart::Builder::new().args([shell::HIDDEN_ARG]).build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            let dir = app.path().app_config_dir()?;
            let path = dir.join(settings::FILE_NAME);
            let (current, mut load_error) = settings::load(&path);
            // 索引快照放在缓存目录：删掉也没关系，只是下次要重新扫描。
            let index = IndexManager::new(app.path().app_cache_dir().ok().map(|d| d.join("index")));
            index.configure(current.index_configs());
            app.manage(index);
            if let Err(e) = shell::apply(app.handle(), &current.general) {
                load_error = Some(match load_error {
                    Some(prev) => format!("{prev}；{e}"),
                    None => e,
                });
            }
            // 窗口默认不显示（见 tauri.conf.json）：登录时自动启动的只在后台常驻。
            let hidden = current.general.resident && std::env::args().any(|a| a == shell::HIDDEN_ARG);
            app.manage(SettingsState { path, current: Mutex::new(current), load_error });
            if !hidden {
                shell::show_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // 常驻时关闭窗口只是隐藏。
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.state::<SettingsState>().get().general.resident
            {
                api.prevent_close();
                shell::hide_main(window.app_handle());
            }
        })
        .invoke_handler(tauri::generate_handler![
            start_search,
            cancel_search,
            open_path,
            reveal_path,
            copy_text,
            pick_folder,
            app_info,
            open_privacy_settings,
            get_settings,
            save_settings,
            export_results,
            index_status,
            rebuild_index,
            hide_window,
        ])
        .build(tauri::generate_context!())
        .expect("启动 Searcher 失败");
    app.run(|app, event| match event {
        RunEvent::Exit => {
            // 停止监听并保存索引快照，下次启动可以直接使用。
            app.state::<IndexManager>().shutdown();
        }
        // 窗口隐藏时点程序坞图标：重新显示窗口。
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { has_visible_windows: false, .. } => shell::show_main(app),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(text: &str) -> SearchRequest {
        SearchRequest {
            text: text.into(),
            roots: vec![".".into()],
            kind: "file".into(),
            case_sensitive: false,
            regex: false,
            include_hidden: false,
            extensions: String::new(),
            size: String::new(),
            modified: String::new(),
            max_depth: None,
        }
    }

    #[test]
    fn builds_query_from_request() {
        let q = build_query(&request("报告 -草稿 *.pdf"), &Settings::default()).unwrap();
        assert_eq!(q.terms.len(), 3);
        assert_eq!(q.kind, KindFilter::File);
        assert_eq!(q.case, CaseMode::Smart);
        assert!(q.with_metadata);
        assert_eq!(q.limit, Some(100_000));
        assert!(q.use_default_excludes);
        assert!(q.pinyin, "拼音匹配默认开启");
    }

    #[test]
    fn panel_filters_settings_and_box_syntax_combine() {
        let mut settings = Settings::default();
        settings.search.excludes = vec!["node_modules".into()];
        settings.search.max_results = 500;
        settings.search.follow_symlinks = true;
        let mut req = request("x type:dir ext:md");
        req.extensions = "pdf, .docx".into();
        req.size = ">1K".into();
        req.max_depth = Some(3);
        let q = build_query(&req, &settings).unwrap();
        assert_eq!(q.kind, KindFilter::Dir, "搜索框里的 type: 覆盖类型按钮");
        assert_eq!(q.extensions, ["md"], "搜索框里的 ext: 覆盖筛选面板");
        assert_eq!(q.size, Some(SizeRange::parse(">1K").unwrap()));
        assert_eq!(q.max_depth, Some(3));
        assert_eq!(q.excludes, ["node_modules"]);
        assert_eq!(q.limit, Some(500));
        assert!(q.follow_symlinks);

        req.text = "size:abc".into();
        assert!(build_query(&req, &settings).unwrap_err().contains("abc"));
        req.text.clear();
        req.modified = "昨天".into();
        assert!(build_query(&req, &settings).unwrap_err().starts_with("筛选面板"));
    }

    #[test]
    fn events_serialize_with_camel_case_and_tag() {
        let ev = UiEvent::Done {
            search_id: 7,
            hits: 1,
            entries: 2,
            warnings: 0,
            elapsed_ms: 3,
            cancelled: false,
            truncated: false,
            indexed_roots: 1,
            pending_roots: 0,
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "done");
        assert_eq!(v["searchId"], 7);
        assert_eq!(v["elapsedMs"], 3);
        assert_eq!(v["indexedRoots"], 1);
    }
}
