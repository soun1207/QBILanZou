//! 前端可调用的命令（IPC 接口）。

use serde::Serialize;
use tauri::{Manager, State};

use crate::creds;
use crate::engine::Task;
use crate::state::{AccountInfo, AppState};
use crate::util::{lock, SETTINGS_JSON};

async fn account_info(state: &State<'_, AppState>) -> Result<AccountInfo, String> {
    let m = state.client.account_map().await.map_err(|e| e.to_string())?;
    let info = AccountInfo {
        user_id: m.user_id_plain(),
        login_user: state
            .client
            .current_username()
            .await
            .unwrap_or_else(|| m.account_plain()),
        account: m.account_plain(),
        total_bytes: m.total_bytes(),
        used_bytes: m.used_bytes(),
    };
    // 官方ID 映射持久化：历史账号下拉显示 官方ID（登录账号）
    {
        let _g = lock(&SETTINGS_JSON);
        let mut ids: std::collections::HashMap<String, String> = state
            .db
            .setting_get("official_ids")
            .unwrap_or(None)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if ids.get(&info.login_user).map(String::as_str) != Some(info.account.as_str()) {
            ids.insert(info.login_user.clone(), info.account.clone());
            let _ = state.db.setting_set("official_ids", &serde_json::to_string(&ids).unwrap_or_default());
        }
    }
    *state.account.write().await = Some(info.clone());
    // 会话就绪才认领队列并起 watcher。启动时不能做这两件事：
    // 那时既没有会话（任务会立刻全部失败），也分不清历史任务属于哪个账号。
    state.engine.activate(&info.login_user);
    state.sync.start_all_watchers(&info.login_user);
    Ok(info)
}

/// 当前登录账号的登录名（未登录 → None）。
async fn current_login_user(state: &AppState) -> Option<String> {
    state.account.read().await.as_ref().map(|a| a.login_user.clone())
}

/// 登录/切号失败后的回滚（M6）：切号前已 stop watchers + deactivate，
/// 失败时把原账号的会话装回 client，并恢复它的传输队列与 watcher——
/// 否则 UI 显示的还是 A，client 里却是 B 的会话（或引擎停在未激活态）。
async fn rollback_session(state: &AppState, prev: Option<&AccountInfo>) {
    if let Some(cur) = prev {
        state.client.restore_session(&cur.login_user).await;
        state.engine.activate(&cur.login_user);
        state.sync.start_all_watchers(&cur.login_user);
    }
}

// ---------- 认证（M3：多账号） ----------

#[tauri::command]
pub async fn auth_login(
    state: State<'_, AppState>,
    username: String,
    password: String,
    // 是否记住密码（QQ 式双勾选：记住密码 / 自动登录）
    remember: Option<bool>,
) -> Result<AccountInfo, String> {
    let remember = remember.unwrap_or(true);
    // 与 auth_logout 对齐（M7）：换号前先停产生新任务的东西（watcher / 传输队列），
    // 再切会话；成功后的 activate 在 account_info 里做。
    let prev = state.account.read().await.clone();
    state.sync.stop_all_watchers();
    state.engine.deactivate();
    // 换号前快照当前会话（本会话内可免密切回）
    if let Some(cur) = &prev {
        state.client.stash_session(&cur.login_user).await;
    }
    if let Err(e) = state.client.login(&username, &password).await {
        tracing::warn!("手动登录失败({username}): {e}");
        // 登录失败：恢复原账号的会话与后台任务，UI 还显示着原账号（M6）
        rollback_session(&state, prev.as_ref()).await;
        return Err(e.to_string());
    }
    tracing::info!("手动登录({username}) 记住密码={remember}");
    if remember {
        match creds::save_for(&username, &password) {
            Ok(()) => {
                tracing::info!("已保存密码({username})");
                remembered_add(&state.db, &username);
            }
            Err(e) => tracing::warn!("保存密码失败({username}): {e}"),
        }
    } else {
        creds::delete_for(&username); // 不记住密码：清除已存的旧密码
        remembered_remove(&state.db, &username);
        tracing::info!("已清除密码({username})");
    }
    // 登录已经成功了，清单写入失败不能报成"登录失败"（L14）
    if let Err(e) = creds::accounts_add(&state.db, &username) {
        tracing::warn!("账号清单写入失败({username}): {e}");
    }
    // 手动登录成功 = 密码是对的，解封自动登录（见 AUTO_LOGIN_MAX_FAILS）
    auto_fail_clear(&state.db, &username);
    let _ = state.db.setting_set("last_user", &username);
    let _ = state.db.setting_set("remember_pwd", if remember { "1" } else { "0" });
    account_info(&state).await
}

/// 读取某账号已保存的密码（登录窗预填用，仅本机凭据管理器）。
#[tauri::command]
pub fn auth_get_saved(username: String) -> Result<Option<String>, String> {
    let found = creds::load_for(&username);
    tracing::info!("读取已存密码({username}): {}", if found.is_some() { "有" } else { "无" });
    Ok(found)
}

/// 自动登录连续失败多少次后不再自动重试该账号。
/// 用户手动登录成功会把计数清零（见 `auth_login`）。
const AUTO_LOGIN_MAX_FAILS: u32 = 3;

