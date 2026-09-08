//! 智能同步引擎：本地文件夹 → 云端单向同步。
//!
//! 设计（M2 v1）：
//! - 每个同步目录一个递归 watcher（notify-debouncer-full，2s 去抖）；
//! - 任何变更事件 → 合并为一次"扫描"：全量对比本地文件与 SQLite 状态表；
//!   - 新/变化（size 或 mtime 不同）→ 入队上传（携带 sync_id）；
//!   - 本地消失 → 按 delete_remote 配置删除云端文件；
//! - 上传完成事件（sync://task-done）→ 回写 synced + remote_file_id；
//! - 云端目录结构：相对路径逐级 mkdir 镜像；同名目录复用。
//!
//! 已知限制：本地重命名表现为"云端删+传"；冲突以本地为准（单向）；
//! sync_state 以 (sync_id, 本地完整路径) 为主键（同一文件可归属多个同步目录）。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use notify::RecursiveMode;
use notify_debouncer_full::{new_debouncer, Debouncer, RecommendedCache};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Listener};

use crate::db::{Db, SyncFolderRow};
use crate::engine::{Engine, TaskKind, TaskState};
use crate::util::lock;

pub const EVENT_SYNC_STATUS: &str = "sync://status";

/// 单个云端目录的翻页硬上限：服务端返回异常时兜底，避免对账永不结束。
const CLOUD_WALK_MAX_PAGES: i64 = 1000;

/// 云端单页条数（core `list_page` 的 limit=60）。`totalPage` 异常（<=0）时，
/// "当页满员"是后面可能还有下一页的唯一可观测信号。
const CLOUD_PAGE_SIZE: usize = 60;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncFolderStatus {
    pub id: i64,
    pub local_path: String,
    pub remote_path: String,
    pub remote_folder_id: i64,
    pub delete_remote: bool,
    pub enabled: bool,
    pub total: u64,
    pub synced: u64,
    pub pending: u64,
    pub last_error: Option<String>,
    pub scanning: bool,
    /// 云端实际文件数（全量对账后写入；None=尚未对账）
    pub cloud_count: Option<u64>,
    /// 对账发现的云端缺失数
    pub missing_cloud: Option<u64>,
}

struct Inner {
    watchers: HashMap<i64, Debouncer<notify::RecommendedWatcher, RecommendedCache>>,
    scheduled: HashSet<i64>,
    /// 每个同步目录一把扫描锁：手动对账/修复与 watcher 触发的 Fast 扫描
    /// 串行执行，避免并发扫描把同一文件重复排队上传（云端出双副本）。
    locks: HashMap<i64, std::sync::Arc<tokio::sync::Mutex<()>>>,
}

/// 扫描模式：Fast=纯本地增量；Audit=云端对账（只读）；Repair=对账并补齐缺失。
#[derive(Clone, Copy, PartialEq, Debug)]
enum ScanMode {
    Fast,
    Audit,
    Repair,
}

pub struct SyncEngine {
    app: AppHandle,
    db: Arc<Db>,
    engine: Arc<Engine>,
    client: Arc<qbilanzou_core::client::QbIlanZouClient>,
    inner: Mutex<Inner>,
    /// 当前活动账号（登录名）。None = 未登录/已登出。
    /// 同步目录按 owner 隔离：扫描/对账/修复/删除联动只作用于当前账号
    /// 名下的目录（M7），切号后旧账号的 watcher 不能动新账号的云端。
    owner: Mutex<Option<String>>,
    /// cloud_stats 是"整体读→改→整体写"的单个 settings 行，
    /// 两个目录同时对账完成会互相覆盖统计；这把锁把该过程串起来。
    stats_lock: Mutex<()>,
    /// 建云端目录是"先列后建"，扫描互斥锁却是 per-sync_id 的。两个同步目录
    /// 指向同一个云端父目录（默认布局下同名很常见）时同时扫描，会都判"不存在"、
    /// 都 mkdir → 云端出现两个同名目录，文件被分散到两边。这把全局锁串起该过程。
    dir_lock: tokio::sync::Mutex<()>,
}

fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    use std::time::UNIX_EPOCH;
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 本地扫描结果。
///
/// `unreadable` 非空表示清单**不完整**——调用方绝不能据此判定"本地文件已消失"。
/// 同步根在移动盘/网络盘上掉线时，`read_dir` 会失败；旧实现直接 `continue`，
/// 于是整轮扫描得到空清单 → 账本里每一行都被判为"本地消失" →
/// `delete_remote` 打开时把云端同步目录整个删空（唯一会造成用户数据丢失的路径）。
pub(crate) struct LocalScan {
    pub(crate) files: Vec<(String, String, u64, i64)>,
    pub(crate) unreadable: Vec<String>,
}

/// Windows 的隐藏/系统属性。`name.starts_with('.')` 只挡得住 Unix 习惯的隐藏文件，
/// 挡不住 `desktop.ini` / `Thumbs.db` / `~$xxx.docx` 这类——它们靠文件属性隐藏，
/// 名字是普通的，会被原样传上云端（还会随文件夹图标设置反复变化、反复重传）。
#[cfg(windows)]
fn is_hidden(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
}

#[cfg(not(windows))]
fn is_hidden(_meta: &std::fs::Metadata) -> bool {
    false
}

/// 递归列出本地文件：(完整路径, 相对路径, size, mtime_ms)。跳过隐藏项与符号链接。
/// 根目录读不到 → 直接 Err（本轮扫描作废）；子目录/条目读不到 → 记进 `unreadable`。
pub(crate) fn walk_local(root: &Path) -> Result<LocalScan, String> {
    if let Err(e) = std::fs::read_dir(root) {
        return Err(format!("同步目录不可读（{}）：{e}", root.display()));
    }
    let mut files = Vec::new();
    let mut unreadable = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                tracing::warn!("子目录不可读({}): {e}", dir.display());
                unreadable.push(dir.to_string_lossy().to_string());
                continue;
            }
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            // 符号链接/junction 一律跳过：跟随它们可能沿 dir/dir/dir/... 无限深挖
            // （指回祖先的 junction），也会把同一份数据重复上传。
            match entry.file_type() {
                Ok(ft) if ft.is_symlink() => continue,
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("读取条目类型失败({}): {e}", entry.path().display());
                    unreadable.push(entry.path().to_string_lossy().to_string());
                    continue;
                }
            }
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!("读取条目属性失败({}): {e}", entry.path().display());
                    unreadable.push(entry.path().to_string_lossy().to_string());
                    continue;
                }
            };
            if is_hidden(&meta) {
                continue;
            }
            let child_rel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if meta.is_dir() {
                stack.push((entry.path(), child_rel));
            } else if meta.is_file() {
                files.push((entry.path().to_string_lossy().to_string(), child_rel, meta.len(), mtime_ms(&meta)));
            }
        }
    }
    Ok(LocalScan { files, unreadable })
}

