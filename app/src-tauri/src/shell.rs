//! 常驻与快捷键：菜单栏（Windows：通知区域）图标、关闭窗口时隐藏、全局快捷键呼出、
//! 登录时自动启动。
//!
//! 常驻时关闭窗口只是隐藏，Searcher 继续运行，索引保持最新；从图标菜单选"退出"
//! 或按 ⌘Q 才真正退出。

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::GlobalShortcutExt;

use crate::settings::{GeneralSettings, parse_shortcut};

const MAIN: &str = "main";
const TRAY_ID: &str = "searcher";

/// 登录时自动启动传入的参数：启动后不弹出窗口。
pub const HIDDEN_ARG: &str = "--hidden";

/// 窗口显示出来后通知前端（聚焦并选中搜索框）。
pub const EVENT_SHOWN: &str = "searcher://shown";
/// 从图标菜单选"设置…"时通知前端打开设置对话框。
pub const EVENT_OPEN_SETTINGS: &str = "searcher://open-settings";

/// 显示主窗口并让它成为当前窗口。
pub fn show_main(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    let _ = app.show();
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        let _ = w.emit(EVENT_SHOWN, ());
    }
}

/// 隐藏主窗口。macOS 上同时隐藏整个应用，焦点回到之前使用的程序。
pub fn hide_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.hide();
    }
    #[cfg(target_os = "macos")]
    let _ = app.hide();
}

/// 全局快捷键：窗口在最前面时隐藏，否则显示。
pub fn toggle_main(app: &AppHandle) {
    let front = app
        .get_webview_window(MAIN)
        .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false));
    if front { hide_main(app) } else { show_main(app) }
}

/// 按设置启用或关闭图标、快捷键、登录时启动。返回给用户看的错误（多个问题合在一起）。
pub fn apply(app: &AppHandle, g: &GeneralSettings) -> Result<(), String> {
    let mut errors = Vec::new();

    if g.resident && app.tray_by_id(TRAY_ID).is_none() {
        if let Err(e) = create_tray(app) {
            errors.push(format!("无法创建菜单栏图标：{e}"));
        }
    } else if !g.resident {
        let _ = app.remove_tray_by_id(TRAY_ID);
    }

    let shortcuts = app.global_shortcut();
    let _ = shortcuts.unregister_all();
    if !g.shortcut.is_empty() {
        match parse_shortcut(&g.shortcut) {
            Ok(s) => {
                if shortcuts.register(s).is_err() {
                    errors.push(format!("快捷键 {} 无法使用，可能已被其他程序占用，请换一个", g.shortcut));
                }
            }
            Err(e) => errors.push(e),
        }
    }

    let autostart = app.autolaunch();
    if autostart.is_enabled().unwrap_or(false) != g.launch_at_login {
        let result = if g.launch_at_login { autostart.enable() } else { autostart.disable() };
        if let Err(e) = result {
            errors.push(format!("无法设置登录时自动启动：{e}"));
        }
    }

    if errors.is_empty() { Ok(()) } else { Err(errors.join("；")) }
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示 Searcher", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "设置…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出 Searcher", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &settings, &PredefinedMenuItem::separator(app)?, &quit])?;

    // macOS 用黑白的"模板图像"，系统按菜单栏深浅色自动着色；Windows 通知区域用彩色应用图标。
    let builder = TrayIconBuilder::with_id(TRAY_ID);
    let builder = if cfg!(target_os = "macos") {
        builder.icon_templated(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
    } else {
        let icon = app
            .default_window_icon()
            .cloned()
            .ok_or_else(|| tauri::Error::InvalidIcon(std::io::Error::other("没有应用图标")))?;
        builder.icon(icon)
    };

    builder
        .tooltip("Searcher")
        .menu(&menu)
        // macOS 习惯点击菜单栏图标弹出菜单；Windows 习惯左键打开窗口、右键弹出菜单。
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "settings" => {
                show_main(app);
                let _ = app.emit_to(MAIN, EVENT_OPEN_SETTINGS, ());
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left, button_state: MouseButtonState::Up, ..
            } = event
                && !cfg!(target_os = "macos")
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}