/// settings 里的 `auth_fail`：`{账号: 连续失败次数}`。
fn auto_fail_map(db: &crate::db::Db) -> std::collections::HashMap<String, u32> {
    db.setting_get("auth_fail")
        .unwrap_or(None)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn auto_fail_save(db: &crate::db::Db, m: &std::collections::HashMap<String, u32>) {
    let _ = db.setting_set("auth_fail", &serde_json::to_string(m).unwrap_or_default());
}

/// 登录成功后清掉该账号的失败计数（手动登录也会调用）。
fn auto_fail_clear(db: &crate::db::Db, user: &str) {
    let _g = lock(&SETTINGS_JSON);
    let mut m = auto_fail_map(db);
    if m.remove(user).is_some() {
        auto_fail_save(db, &m);
    }
}

#[tauri::command]
pub async fn auth_auto(state: State<'_, AppState>) -> Result<Option<AccountInfo>, String> {
    // 依次尝试：last_user → 已保存账号清单
    let mut candidates: Vec<String> = Vec::new();
    if let Some(last) = state.db.setting_get("last_user").unwrap_or(None) {
        candidates.push(last);
    }
    for u in creds::accounts_list(&state.db) {
        if !candidates.contains(&u) {
            candidates.push(u);
        }
    }
    // 别每次开机都把所有存过的密码轮一遍：在别处改过密码的旧账号会稳定
    // 贡献失败登录，账号一多就是"同一 IP 连续多次登录失败"，够得着服务端风控。
    // 连续失败 AUTO_LOGIN_MAX_FAILS 次就不再自动试，等用户手动登录一次再解封。
    //
    // auth_fail 的读与写回分别在 SETTINGS_JSON 锁内的同步段完成（M5）：
    // 整段只持一份快照跨 await 的话，并发的手动登录清零会被这里的旧快照覆盖。
    let mut result = None;
    for username in candidates {
        let Some(password) = creds::load_for(&username) else { continue };
        let n = {
            let _g = lock(&SETTINGS_JSON);
            auto_fail_map(&state.db).get(&username).copied().unwrap_or(0)
        };
        if n >= AUTO_LOGIN_MAX_FAILS {
            tracing::info!("跳过自动登录({username})：已连续失败 {n} 次，请手动登录一次");
            continue;
        }
        match state.client.login(&username, &password).await {
            Ok(()) => {
                auto_fail_clear(&state.db, &username);
                let _ = state.db.setting_set("last_user", &username);
                result = Some(username);
                break;
            }
            Err(e) => {
                // 写回时重新读最新 map 再改，不清掉别人刚写进去的计数
                let n2 = {
                    let _g = lock(&SETTINGS_JSON);
                    let mut m = auto_fail_map(&state.db);
                    let cur = m.get(&username).copied().unwrap_or(0) + 1;
                    m.insert(username.clone(), cur);
                    auto_fail_save(&state.db, &m);
                    cur
                };
                tracing::warn!("自动登录失败({username}) 第 {n2} 次: {e}");
            }
        }
    }
    match result {
        Some(_) => account_info(&state).await.map(Some),
        None => Ok(None),
    }
}

/// 退出登录：清除会话与缓存，保留账号与凭据（可重新登录）。
#[tauri::command]
pub async fn auth_logout(state: State<'_, AppState>) -> Result<(), String> {
    // 顺序：先停产生新任务的东西（watcher / 传输队列），再清会话。
    // 反过来的话，停机期间被 watcher 触发的扫描会拿着已失效的 token 排队上传。
    state.sync.stop_all_watchers();
    state.engine.deactivate();
    if let Some(cur) = state.account.read().await.clone() {
        state.client.drop_session(&cur.login_user).await;
    }
    // drop_session 只丢缓存条目，当前 token/uuid/user_id/account 还在 client 里；
    // 不清的话"退出登录"后各个文件命令照样能拿数据（历史 bug）。
    state.client.logout().await;
    *state.account.write().await = None;
    tracing::info!("已退出登录：会话、传输队列、watcher 均已清理");
    Ok(())
}

/// 切换账号：本会话内登录过的免密切回；其次用保存的密码；都没有则报错（前端弹登录窗）。
#[tauri::command]
pub async fn account_switch(
    state: State<'_, AppState>,
    username: String,
) -> Result<AccountInfo, String> {
    let prev = state.account.read().await.clone();
    if let Some(cur) = &prev {
        if cur.login_user == username {
            return Ok(cur.clone());
        }
    }
    // 与 auth_logout 对齐（M7）：先停产生新任务的东西（watcher / 传输队列），
    // 再切会话；成功后的 activate 在 account_info 里做。
    state.sync.stop_all_watchers();
    state.engine.deactivate();
    if let Some(cur) = &prev {
        // 快照当前会话，供切回时免密
        state.client.stash_session(&cur.login_user).await;
    }
    match switch_try(&state, &username).await {
        Ok(info) => Ok(info),
        Err(e) => {
            // 失败回滚（M6）：restore_session 已把 B 的会话装进 client，
            // 不装回 A 的话 UI 显示 A、client 却是 B
            rollback_session(&state, prev.as_ref()).await;
            Err(e)
        }
    }
}

/// 切换账号的实际尝试：缓存会话 → 密码登录。失败时 client 里的会话状态
/// 不确定（可能已是目标账号），由调用方负责回滚。
async fn switch_try(state: &State<'_, AppState>, username: &str) -> Result<AccountInfo, String> {
    // 1) 本会话缓存恢复（无论该账号是否存过密码）
    if state.client.restore_session(username).await {
        match account_info(state).await {
            Ok(info) => {
                tracing::info!("切换账号({username})：恢复本会话会话");
                let _ = state.db.setting_set("last_user", username);
                return Ok(info);
            }
            Err(e) => {
                tracing::warn!("切换账号({username}) 缓存会话失效: {e}");
                state.client.drop_session(username).await;
                // 失效则继续尝试密码路径
            }
        }
    }
    // 2) 已保存密码 → 重新登录
    let Some(password) = creds::load_for(username) else {
        return Err(format!("未保存账号 {username} 的密码"));
    };
    state
        .client
        .login(username, &password)
        .await
        .map_err(|e| format!("切换失败: {e}"))?;
    let _ = state.db.setting_set("last_user", username);
    account_info(state).await
}

/// 已保存账号清单（附官方ID、是否有保存密码、是否本会话内登录过——后两者决定该行是"切换"还是"登录"）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRow {
    pub user: String,
    pub official_id: Option<String>,
    pub saved: bool,
    pub session: bool,
}

