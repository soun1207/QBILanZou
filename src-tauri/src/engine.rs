//! 传输引擎：任务队列 + N 并发 worker + 进度事件 + 通知 + SQLite 持久化。
//!
//! M2 说明：
//! - 任务全部落库（transfers 表），重启后未完成任务自动恢复为排队；
//! - 上传支持协作式取消（核心库在阶段边界/分片前检查取消标志）；
//! - 分片上传单片失败自动重试 ×3（已传分片不重传）；
//! - 任务可携带 sync_id，完成后通知同步引擎回写状态。

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::mpsc;

use crate::db::Db;
use crate::state::AppState;
use crate::util::lock;

pub const EVENT_TRANSFER: &str = "transfer://updated";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskKind {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Queued,
    Running,
    /// 用户手动暂停。**下载是真续传**（保留 `.part`，继续时发 `Range` 接着传）；
    /// **上传是从头传**（分片状态不跨调用保留），所以上传不给暂停按钮。
    Paused,
    Done,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: u64,
    pub kind: TaskKind,
    pub name: String,
    /// 上传=本地源路径；下载=目标完整路径
    pub local_path: String,
    pub remote_folder: i64,
    pub file_id: Option<i64>,
    pub size: u64,
    pub transferred: u64,
    pub state: TaskState,
    pub error: Option<String>,
    /// 实时速度（字节/秒）
    pub speed_bps: u64,
    pub created_at: String,
    /// 关联同步目录 id（仅同步任务有）
    #[serde(rename = "syncId")]
    pub sync_id: Option<i64>,
    /// 暂停时保留下来的 `.part` 路径（仅下载任务）。继续时据此续传；
    /// 落库是必须的——不然重启后"已暂停"的下载找不回自己那半截文件。
    #[serde(skip)]
    pub part_path: Option<String>,
    /// 任务归属账号（登录名）。None=旧库遗留行，首次登录时被采纳。
    /// 有了它，切号后队列里 A 的任务不会用 B 的会话执行。
    #[serde(skip)]
    pub owner: Option<String>,
    #[serde(skip)]
    pub cancel: Arc<AtomicBool>,
    /// 与 cancel 配套：置位表示"这次停下来是暂停"，核心库据此保留 `.part`。
    /// 必须和 cancel 分开——core 只认一个取消标志，靠它区分暂停与取消。
    #[serde(skip)]
    pub keep_part: Arc<AtomicBool>,
    #[serde(skip)]
    last_emit: Arc<Mutex<Instant>>,
    #[serde(skip)]
    last_bytes: u64,
    #[serde(skip)]
    last_tick: Instant,
}

impl Task {
    pub(crate) fn new(kind: TaskKind, name: String, local_path: String, remote_folder: i64, file_id: Option<i64>, size: u64, id: u64) -> Self {
        Self {
            id,
            kind,
            name,
            local_path,
            remote_folder,
            file_id,
            size,
            transferred: 0,
            state: TaskState::Queued,
            error: None,
            speed_bps: 0,
            created_at: chrono::Local::now().format("%H:%M:%S").to_string(),
            sync_id: None,
            part_path: None,
            owner: None,
            cancel: Arc::new(AtomicBool::new(false)),
            keep_part: Arc::new(AtomicBool::new(false)),
            last_emit: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1))),
            last_bytes: 0,
            last_tick: Instant::now() - Duration::from_secs(1),
        }
    }
}

struct Job {
    task: Task,
}

/// 引擎与 worker 共享的可变状态。
pub(crate) struct Shared {
    tasks: Mutex<Vec<Task>>,
    /// 当前活动账号（登录名）。None = 未登录/已登出，任何任务都不执行。
    owner: Mutex<Option<String>>,
    /// 已投进 channel、尚未被 worker 领取的任务 id。
    /// 防止 activate 被多次调用（登录 → 切号 → 切回）时同一任务被派发多份。
    in_channel: Mutex<HashSet<u64>>,
    /// 同步任务完成计数 (成功, 失败)，队列排空时汇总成**一条**通知。
    sync_tally: Mutex<(u64, u64)>,
}

impl Shared {
    fn new() -> Self {
        Self {
            tasks: Mutex::new(Vec::new()),
            owner: Mutex::new(None),
            in_channel: Mutex::new(HashSet::new()),
            sync_tally: Mutex::new((0, 0)),
        }
    }
}

// ---------- 状态机（与 AppHandle 无关的部分，可单测） ----------
//
// Engine 的每个方法都要 emit 事件，而 emit 要 AppHandle，AppHandle 在单测里
// 造不出来（tauri::test 的 MockRuntime 与代码里写死的 Wry 不是同一个类型）。
// 所以把"改状态"从"发事件"里拆出来：下面这些函数只碰 Shared + Db，
// Engine 的方法退化成"调它 + emit"，状态机就能脱离 Tauri 回归测试。

/// 任务归属校验：当前活动账号是否**没有**资格执行这条任务。
/// - 未登录（`active=None`）→ 一律不跑，任务留在队列里等登录；
/// - 任务无归属（旧库遗留行、空串）→ 交给当前账号；
/// - 归属与活动账号不同 → 不跑，等原账号回来。
///
/// 少了这一步，切号后队列里 A 的上传会用 B 的会话执行（传错账号、删错文件）。
fn owner_mismatch(active: Option<&str>, task_owner: Option<&str>) -> bool {
    match (active, task_owner.filter(|s| !s.is_empty())) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(a), Some(b)) => a != b,
    }
}

/// 绑定活动账号：无归属的任务由**首个登录的账号**接管，返回该账号名下
/// 所有排队任务（调用方负责派发）。
fn adopt_and_collect(shared: &Shared, db: &Db, user: &str) -> Vec<Task> {
    *lock(&shared.owner) = Some(user.to_string());
    let mut to_send = Vec::new();
    let mut ts = lock(&shared.tasks);
    for t in ts.iter_mut() {
        if t.owner.as_deref().unwrap_or("").is_empty() {
            t.owner = Some(user.to_string());
            if let Err(e) = db.transfer_upsert(t) {
                tracing::warn!("任务归属落库失败(id {}): {e}", t.id);
            }
        }
        if t.owner.as_deref() == Some(user) && t.state == TaskState::Queued {
            to_send.push(t.clone());
        }
    }
    to_send
}