/// `sync://task-done` 的解析结果。`file_id` 为 `Some` 才算成功，
/// 其余一律走 `sync_state_mark_error`（**保留**已知的 remote_file_id）。
#[derive(Debug, PartialEq, Eq)]
struct TaskDone {
    sync_id: i64,
    local_path: String,
    file_id: Option<i64>,
}

/// 解析 task-done 载荷；返回 None = 事件无法定位账本行，只能丢弃。
///
/// 字段顺序很重要：`fileId` 只有成功事件才有，失败/被移除的事件里是 null。
/// 若把它当必需字段先解析，失败路径会在这里直接返回，mark_error 变成死代码，
/// 账本行永远卡在 pending（历史 bug）。
fn task_done_outcome(v: &serde_json::Value) -> Option<TaskDone> {
    let ok = v.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let local_path = v.get("localPath").and_then(serde_json::Value::as_str)?.to_string();
    // 账本主键是 (sync_id, local_path)，缺归属就无法定位行，直接丢弃。
    let Some(sync_id) = v.get("syncId").and_then(serde_json::Value::as_i64) else {
        tracing::warn!("task-done 缺少 syncId，忽略: {local_path}");
        return None;
    };
    let file_id = v.get("fileId").and_then(serde_json::Value::as_i64);
    if ok && file_id.is_none() {
        // 声称成功却没有云端 ID：宁可标错也不能用 None 覆盖已知 ID
        tracing::warn!("task-done 声称成功但缺少 fileId，按失败处理: {local_path}");
    }
    Some(TaskDone {
        sync_id,
        local_path,
        file_id: if ok { file_id } else { None },
    })
}

/// "本地已消失"的账本行分类结果。
struct MissingPlan {
    /// 待删的云端 ID
    to_delete_remote: Vec<i64>,
    /// 与 to_delete_remote 同序：云端删成功后才允许删对应账本行
    linked_rows: Vec<String>,
    /// 不涉及云端删除、可以立刻移除的账本行
    drop_rows: Vec<String>,
    missing: usize,
    no_remote_id: usize,
}

/// 把账本里"本地已经没有"的行分成三类：删云端+联动删行 / 直接删行 / 不动。
///
/// - `judge_missing=false` 且非对账 → 本轮清单不完整（partial），既不删云端也不动账本；
/// - 对账（`audit=true`）→ 照常统计用于展示，但调用方不会执行任何删除。
///
/// 按 `state_rows`（有序 Vec）迭代而非 HashMap：删除顺序与日志因此可复现。
fn classify_missing(
    state_rows: &[crate::db::SyncStateRow],
    local_set: &HashSet<&str>,
    delete_remote: bool,
    judge_missing: bool,
    audit: bool,
) -> MissingPlan {
    let mut plan = MissingPlan {
        to_delete_remote: Vec::new(),
        linked_rows: Vec::new(),
        drop_rows: Vec::new(),
        missing: 0,
        no_remote_id: 0,
    };
    if !judge_missing && !audit {
        return plan;
    }
    for r in state_rows {
        if local_set.contains(r.local_path.as_str()) {
            continue;
        }
        plan.missing += 1;
        match r.remote_file_id {
            Some(fid) if delete_remote => {
                plan.to_delete_remote.push(fid);
                plan.linked_rows.push(r.local_path.clone());
            }
            // 无需删云端的行可以立刻从账本移除
            Some(_) => plan.drop_rows.push(r.local_path.clone()),
            None => {
                plan.no_remote_id += 1;
                plan.drop_rows.push(r.local_path.clone());
            }
        }
    }
    plan
}

/// 同步目录归属校验（M7）：当前活动账号是否有权操作这个目录。
/// 规则与 engine 的 owner_mismatch 对齐：未登录一律不动；无归属的旧库行
/// 交给当前账号（登录时已由 sync_folders_for 认领落库）；归属不同不动。
fn folder_belongs(active: Option<&str>, folder_owner: Option<&str>) -> bool {
    match (active, folder_owner.filter(|s| !s.is_empty())) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(a), Some(b)) => a == b,
    }
}

/// 云端翻页判定（M8/P2-02）：Ok(true)=继续翻页，Ok(false)=清单完整结束，
/// Err=清单被截断。对账/修复拿到不完整清单会把"没列到"误判成"云端已删"
/// （gone 判定）或"缺失待补"，cloud_stats 也会写成偏小的数——所以截断必须
/// 让整轮扫描失败，与本地 walk_local 的 unreadable 保护对齐，不能 warn 了事。
fn cloud_walk_turn(page: i64, total_page: i64, page_len: usize) -> Result<bool, String> {
    // 正常路径：totalPage 有效，自己的页号到了就完整结束（即使当页满员）。
    if total_page > 0 && page >= total_page {
        return Ok(false);
    }
    if page >= CLOUD_WALK_MAX_PAGES {
        return Err(format!(
            "云端目录翻页达到上限 {CLOUD_WALK_MAX_PAGES} 页，清单不完整，本轮对账中止"
        ));
    }
    if total_page <= 0 {
        // 服务端没回有效的 totalPage：当页满员就无法确定后面还有没有，
        // 按截断处理；不足一页（含空目录）视为完整，不误报。
        if page_len >= CLOUD_PAGE_SIZE {
            return Err("云端目录 totalPage 返回异常且当页已满，清单可能不完整，本轮对账中止".into());
        }
        return Ok(false);
    }
    Ok(true)
}