#[tauri::command]
pub async fn accounts_list(state: State<'_, AppState>) -> Result<Vec<AccountRow>, String> {
    let ids: std::collections::HashMap<String, String> = state
        .db
        .setting_get("official_ids")
        .unwrap_or(None)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut rows = Vec::new();
    for user in creds::accounts_list(&state.db) {
        let session = state.client.has_session(&user).await;
        rows.push(AccountRow {
            official_id: ids.get(&user).cloned(),
            saved: creds::load_for(&user).is_some(),
            session,
            user,
        });
    }
    Ok(rows)
}

/// "记住密码的账号"清单（settings JSON，独立于会话账号列表；右上角退出不清除）。
fn remembered_add(db: &crate::db::Db, user: &str) {
    let _g = lock(&SETTINGS_JSON);
    let mut v: Vec<String> = db
        .setting_get("remembered_users")
        .unwrap_or(None)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if !v.iter().any(|u| u == user) {
        v.push(user.to_string());
    }
    let _ = db.setting_set("remembered_users", &serde_json::to_string(&v).unwrap_or_default());
}

fn remembered_remove(db: &crate::db::Db, user: &str) {
    let _g = lock(&SETTINGS_JSON);
    let mut v: Vec<String> = db
        .setting_get("remembered_users")
        .unwrap_or(None)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    v.retain(|u| u != user);
    let _ = db.setting_set("remembered_users", &serde_json::to_string(&v).unwrap_or_default());
}

/// 移除已保存账号（清除凭据）。
#[tauri::command]
pub async fn account_remove(state: State<'_, AppState>, username: String) -> Result<(), String> {
    creds::delete_for(&username);
    remembered_remove(&state.db, &username);
    auto_fail_clear(&state.db, &username);
    creds::accounts_remove(&state.db, &username)?;
    Ok(())
}

/// 退出账号：仅从右上角账号清单移除（不动已保存密码，登录窗重新登录后自动回来）。
#[tauri::command]
pub async fn account_detach(state: State<'_, AppState>, username: String) -> Result<(), String> {
    creds::accounts_remove(&state.db, &username)?;
    Ok(())
}

/// 登录窗下拉建议用：本机记住过密码的账号清单。
#[tauri::command]
pub async fn auth_remembered_users(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    Ok(state
        .db
        .setting_get("remembered_users")
        .unwrap_or(None)
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default())
}

#[tauri::command]
pub async fn account_refresh(state: State<'_, AppState>) -> Result<AccountInfo, String> {
    account_info(&state).await
}

// ---------- 设置中心（M3） ----------

/// 前端可以自由读写的设置键白名单。settings 表同时存着 `accounts`、
/// `official_ids`、`cloud_stats`、`remembered_users` 这些内部状态——
/// 不设白名单的话渲染进程（或注入到其中的脚本）能直接改账号清单和同步账本。
/// `last_user` 只读：登录窗要用它预填账号，但改它没有正当用途。
const UI_SETTING_READ: &[&str] = &["auto_login", "remember_pwd", "download_dir", "last_user"];
const UI_SETTING_WRITE: &[&str] = &["auto_login", "remember_pwd", "download_dir"];

#[tauri::command]
pub async fn setting_get(state: State<'_, AppState>, key: String) -> Result<Option<String>, String> {
    if !UI_SETTING_READ.contains(&key.as_str()) {
        return Err(format!("不允许读取设置项 {key}"));
    }
    state.db.setting_get(&key)
}

#[tauri::command]
pub async fn setting_set(state: State<'_, AppState>, key: String, value: String) -> Result<(), String> {
    if !UI_SETTING_WRITE.contains(&key.as_str()) {
        return Err(format!("不允许写入设置项 {key}"));
    }
    state.db.setting_set(&key, &value)
}

// ---------- 自动更新（M3） ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
}

#[tauri::command]
pub async fn updater_check(app: tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app
        .updater_builder()
        .build()
        .map_err(|e| format!("更新配置无效: {e}"))?;
    let update = updater
        .check()
        .await
        .map_err(|e| format!("检查更新失败: {e}"))?;
    Ok(update.map(|u| UpdateInfo {
        version: u.version.clone(),
        notes: u.body.clone(),
    }))
}

#[tauri::command]
pub async fn updater_install(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app
        .updater_builder()
        .build()
        .map_err(|e| format!("更新配置无效: {e}"))?;
    let update = updater
        .check()
        .await
        .map_err(|e| format!("检查更新失败: {e}"))?
        .ok_or_else(|| "已是最新版本".to_string())?;
    let mut downloaded: u64 = 0;
    update
        .download_and_install(
            |chunk, total| {
                downloaded += chunk as u64;
                if let Some(total) = total {
                    tracing::info!("更新下载 {downloaded}/{total} 字节");
                }
            },
            || tracing::info!("更新下载完成，开始安装"),
        )
        .await
        .map_err(|e| format!("更新安装失败: {e}"))?;
    // Windows 下通常走不到这行：download_and_install 会拉起安装器并结束本进程，
    // 安装器自己负责重启。留着是因为它是 tauri-plugin-updater 的标准收尾，
    // 安装器没有接管进程时（配置换成 quiet 模式、或换平台）还得靠它。
    app.restart(); // 永不返回
}

// ---------- 窗口形态（M3） ----------

/// login：QQ 式小窗（固定尺寸）；main：完整面板（可缩放）。切换后居中。
#[tauri::command]
pub fn ui_window_mode(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    let Some(w) = app.get_webview_window("main") else {
        return Err("主窗口不存在".into());
    };
    match mode.as_str() {
        "login" => {
            let _ = w.set_resizable(false);
            // 先撤掉 main 模式设的 1050×670 最小尺寸，否则 420×420 会被夹回去，
            // 登录窗保持在主面板大小（退出登录后必现）。
            let _ = w.set_min_size(None::<tauri::LogicalSize<f64>>);
            let _ = w.set_size(tauri::LogicalSize::new(420.0, 420.0));
        }
        "main" => {
            let _ = w.set_resizable(true);
            let _ = w.set_min_size(Some(tauri::LogicalSize::new(1050.0, 670.0)));
            let _ = w.set_size(tauri::LogicalSize::new(1050.0, 670.0));
        }
        other => return Err(format!("未知窗口模式: {other}")),
    }
    let _ = w.center();
    Ok(())
}

