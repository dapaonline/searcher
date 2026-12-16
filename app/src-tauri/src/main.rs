//! Searcher 图形界面（Tauri 2）。
//!
//! 前端通过 [`start_search`] 发起搜索，结果经 `Channel` 分批推回前端；新搜索会自动
//! 取消上一次搜索。打开文件、定位、复制等操作也都在 Rust 侧完成，前端没有直接访问
//! 文件系统或插件的权限（见 `capabilities/default.json`）。

// 发布版在 Windows 上不弹出控制台窗口。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use searcher_core::{
    CancelToken, CaseMode, KindFilter, SearchEvent, SearchHit, SearchOptions, SearchQuery, WarningKind,
    parse_terms, platform,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

/// 界面里最多保留的结果数，超过后停止搜索并提示缩小范围。
const MAX_RESULTS: usize = 100_000;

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
        }
    }
}

fn build_query(req: &SearchRequest) -> SearchQuery {
    let mut q = SearchQuery::new(req.roots.iter().map(PathBuf::from));
    q.terms = parse_terms(&req.text, req.regex);
    q.case = if req.case_sensitive { CaseMode::Sensitive } else { CaseMode::Smart };
    q.kind = match req.kind.as_str() {
        "file" => KindFilter::File,
        "dir" => KindFilter::Dir,
        _ => KindFilter::Any,
    };
    q.include_hidden = req.include_hidden;
    q.with_metadata = true;
    q.limit = Some(MAX_RESULTS);
    q
}

/// 开始一次搜索；会先取消正在进行的搜索。查询有误时返回错误文本。
#[tauri::command]
fn start_search(
    state: State<'_, AppState>,
    request: SearchRequest,
    search_id: u64,
    on_event: Channel<UiEvent>,
) -> Result<(), String> {
    state.replace(None);
    let options = SearchOptions { batch_size: 1000, ..Default::default() };
    let handle = searcher_core::search(build_query(&request), options).map_err(|e| e.to_string())?;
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
async fn pick_folder(app: AppHandle) -> Option<String> {
    let picked = app.dialog().file().set_title("选择搜索目录").blocking_pick_folder()?;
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

#[tauri::command]
fn open_privacy_settings(app: AppHandle) -> Result<(), String> {
    let url = platform::privacy_settings_url().ok_or("当前系统没有这个设置页面")?;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            start_search,
            cancel_search,
            open_path,
            reveal_path,
            copy_text,
            pick_folder,
            app_info,
            open_privacy_settings,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Searcher 失败");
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
        }
    }

    #[test]
    fn builds_query_from_request() {
        let q = build_query(&request("报告 -草稿 *.pdf"));
        assert_eq!(q.terms.len(), 3);
        assert_eq!(q.kind, KindFilter::File);
        assert_eq!(q.case, CaseMode::Smart);
        assert!(q.with_metadata);
        assert_eq!(q.limit, Some(MAX_RESULTS));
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
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "done");
        assert_eq!(v["searchId"], 7);
        assert_eq!(v["elapsedMs"], 3);
    }
}