/// 解绑活动账号并中止在途任务。排队中的任务**保持 Queued**，
/// 等原账号再次登录时由 activate 接着跑。
fn abort_running(shared: &Shared) {
    *lock(&shared.owner) = None;
    for t in lock(&shared.tasks).iter() {
        if t.state == TaskState::Running {
            t.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// 取消：置取消标志；排队中的任务当场落 Cancelled（worker 还没碰过它，
/// 不置状态的话它会一直显示"排队中"）。
/// 返回需要调用方补发 `ok=false` task-done 的同步任务：已进 channel 的
/// 取消任务由 worker 走 finish 发（取消路径必须继续调 finish），而**没进
/// channel 的排队任务**（重启恢复未派发、归属不符被退回）永远不会再有
/// finish——不补发的话账本行永远卡在 pending（M1）。
fn mark_cancelled(shared: &Shared, db: &Db, id: u64) -> Option<Task> {
    // 先读 channel 占位再动任务列表，避免与 begin_job 形成 tasks→in_channel 的反序嵌套。
    // 竞态最差结果是 task-done 多发一次：mark_error 幂等，无害。
    let in_chan = lock(&shared.in_channel).contains(&id);
    let mut ts = lock(&shared.tasks);
    let t = ts.iter_mut().find(|t| t.id == id)?;
    // 取消 ≠ 暂停：把 keep_part 撤下来，在途的 worker 收尾时才会删掉 .part。
    // 顺序要紧（先撤保留、再置取消），否则 worker 可能看到"取消但保留"。
    t.keep_part.store(false, Ordering::Relaxed);
    t.cancel.store(true, Ordering::Relaxed);
    // Paused 也要在这里落终态：它的 Job 早被 worker 消费掉了，没有任何人会
    // 再走 finish，漏掉的话点"取消"后任务永远停在"已暂停"。
    if !matches!(t.state, TaskState::Queued | TaskState::Paused) {
        return None;
    }
    t.state = TaskState::Cancelled;
    let _ = db.transfer_upsert(t);
    if t.sync_id.is_some() && !in_chan {
        return Some(t.clone());
    }
    None
}

/// 摘出任务残留的 `.part` 路径并从任务上抹掉。取消/移除已暂停的下载时，
/// 那半截文件不会再有人认领（worker 早就退出了），调用方负责删。
fn take_stale_part(shared: &Shared, id: u64) -> Option<String> {
    let mut ts = lock(&shared.tasks);
    let t = ts.iter_mut().find(|t| t.id == id)?;
    if t.state == TaskState::Paused {
        return t.part_path.take();
    }
    None
}

/// 暂停：置取消标志让在途传输停下。**下载保留已传字节**（keep_part 让核心库
/// 留下 `.part`，继续时发 Range 续传）；上传做不到续传（分片状态不跨调用保留），
/// 所以上传任务的进度归零、继续即从头传。
/// 返回 false 表示该任务不处于可暂停状态（已完成/失败/已取消）。
fn mark_paused(shared: &Shared, db: &Db, id: u64) -> bool {
    let mut ts = lock(&shared.tasks);
    let Some(t) = ts.iter_mut().find(|t| t.id == id) else {
        return false;
    };
    if !matches!(t.state, TaskState::Queued | TaskState::Running) {
        return false;
    }
    // 先置 keep_part 再置 cancel：反过来的话，worker 可能在两次 store 之间
    // 看到"已取消但不保留"，把刚要续传的 .part 删掉。
    if t.kind == TaskKind::Down {
        t.keep_part.store(true, Ordering::Relaxed);
    } else {
        t.transferred = 0;
    }
    t.cancel.store(true, Ordering::Relaxed);
    t.state = TaskState::Paused;
    t.speed_bps = 0;
    let _ = db.transfer_upsert(t);
    true
}

/// worker 收尾时的终态修正：任务是被"暂停"停下的，就不该记成"已取消"。
///
/// 暂停靠的是同一个 cancel 标志（核心库只认这一个），run_job 收到
/// `Error::Cancelled` 后本来会落 Cancelled，把用户刚点出来的"已暂停"覆盖掉。
fn settle_state(shared: &Shared, id: u64, proposed: TaskState) -> TaskState {
    if proposed != TaskState::Cancelled {
        return proposed;
    }
    let ts = lock(&shared.tasks);
    match ts.iter().find(|t| t.id == id) {
        Some(t) if t.state == TaskState::Paused => TaskState::Paused,
        _ => proposed,
    }
}

/// 已有未完成任务在写同一个目标路径 → 复用它的 id。
/// 两条任务同时写一个文件（重复点击、不同目录的同名文件下到同一处）
/// 会互相覆盖内容，而两边都会显示"完成"。
fn reuse_download(tasks: &[Task], dest_path: &str) -> Option<u64> {
    tasks
        .iter()
        .find(|t| {
            t.kind == TaskKind::Down
                && t.local_path == dest_path
                && matches!(t.state, TaskState::Queued | TaskState::Running | TaskState::Paused)
        })
        .map(|t| t.id)
}

/// 从列表摘除任务并置取消标志。若它是同步任务则返回它——调用方必须补发
/// `ok=false` 的 task-done，否则账本行永远卡在 pending。
fn detach(shared: &Shared, id: u64) -> Option<Task> {
    let mut ts = lock(&shared.tasks);
    let mut sync_task = None;
    if let Some(t) = ts.iter_mut().find(|t| t.id == id) {
        t.cancel.store(true, Ordering::Relaxed);
        if t.sync_id.is_some() {
            sync_task = Some(t.clone());
        }
    }
    ts.retain(|t| t.id != id);
    sync_task
}

/// 这次 finish 是不是"什么也没变"。取消排队中的任务时 `cancel()` 已经写过一次
/// Cancelled，worker 取到那个已作废的 Job 后又会走到 finish；重复写库没有意义。
fn is_redundant(t: &Task, state: TaskState, error: &Option<String>, has_done: bool) -> bool {
    t.state == state && t.error == *error && !has_done
}

/// `begin_job` 的判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
enum BeginJob {
    /// 任务在投递前已被取消 → 调用方必须继续走 finish（同步任务靠它发 task-done）。
    Cancelled,
    /// 归属与当前活动账号不符（或未登录）→ 已退回 Queued，等原账号登录后由 activate 再派发。
    Deferred(Option<String>),
    /// 校验通过，已置 Running。
    Run,
}

/// worker 领到任务后的第一步（M3/L8）：取消判断、归属校验、置 Running 与
/// 移出 in_channel 在同一个临界区内完成：
/// - in_channel 提前移除的话，并发的 activate() 会把同一任务再派发一份（M3，云端双副本）；
/// - 归属校验与置 Running 分两把锁的话，校验通过到置状态之间 deactivate()
///   会插进来，任务带着 Running 状态却没有有效会话（L8）。
///
/// 三条出路都要把 id 移出 in_channel：Run（已开始执行）、Cancelled（终态）、
/// Deferred（退回排队，占位留着会让 activate 的再派发被去重挡掉）。
fn begin_job(shared: &Shared, db: &Db, task: &Task) -> BeginJob {
    let mut ic = lock(&shared.in_channel);
    let verdict = if task.cancel.load(Ordering::Relaxed) {
        BeginJob::Cancelled
    } else {
        let owner = lock(&shared.owner).clone();
        let mut ts = lock(&shared.tasks);
        if owner_mismatch(owner.as_deref(), task.owner.as_deref()) {
            if let Some(t) = ts.iter_mut().find(|t| t.id == task.id) {
                t.state = TaskState::Queued;
                let _ = db.transfer_upsert(t);
            }
            BeginJob::Deferred(owner)
        } else {
            if let Some(t) = ts.iter_mut().find(|t| t.id == task.id) {
                t.state = TaskState::Running;
                let _ = db.transfer_upsert(t);
            }
            BeginJob::Run
        }
    };
    ic.remove(&task.id);
    verdict
}

pub struct Engine {
    shared: Arc<Shared>,
    tx: mpsc::UnboundedSender<Job>,
    next_id: AtomicU64,
    app: AppHandle,
    db: Arc<Db>,
}

/// 启动时清掉崩溃/强杀残留的下载临时文件。
///
/// `download_file` 自己会在取消、出错、rename 失败时删 `.part`，但进程被强杀
/// （任务管理器结束、断电）时那几条清理路径一条都跑不到，半截文件就永久留在
/// 用户的下载目录里。恢复出来的下载任务重跑时会用新的序号，旧的永远没人认领。
///
/// 只删「恢复出来的下载任务目标路径 + `.<纯数字>.part`」这一种名字，不做通配扫目录：
/// 别人的同名文件不会被误伤。单实例插件保证此刻没有本应用的其它下载在写。
fn sweep_stale_parts(shared: &Shared) {
    let targets: Vec<String> = lock(&shared.tasks)
        .iter()
        .filter(|t| t.kind == TaskKind::Down)
        .map(|t| t.local_path.clone())
        .collect();
    for target in targets {
        let path = Path::new(&target);
        let (Some(dir), Some(stem)) = (path.parent(), path.file_name()) else { continue };
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        let stem = stem.to_string_lossy().to_string();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // <目标文件名>.<序号>.part
            let Some(rest) = name.strip_prefix(&stem) else { continue };
            let Some(seq) = rest.strip_prefix('.').and_then(|r| r.strip_suffix(".part")) else {
                continue;
            };
            if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Ok(()) => tracing::info!("清理残留下载临时文件: {}", entry.path().display()),
                Err(e) => tracing::warn!("清理 {} 失败: {e}", entry.path().display()),
            }
        }
    }
}

impl Engine {
    pub fn new(app: AppHandle, concurrency: usize, db: Arc<Db>) -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel::<Job>();
        let shared = Arc::new(Shared::new());
        let next_id = AtomicU64::new(1);

        // 重启恢复：未完成任务读回内存，保持 Queued。
        // **不在这里派发**——此时 app.manage(AppState) 还没执行，
        // worker 里的 app.state::<AppState>() 会 panic；而且没有会话，
        // 派发出去也只会立刻以"未登录"失败。真正的派发在 activate()（登录后）。
        //
        // next_id 的种子要取**全表**最大 id（含终态行）：只看未完成任务时，
        // 历史最大 id 会被重用，新任务的 upsert 直接覆盖同号旧记录（H1）。
        let mut max_id = match db.transfers_max_id() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("读取任务最大 id 失败: {e}");
                0
            }
        };
        match db.transfers_load_open() {
            Ok(mut open) => {
                {
                    let mut ts = lock(&shared.tasks);
                    for t in open.drain(..) {
                        max_id = max_id.max(t.id);
                        ts.push(t);
                    }
                }
                sweep_stale_parts(&shared);
            }
            Err(e) => tracing::warn!("恢复传输队列失败: {e}"),
        }
        if max_id > 0 {
            next_id.store(max_id + 1, Ordering::Relaxed);
        }

        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        for _ in 0..concurrency.max(1) {
            let rx = rx.clone();
            let shared = shared.clone();
            let app = app.clone();
            let db = db.clone();
            // setup 回调不在 tokio 上下文中，必须用 Tauri 托管的 async runtime
            tauri::async_runtime::spawn(async move {
                loop {
                    let job = { rx.lock().await.recv().await };
                    let Some(job) = job else { break };
                    run_job(&app, &shared, &db, job).await;
                }
            });
        }
        Arc::new(Self {
            shared,
            tx,
            next_id,
            app,
            db,
        })
    }

    fn owner(&self) -> Option<String> {
        lock(&self.shared.owner).clone()
    }

    /// 投递任务给 worker（同一 id 只会在 channel 里存在一份）。
    fn dispatch(&self, task: Task) {
        let id = task.id;
        {
            let mut ic = lock(&self.shared.in_channel);
            if !ic.insert(id) {
                return;
            }
        }
        if self.tx.send(Job { task }).is_err() {
            // worker 全灭：占位要抹掉，否则这个 id 永远无法再被派发（L11）
            lock(&self.shared.in_channel).remove(&id);
            tracing::warn!("传输 worker 已停止，任务 {id} 未能派发");
        }
    }

    /// 登录/切号成功后调用：绑定活动账号并派发该账号名下所有排队任务
    /// （含重启恢复回来的）。旧库遗留的无归属任务由**首个登录的账号**接管。
    pub fn activate(&self, user: &str) {
        let to_send = adopt_and_collect(&self.shared, &self.db, user);
        if !to_send.is_empty() {
            tracing::info!("恢复排队任务 {} 个（账号 {user}）", to_send.len());
        }
        for t in to_send {
            self.dispatch(t);
        }
        self.emit();
    }

    /// 退出登录/切走账号：解绑活动账号并中止在途任务。
    /// 排队中的任务保持 Queued，等原账号再次登录时由 activate 接着跑；
    /// 不解绑的话 worker 会拿**新账号**的会话去执行旧账号的上传/删除。
    pub fn deactivate(&self) {
        abort_running(&self.shared);
        self.emit();
    }

    /// 取消某个同步目录名下所有未完成任务（移除同步目录时调用），
    /// 否则任务完成后的 task-done 会把账本行"复活"成指向已删目录的孤儿。
    pub fn cancel_by_sync(&self, sync_id: i64) {
        let ids: Vec<u64> = {
            let mut ts = lock(&self.shared.tasks);
            let mut ids = Vec::new();
            for t in ts.iter_mut() {
                if t.sync_id == Some(sync_id)
                    && matches!(
                        t.state,
                        TaskState::Queued | TaskState::Running | TaskState::Paused
                    )
                {
                    t.cancel.store(true, Ordering::Relaxed);
                    ids.push(t.id);
                }
            }
            ids
        };
        for id in ids {
            self.remove(id);
        }
    }

    pub fn add_uploads(&self, paths: Vec<String>, folder_id: i64) -> Vec<u64> {
        self.add_uploads_inner(paths, folder_id, None)
    }

    /// 同步引擎专用：任务携带 sync_id，完成后回写同步状态。
    pub fn add_uploads_with_sync(&self, paths: Vec<String>, folder_id: i64, sync_id: i64) -> Vec<u64> {
        self.add_uploads_inner(paths, folder_id, Some(sync_id))
    }

    fn add_uploads_inner(&self, paths: Vec<String>, folder_id: i64, sync_id: Option<i64>) -> Vec<u64> {
        let owner = self.owner();
        let mut ids = Vec::new();
        for p in paths {
            let name = Path::new(&p)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| p.clone());
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let mut task = Task::new(TaskKind::Up, name, p, folder_id, None, size, id);
            task.sync_id = sync_id;
            task.owner = owner.clone();
            ids.push(id);
            lock(&self.shared.tasks).push(task.clone());
            // 落库失败要说出来：内存有任务、worker 会跑，但重启后它就消失了
            if let Err(e) = self.db.transfer_upsert(&task) {
                tracing::warn!("上传任务落库失败({}): {e}", task.name);
            }
            self.dispatch(task);
        }
        self.emit();
        ids
    }

    /// 入队一个下载。若已有未完成任务写同一个目标路径，直接复用它的 id——
    /// 两条任务同时写一个文件（重复点击、不同目录的同名文件下到同一处）
    /// 会互相覆盖内容，而两边都会显示"完成"。
    pub fn add_download(&self, file_id: i64, name: String, dest_path: String, size: u64) -> u64 {
        // 查重与入队必须在同一段锁里（L9）：分两段锁时另一个 add_download
        // 会插在中间，两条任务同时写同一个目标文件。
        let (id, task) = {
            let mut ts = lock(&self.shared.tasks);
            if let Some(existing) = reuse_download(&ts, &dest_path) {
                tracing::info!("下载目标已在队列中，复用任务 {existing}: {dest_path}");
                return existing;
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let mut task = Task::new(TaskKind::Down, name, dest_path, 0, Some(file_id), size, id);
            task.owner = self.owner();
            ts.push(task.clone());
            (id, task)
        };
        if let Err(e) = self.db.transfer_upsert(&task) {
            tracing::warn!("下载任务落库失败({}): {e}", task.name);
        }
        self.dispatch(task);
        self.emit();
        id
    }

    pub fn snapshot(&self) -> Vec<Task> {
        lock(&self.shared.tasks).clone()
    }

    pub fn cancel(&self, id: u64) {
        // channel 外的排队同步任务不会再有 finish，这里补发 ok=false 的
        // task-done（与 remove 同理），否则账本行永远卡在 pending（M1）。
        let sync_task = mark_cancelled(&self.shared, &self.db, id);
        // 暂停中的下载没有在途 worker 帮它收尾，残留的 .part 只能这里删
        if let Some(p) = take_stale_part(&self.shared, id) {
            let _ = std::fs::remove_file(&p);
        }
        if let Some(t) = sync_task {
            let _ = self.app.emit(
                "sync://task-done",
                serde_json::json!({
                    "taskId": t.id, "syncId": t.sync_id, "localPath": t.local_path,
                    "fileId": t.file_id, "ok": false,
                }),
            );
        }
        self.emit();
    }

    /// 暂停一个排队中/传输中的任务。下载保留已传字节（续传），上传从头传。
    pub fn pause(&self, id: u64) -> bool {
        let ok = mark_paused(&self.shared, &self.db, id);
        if ok {
            self.emit();
        }
        ok
    }

    /// 继续一个已暂停的下载：保留 `.part` 重新入队，由核心库发 Range 续传。
    pub fn resume(&self, id: u64) -> bool {
        self.requeue(id, true)
    }

    /// 重试：从头再来，丢掉上次残留的 `.part`。
    pub fn retry(&self, id: u64) -> bool {
        self.requeue(id, false)
    }

    /// 重新入队。`keep_progress=true` 是"继续"（保留 `.part` 续传），
    /// false 是"重试"（删掉 `.part` 从头传）——两者只差这一点，
    /// 但把它们合成一个函数才能保证复位的其余部分不会走岔。
    fn requeue(&self, id: u64, keep_progress: bool) -> bool {
        let owner = self.owner();
        let (task, stale_part) = {
            let mut ts = lock(&self.shared.tasks);
            match ts.iter_mut().find(|t| t.id == id) {
                Some(t)
                    if matches!(
                        t.state,
                        TaskState::Error | TaskState::Cancelled | TaskState::Paused
                    ) =>
                {
                    let mut stale = None;
                    t.state = TaskState::Queued;
                    t.error = None;
                    if keep_progress {
                        // 进度以 .part 的实际长度为准：进度回调是节流的，
                        // 内存里记的字节数可能比落盘少，显示成"倒退"很怪。
                        t.transferred = t
                            .part_path
                            .as_deref()
                            .and_then(|p| std::fs::metadata(p).ok())
                            .map(|m| m.len())
                            .unwrap_or(0);
                    } else {
                        stale = t.part_path.take();
                        t.transferred = 0;
                    }
                    t.speed_bps = 0;
                    t.last_bytes = t.transferred;
                    t.last_tick = Instant::now() - Duration::from_secs(1);
                    // 换一对新标志：旧的还带着上次的置位，复用会让新任务一启动就自尽
                    t.cancel = Arc::new(AtomicBool::new(false));
                    t.keep_part = Arc::new(AtomicBool::new(false));
                    // 用户在当前账号下点了重试 → 归属跟到当前账号
                    if owner.is_some() {
                        t.owner = owner.clone();
                    }
                    let _ = self.db.transfer_upsert(t);
                    (Some(t.clone()), stale)
                }
                _ => (None, None),
            }
        };
        // 锁外删：文件系统调用不该拖着 tasks 锁
        if let Some(p) = stale_part {
            let _ = std::fs::remove_file(&p);
        }
        match task {
            Some(t) => {
                self.dispatch(t);
                self.emit();
                true
            }
            None => false,
        }
    }

    /// 从列表移除任务（取消进行中的，删除记录）。
    /// 同步任务被移除后 run_job 的 finish 找不到行、不会再发完成事件，
    /// 这里补发 ok=false，让同步引擎把账本标为 error 而不是永久卡 pending。
    pub fn remove(&self, id: u64) {
        // 摘除前先取 .part：detach 之后任务已不在列表里，路径就找不回来了
        let stale_part = take_stale_part(&self.shared, id);
        let sync_task = detach(&self.shared, id);
        let _ = self.db.transfer_delete(id);
        if let Some(p) = stale_part {
            let _ = std::fs::remove_file(&p);
        }
        if let Some(t) = sync_task {
            let _ = self.app.emit(
                "sync://task-done",
                serde_json::json!({
                    "taskId": t.id, "syncId": t.sync_id, "localPath": t.local_path,
                    "fileId": t.file_id, "ok": false,
                }),
            );
        }
        self.emit();
    }

    /// 清理已完成/已取消/失败的任务记录。已暂停的不清（用户还打算继续）。
    pub fn clear_finished(&self) {
        {
            let mut ts = lock(&self.shared.tasks);
            ts.retain(|t| {
                matches!(
                    t.state,
                    TaskState::Queued | TaskState::Running | TaskState::Paused
                )
            });
        }
        let _ = self
            .db
            .with_conn(|conn| conn.execute("DELETE FROM transfers WHERE state IN ('done','error','cancelled')", []).map(|_| ()));
        self.emit();
    }

    pub fn emit(&self) {
        emit(&self.app, &self.shared);
    }
}