// ---------- 诊断（M3） ----------

#[tauri::command]
pub fn open_log_dir() -> Result<(), String> {
    let dir = crate::logging::log_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    Ok(())
}

#[tauri::command]
pub fn diagnostics_export(app: tauri::AppHandle, dest_dir: String) -> Result<String, String> {
    // dest_dir 来自渲染进程：拒绝 ".." 分量（L15），导出目录必须就是用户所选位置
    reject_parent_dir(std::path::Path::new(&dest_dir), "导出目录")?;
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let out = std::path::Path::new(&dest_dir).join(format!("QBQBILanZou-诊断-{ts}"));
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;

    // 日志（最近 3 个滚动文件；手机号脱敏，诊断包可能被用户分享给他人）
    let log_dir = crate::logging::log_dir();
    let mut logs = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&log_dir) {
        for e in rd.flatten() {
            logs.push((e.metadata().ok().and_then(|m| m.modified().ok()), e.path()));
        }
    }
    logs.sort_by_key(|(m, _)| std::cmp::Reverse(*m));
    for (_, p) in logs.into_iter().take(3) {
        if let Some(name) = p.file_name() {
            // 新日志在 writer 层已经打过码；这一遍是为了兜住旧版本留下的明文日志文件
            let _ = std::fs::write(
                out.join(name),
                crate::logging::mask_phones(&std::fs::read_to_string(&p).unwrap_or_default()),
            );
        }
    }

    // 环境信息
    let pkg = app.package_info();
    let info = format!(
        "QBILanZou 诊断信息\n版本: {} (v{})\n系统: {} {}\n时间: {}\n",
        pkg.name,
        pkg.version,
        std::env::consts::OS,
        std::env::consts::ARCH,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
    );
    std::fs::write(out.join("info.txt"), info).map_err(|e| e.to_string())?;
    Ok(out.to_string_lossy().to_string())
}

// ---------- 文件 ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileNode {
    pub id: i64,
    pub name: String,
    pub is_folder: bool,
    /// 字节
    pub size: i64,
    pub updated_at: Option<String>,
    pub parent_id: i64,
}

fn to_node(i: qbilanzou_core::types::ListItem) -> FileNode {
    FileNode {
        id: i.id(),
        name: i.name().to_string(),
        is_folder: i.is_folder(),
        size: i.file_size * 1024,
        updated_at: i.upd_time,
        parent_id: i.parent_id,
    }
}

#[tauri::command]
pub async fn list_dir(state: State<'_, AppState>, folder_id: i64) -> Result<Vec<FileNode>, String> {
    let items = state
        .client
        .list_all(folder_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(items.into_iter().map(to_node).collect())
}

#[tauri::command]
pub async fn mkdir(state: State<'_, AppState>, parent_id: i64, name: String) -> Result<i64, String> {
    state
        .client
        .mkdir(parent_id, &name)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn rename_entry(
    state: State<'_, AppState>,
    is_folder: bool,
    id: i64,
    new_name: String,
) -> Result<(), String> {
    if is_folder {
        state
            .client
            .rename_folder(id, &new_name)
            .await
            .map_err(|e| e.to_string())
    } else {
        state
            .client
            .rename_file(id, &new_name)
            .await
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
pub async fn move_entries(
    state: State<'_, AppState>,
    file_ids: Vec<i64>,
    folder_ids: Vec<i64>,
    target_id: i64,
) -> Result<(), String> {
    state
        .client
        .move_objects(&file_ids, &folder_ids, target_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_entries(
    state: State<'_, AppState>,
    file_ids: Vec<i64>,
    folder_ids: Vec<i64>,
) -> Result<(), String> {
    state
        .client
        .delete(&file_ids, &folder_ids)
        .await
        .map_err(|e| e.to_string())
}

// ---------- 传输 ----------

#[tauri::command]
pub async fn transfer_add_uploads(
    state: State<'_, AppState>,
    paths: Vec<String>,
    folder_id: i64,
) -> Result<Vec<u64>, String> {
    Ok(state.engine.add_uploads(paths, folder_id))
}

/// 拖拽上传的结果概要（前端据此提示"忽略了几项"）。
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropUploadResult {
    /// 入队的文件数
    pub files: u64,
    /// 展开的文件夹数（顶层拖入的）
    pub folders: u64,
    /// 因不可读被跳过的子目录/条目数
    pub skipped: u64,
}

/// 拖拽入队：路径可以是文件也可以是文件夹。
///
/// 文件夹递归展开，按相对路径在**当前目录**下镜像建同名子目录再上传
/// （复用同步引擎的 `walk_local` / `ensure_cloud_dir`：隐藏与系统属性文件、
/// `.` 开头项、符号链接的跳过规则与同步完全一致，不会把 `desktop.ini`
/// 这类东西传上去，也不会跟着 junction 无限深挖）。
///
/// 建目录要联网，所以这个命令是 async 的：整批路径处理完才返回，
/// 前端拿到计数后再弹传输面板。单个顶层项失败不影响其余项（记 warn 继续）。
#[tauri::command]
pub async fn transfer_add_drop(
    state: State<'_, AppState>,
    paths: Vec<String>,
    folder_id: i64,
) -> Result<DropUploadResult, String> {
    let mut out = DropUploadResult::default();
    // 一次拖拽共享目录缓存：拖 10 个文件夹进同一个目录时不重复列云端
    let mut dir_cache: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    dir_cache.insert(String::new(), folder_id);
    for p in paths {
        let path = std::path::Path::new(&p);
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("拖拽项不可读({p}): {e}");
                out.skipped += 1;
                continue;
            }
        };
        if meta.is_file() {
            state.engine.add_uploads(vec![p.clone()], folder_id);
            out.files += 1;
            continue;
        }
        if !meta.is_dir() {
            out.skipped += 1;
            continue;
        }
        // 顶层文件夹名即云端一级目录名；其下按相对路径继续镜像
        let Some(top) = path.file_name().map(|s| s.to_string_lossy().to_string()) else {
            tracing::warn!("拖拽文件夹取名失败({p})");
            out.skipped += 1;
            continue;
        };
        let scan = match crate::sync::walk_local(path) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("展开拖拽文件夹失败({p}): {e}");
                out.skipped += 1;
                continue;
            }
        };
        out.folders += 1;
        out.skipped += scan.unreadable.len() as u64;
        for (full, rel, _size, _mtime) in scan.files {
            // rel 是相对拖入文件夹的路径；云端父目录 = <顶层名>/<rel 的父目录>
            let parent_rel = match std::path::Path::new(&rel).parent() {
                Some(par) if !par.as_os_str().is_empty() => {
                    format!("{top}/{}", par.to_string_lossy().replace('\\', "/"))
                }
                _ => top.clone(),
            };
            let dir_id = match state
                .sync
                .ensure_cloud_dir(folder_id, &parent_rel, &mut dir_cache)
                .await
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!("建云端目录失败({parent_rel}): {e}");
                    out.skipped += 1;
                    continue;
                }
            };
            state.engine.add_uploads(vec![full], dir_id);
            out.files += 1;
        }
    }
    tracing::info!(
        "拖拽上传入队：文件 {} 个，展开文件夹 {} 个，跳过 {} 项",
        out.files,
        out.folders,
        out.skipped
    );
    Ok(out)
}