/// 廉价的"目录还在吗"复查（M9）：scan_inner 在拿锁前就快照了目录配置，
/// 等锁期间 sync_remove_folder 可能已把目录删掉。扫描途中的关键副作用点
/// （删除联动、入队上传、账本回写、状态事件）都要先过这一关。
fn ensure_folder_alive(db: &Db, sync_id: i64) -> Result<(), String> {
    if db.sync_folder_exists(sync_id)? {
        Ok(())
    } else {
        Err("同步目录已移除，本轮扫描中止".into())
    }
}

impl SyncEngine {
    pub fn new(
        app: AppHandle,
        db: Arc<Db>,
        engine: Arc<Engine>,
        client: Arc<qbilanzou_core::client::QbIlanZouClient>,
    ) -> Arc<Self> {
        Arc::new(Self {
            app,
            db,
            engine,
            client,
            inner: Mutex::new(Inner {
                watchers: HashMap::new(),
                scheduled: HashSet::new(),
                locks: HashMap::new(),
            }),
            owner: Mutex::new(None),
            stats_lock: Mutex::new(()),
            dir_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// 监听传输完成事件，回写同步状态。
    pub fn start_listeners(self: &Arc<Self>) {
        let engine = self.clone();
        self.app.listen("sync://task-done", move |event| {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(event.payload()) else {
                return;
            };
            let Some(TaskDone { sync_id, local_path, file_id }) = task_done_outcome(&v) else {
                return;
            };
            let local_path = local_path.as_str();
            if let Some(file_id) = file_id {
                // 一次查询复用两处结果（L16）：pending 行的 size/mtime + 是否还有剩余 pending。
                // 记的是"入队那一刻"的 size/mtime（账本 pending 行里的值），不是现在的。
                // 上传途中文件又被改过时，用当前值会把新内容也标成 synced，
                // 而云端存的还是旧字节——这次修改就永远补不上了。
                let rows = engine.db.sync_state_list(sync_id).ok();
                let pending = rows
                    .as_deref()
                    .and_then(|rs| rs.iter().find(|r| r.local_path == local_path))
                    .map(|r| (r.size, r.mtime_ms));
                let (size, mtime) = pending.unwrap_or_else(|| {
                    let meta = std::fs::metadata(local_path).ok();
                    (
                        meta.as_ref().map(|m| m.len()).unwrap_or(0),
                        meta.as_ref().map(mtime_ms).unwrap_or_else(now_ms),
                    )
                });
                if let Err(e) = engine.db.sync_state_upsert(
                    local_path, sync_id, size, mtime, Some(file_id), "synced",
                ) {
                    tracing::warn!("同步状态回写失败 {local_path}: {e}");
                }
                // 批次全部完成（无剩余待同步）→ 稍候自动对账一次，刷新"云端 Y"显示
                if let Some(rs) = &rows {
                    if !rs.iter().any(|r| r.state == "pending") {
                        let eng = engine.clone();
                        // 事件回调可能跑在非 tokio 线程上，tokio::spawn 会 panic；
                        // 全项目统一走 tauri 的运行时句柄。
                        tauri::async_runtime::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                            if let Err(e) = eng.audit_folder(sync_id).await {
                                tracing::warn!("自动对账失败(sync {sync_id}): {e}");
                            } else {
                                tracing::info!("自动对账完成(sync {sync_id})");
                            }
                        });
                    }
                }
            } else {
                // 失败仅标记状态，保留已知的 remote_file_id（删除联动仍可定位云端副本）
                if let Err(e) = engine.db.sync_state_mark_error(sync_id, local_path) {
                    tracing::warn!("同步状态标记失败 {local_path}: {e}");
                }
            }
            engine.schedule_scan(sync_id);
        });
    }

    /// 登录/切号成功：为**当前账号名下**启用的同步目录建 watcher（M7）。
    /// 旧库无归属的行由该账号认领落库（语义与 transfers.owner 一致）。
    pub fn start_all_watchers(self: &Arc<Self>, owner: &str) {
        *lock(&self.owner) = Some(owner.to_string());
        match self.db.sync_folders_for(owner) {
            Ok(folders) => {
                for f in folders {
                    if f.enabled {
                        self.start_watcher(f.id, Path::new(&f.local_path));
                    }
                }
            }
            Err(e) => tracing::warn!("读取同步目录失败: {e}"),
        }
    }

    pub fn start_watcher(self: &Arc<Self>, sync_id: i64, path: &Path) {
        {
            let inner = lock(&self.inner);
            if inner.watchers.contains_key(&sync_id) {
                return;
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut debouncer = match new_debouncer(Duration::from_secs(2), None, tx) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("创建 watcher 失败({}): {e}", path.display());
                return;
            }
        };
        if let Err(e) = debouncer.watch(path, RecursiveMode::Recursive) {
            tracing::warn!("watch 失败({}): {e}", path.display());
            return;
        }
        lock(&self.inner).watchers.insert(sync_id, debouncer);

        let engine = self.clone();
        std::thread::spawn(move || {
            for res in rx {
                match res {
                    Ok(_events) => engine.schedule_scan(sync_id),
                    Err(e) => tracing::warn!("watch 事件错误(sync {sync_id}): {e:?}"),
                }
            }
        });
        tracing::info!("同步 watcher 已启动: sync {sync_id} -> {}", path.display());
    }

    pub fn stop_watcher(&self, sync_id: i64) {
        let mut inner = lock(&self.inner);
        inner.watchers.remove(&sync_id);
        // 扫描锁一并清掉（L17）：只增不减的话每增删一次目录就泄漏一个 Arc<Mutex>。
        // 在途扫描持的是同一份 Arc，摘除不影响它跑完；新扫描会因目录不存在而中止（M9）。
        inner.locks.remove(&sync_id);
    }

    /// 退出登录/切号：停掉全部 watcher并解绑活动账号。留着的话，未登录期间的
    /// 本地改动会不断触发扫描 → 排队上传 → 因无会话全部失败，账本被刷成一片 error；
    /// 不解绑的话，旧账号的扫描会落到新账号的云端上（M7）。
    pub fn stop_all_watchers(&self) {
        let mut inner = lock(&self.inner);
        let n = inner.watchers.len();
        inner.watchers.clear();
        inner.scheduled.clear();
        *lock(&self.owner) = None;
        if n > 0 {
            tracing::info!("已停止 {n} 个同步 watcher（退出登录/切号）");
        }
    }

    /// 合并短时间内的多次扫描请求。
    pub fn schedule_scan(self: &Arc<Self>, sync_id: i64) {
        {
            let mut inner = lock(&self.inner);
            if inner.scheduled.contains(&sync_id) {
                return;
            }
            inner.scheduled.insert(sync_id);
        }
        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            lock(&engine.inner).scheduled.remove(&sync_id);
            if let Err(e) = engine.scan_folder(sync_id).await {
                tracing::warn!("扫描 sync {sync_id} 失败: {e}");
                engine.push_error_status(sync_id, &e);
            }
        });
    }

    /// 登录后全量扫描（前端触发）。只扫当前账号名下的目录（M7）。
    pub async fn rescan_all(&self) -> Result<(), String> {
        let owner = lock(&self.owner).clone();
        let folders = self.db.sync_folders()?;
        for f in folders {
            if f.enabled && folder_belongs(owner.as_deref(), f.owner.as_deref()) {
                if let Err(e) = self.scan_folder(f.id).await {
                    tracing::warn!("扫描 sync {} 失败: {e}", f.id);
                }
            }
        }
        Ok(())
    }

    /// 快速扫描：纯本地比对（watcher 触发 / 例行）。
    pub async fn scan_folder(&self, sync_id: i64) -> Result<SyncFolderStatus, String> {
        self.scan_inner(sync_id, ScanMode::Fast).await
    }

    /// 云端对账：本地 / 账本 / 云端 三方核对，只读（不补传、不执行云端删除）。
    pub async fn audit_folder(&self, sync_id: i64) -> Result<SyncFolderStatus, String> {
        self.scan_inner(sync_id, ScanMode::Audit).await
    }

    /// 重新同步：对账并补齐该目录云端缺失文件。
    pub async fn repair_folder(&self, sync_id: i64) -> Result<SyncFolderStatus, String> {
        self.scan_inner(sync_id, ScanMode::Repair).await
    }

    async fn scan_inner(&self, sync_id: i64, mode: ScanMode) -> Result<SyncFolderStatus, String> {
        // 同目录扫描串行化（锁等待期间不发"进行中"，避免前端误显示）
        let scan_lock = {
            let mut inner = lock(&self.inner);
            inner.locks.entry(sync_id).or_default().clone()
        };
        let _guard = scan_lock.lock().await;

        // 目录配置在拿到锁之后再读（M9）：等锁期间 sync_remove_folder 可能已把
        // 目录删掉，delete_remote 也可能被改过——拿锁前的快照不可信，一律用最新行。
        let folder = self
            .db
            .sync_folders()?
            .into_iter()
            .find(|f| f.id == sync_id)
            .ok_or_else(|| "同步目录不存在或已移除".to_string())?;
        // 只扫当前账号名下的目录（M7）：切号后旧账号的 watcher/定时扫描不能动新账号的云端
        if !folder_belongs(lock(&self.owner).as_deref(), folder.owner.as_deref()) {
            return Err("同步目录不属于当前账号".into());
        }

        // 开始即发出"进行中"状态，前端该行即时反馈
        if let Ok(mut st) = self.build_status(&folder) {
            st.scanning = true;
            let _ = self.app.emit(EVENT_SYNC_STATUS, &st);
        }

        // 失败也要解除"进行中"，否则该行永远停在旧状态
        match self.scan_run(&folder, mode).await {
            Ok(st) => Ok(st),
            Err(e) => {
                self.push_error_status(sync_id, &e);
                Err(e)
            }
        }
    }

    async fn scan_run(
        &self,
        folder: &SyncFolderRow,
        mode: ScanMode,
    ) -> Result<SyncFolderStatus, String> {
        let sync_id = folder.id;

        // 1) 本地文件清单（键=完整路径）。根不可读 → 整轮作废，绝不往下走。
        let scan = walk_local(Path::new(&folder.local_path))?;
        let local = scan.files;
        let partial = !scan.unreadable.is_empty();
        if partial {
            tracing::warn!(
                "同步扫描({}): {} 个路径不可读，本轮跳过\"本地消失\"判定",
                folder.local_path,
                scan.unreadable.len()
            );
        }

        // 2) 与状态表对比；对账/修复模式下再与云端实际核对
        let state_rows = self.db.sync_state_list(sync_id)?;
        let mut state_map: HashMap<&str, (u64, i64, Option<i64>, &str)> = HashMap::new();
        for r in &state_rows {
            state_map.insert(
                r.local_path.as_str(),
                (r.size, r.mtime_ms, r.remote_file_id, r.state.as_str()),
            );
        }

        let mut to_upload: Vec<String> = Vec::new();
        let mut missing_cloud = 0u64;
        let mut cloud_map: HashMap<String, i64> = HashMap::new();
        if mode != ScanMode::Fast {
            self.cloud_walk(folder.remote_folder_id, "", &mut cloud_map)
                .await?;
        }
        // 云端列表拉完（可能耗时几十秒），这期间目录可能已被移除（M9）：
        // 下面的回写/删除/入队一律以"目录仍存在"为前提。
        ensure_folder_alive(&self.db, sync_id)?;
        // 云端 ID 集合（gone 判定 O(1)）与 完整路径→相对路径 索引
        let cloud_ids: HashSet<i64> = cloud_map.values().copied().collect();
        let rel_map: HashMap<&str, &str> = local
            .iter()
            .map(|(f, r, ..)| (f.as_str(), r.as_str()))
            .collect();
        // 引擎里仍在排队/传输的上传：任何模式都要避开，重复排队会在云端留下双副本。
        // Fast 模式尤其容易撞上——文件在上传途中又被写了一次（编辑器保存、拷贝未完），
        // 账本里记的还是入队时的 size/mtime，比对就判成"已变化"。
        let active_up: HashSet<String> = self
            .engine
            .snapshot()
            .into_iter()
            .filter(|t| {
                matches!(t.kind, TaskKind::Up)
                    && matches!(t.state, TaskState::Queued | TaskState::Running)
            })
            .map(|t| t.local_path)
            .collect();
        for (full, rel, size, mtime) in &local {
            let rel_key = rel.as_str();
            match state_map.get(full.as_str()) {
                Some((s_size, s_mtime, s_fid, s_state)) if *s_size == *size && *s_mtime == *mtime => {
                    // 大小/时间未变 → 本应已同步；对账/修复时核实云端副本是否还在
                    if mode == ScanMode::Fast {
                        continue;
                    }
                    let gone = s_fid
                        .map(|fid| !cloud_ids.contains(&fid))
                        .unwrap_or(false);
                    if gone {
                        if let Some(&adopt) = cloud_map.get(rel_key) {
                            // 云端同名文件仍在（网页端重建过）→ 采纳其 ID，免重复上传
                            let _ = self.db.sync_state_upsert(
                                full, sync_id, *size, *mtime, Some(adopt), "synced",
                            );
                        } else {
                            missing_cloud += 1;
                            if mode == ScanMode::Repair {
                                to_upload.push(full.clone());
                            }
                        }
                    } else if mode == ScanMode::Repair
                        && s_fid.is_none()
                        && (*s_state == "error"
                            || (*s_state == "pending" && !active_up.contains(full.as_str())))
                    {
                        // 卡住的账本行（上传失败残留 / 旧版重启丢失归属的 pending）：
                        // 云端同名存在则采纳，否则补传
                        match cloud_map.get(rel_key) {
                            Some(&adopt) => {
                                let _ = self.db.sync_state_upsert(
                                    full, sync_id, *size, *mtime, Some(adopt), "synced",
                                );
                                tracing::info!("修复({full}): 云端同名仍在，采纳其 ID");
                            }
                            None => {
                                tracing::info!("修复({full}): 账本状态 {s_state} 且云端缺失，重新入队");
                                to_upload.push(full.clone());
                            }
                        }
                    }
                }
                _ => {
                    // 新文件/已变化 → 增量上传（对账模式只读，不排队）
                    // 已有在途任务写这个文件就跳过：它完成后会 schedule_scan，
                    // 那时账本存的是入队时的 size/mtime，仍与新内容不符 → 再排一次。
                    if mode != ScanMode::Audit && !active_up.contains(full.as_str()) {
                        to_upload.push(full.clone());
                    }
                }
            }
        }

        // 3) 本地消失 → 视配置删除云端。
        //    对账模式只读：不删云端、也不删本地账本行（保留 remote_file_id，
        //    否则后续 Fast 扫描的删除联动会因丢失 ID 而永久失效）。
        //    本轮清单不完整（partial）时同样跳过：清单里"没有"不代表本地真的没有。
        let local_set: HashSet<&str> = local.iter().map(|(f, ..)| f.as_str()).collect();
        let judge_missing = mode != ScanMode::Audit && !partial;
        let MissingPlan {
            to_delete_remote,
            linked_rows,
            drop_rows,
            missing,
            no_remote_id,
        } = classify_missing(
            &state_rows,
            &local_set,
            folder.delete_remote,
            judge_missing,
            mode == ScanMode::Audit,
        );
        // 删除联动是扫描里破坏力最大的副作用，动手前复查目录还在（M9）
        ensure_folder_alive(&self.db, sync_id)?;
        if judge_missing {
            for full in &drop_rows {
                let _ = self.db.sync_state_delete(sync_id, full);
            }
        }
        if missing > 0 {
            if mode == ScanMode::Audit {
                tracing::info!(
                    "对账({}): 本地消失 {} 项，待删云端 {} 项{}（对账只读，未执行删除；联动={})",
                    folder.local_path,
                    missing,
                    to_delete_remote.len(),
                    if no_remote_id > 0 {
                        format!("，无云端ID {} 项", no_remote_id)
                    } else {
                        String::new()
                    },
                    folder.delete_remote
                );
            } else {
                tracing::info!(
                    "同步扫描({}): 本地消失 {} 项，删除云端 {} 项{}（联动={})",
                    folder.local_path,
                    missing,
                    to_delete_remote.len(),
                    if no_remote_id > 0 {
                        format!("，无云端ID跳过 {} 项", no_remote_id)
                    } else {
                        String::new()
                    },
                    folder.delete_remote
                );
            }
        }
        // 顺序：**先删云端、成功后才删账本行**。反过来的话，云端删除失败时
        // remote_file_id 已经没了，这些文件在云端永久残留且再也无法被联动删除。
        // 分块删除（L12）：整批一次请求在列表极大时会因请求体超限整批失败、永不收敛；
        // 逐块进行，块间仍保持"先删云端成功才删账本行"。
        if judge_missing && !to_delete_remote.is_empty() {
            debug_assert_eq!(to_delete_remote.len(), linked_rows.len(), "两份名单必须同序等长");
            for (fids, rows) in to_delete_remote.chunks(200).zip(linked_rows.chunks(200)) {
                // 跨 await 的长过程，每块动手前复查目录还在（M9）
                ensure_folder_alive(&self.db, sync_id)?;
                match self.client.delete(fids, &[]).await {
                    Ok(_) => {
                        tracing::info!("已删除云端 {} 项（{}）", fids.len(), folder.local_path);
                        for full in rows {
                            let _ = self.db.sync_state_delete(sync_id, full);
                        }
                    }
                    Err(e) => tracing::warn!(
                        "云端删除失败({}): {e}；保留 {} 条账本行，下轮扫描重试",
                        folder.local_path,
                        rows.len()
                    ),
                }
            }
        }

        // 4) 入队上传（云端父目录按需创建；先登记 pending 状态）
        // 入队前复查目录还在（M9）：目录已删时这些任务完成后会把账本行"复活"成孤儿。
        if !to_upload.is_empty() {
            ensure_folder_alive(&self.db, sync_id)?;
        }
        let mut dir_cache: HashMap<String, i64> = HashMap::new();
        dir_cache.insert(String::new(), folder.remote_folder_id);
        for full in &to_upload {
            let rel = rel_map
                .get(full.as_str())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let parent_rel = Path::new(&rel)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let dir_id = self
                .ensure_cloud_dir(folder.remote_folder_id, &parent_rel, &mut dir_cache)
                .await?;
            let meta = std::fs::metadata(full).ok();
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime = meta.as_ref().map(mtime_ms).unwrap_or_else(now_ms);
            // 已知的 remote_file_id 必须带上：用 None 覆盖会让这行丢掉云端归属，
            // 后续删除联动定位不到旧副本（历史 bug，别改回 None）。
            let prev_fid = state_map.get(full.as_str()).and_then(|(.., fid, _)| *fid);
            let _ = self
                .db
                .sync_state_upsert(full, sync_id, size, mtime, prev_fid, "pending");
            self.engine
                .add_uploads_with_sync(vec![full.clone()], dir_id, sync_id);
        }

        if mode != ScanMode::Fast {
            // 持久化对账结果与发状态事件前最后复查一次（M9）：
            // 目录已删时 cloud_stats 会写成孤儿条目，状态行也会"复活"在前端。
            ensure_folder_alive(&self.db, sync_id)?;
            let cloud = cloud_map.len() as u64;
            self.persist_cloud_stats(sync_id, cloud, missing_cloud);
            tracing::info!(
                "对账完成({}): 云端现有 {} 项，缺失待补 {} 项（模式={:?}）",
                folder.local_path,
                cloud,
                missing_cloud,
                mode
            );
        }

        // 发状态事件前复查（M9）：目录已删时这一发会让已移除的行"复活"在前端。
        ensure_folder_alive(&self.db, sync_id)?;
        self.status_of(folder).await
    }

    pub(crate) async fn ensure_cloud_dir(
        &self,
        root_id: i64,
        rel: &str,
        cache: &mut HashMap<String, i64>,
    ) -> Result<i64, String> {
        if rel.is_empty() {
            return Ok(root_id);
        }
        if let Some(id) = cache.get(rel) {
            return Ok(*id);
        }
        let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        // 全局串行：见 dir_lock 的说明。只有真要建目录时才走到这里（有 cache 挡着），
        // 所以串行化的代价可以忽略。
        let _g = self.dir_lock.lock().await;
        let mut current = root_id;
        let mut acc = String::new();
        for part in parts {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            if let Some(id) = cache.get(&acc) {
                current = *id;
                continue;
            }
            let items = self
                .client
                .list_all(current)
                .await
                .map_err(|e| format!("列云端目录失败: {e}"))?;
            let found = items.iter().find(|i| i.is_folder() && i.name() == part);
            current = match found {
                Some(i) => i.id(),
                None => self
                    .client
                    .mkdir(current, part)
                    .await
                    .map_err(|e| format!("创建云端目录 {part} 失败: {e}"))?,
            };
            cache.insert(acc.clone(), current);
        }
        Ok(current)
    }

    fn build_status(&self, folder: &SyncFolderRow) -> Result<SyncFolderStatus, String> {
        let rows = self.db.sync_state_list(folder.id)?;
        let synced = rows.iter().filter(|r| r.state == "synced").count() as u64;
        let pending = rows.iter().filter(|r| r.state == "pending").count() as u64;
        let (cloud_count, missing_cloud) = self.cloud_stats(folder.id);
        Ok(SyncFolderStatus {
            id: folder.id,
            local_path: folder.local_path.clone(),
            remote_path: folder.remote_path.clone(),
            remote_folder_id: folder.remote_folder_id,
            delete_remote: folder.delete_remote,
            enabled: folder.enabled,
            total: rows.len() as u64,
            synced,
            pending,
            last_error: None,
            scanning: false,
            cloud_count,
            missing_cloud,
        })
    }

    /// 云端对账结果持久化（settings JSON，键=同步目录 id）。
    fn persist_cloud_stats(&self, sync_id: i64, cloud: u64, missing: u64) {
        let _g = lock(&self.stats_lock);
        let mut m: std::collections::HashMap<String, serde_json::Value> = self
            .db
            .setting_get("cloud_stats")
            .unwrap_or(None)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        m.insert(
            sync_id.to_string(),
            serde_json::json!({ "cloud": cloud, "missing": missing }),
        );
        let _ = self.db.setting_set("cloud_stats", &serde_json::to_string(&m).unwrap_or_default());
    }

    /// 移除同步目录时清掉它的对账统计：不清的话这些条目会在 settings
    /// 的单行 JSON 里无限累积，反复增删同步目录后越滚越大。
    pub fn clear_cloud_stats(&self, sync_id: i64) {
        let _g = lock(&self.stats_lock);
        let mut m: std::collections::HashMap<String, serde_json::Value> = self
            .db
            .setting_get("cloud_stats")
            .unwrap_or(None)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if m.remove(&sync_id.to_string()).is_some() {
            let _ = self.db.setting_set("cloud_stats", &serde_json::to_string(&m).unwrap_or_default());
        }
    }

    fn cloud_stats(&self, sync_id: i64) -> (Option<u64>, Option<u64>) {
        let m: Option<std::collections::HashMap<String, serde_json::Value>> = self
            .db
            .setting_get("cloud_stats")
            .unwrap_or(None)
            .and_then(|s| serde_json::from_str(&s).ok());
        match m.and_then(|v| v.get(&sync_id.to_string()).cloned()) {
            Some(o) => (
                o.get("cloud").and_then(|x| x.as_u64()),
                o.get("missing").and_then(|x| x.as_u64()),
            ),
            None => (None, None),
        }
    }

    /// 递归列出云端目录树 → HashMap<相对路径(含/,以目标根为基准), file_id>。
    /// 清单被截断（翻页超限 / totalPage 异常且当页满员）时返回 Err——
    /// 对账/修复拿到不完整清单会把"没列到"误判成"云端已删"或"缺失待补"（M8）。
    async fn cloud_walk(
        &self,
        folder_id: i64,
        prefix: &str,
        out: &mut HashMap<String, i64>,
    ) -> Result<(), String> {
        let mut page = 1;
        loop {
            let resp = self
                .client
                .list_page(folder_id, page)
                .await
                .map_err(|e| format!("列云端目录失败: {e}"))?;
            let page_len = resp.list.len();
            for it in &resp.list {
                if it.is_folder() {
                    let child_prefix = format!("{prefix}{}/", it.name());
                    Box::pin(self.cloud_walk(it.id(), &child_prefix, out)).await?;
                } else {
                    out.insert(format!("{prefix}{}", it.name()), it.file_id);
                }
            }
            // 用自己的页号判断，不用服务端回显的 offset：offset 带 serde default，
            // 服务端漏回该字段时恒为 0，`0 < total_page` 永真 → 死循环翻页。
            // 这里还带 300ms 限速，表现就是"进行中…"永不结束。
            if !cloud_walk_turn(page, resp.total_page, page_len)? {
                break;
            }
            page += 1;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(())
    }

    async fn status_of(&self, folder: &SyncFolderRow) -> Result<SyncFolderStatus, String> {
        let st = self.build_status(folder)?;
        let _ = self.app.emit(EVENT_SYNC_STATUS, &st);
        Ok(st)
    }

    fn push_error_status(&self, sync_id: i64, err: &str) {
        if let Ok(folders) = self.db.sync_folders() {
            if let Some(f) = folders.into_iter().find(|f| f.id == sync_id) {
                // 已切号/已登出时不给别的账号的目录发状态（M7）：
                // 事件会把该行"复活"在前端列表里。
                if !folder_belongs(lock(&self.owner).as_deref(), f.owner.as_deref()) {
                    return;
                }
                let mut st = self
                    .build_status(&f)
                    .unwrap_or_else(|_| SyncFolderStatus {
                        id: f.id,
                        local_path: f.local_path.clone(),
                        remote_path: f.remote_path.clone(),
                        remote_folder_id: f.remote_folder_id,
                        delete_remote: f.delete_remote,
                        enabled: f.enabled,
                        total: 0,
                        synced: 0,
                        pending: 0,
                        last_error: None,
                        scanning: false,
                        cloud_count: None,
                        missing_cloud: None,
                    });
                st.last_error = Some(err.to_string());
                let _ = self.app.emit(EVENT_SYNC_STATUS, &st);
            }
        }
    }

    /// 前端主动拉取全部状态。只返回当前账号名下的目录（M7）。
    pub async fn statuses(&self) -> Result<Vec<SyncFolderStatus>, String> {
        let owner = lock(&self.owner).clone();
        let folders = self.db.sync_folders()?;
        let mut out = Vec::new();
        for f in &folders {
            if folder_belongs(owner.as_deref(), f.owner.as_deref()) {
                out.push(self.build_status(f)?);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SyncStateRow;
    use serde_json::json;

    fn row(path: &str, fid: Option<i64>) -> SyncStateRow {
        SyncStateRow {
            local_path: path.into(),
            size: 10,
            mtime_ms: 100,
            remote_file_id: fid,
            state: "synced".into(),
        }
    }

    fn set<'a>(paths: &'a [&'a str]) -> HashSet<&'a str> {
        paths.iter().copied().collect()
    }

    // ---------- walk_local ----------

    /// 同步根不可读（移动盘拔了、网络盘掉线）→ 整轮扫描作废。
    /// 返回空清单的话，账本里每一行都会被判成"本地消失"，
    /// 删除联动打开时会把云端同步目录整个删空。
    #[test]
    fn walk_local_errors_on_unreadable_root() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("不存在的盘符目录");
        assert!(walk_local(&gone).is_err());
    }

    /// 正常扫描：递归、相对路径用 `/`、跳过 `.` 开头的文件与目录。
    #[test]
    fn walk_local_recurses_and_skips_dot_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::write(root.join(".secret"), b"s").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"bb").unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".git").join("HEAD"), b"h").unwrap();

        let scan = walk_local(root).unwrap();
        let mut rels: Vec<&str> = scan.files.iter().map(|(_, r, ..)| r.as_str()).collect();
        rels.sort_unstable();
        assert_eq!(rels, vec!["a.txt", "sub/b.txt"]);
        assert!(scan.unreadable.is_empty(), "全部可读时 unreadable 必须为空");
        let (_, _, size, _) = scan.files.iter().find(|(_, r, ..)| r == "sub/b.txt").unwrap();
        assert_eq!(*size, 2);
    }

    // ---------- classify_missing ----------

    /// 清单不完整（partial）时一行都不能动：清单里"没有"不代表本地真的没有。
    #[test]
    fn classify_missing_does_nothing_when_scan_is_partial() {
        let rows = vec![row("C:/x/a.txt", Some(11)), row("C:/x/b.txt", None)];
        let plan = classify_missing(&rows, &set(&[]), true, false, false);
        assert_eq!(plan.missing, 0);
        assert!(plan.to_delete_remote.is_empty());
        assert!(plan.drop_rows.is_empty(), "partial 时连账本行也不能删");
    }

    /// 对账模式只读：照常统计（用于"云端缺失 N"展示），删不删由调用方决定。
    #[test]
    fn classify_missing_still_counts_in_audit_mode() {
        let rows = vec![row("C:/x/a.txt", Some(11))];
        let plan = classify_missing(&rows, &set(&[]), true, false, true);
        assert_eq!(plan.missing, 1);
        assert_eq!(plan.to_delete_remote, vec![11]);
    }

    /// 删除联动开启：有云端 ID 的行进 to_delete_remote，并在 linked_rows 里**同序**
    /// 留一份账本路径——云端删成功后才按这份名单删账本行。
    /// 无云端 ID 的行没什么可删，直接从账本移除。
    #[test]
    fn classify_missing_links_remote_deletes_to_ledger_rows() {
        let rows = vec![
            row("C:/x/a.txt", Some(11)),
            row("C:/x/keep.txt", Some(12)),
            row("C:/x/b.txt", None),
            row("C:/x/c.txt", Some(13)),
        ];
        let plan = classify_missing(&rows, &set(&["C:/x/keep.txt"]), true, true, false);

        assert_eq!(plan.missing, 3, "还在本地的行不算消失");
        assert_eq!(plan.to_delete_remote, vec![11, 13]);
        assert_eq!(plan.linked_rows, vec!["C:/x/a.txt", "C:/x/c.txt"], "必须与 to_delete_remote 同序");
        assert_eq!(plan.drop_rows, vec!["C:/x/b.txt"]);
        assert_eq!(plan.no_remote_id, 1);
    }

    /// 删除联动关闭（默认）：一个云端文件都不能删，账本行直接清掉。
    #[test]
    fn classify_missing_never_touches_cloud_when_link_disabled() {
        let rows = vec![row("C:/x/a.txt", Some(11)), row("C:/x/b.txt", None)];
        let plan = classify_missing(&rows, &set(&[]), false, true, false);
        assert!(plan.to_delete_remote.is_empty());
        assert!(plan.linked_rows.is_empty());
        assert_eq!(plan.drop_rows, vec!["C:/x/a.txt", "C:/x/b.txt"]);
    }

    /// 嵌套同步目录：同一个文件同时归属外层和内层两个同步目录，
    /// 各自的账本行记着**各自**的云端副本 ID，判缺失时互不干扰、各删各的。
    /// （账本主键是 (sync_id, local_path)，见 db 层 sync_state_is_scoped_per_folder。）
    #[test]
    fn classify_missing_is_independent_per_nested_folder() {
        let outer = vec![row("C:/x/a.txt", Some(11)), row("C:/x/sub/n.txt", Some(12))];
        let inner = vec![row("C:/x/sub/n.txt", Some(22))];
        // sub/n.txt 被删掉，外层的 a.txt 还在
        let local = set(&["C:/x/a.txt"]);

        let po = classify_missing(&outer, &local, true, true, false);
        let pi = classify_missing(&inner, &local, true, true, false);

        assert_eq!(po.to_delete_remote, vec![12], "外层只删自己那份云端副本");
        assert_eq!(pi.to_delete_remote, vec![22], "内层删自己那份");
        assert_eq!(po.missing, 1);
        assert_eq!(pi.missing, 1);
    }

    // ---------- folder_belongs / cloud_walk_turn ----------

    /// M7：同步目录按归属账号隔离，规则与 engine 的 owner_mismatch 对齐。
    #[test]
    fn folder_belongs_rules() {
        assert!(!folder_belongs(None, Some("A")), "未登录不动任何目录");
        assert!(!folder_belongs(None, None), "未登录连无归属目录也不动");
        assert!(folder_belongs(Some("A"), None), "无归属旧行交给当前账号");
        assert!(folder_belongs(Some("A"), Some("")), "空串等同于无归属");
        assert!(folder_belongs(Some("A"), Some("A")));
        assert!(!folder_belongs(Some("B"), Some("A")), "切号后不动别人名下的目录");
    }

    /// M8/P2-02：云端清单被截断必须报错（整轮对账作废），不能 warn 了事；
    /// 正常结束与空目录不得误报。
    #[test]
    fn cloud_walk_turn_errors_on_truncation_only() {
        // 正常：totalPage 有效，页号到了就结束（当页满员也算完整）
        assert!(!cloud_walk_turn(1, 1, 60).unwrap());
        assert!(!cloud_walk_turn(3, 3, 17).unwrap());
        // 正常：还有下一页
        assert!(cloud_walk_turn(1, 3, 60).unwrap());
        // 截断：翻页达硬上限
        assert!(cloud_walk_turn(CLOUD_WALK_MAX_PAGES, CLOUD_WALK_MAX_PAGES + 500, 60).is_err());
        // 截断：totalPage 异常（<=0）且当页满员 → 后面可能还有，按截断报错
        assert!(cloud_walk_turn(1, 0, 60).is_err());
        assert!(cloud_walk_turn(1, -1, 60).is_err());
        // 不误报：totalPage 异常但当页不满（含空目录）→ 清单完整
        assert!(!cloud_walk_turn(1, 0, 0).unwrap(), "空目录不得误报");
        assert!(!cloud_walk_turn(1, 0, 23).unwrap());
    }

    // ---------- task_done_outcome ----------

    /// 成功事件：带 fileId 才算成功。
    #[test]
    fn task_done_outcome_accepts_success_with_file_id() {
        let v = json!({"taskId": 1, "syncId": 7, "localPath": "C:/x/a.txt", "fileId": 99, "ok": true});
        assert_eq!(
            task_done_outcome(&v),
            Some(TaskDone { sync_id: 7, local_path: "C:/x/a.txt".into(), file_id: Some(99) })
        );
    }

    /// 失败事件（含 engine.remove 补发的 ok=false）：必须解析出来走 mark_error。
    /// 早期实现把 fileId 当必需字段先解析，失败路径直接 return，
    /// mark_error 成了死代码，账本行永远卡在 pending。
    #[test]
    fn task_done_outcome_keeps_failures_parseable() {
        let v = json!({"taskId": 1, "syncId": 7, "localPath": "C:/x/a.txt", "fileId": null, "ok": false});
        let got = task_done_outcome(&v).expect("失败事件不能被丢弃");
        assert_eq!(got.sync_id, 7);
        assert!(got.file_id.is_none(), "file_id=None → 调用方走 mark_error");
    }

    /// 声称成功却没有云端 ID：按失败处理，绝不能用 None 覆盖已知的 remote_file_id。
    #[test]
    fn task_done_outcome_treats_ok_without_file_id_as_failure() {
        let v = json!({"syncId": 7, "localPath": "C:/x/a.txt", "ok": true});
        assert!(task_done_outcome(&v).unwrap().file_id.is_none());
    }

    /// 缺 syncId / 缺 localPath → 无法定位账本行（主键是这两者），只能丢弃。
    #[test]
    fn task_done_outcome_drops_unaddressable_events() {
        assert!(task_done_outcome(&json!({"localPath": "C:/x/a.txt", "ok": true, "fileId": 9})).is_none());
        assert!(task_done_outcome(&json!({"syncId": 7, "ok": true, "fileId": 9})).is_none());
    }
}