fn emit(app: &AppHandle, shared: &Arc<Shared>) {
    let snap: Vec<Task> = lock(&shared.tasks).clone();
    let _ = app.emit(EVENT_TRANSFER, &snap);
}

#[allow(clippy::too_many_arguments)]
fn finish(
    app: &AppHandle,
    shared: &Arc<Shared>,
    db: &Db,
    id: u64,
    state: TaskState,
    error: Option<String>,
    done: Option<(Option<i64>, u64)>,
) {
    let mut notify: Option<(bool, String)> = None;
    let mut sync_done: Option<(Option<i64>, Task)> = None;
    {
        let mut ts = lock(&shared.tasks);
        if let Some(t) = ts.iter_mut().find(|t| t.id == id) {
            // 落库前先看有没有真变化：取消排队中的任务时 cancel() 已经写过一次
            // Cancelled，worker 取到那个已作废的 Job 后又会走到这里。
            let unchanged = is_redundant(t, state, &error, done.is_some());
            t.state = state;
            t.error = error;
            t.speed_bps = 0;
            if let Some((fid, bytes)) = done {
                t.file_id = fid.or(t.file_id);
                t.transferred = bytes;
            }
            if !unchanged {
                let _ = db.transfer_upsert(t);
            }
            let title = if state == TaskState::Done { "传输完成" } else { "传输失败" };
            let body = match state {
                TaskState::Done => format!("「{}」已完成", t.name),
                TaskState::Error => format!(
                    "「{}」失败：{}",
                    t.name,
                    t.error.clone().unwrap_or_else(|| "未知错误".into())
                ),
                _ => String::new(),
            };
            if t.sync_id.is_some() {
                // 同步任务不逐个弹通知：首次扫描动辄上百个文件，
                // 一个文件一条通知就是通知轰炸。累计到队列排空后汇总成一条。
                if state == TaskState::Done {
                    lock(&shared.sync_tally).0 += 1;
                } else if state == TaskState::Error {
                    lock(&shared.sync_tally).1 += 1;
                }
            } else if !body.is_empty() {
                notify = Some((state == TaskState::Done, format!("{title}：{body}")));
            }
            if t.sync_id.is_some() {
                sync_done = Some((t.file_id, t.clone()));
            }
        }
    }
    emit(app, shared);

    // 队列排空 → 汇总同步通知（只在确有同步任务完成过时发）
    let drained = !lock(&shared.tasks)
        .iter()
        .any(|t| matches!(t.state, TaskState::Queued | TaskState::Running));
    if drained {
        let (ok_n, err_n) = {
            let mut tally = lock(&shared.sync_tally);
            std::mem::take(&mut *tally)
        };
        if ok_n + err_n > 0 {
            let body = if err_n == 0 {
                format!("已同步 {ok_n} 个文件")
            } else {
                format!("已同步 {ok_n} 个文件，{err_n} 个失败")
            };
            let _ = app
                .notification()
                .builder()
                .title(if err_n == 0 { "同步完成" } else { "同步完成（有失败）" })
                .body(body)
                .show();
        }
    }

    // 同步任务完成 → 通知 SyncEngine 回写状态
    if let Some((file_id, task)) = sync_done {
        app.emit("sync://task-done", serde_json::json!({
            "taskId": task.id, "syncId": task.sync_id, "localPath": task.local_path,
            "fileId": file_id, "ok": state == TaskState::Done,
        }))
        .ok();
    }

    if let Some((ok, body)) = notify {
        let _ = app
            .notification()
            .builder()
            .title(if ok { "传输完成" } else { "传输失败" })
            .body(body)
            .show();
    }
}