/// Windows 保留设备名（不分大小写，带扩展名也算保留，如 `CON.txt`）。
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 清洗来自云端的文件名，保证能安全落成本地路径的一个分量（L15/L28）：
/// - `\\/:*?"<>|` 与控制字符替换为 `_`——路径分隔符被换掉后，`..` 分量
///   与绝对路径注入（`C:\x`、`\\host\share`）自然失效；
/// - 结尾的点/空格去掉（Windows 不允许）；
/// - 保留设备名加 `_` 前缀；
/// - 清洗后为空（如名字就是 `..`）直接报错拒绝。
fn sanitize_file_name(name: &str) -> Result<String, String> {
    let cleaned: String = name
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).trim();
    if cleaned.is_empty() {
        return Err(format!("文件名「{name}」清洗后为空，拒绝写入"));
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_uppercase();
    if RESERVED_NAMES.contains(&stem.as_str()) {
        Ok(format!("_{cleaned}"))
    } else {
        Ok(cleaned.to_string())
    }
}

/// 拒绝路径里的 `..` 分量（渲染进程被篡改时用来跳出用户所选目录）。
fn reject_parent_dir(path: &std::path::Path, what: &str) -> Result<(), String> {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("{what}包含非法的 “..” 分量"));
    }
    Ok(())
}

/// 下载目标 = 用户所选目录 + 云端文件名。云端文件名（或渲染进程）不可信：
/// 清洗最后一个分量并拒绝 `..`，保证最终路径一定落在用户所选目录内（L28）。
fn sanitize_download_dest(dest_path: &str) -> Result<String, String> {
    let p = std::path::Path::new(dest_path);
    reject_parent_dir(p, "下载路径")?;
    let file_name = p
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "下载目标缺少文件名".to_string())?;
    let clean = sanitize_file_name(file_name)?;
    let parent = p.parent().unwrap_or_else(|| std::path::Path::new(""));
    Ok(parent.join(clean).to_string_lossy().to_string())
}

#[tauri::command]
pub async fn transfer_add_download(
    state: State<'_, AppState>,
    file_id: i64,
    name: String,
    dest_path: String,
    size: i64,
) -> Result<u64, String> {
    let dest_path = sanitize_download_dest(&dest_path)?;
    Ok(state
        .engine
        .add_download(file_id, name, dest_path, size.max(0) as u64))
}

#[tauri::command]
pub async fn transfer_cancel(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    state.engine.cancel(id);
    Ok(())
}

#[tauri::command]
pub async fn transfer_retry(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    if state.engine.retry(id) {
        Ok(())
    } else {
        Err("该任务不可重试".into())
    }
}

#[tauri::command]
pub async fn transfer_pause(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    if state.engine.pause(id) {
        Ok(())
    } else {
        Err("该任务不可暂停".into())
    }
}

#[tauri::command]
pub async fn transfer_resume(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    if state.engine.resume(id) {
        Ok(())
    } else {
        Err("该任务不可继续".into())
    }
}

#[tauri::command]
pub fn transfer_snapshot(state: State<'_, AppState>) -> Vec<Task> {
    state.engine.snapshot()
}

#[tauri::command]
pub fn reveal_in_explorer(path: String) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer")
            .arg("/select,")
            .arg(&path)
            .spawn();
    }
}

// ---------- 回收站（M2） ----------

#[tauri::command]
pub async fn recycle_list(state: State<'_, AppState>) -> Result<Vec<FileNode>, String> {
    let items = state
        .client
        .recycle_all()
        .await
        .map_err(|e| e.to_string())?;
    Ok(items.into_iter().map(to_node).collect())
}

