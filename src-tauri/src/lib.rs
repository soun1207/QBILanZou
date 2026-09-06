//! 蓝奏云优享版桌面客户端 —— Tauri 2 壳层。

mod commands;
mod creds;
mod db;
mod engine;
mod logging;
mod state;
mod sync;
mod tray;
mod util;

use std::sync::Arc;

use tauri::{Manager, WindowEvent};

use crate::state::AppState;

/// 递归删除预览缓存目录里的 `*.part`（深度上限 `depth`，目录结构是
/// `preview/<账号>/<文件>`，2 层足够）。这个目录整个由本应用管理，
/// 里面的 `.part` 不可能是别人的文件，直接删。
fn sweep_preview_parts(dir: &std::path::Path, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        // 不跟随符号链接/junction（L21）：缓存目录里不该有它们，
        // 跟随下去会把清理动作带出缓存目录之外。
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let path = entry.path();
        if meta.is_dir() {
            if depth > 1 {
                sweep_preview_parts(&path, depth - 1);
            }
        } else if path.extension().is_some_and(|e| e == "part") {
            let _ = std::fs::remove_file(&path);
        }
    }
}

pub fn run() {
    logging::init();
    // panic 也要落日志（M12）：expect 触发的 panic 默认只到 stderr，
    // windows_subsystem = "windows" 下用户机器上 stderr 无处可看，等于零信息。
    // 走 tracing 落盘后再交给默认 hook（保持原有崩溃行为与输出去向）。
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("未捕获的 panic: {info}");
        default_hook(info);
    }));

    let client = Arc::new(
        qbilanzou_core::client::QbIlanZouClient::new(Default::default()).expect("初始化客户端失败"),
    );

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // 二次启动：唤起已有窗口
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(client)
        .setup(|app| {
            let client = app
                .state::<Arc<qbilanzou_core::client::QbIlanZouClient>>()
                .inner()
                .clone();

            // 应用数据目录 + SQLite
            let data_dir = app
                .path()
                .app_data_dir()
                .expect("无法定位应用数据目录");
            let db = Arc::new(
                db::Db::open(&data_dir.join("qbilanzou.db")).expect("打开数据库失败"),
            );

            // 预览缓存里的残留临时文件（强杀时 download_file 的清理路径跑不到）。
            // 下载目录那边由 Engine::new 按恢复出来的任务目标逐个清（见 sweep_stale_parts）。
            if let Ok(cache) = app.path().app_cache_dir() {
                sweep_preview_parts(&cache.join("preview"), 2);
            }

            let engine = engine::Engine::new(app.handle().clone(), 3, db.clone());
            let sync = sync::SyncEngine::new(app.handle().clone(), db.clone(), engine.clone(), client.clone());
            sync.start_listeners();
            // watcher 与队列恢复都推迟到登录成功（account_info → engine.activate +
            // sync.start_all_watchers）：这里还没有会话，起了也只会排出一堆失败任务。

            app.manage(AppState {
                client,
                engine,
                sync,
                db,
                account: tokio::sync::RwLock::new(None),
            });
            tray::setup(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::auth_login,
            commands::auth_auto,
            commands::auth_get_saved,
            commands::auth_remembered_users,
            commands::auth_logout,
            commands::account_refresh,
            commands::account_switch,
            commands::accounts_list,
            commands::account_remove,
            commands::account_detach,
            commands::setting_get,
            commands::setting_set,
            commands::updater_check,
            commands::updater_install,
            commands::open_log_dir,
            commands::diagnostics_export,
            commands::ui_window_mode,
            commands::list_dir,
            commands::mkdir,
            commands::rename_entry,
            commands::move_entries,
            commands::delete_entries,
            commands::recycle_list,
            commands::recycle_restore,
            commands::recycle_purge,
            commands::recycle_clear,
            commands::search_all,
            commands::share_create,
            commands::transfer_add_uploads,
            commands::transfer_add_download,
            commands::transfer_cancel,
            commands::transfer_retry,
            commands::transfer_remove,
            commands::transfer_clear_finished,
            commands::transfer_snapshot,
            commands::autostart_set,
            commands::autostart_status,
            commands::sync_add_folder,
            commands::sync_remove_folder,
            commands::sync_update_folder,
            commands::sync_audit,
            commands::sync_repair_all,
            commands::sync_repair_folder,
            commands::sync_statuses,
            commands::sync_rescan,
            commands::preview_file,
            commands::reveal_in_explorer,
        ])
        .on_window_event(|window, event| {
            // 关闭窗口 → 隐藏到托盘。
            // 关机/注销不走这里：Windows 发的是 WM_QUERYENDSESSION/WM_ENDSESSION，
            // 由 DefWindowProc 处理，prevent_close 拦不住也拖不住关机流程；
            // 这里只对用户点 ✕（WM_CLOSE）生效。（未实测真实关机路径，见检查报告 P2-21）
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("Tauri 运行失败");
}