async fn run_job(app: &AppHandle, shared: &Arc<Shared>, db: &Db, job: Job) {
    let task = job.task;
    // 取消判断、归属校验、置 Running 与移出 in_channel 是同一个临界区（begin_job）。
    match begin_job(shared, db, &task) {
        BeginJob::Cancelled => {
            // 取消排队中的任务时 cancel() 已经落过 Cancelled，但已发出的 Job 摘不出
            // channel，worker 取到后仍会走到这里。仍然要走 finish：同步任务靠它发
            // ok=false 的 task-done，少了账本会永远卡 pending。重复写库由 finish 内部去重。
            // 暂停共用 cancel 标志，settle_state 保证不把"已暂停"覆盖成"已取消"。
            let state = settle_state(shared, task.id, TaskState::Cancelled);
            finish(app, shared, db, task.id, state, None, None);
            return;
        }
        BeginJob::Deferred(owner) => {
            // 账号归属校验：未登录、或活动账号已经换人 → 退回排队，等原账号登录后再跑。
            // 少了这一步，切号后队列里 A 的上传会用 B 的会话执行（传错账号、删错文件）。
            tracing::info!(
                "任务 {} 归属 {:?} 与当前账号 {:?} 不符，保持排队",
                task.id,
                task.owner,
                owner
            );
            emit(app, shared);
            return;
        }
        BeginJob::Run => emit(app, shared),
    }

    let client = app.state::<AppState>().client.clone();

    // 进度回调：更新 transferred + 实时速度（>0.2s 窗口计算一次均值），200ms 节流 emit
    let shared_p = shared.clone();
    let app_p = app.clone();
    let id_p = task.id;
    let prog = move |transferred: u64| {
        let should_emit = {
            let mut ts = lock(&shared_p.tasks);
            let Some(t) = ts.iter_mut().find(|t| t.id == id_p) else { return };
            t.transferred = transferred;
            let now = Instant::now();
            let dt = now.duration_since(t.last_tick).as_secs_f64();
            if dt >= 0.2 {
                t.speed_bps = ((transferred.saturating_sub(t.last_bytes)) as f64 / dt) as u64;
                t.last_bytes = transferred;
                t.last_tick = now;
            }
            // 节流窗口要**回写**，否则 last_emit 永远是初始值、
            // elapsed() 恒大于 200ms，节流形同虚设（每个数据块都全量广播）。
            let mut le = lock(&t.last_emit);
            if le.elapsed() >= Duration::from_millis(200) {
                *le = now;
                true
            } else {
                false
            }
        };
        if should_emit {
            emit(&app_p, &shared_p);
        }
    };
    let prog_ref: Option<&(dyn Fn(u64) + Send + Sync)> = Some(&prog);

    let outcome: Result<(Option<i64>, u64), qbilanzou_core::error::Error> = match task.kind {
        TaskKind::Up => {
            client
                .upload_file_opts(
                    Path::new(&task.local_path),
                    task.remote_folder,
                    Some(&task.cancel),
                    prog_ref,
                )
                .await
                .map(|o| {
                    let fid = match &o {
                        qbilanzou_core::upload::UploadOutcome::Rapid { file_id } => *file_id,
                        qbilanzou_core::upload::UploadOutcome::Uploaded { file_id, .. } => *file_id,
                    };
                    (Some(fid), task.size)
                })
        }
        TaskKind::Down => {
            let Some(fid) = task.file_id else {
                finish(app, shared, db, task.id, TaskState::Error, Some("缺少 fileId".into()), None);
                return;
            };
            let dest = Path::new(&task.local_path);
            // 上次暂停留下的 .part（存在才用）：续传的起点由核心库按该文件的
            // 实际长度算，这里只负责把路径递过去。
            let part = task
                .part_path
                .as_deref()
                .map(std::path::PathBuf::from)
                .filter(|p| p.exists());
            // 新建的 .part 要立刻记到任务上并落库：暂停可能发生在几秒后，
            // 也可能是进程被强杀——路径没存下来，那半截文件就成了孤儿。
            let shared_np = shared.clone();
            let db_np = db.clone();
            let id_np = task.id;
            let on_part = move |p: &Path| {
                let s = p.to_string_lossy().to_string();
                let mut ts = lock(&shared_np.tasks);
                if let Some(t) = ts.iter_mut().find(|t| t.id == id_np) {
                    if t.part_path.as_deref() != Some(s.as_str()) {
                        t.part_path = Some(s);
                        let _ = db_np.transfer_upsert(t);
                    }
                }
            };
            client
                .download_with(
                    fid,
                    dest,
                    qbilanzou_core::download::DownloadOpts {
                        part: part.as_deref(),
                        on_part: Some(&on_part),
                        progress: prog_ref,
                        cancel: Some(&task.cancel),
                        keep_part: Some(&task.keep_part),
                        max_bytes: None,
                    },
                )
                .await
                .map(|n| (None, n))
        }
    };

    match outcome {
        Ok((file_id, transferred)) => {
            finish(app, shared, db, task.id, TaskState::Done, None, Some((file_id, transferred)))
        }
        Err(e) => {
            let msg = e.to_string();
            let state = if task.cancel.load(Ordering::Relaxed) || msg.contains("已取消") {
                // 暂停与取消共用同一个 cancel 标志（核心库只认这一个），
                // settle_state 负责把"用户点的是暂停"这一情况还原回 Paused。
                settle_state(shared, task.id, TaskState::Cancelled)
            } else {
                tracing::warn!("传输失败({}): {} — {msg}", task.name, if matches!(task.kind, TaskKind::Up) { "上传" } else { "下载" });
                TaskState::Error
            };
            let err = if state == TaskState::Paused { None } else { Some(msg) };
            finish(app, shared, db, task.id, state, err, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_db(dir: &tempfile::TempDir) -> Arc<Db> {
        Arc::new(Db::open(&dir.path().join("t.db")).unwrap())
    }

    fn push(shared: &Shared, id: u64, kind: TaskKind, path: &str, owner: Option<&str>, state: TaskState) -> Task {
        let mut t = Task::new(kind, format!("f{id}"), path.into(), 0, Some(id as i64), 10, id);
        t.owner = owner.map(|s| s.to_string());
        t.state = state;
        lock(&shared.tasks).push(t.clone());
        t
    }

    fn state_of(shared: &Shared, id: u64) -> TaskState {
        lock(&shared.tasks).iter().find(|t| t.id == id).unwrap().state
    }

    fn cancelled(shared: &Shared, id: u64) -> bool {
        lock(&shared.tasks)
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .cancel
            .load(Ordering::Relaxed)
    }

    fn db_state(db: &Db, id: u64) -> Option<String> {
        db.with_conn(|c| {
            c.query_row("SELECT state FROM transfers WHERE id=?1", [id as i64], |r| r.get::<_, String>(0))
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })
        })
        .unwrap()
    }

    /// 退出登录：在途任务被中止，**排队中的任务保持 Queued**。
    /// 若把排队任务一并取消，用户切回原账号后队列是空的，文件永远不会传上去。
    #[test]
    fn deactivate_aborts_running_but_keeps_queued() {
        let shared = Shared::new();
        *lock(&shared.owner) = Some("A".into());
        push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Running);
        push(&shared, 2, TaskKind::Up, "b", Some("A"), TaskState::Queued);

        abort_running(&shared);

        assert!(lock(&shared.owner).is_none(), "退出登录必须解绑活动账号");
        assert!(cancelled(&shared, 1), "在途任务要被中止");
        assert!(!cancelled(&shared, 2), "排队任务不该被取消");
        assert_eq!(state_of(&shared, 2), TaskState::Queued);
    }

    /// 账号切换：只派发当前账号名下的排队任务，别人的任务原地不动。
    /// 派发别人的任务 = 用 B 的会话执行 A 的上传（传错账号）。
    #[test]
    fn activate_isolates_other_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Queued);
        push(&shared, 2, TaskKind::Up, "b", Some("B"), TaskState::Queued);
        push(&shared, 3, TaskKind::Up, "c", Some("A"), TaskState::Running);

        let to_send = adopt_and_collect(&shared, &db, "A");

        assert_eq!(to_send.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1], "只派发 A 的排队任务");
        assert_eq!(lock(&shared.owner).as_deref(), Some("A"));
    }

    /// 旧库遗留的无归属任务由**首个登录的账号**接管，并且落库
    /// （不落库的话下次重启又是无归属，会被当时登录的任意账号捡走）。
    #[test]
    fn activate_adopts_orphan_tasks_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        let orphan = push(&shared, 1, TaskKind::Up, "a", None, TaskState::Queued);
        db.transfer_upsert(&orphan).unwrap();

        let to_send = adopt_and_collect(&shared, &db, "A");

        assert_eq!(to_send.len(), 1);
        assert_eq!(lock(&shared.tasks)[0].owner.as_deref(), Some("A"));
        assert_eq!(db.transfers_load_open().unwrap()[0].owner.as_deref(), Some("A"));
    }

    /// 归属校验四种组合。未登录时**任何**任务都不能跑（此时没有会话）。
    #[test]
    fn owner_mismatch_rules() {
        assert!(owner_mismatch(None, Some("A")), "未登录不跑任何任务");
        assert!(owner_mismatch(None, None), "未登录连无归属任务也不跑");
        assert!(!owner_mismatch(Some("A"), None), "无归属任务交给当前账号");
        assert!(!owner_mismatch(Some("A"), Some("")), "空串等同于无归属");
        assert!(!owner_mismatch(Some("A"), Some("A")));
        assert!(owner_mismatch(Some("B"), Some("A")), "切号后不跑别人的任务");
    }

    /// 同一目标路径并发下载会互相覆盖内容、两边都显示"完成"，必须复用已有任务。
    #[test]
    fn download_dedup_reuses_unfinished_task() {
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Down, r"C:\d\a.zip", Some("A"), TaskState::Running);
        push(&shared, 2, TaskKind::Down, r"C:\d\b.zip", Some("A"), TaskState::Done);
        push(&shared, 3, TaskKind::Down, r"C:\d\c.zip", Some("A"), TaskState::Queued);
        push(&shared, 4, TaskKind::Up, r"C:\d\u.zip", Some("A"), TaskState::Queued);

        let ts = lock(&shared.tasks);
        assert_eq!(reuse_download(&ts, r"C:\d\a.zip"), Some(1), "在途的要复用");
        assert_eq!(reuse_download(&ts, r"C:\d\c.zip"), Some(3), "排队的要复用");
        assert_eq!(reuse_download(&ts, r"C:\d\b.zip"), None, "已完成的不复用（重新下载是合法诉求）");
        assert_eq!(reuse_download(&ts, r"C:\d\u.zip"), None, "上传任务不参与下载去重");
        assert_eq!(reuse_download(&ts, r"C:\d\x.zip"), None);
    }

    /// 取消排队中的任务要当场落 Cancelled 并写库：worker 还没碰过它，
    /// 不置状态它会一直显示"排队中"。在途任务只置标志，状态由 worker 收尾。
    #[test]
    fn cancel_queued_marks_cancelled_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        let a = push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Queued);
        let b = push(&shared, 2, TaskKind::Up, "b", Some("A"), TaskState::Running);
        db.transfer_upsert(&a).unwrap();
        db.transfer_upsert(&b).unwrap();

        let _ = mark_cancelled(&shared, &db, 1);
        let _ = mark_cancelled(&shared, &db, 2);

        assert_eq!(state_of(&shared, 1), TaskState::Cancelled);
        assert_eq!(db_state(&db, 1).as_deref(), Some("cancelled"));
        assert!(cancelled(&shared, 2));
        assert_eq!(state_of(&shared, 2), TaskState::Running, "在途任务的终态由 worker 写");
        assert_eq!(db_state(&db, 2).as_deref(), Some("running"));
    }

    /// M1：channel 外的排队同步任务（重启恢复未派发、归属不符被退回）被取消时，
    /// 不会再有 worker 走 finish——mark_cancelled 必须把它回传给调用方补发
    /// ok=false 的 task-done，否则账本行永远卡在 pending。
    /// 已进 channel 的由 worker 的 finish 发，不能重复发。
    #[test]
    fn cancel_queued_sync_task_outside_channel_reports_for_task_done() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Queued);
        lock(&shared.tasks)[0].sync_id = Some(7);
        db.transfer_upsert(&lock(&shared.tasks)[0]).unwrap();

        let got = mark_cancelled(&shared, &db, 1).expect("channel 外的同步排队任务取消后必须补发 task-done");
        assert_eq!(got.id, 1);
        assert_eq!(got.sync_id, Some(7));
        assert_eq!(state_of(&shared, 1), TaskState::Cancelled);

        // 已进 channel 的：worker 会走 finish 发 task-done，这里不能再发
        push(&shared, 2, TaskKind::Up, "b", Some("A"), TaskState::Queued);
        lock(&shared.tasks)[1].sync_id = Some(7);
        lock(&shared.in_channel).insert(2);
        assert!(mark_cancelled(&shared, &db, 2).is_none(), "channel 内的任务由 finish 发 task-done");

        // 非同步任务不需要补发
        push(&shared, 3, TaskKind::Up, "c", Some("A"), TaskState::Queued);
        assert!(mark_cancelled(&shared, &db, 3).is_none());
        // 不存在的任务不 panic
        assert!(mark_cancelled(&shared, &db, 99).is_none());
    }

    /// M3/L8：校验通过 → 同一临界区内置 Running 并移出 in_channel。
    /// in_channel 提前移除的话，并发的 activate() 会把同一任务再派发一份。
    #[test]
    fn begin_job_run_sets_running_and_clears_channel() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        *lock(&shared.owner) = Some("A".into());
        let t = push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Queued);
        db.transfer_upsert(&t).unwrap();
        lock(&shared.in_channel).insert(1);

        assert_eq!(begin_job(&shared, &db, &t), BeginJob::Run);
        assert!(lock(&shared.in_channel).is_empty(), "已领取的任务要移出 channel");
        assert_eq!(state_of(&shared, 1), TaskState::Running);
        assert_eq!(db_state(&db, 1).as_deref(), Some("running"));
    }

    /// M3：归属不符 → 退回 Queued 并移出 in_channel（占位留着的话，
    /// activate 的再派发会被去重挡掉，任务永远卡住）。
    #[test]
    fn begin_job_defers_foreign_task_but_frees_channel() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        *lock(&shared.owner) = Some("A".into());
        let t = push(&shared, 1, TaskKind::Up, "a", Some("B"), TaskState::Queued);
        db.transfer_upsert(&t).unwrap();
        lock(&shared.in_channel).insert(1);

        assert_eq!(begin_job(&shared, &db, &t), BeginJob::Deferred(Some("A".into())));
        assert_eq!(state_of(&shared, 1), TaskState::Queued, "别人的任务退回排队");
        assert_eq!(db_state(&db, 1).as_deref(), Some("queued"));
        assert!(lock(&shared.in_channel).is_empty(), "占位要释放，等原账号登录后再派发");
    }

    /// 投递前已被取消的任务 → Cancelled（调用方继续走 finish 发 task-done），
    /// 同样要移出 in_channel。
    #[test]
    fn begin_job_cancelled_goes_to_finish() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        *lock(&shared.owner) = Some("A".into());
        let t = push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Queued);
        t.cancel.store(true, Ordering::Relaxed);
        lock(&shared.in_channel).insert(1);

        assert_eq!(begin_job(&shared, &db, &t), BeginJob::Cancelled);
        assert!(lock(&shared.in_channel).is_empty());
        assert_eq!(state_of(&shared, 1), TaskState::Queued, "终态由 finish 写，begin_job 不动");
    }

    /// finish 的去重条件：取消排队中的任务后 worker 还会拿着作废 Job 再走一次
    /// finish，状态和错误都没变 → 不必重复写库。但只要有 done 数据就必须落库。
    #[test]
    fn finish_dedups_repeat_cancel_only() {
        let shared = Shared::new();
        let mut t = push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Cancelled);

        assert!(is_redundant(&t, TaskState::Cancelled, &None, false), "重复的取消不写库");
        assert!(!is_redundant(&t, TaskState::Error, &None, false), "状态变了要写库");
        assert!(!is_redundant(&t, TaskState::Cancelled, &Some("网络错误".into()), false), "错误变了要写库");
        assert!(!is_redundant(&t, TaskState::Cancelled, &None, true), "带完成数据一定写库");

        t.error = Some("网络错误".into());
        assert!(is_redundant(&t, TaskState::Cancelled, &Some("网络错误".into()), false));
    }

    /// 移除同步任务时必须把它交还给调用方补发 `ok=false` 的 task-done：
    /// run_job 的 finish 之后找不到这行、不会再发事件，账本行会永久卡在 pending。
    #[test]
    fn remove_sync_task_is_returned_for_task_done() {
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Running);
        lock(&shared.tasks)[0].sync_id = Some(7);
        push(&shared, 2, TaskKind::Up, "b", Some("A"), TaskState::Running);

        let got = detach(&shared, 1).expect("同步任务必须回传给调用方");
        assert_eq!(got.sync_id, Some(7));
        assert_eq!(got.id, 1);
        assert!(got.cancel.load(Ordering::Relaxed), "摘除前要先置取消标志");
        assert_eq!(lock(&shared.tasks).len(), 1, "任务已从列表摘除");

        assert!(detach(&shared, 2).is_none(), "普通任务不需要补发 task-done");
        assert!(lock(&shared.tasks).is_empty());
        assert!(detach(&shared, 99).is_none(), "移除不存在的任务不应 panic");
    }

    /// 暂停：置取消标志停下在途传输、状态落 Paused。
    /// **下载保留已传字节**（keep_part 让核心库留下 .part，继续时发 Range 续传）；
    /// **上传归零**（分片状态不跨调用保留，继续即从头传，留着旧进度是骗人）。
    /// 终态任务不可暂停。
    #[test]
    fn pause_keeps_download_progress_but_resets_upload() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Down, "a", Some("A"), TaskState::Running);
        lock(&shared.tasks)[0].transferred = 4096;
        push(&shared, 2, TaskKind::Up, "b", Some("A"), TaskState::Running);
        lock(&shared.tasks)[1].transferred = 4096;
        push(&shared, 3, TaskKind::Up, "c", Some("A"), TaskState::Done);

        assert!(mark_paused(&shared, &db, 1), "传输中的任务可暂停");
        assert_eq!(state_of(&shared, 1), TaskState::Paused);
        assert!(cancelled(&shared, 1), "暂停要置取消标志才能让在途传输停下");
        assert_eq!(
            lock(&shared.tasks)[0].transferred,
            4096,
            "下载能续传，已传字节要留着"
        );
        assert!(
            lock(&shared.tasks)[0].keep_part.load(Ordering::Relaxed),
            "下载暂停必须置 keep_part，否则核心库会把 .part 删掉"
        );

        assert!(mark_paused(&shared, &db, 2), "上传也可暂停");
        assert_eq!(state_of(&shared, 2), TaskState::Paused);
        assert_eq!(lock(&shared.tasks)[1].transferred, 0, "上传继续是从头传，进度归零");
        assert!(
            !lock(&shared.tasks)[1].keep_part.load(Ordering::Relaxed),
            "上传没有 .part 可留"
        );

        assert!(!mark_paused(&shared, &db, 3), "已完成的不可暂停");
        assert_eq!(state_of(&shared, 3), TaskState::Done);
        assert!(!mark_paused(&shared, &db, 99), "不存在的任务不应 panic");
    }

    /// 取消一个暂停中的下载，必须把 keep_part 撤下来并交出 .part 路径：
    /// 那半截文件没有在途 worker 会收尾，不删就永远留在用户的下载目录里。
    #[test]
    fn cancel_of_paused_download_surrenders_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Down, "a", Some("A"), TaskState::Paused);
        {
            let mut ts = lock(&shared.tasks);
            ts[0].part_path = Some("C:/tmp/a.0.part".into());
            ts[0].keep_part.store(true, Ordering::Relaxed);
        }

        mark_cancelled(&shared, &db, 1);
        assert!(
            !lock(&shared.tasks)[0].keep_part.load(Ordering::Relaxed),
            "取消 ≠ 暂停，keep_part 要撤掉"
        );
        assert_eq!(take_stale_part(&shared, 1).as_deref(), None, "已落终态，不再算暂停");

        // 仍处于 Paused 的任务才交出 .part 给调用方删
        push(&shared, 2, TaskKind::Down, "b", Some("A"), TaskState::Paused);
        lock(&shared.tasks)[1].part_path = Some("C:/tmp/b.0.part".into());
        assert_eq!(
            take_stale_part(&shared, 2).as_deref(),
            Some("C:/tmp/b.0.part")
        );
        assert!(take_stale_part(&shared, 2).is_none(), "取过一次就摘掉了，不会重复删");
    }

    /// 暂停与取消共用同一个 cancel 标志，run_job 收尾时必须靠 settle_state
    /// 把"用户点的是暂停"还原回 Paused，否则刚点的暂停会被覆盖成"已取消"。
    #[test]
    fn settle_state_keeps_paused_over_cancelled() {
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Down, "a", Some("A"), TaskState::Paused);
        push(&shared, 2, TaskKind::Down, "b", Some("A"), TaskState::Running);

        assert_eq!(settle_state(&shared, 1, TaskState::Cancelled), TaskState::Paused);
        assert_eq!(settle_state(&shared, 2, TaskState::Cancelled), TaskState::Cancelled);
        assert_eq!(settle_state(&shared, 1, TaskState::Error), TaskState::Error, "只修正取消这一种");
        assert_eq!(settle_state(&shared, 99, TaskState::Cancelled), TaskState::Cancelled);
    }

    /// 取消一个已暂停的任务必须落 Cancelled：它的 Job 早被 worker 消费掉了，
    /// 没有任何人会再走 finish，漏掉的话任务永远停在"已暂停"。
    #[test]
    fn cancel_paused_task_reaches_terminal_state() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(&dir);
        let shared = Shared::new();
        push(&shared, 1, TaskKind::Up, "a", Some("A"), TaskState::Paused);
        lock(&shared.tasks)[0].sync_id = Some(7);

        let got = mark_cancelled(&shared, &db, 1).expect("暂停中的同步任务要补发 task-done");
        assert_eq!(got.sync_id, Some(7));
        assert_eq!(state_of(&shared, 1), TaskState::Cancelled);
    }
}