#[tauri::command]
pub async fn recycle_restore(
    state: State<'_, AppState>,
    file_ids: Vec<i64>,
    folder_ids: Vec<i64>,
) -> Result<(), String> {
    state
        .client
        .recycle_restore(&file_ids, &folder_ids)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recycle_purge(
    state: State<'_, AppState>,
    file_ids: Vec<i64>,
    folder_ids: Vec<i64>,
) -> Result<(), String> {
    state
        .client
        .recycle_purge(&file_ids, &folder_ids)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recycle_clear(state: State<'_, AppState>) -> Result<(), String> {
    state.client.recycle_clear().await.map_err(|e| e.to_string())
}

// ---------- 全局搜索 / 分享（M2） ----------

#[tauri::command]
pub async fn search_all(
    state: State<'_, AppState>,
    keyword: String,
    folder_id: i64,
) -> Result<Vec<FileNode>, String> {
    let items = state
        .client
        .search_all(&keyword, folder_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(items.into_iter().map(to_node).collect())
}

#[tauri::command]
pub async fn share_create(
    state: State<'_, AppState>,
    file_id: i64,
    code: String,
    term_days: i64,
) -> Result<String, String> {
    state
        .client
        .share_create(file_id, &code, term_days)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn share_create_folder(
    state: State<'_, AppState>,
    folder_id: i64,
    code: String,
    term_days: i64,
) -> Result<String, String> {
    state
        .client
        .share_save(None, &[], &[folder_id], &code, term_days)
        .await
        .map_err(|e| e.to_string())
}

// ---------- 我的分享（M4） ----------

/// 一条分享（前端表格一行）。文件名/大小/下载数来自嵌套的 `fileList`：
/// 顶层只有 `fileIds` 那串 id，直接展示对用户毫无意义。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareNode {
    pub share_id: i64,
    pub url: String,
    /// 提取码，空串 = 无
    pub code: String,
    /// 有效期（天）：1/7/30，0=永久
    pub term: i64,
    pub file_ids: Vec<i64>,
    pub folder_ids: Vec<i64>,
    /// 分享内容的显示名：单个直接用文件名，多个显示"A 等 N 项"
    pub name: String,
    /// 字节
    pub size: i64,
    pub downloads: i64,
    pub created_at: Option<String>,
    /// 过期时刻（本地时区字符串）；永久分享为 None
    pub expires_at: Option<String>,
    /// 已过期。**由创建时间 + term 在本地推算**：服务端那个 `status`
    /// 字段实测恒为 0，不能拿来判失效（"清空失效链接"就靠这个）。
    pub expired: bool,
}

fn split_ids(s: Option<&str>) -> Vec<i64> {
    s.unwrap_or("")
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect()
}

/// 分享是否已过期，以及过期时刻。`term=0` 是永久。
/// 服务端时间串是 `%Y-%m-%d %H:%M:%S`，按本地时区解释（与官网显示一致）。
fn share_expiry(add_time: Option<&str>, term: i64, now: chrono::NaiveDateTime)
    -> (Option<String>, bool)
{
    if term <= 0 {
        return (None, false);
    }
    let Some(t) = add_time
        .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok())
    else {
        // 解析不出创建时间就不敢判失效：误判会让"清空失效链接"删掉有效分享
        return (None, false);
    };
    let end = t + chrono::Duration::days(term);
    (Some(end.format("%Y-%m-%d %H:%M:%S").to_string()), end <= now)
}

fn to_share_node(s: qbilanzou_core::types::ShareItem, now: chrono::NaiveDateTime) -> ShareNode {
    let files = &s.file_list;
    let first = files.first().and_then(|f| f.file_name.clone()).unwrap_or_default();
    let name = if files.len() > 1 {
        format!("{first} 等 {} 项", files.len())
    } else {
        first
    };
    let (expires_at, expired) = share_expiry(s.add_time.as_deref(), s.term, now);
    ShareNode {
        share_id: s.share_id,
        url: s.share_url.unwrap_or_default(),
        code: s.code.unwrap_or_default(),
        term: s.term,
        file_ids: split_ids(s.file_ids.as_deref()),
        folder_ids: split_ids(s.folder_ids.as_deref()),
        name,
        size: files.iter().map(|f| f.file_size * 1024).sum(),
        downloads: files.iter().map(|f| f.file_downloads).sum(),
        created_at: s.add_time,
        expires_at,
        expired,
    }
}

#[tauri::command]
pub async fn share_list(state: State<'_, AppState>) -> Result<Vec<ShareNode>, String> {
    let items = state.client.share_list().await.map_err(|e| e.to_string())?;
    let now = chrono::Local::now().naive_local();
    Ok(items.into_iter().map(|s| to_share_node(s, now)).collect())
}

/// 编辑一条已有分享（改有效期/提取码）。文件与文件夹 id 原样回传——
/// 端点是"整体保存"，漏传就等于把分享内容改空了。
#[tauri::command]
pub async fn share_edit(
    state: State<'_, AppState>,
    share_id: i64,
    file_ids: Vec<i64>,
    folder_ids: Vec<i64>,
    code: String,
    term_days: i64,
) -> Result<String, String> {
    state
        .client
        .share_save(Some(share_id), &file_ids, &folder_ids, &code, term_days)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn share_cancel(state: State<'_, AppState>, share_ids: Vec<i64>) -> Result<(), String> {
    state
        .client
        .share_cancel(&share_ids)
        .await
        .map_err(|e| e.to_string())
}

/// 清空失效链接。**服务端没有这个端点**（实测 /share/clear 等一律 404），
/// 官网那个按钮也是前端自己挑出过期项再逐条取消——这里同样：
/// 重新拉一次列表（不信任前端传来的判断），本地算出已过期的，批量取消。
/// 返回清掉的条数。
#[tauri::command]
pub async fn share_clear_expired(state: State<'_, AppState>) -> Result<usize, String> {
    let items = state.client.share_list().await.map_err(|e| e.to_string())?;
    let now = chrono::Local::now().naive_local();
    let ids: Vec<i64> = items
        .into_iter()
        .map(|s| to_share_node(s, now))
        .filter(|s| s.expired)
        .map(|s| s.share_id)
        .collect();
    let n = ids.len();
    state.client.share_cancel(&ids).await.map_err(|e| e.to_string())?;
    Ok(n)
}

// ---------- 操作记录（M4） ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordNode {
    pub file_id: i64,
    pub name: String,
    /// 字节
    pub size: i64,
    pub time: Option<String>,
}

/// `kind`："open" = 最近打开，"transfer" = 最近转存。
#[tauri::command]
pub async fn record_list(
    state: State<'_, AppState>,
    kind: String,
) -> Result<Vec<RecordNode>, String> {
    use qbilanzou_core::client::RecordKind;
    let k = match kind.as_str() {
        "open" => RecordKind::Open,
        "transfer" => RecordKind::Transfer,
        other => return Err(format!("未知的记录类型: {other}")),
    };
    let items = state.client.record_list(k).await.map_err(|e| e.to_string())?;
    Ok(items
        .into_iter()
        .map(|i| RecordNode {
            file_id: i.file_id,
            name: i.file_name.unwrap_or_default(),
            size: i.file_size * 1024,
            time: i.upd_time,
        })
        .collect())
}

// ---------- 传输管理（M2） ----------

#[tauri::command]
pub async fn transfer_remove(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    state.engine.remove(id);
    Ok(())
}

#[tauri::command]
pub async fn transfer_clear_finished(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.clear_finished();
    Ok(())
}

// ---------- 开机自启（M2） ----------

#[tauri::command]
pub fn autostart_set(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let autolaunch = app.autolaunch();
    if enabled {
        autolaunch.enable().map_err(|e| e.to_string())
    } else {
        autolaunch.disable().map_err(|e| e.to_string())
    }
}

#[tauri::command]
pub fn autostart_status(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

// ---------- 同步（M2） ----------

#[tauri::command]
pub async fn sync_add_folder(
    state: State<'_, AppState>,
    local_path: String,
    remote_folder_id: i64,
    remote_path: String,
    delete_remote: bool,
) -> Result<i64, String> {
    if !std::path::Path::new(&local_path).is_dir() {
        return Err("本地目录不存在".into());
    }
    // 规范化后再入库：同一目录用 "D:\x" / "D:/x" / "D:\x\" 添加两次会得到
    // 两个同步目录，两套 watcher 把每个文件都上传两遍（云端双副本）。
    let local_path = std::fs::canonicalize(&local_path)
        .map_err(|e| format!("无法解析本地目录：{e}"))?
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    // 嵌套目录同理：父目录的 watcher 覆盖子目录，两边都会排队上传同一文件。
    for f in state.db.sync_folders()? {
        if f.local_path == local_path {
            continue; // 同一目录 → 走下面的更新路径
        }
        if is_subpath(&local_path, &f.local_path) {
            return Err(format!("该目录已包含在同步目录“{}”中", f.local_path));
        }
        if is_subpath(&f.local_path, &local_path) {
            return Err(format!("同步目录“{}”在该目录之下，请先移除它", f.local_path));
        }
    }
    // 归属账号随目录落库（M7）：扫描/对账/删除联动只作用于当前账号名下的目录
    let owner = current_login_user(&state).await.unwrap_or_default();
    let id = state.db.sync_add_folder(&local_path, remote_folder_id, &remote_path, delete_remote, &owner)?;
    state.sync.start_watcher(id, std::path::Path::new(&local_path));
    state.sync.schedule_scan(id);
    Ok(id)
}

/// `child` 是否在 `parent` 之下（按路径分量比较，不做大小写折叠以外的规范化）。
fn is_subpath(child: &str, parent: &str) -> bool {
    let norm = |s: &str| {
        s.replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    };
    let (c, p) = (norm(child), norm(parent));
    c.len() > p.len() && c.starts_with(&p) && c.as_bytes()[p.len()] == b'/'
}

#[tauri::command]
pub async fn sync_remove_folder(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    state.sync.stop_watcher(id);
    // 在途任务必须先取消：它们完成后会往刚被删掉的账本里回写，
    // 目录再次被添加时那些孤儿行会让新目录一上来就显示错误状态。
    state.engine.cancel_by_sync(id);
    state.sync.clear_cloud_stats(id);
    state.db.sync_remove_folder(id)
}

/// 行内切换"删除联动"。
#[tauri::command]
pub async fn sync_update_folder(
    state: State<'_, AppState>,
    id: i64,
    delete_remote: bool,
) -> Result<(), String> {
    state.db.sync_set_delete_remote(id, delete_remote)
}

/// 云端对账：三方核对，只读（不补传、不执行云端删除）。
/// 只作用于当前账号名下的目录（M7）；旧库无归属行由当前账号认领。
#[tauri::command]
pub async fn sync_audit(state: State<'_, AppState>) -> Result<(), String> {
    let Some(owner) = current_login_user(&state).await else {
        return Ok(());
    };
    let folders = state.db.sync_folders_for(&owner)?;
    for f in &folders {
        if !f.enabled {
            continue;
        }
        if let Err(e) = state.sync.audit_folder(f.id).await {
            tracing::warn!("对账失败({}): {e}", f.local_path);
        }
    }
    Ok(())
}

/// 重新同步（全局）：补齐所有同步目录的云端缺失文件。
/// 只作用于当前账号名下的目录（M7）；旧库无归属行由当前账号认领。
#[tauri::command]
pub async fn sync_repair_all(state: State<'_, AppState>) -> Result<(), String> {
    let Some(owner) = current_login_user(&state).await else {
        return Ok(());
    };
    let folders = state.db.sync_folders_for(&owner)?;
    for f in &folders {
        if !f.enabled {
            continue;
        }
        if let Err(e) = state.sync.repair_folder(f.id).await {
            tracing::warn!("补齐失败({}): {e}", f.local_path);
        }
    }
    Ok(())
}

/// 重新同步（单目录）：补齐该目录云端缺失文件。
#[tauri::command]
pub async fn sync_repair_folder(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    state.sync.repair_folder(id).await?;
    Ok(())
}

#[tauri::command]
pub async fn sync_statuses(state: State<'_, AppState>) -> Result<Vec<crate::sync::SyncFolderStatus>, String> {
    state.sync.statuses().await
}

#[tauri::command]
pub async fn sync_rescan(state: State<'_, AppState>) -> Result<(), String> {
    state.sync.rescan_all().await
}

#[cfg(test)]
mod tests {
    use super::{
        sanitize_download_dest, sanitize_file_name, share_expiry, split_ids, to_share_node,
    };

    fn at(s: &str) -> chrono::NaiveDateTime {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    /// L28：云端文件名不可信，非法字符/保留名/结尾点空格都要清洗，
    /// `..` 与绝对路径注入必须失效。
    #[test]
    fn sanitize_file_name_neutralizes_hostile_names() {
        assert_eq!(sanitize_file_name("报告 v2.txt").unwrap(), "报告 v2.txt");
        // 路径分隔符被换掉 → 不再能跳出目录
        assert_eq!(sanitize_file_name(r"..\..\evil.exe").unwrap(), ".._.._evil.exe");
        assert_eq!(sanitize_file_name("a/b\\c:d*e?f\"g<h>i|j.txt").unwrap(), "a_b_c_d_e_f_g_h_i_j.txt");
        // 绝对路径注入失效
        assert_eq!(sanitize_file_name(r"C:\Windows\x.dll").unwrap(), "C__Windows_x.dll");
        // 保留设备名（带扩展名也算）加前缀
        assert_eq!(sanitize_file_name("CON").unwrap(), "_CON");
        assert_eq!(sanitize_file_name("aux.txt").unwrap(), "_aux.txt");
        // 结尾的点/空格去掉
        assert_eq!(sanitize_file_name("name.txt. ").unwrap(), "name.txt");
        // 清洗后为空（名字就是 ".."）→ 拒绝
        assert!(sanitize_file_name("..").is_err());
        assert!(sanitize_file_name("...").is_err());
        assert!(sanitize_file_name(".").is_err());
    }

    /// L15/L28：下载目标必须落在用户所选目录内——最后一个分量被清洗，
    /// 路径中间的 `..` 分量直接拒绝。
    #[test]
    fn sanitize_download_dest_stays_inside_chosen_dir() {
        assert_eq!(
            sanitize_download_dest(r"D:\dl\a:b.txt").unwrap(),
            std::path::Path::new(r"D:\dl").join("a_b.txt").to_string_lossy()
        );
        assert!(sanitize_download_dest(r"D:\dl\..\evil\a.txt").is_err());
        assert!(sanitize_download_dest(r"D:\dl\..").is_err());
        // 正常路径不受影响
        let got = sanitize_download_dest(r"D:\下载\报告.pdf").unwrap();
        assert!(got.ends_with("报告.pdf"));
    }

    /// 失效判定完全在本地算（服务端的 status 实测恒为 0，指望不上）。
    /// term=0 是永久；创建时间解析不出来时**不判失效**——
    /// "清空失效链接"照这个结果批量取消，误判就是删掉用户还在用的分享。
    #[test]
    fn share_expiry_computed_locally_and_fails_safe() {
        let now = at("2026-09-09 12:00:00");

        let (end, expired) = share_expiry(Some("2026-09-08 23:02:27"), 7, now);
        assert_eq!(end.as_deref(), Some("2026-09-15 23:02:27"));
        assert!(!expired, "7 天期还剩 6 天");

        let (end, expired) = share_expiry(Some("2026-09-01 10:00:00"), 1, now);
        assert_eq!(end.as_deref(), Some("2026-09-02 10:00:00"));
        assert!(expired, "1 天期早已过");

        // 永久：没有过期时刻，永不失效
        assert_eq!(share_expiry(Some("2020-01-01 00:00:00"), 0, now), (None, false));
        // 创建时间缺失/格式不认识：宁可当作有效
        assert_eq!(share_expiry(None, 7, now), (None, false));
        assert_eq!(share_expiry(Some("昨天"), 1, now), (None, false));
    }

    /// 分享行的展示字段来自嵌套的 fileList（顶层只有一串 id）；
    /// 多文件分享要有个说得过去的名字，大小按 KB→字节换算。
    #[test]
    fn to_share_node_summarizes_nested_files() {
        use qbilanzou_core::types::{ShareFile, ShareItem};
        let mk = |name: &str, kb: i64, dl: i64| ShareFile {
            file_id: 1,
            file_name: Some(name.into()),
            file_size: kb,
            file_type: 1,
            file_downloads: dl,
            upd_time: None,
        };
        let item = ShareItem {
            share_id: 7,
            share_url: Some("https://www.ilanzou.com/s/X".into()),
            code: Some("1a2b".into()),
            term: 7,
            file_ids: Some("11,12".into()),
            folder_ids: None,
            add_time: Some("2026-09-08 23:02:27".into()),
            upd_time: None,
            file_list: vec![mk("a.rar", 2, 3), mk("b.zip", 3, 4)],
        };
        let n = to_share_node(item, at("2026-09-09 12:00:00"));
        assert_eq!(n.name, "a.rar 等 2 项");
        assert_eq!(n.size, 5 * 1024, "KB → 字节");
        assert_eq!(n.downloads, 7);
        assert_eq!(n.file_ids, vec![11, 12]);
        assert!(n.folder_ids.is_empty(), "folderIds 为 null 时不能解出垃圾 id");
        assert!(!n.expired);
    }

    #[test]
    fn split_ids_ignores_empty_and_garbage() {
        assert_eq!(split_ids(Some("1,2,3")), vec![1, 2, 3]);
        assert_eq!(split_ids(Some(" 4 , 5 ")), vec![4, 5]);
        assert!(split_ids(Some("")).is_empty());
        assert!(split_ids(None).is_empty());
        assert_eq!(split_ids(Some("1,,x,2")), vec![1, 2]);
    }
}
