//! SQLite 持久化：传输队列 / 设置 / 同步状态。
//! 单连接 + std Mutex：所有调用都是短事务，不跨 await 持锁。

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::engine::{Task, TaskKind, TaskState};
use crate::util::lock;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS transfers (
                id INTEGER PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                local_path TEXT NOT NULL,
                remote_folder INTEGER NOT NULL,
                file_id INTEGER,
                size INTEGER NOT NULL,
                transferred INTEGER NOT NULL,
                state TEXT NOT NULL,
                error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                sync_id INTEGER,
                owner TEXT,
                part_path TEXT
            );
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sync_folders (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                local_path TEXT UNIQUE NOT NULL,
                remote_folder_id INTEGER NOT NULL,
                remote_path TEXT NOT NULL,
                delete_remote INTEGER NOT NULL DEFAULT 0,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                owner TEXT
            );
            CREATE TABLE IF NOT EXISTS sync_state (
                local_path TEXT NOT NULL,
                sync_id INTEGER NOT NULL,
                size INTEGER NOT NULL,
                mtime_ms INTEGER NOT NULL,
                remote_file_id INTEGER,
                state TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (sync_id, local_path)
            );
            CREATE INDEX IF NOT EXISTS idx_sync_state_folder ON sync_state(sync_id);
            "#,
        )
        .map_err(|e| e.to_string())?;
        // 旧库迁移：transfers 表补 sync_id 列（v1.0.3 及之前没有，缺列会导致
        // 重启恢复的同步任务丢失归属 → sync_state 永久卡 pending）
        ensure_column(&conn, "transfers", "sync_id", "sync_id INTEGER").map_err(|e| e.to_string())?;
        // 多账号隔离：任务归属账号。旧行为 NULL，首次登录时被采纳。
        ensure_column(&conn, "transfers", "owner", "owner TEXT").map_err(|e| e.to_string())?;
        // 多账号隔离：同步目录归属账号。旧行为 NULL，首个登录账号认领
        // （sync_state 通过 sync_id 关联本表，归属随目录走，不必加列）。
        ensure_column(&conn, "sync_folders", "owner", "owner TEXT").map_err(|e| e.to_string())?;
        // 下载断点续传：暂停时保留的 .part 路径。没有它，重启后"已暂停"的下载
        // 找不到自己那半截文件，只能从头传（而 .part 还会被当成垃圾清掉）。
        ensure_column(&conn, "transfers", "part_path", "part_path TEXT").map_err(|e| e.to_string())?;
        migrate_sync_state_pk(&conn).map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    // ---------- 传输 ----------

    /// 通用短事务访问（避免为每个小操作写专门方法）。
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>) -> Result<T, String> {
        let conn = lock(&self.conn);
        f(&conn).map_err(|e| e.to_string())
    }

    pub fn transfer_upsert(&self, t: &Task) -> Result<(), String> {
        let state = serde_state(t.state);
        let conn = lock(&self.conn);
        conn.execute(
            r#"INSERT INTO transfers (id, kind, name, local_path, remote_folder, file_id, size, transferred, state, error, created_at, updated_at, sync_id, owner, part_path)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
               ON CONFLICT(id) DO UPDATE SET
                 kind=excluded.kind, name=excluded.name, local_path=excluded.local_path,
                 remote_folder=excluded.remote_folder,
                 file_id=excluded.file_id, size=excluded.size, transferred=excluded.transferred,
                 state=excluded.state, error=excluded.error, updated_at=excluded.updated_at,
                 sync_id=excluded.sync_id, owner=excluded.owner, part_path=excluded.part_path"#,
            rusqlite::params![
                t.id as i64,
                serde_kind(t.kind),
                t.name,
                t.local_path,
                t.remote_folder,
                t.file_id,
                t.size as i64,
                t.transferred as i64,
                state,
                t.error,
                t.created_at,
                now_str(),
                t.sync_id,
                t.owner,
                t.part_path,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn transfer_delete(&self, id: u64) -> Result<(), String> {
        lock(&self.conn)
            .execute("DELETE FROM transfers WHERE id=?1", rusqlite::params![id as i64])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 全表最大任务 id（含 done/error/cancelled 等终态行）。
    /// `next_id` 若只看未完成任务，历史最大 id 会被重用，新任务的
    /// upsert 直接覆盖掉同号的旧记录（H1）。
    pub fn transfers_max_id(&self) -> Result<u64, String> {
        lock(&self.conn)
            .query_row("SELECT COALESCE(MAX(id), 0) FROM transfers", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|v| v as u64)
            .map_err(|e| e.to_string())
    }

    /// 启动恢复：读取未完成任务（queued/running→queued，paused 保持 paused），含 sync_id 归属。
    ///
    /// 已暂停的任务**不能**跟着恢复成 Queued：那样一登录 activate() 就把它派发出去，
    /// 用户上次明确按下的"暂停"在重启后自己失效了。它留在列表里等用户点"继续"。
    pub fn transfers_load_open(&self) -> Result<Vec<Task>, String> {
        let conn = lock(&self.conn);
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, name, local_path, remote_folder, file_id, size, transferred, error, created_at, sync_id, owner, state, part_path
                 FROM transfers WHERE state IN ('queued','running','paused') ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Row {
                    id: r.get::<_, i64>(0)? as u64,
                    kind: r.get::<_, String>(1)?,
                    name: r.get::<_, String>(2)?,
                    local_path: r.get::<_, String>(3)?,
                    remote_folder: r.get::<_, i64>(4)?,
                    file_id: r.get::<_, Option<i64>>(5)?,
                    size: r.get::<_, i64>(6)? as u64,
                    transferred: r.get::<_, i64>(7)? as u64,
                    error: r.get::<_, Option<String>>(8)?,
                    created_at: r.get::<_, String>(9)?,
                    sync_id: r.get::<_, Option<i64>>(10)?,
                    owner: r.get::<_, Option<String>>(11)?,
                    state: r.get::<_, String>(12)?,
                    part_path: r.get::<_, Option<String>>(13)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let row = row.map_err(|e| e.to_string())?;
            let kind = if row.kind == "up" { TaskKind::Up } else { TaskKind::Down };
            let mut task = Task::new(
                kind,
                row.name,
                row.local_path,
                row.remote_folder,
                row.file_id,
                row.size,
                row.id,
            );
            task.transferred = row.transferred;
            task.error = row.error;
            task.state = if row.state == "paused" {
                TaskState::Paused
            } else {
                TaskState::Queued
            };
            task.sync_id = row.sync_id;
            task.part_path = row.part_path;
            // 空串按"无归属"处理：旧库遗留行会被首个登录账号采纳。
            task.owner = row.owner.filter(|s| !s.is_empty());
            task.created_at = row.created_at;
            out.push(task);
        }
        Ok(out)
    }

    // ---------- 设置 ----------

    pub fn setting_get(&self, key: &str) -> Result<Option<String>, String> {
        let conn = lock(&self.conn);
        let mut stmt = conn
            .prepare("SELECT value FROM settings WHERE key=?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(rusqlite::params![key])
            .map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            Ok(Some(row.get(0).map_err(|e| e.to_string())?))
        } else {
            Ok(None)
        }
    }

    pub fn setting_set(&self, key: &str, value: &str) -> Result<(), String> {
        lock(&self.conn)
            .execute(
                "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                rusqlite::params![key, value],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ---------- 同步 ----------

    pub fn sync_add_folder(
        &self,
        local_path: &str,
        remote_folder_id: i64,
        remote_path: &str,
        delete_remote: bool,
        owner: &str,
    ) -> Result<i64, String> {
        // 单次持锁完成"写入 + 取 id"：分两次加锁时，并发的
        // sync_remove_folder 会让第二步查不到行（历史 TOCTOU）。
        // 同一本地目录被再次添加时更新云端目标，而不是沉默复用旧配置——
        // 否则用户改了云端目录却毫无反应（INSERT OR IGNORE 的老行为）。
        // owner 同步更新：目录在当前账号下被重新添加，归属跟到当前账号。
        let conn = lock(&self.conn);
        conn.execute(
            "INSERT INTO sync_folders(local_path, remote_folder_id, remote_path, delete_remote, enabled, created_at, owner)
             VALUES(?1,?2,?3,?4,1,?5,?6)
             ON CONFLICT(local_path) DO UPDATE SET
               remote_folder_id=excluded.remote_folder_id, remote_path=excluded.remote_path,
               delete_remote=excluded.delete_remote, enabled=1, owner=excluded.owner",
            rusqlite::params![local_path, remote_folder_id, remote_path, delete_remote as i64, now_str(), owner],
        )
        .map_err(|e| e.to_string())?;
        let id = conn
            .query_row(
                "SELECT id FROM sync_folders WHERE local_path=?1",
                rusqlite::params![local_path],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub fn sync_remove_folder(&self, id: i64) -> Result<(), String> {
        let conn = lock(&self.conn);
        conn.execute("DELETE FROM sync_folders WHERE id=?1", rusqlite::params![id])
            .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM sync_state WHERE sync_id=?1", rusqlite::params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn sync_folders(&self) -> Result<Vec<SyncFolderRow>, String> {
        let conn = lock(&self.conn);
        let mut stmt = conn
            .prepare("SELECT id, local_path, remote_folder_id, remote_path, delete_remote, enabled, owner FROM sync_folders ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SyncFolderRow {
                    id: r.get(0)?,
                    local_path: r.get(1)?,
                    remote_folder_id: r.get(2)?,
                    remote_path: r.get(3)?,
                    delete_remote: r.get::<_, i64>(4)? != 0,
                    enabled: r.get::<_, i64>(5)? != 0,
                    owner: r.get::<_, Option<String>>(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 某账号名下的同步目录。旧库无归属（NULL/空串）的行由**首个登录的账号**
    /// 认领（UPDATE 写回），语义与 transfers.owner 一致：不落库的话下次重启
    /// 又会被当时登录的任意账号捡走。
    pub fn sync_folders_for(&self, owner: &str) -> Result<Vec<SyncFolderRow>, String> {
        let conn = lock(&self.conn);
        conn.execute(
            "UPDATE sync_folders SET owner=?1 WHERE owner IS NULL OR owner=''",
            rusqlite::params![owner],
        )
        .map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, local_path, remote_folder_id, remote_path, delete_remote, enabled, owner FROM sync_folders WHERE owner=?1 ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![owner], |r| {
                Ok(SyncFolderRow {
                    id: r.get(0)?,
                    local_path: r.get(1)?,
                    remote_folder_id: r.get(2)?,
                    remote_path: r.get(3)?,
                    delete_remote: r.get::<_, i64>(4)? != 0,
                    enabled: r.get::<_, i64>(5)? != 0,
                    owner: r.get::<_, Option<String>>(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 廉价的"目录还在吗"复查：扫描途中目录被移除时，后续副作用（删除联动、
    /// 入队上传、账本回写、状态事件）一律不能落到已删目录上。
    pub fn sync_folder_exists(&self, id: i64) -> Result<bool, String> {
        lock(&self.conn)
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_folders WHERE id=?1)",
                rusqlite::params![id],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .map_err(|e| e.to_string())
    }

    pub fn sync_state_list(&self, sync_id: i64) -> Result<Vec<SyncStateRow>, String> {
        let conn = lock(&self.conn);
        let mut stmt = conn
            .prepare("SELECT local_path, size, mtime_ms, remote_file_id, state FROM sync_state WHERE sync_id=?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![sync_id], |r| {
                Ok(SyncStateRow {
                    local_path: r.get(0)?,
                    size: r.get::<_, i64>(1)? as u64,
                    mtime_ms: r.get(2)?,
                    remote_file_id: r.get(3)?,
                    state: r.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 状态表统一写入（pending/synced/error）。
    pub fn sync_state_upsert(
        &self,
        path: &str,
        sync_id: i64,
        size: u64,
        mtime_ms: i64,
        remote_file_id: Option<i64>,
        state: &str,
    ) -> Result<(), String> {
        lock(&self.conn)
            .execute(
                "INSERT INTO sync_state(local_path, sync_id, size, mtime_ms, remote_file_id, state, updated_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(sync_id, local_path) DO UPDATE SET size=excluded.size, mtime_ms=excluded.mtime_ms,
                     remote_file_id=excluded.remote_file_id, state=excluded.state, updated_at=excluded.updated_at",
                rusqlite::params![path, sync_id, size as i64, mtime_ms, remote_file_id, state, now_str()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 删除单个账本行。必须带 sync_id：主键是 (sync_id, local_path)，
    /// 同一路径可能同时属于多个同步目录（嵌套/重复添加）。
    pub fn sync_state_delete(&self, sync_id: i64, path: &str) -> Result<(), String> {
        lock(&self.conn)
            .execute(
                "DELETE FROM sync_state WHERE sync_id=?1 AND local_path=?2",
                rusqlite::params![sync_id, path],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 上传失败：仅标记状态，保留已知的 remote_file_id（本地文件若随后被删，删除联动仍能定位云端副本）。
    pub fn sync_state_mark_error(&self, sync_id: i64, path: &str) -> Result<(), String> {
        lock(&self.conn)
            .execute(
                "UPDATE sync_state SET state='error', updated_at=?1 WHERE sync_id=?2 AND local_path=?3",
                rusqlite::params![now_str(), sync_id, path],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 行内切换"删除联动"。
    pub fn sync_set_delete_remote(&self, id: i64, flag: bool) -> Result<(), String> {
        lock(&self.conn)
            .execute(
                "UPDATE sync_folders SET delete_remote=?1 WHERE id=?2",
                rusqlite::params![flag as i64, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SyncFolderRow {
    pub id: i64,
    pub local_path: String,
    pub remote_folder_id: i64,
    pub remote_path: String,
    pub delete_remote: bool,
    pub enabled: bool,
    /// 归属账号（登录名）。None=旧库遗留行，首个登录账号认领。
    pub owner: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SyncStateRow {
    pub local_path: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub remote_file_id: Option<i64>,
    pub state: String,
}

struct Row {
    id: u64,
    kind: String,
    name: String,
    local_path: String,
    remote_folder: i64,
    file_id: Option<i64>,
    size: u64,
    transferred: u64,
    error: Option<String>,
    created_at: String,
    sync_id: Option<i64>,
    owner: Option<String>,
    state: String,
    part_path: Option<String>,
}

/// 旧库迁移：表存在但缺某列时补列（幂等）。
fn ensure_column(conn: &Connection, table: &str, col: &str, ddl: &str) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .flatten()
        .collect();
    drop(stmt);
    if !names.iter().any(|n| n == col) {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {ddl}"), [])?;
    }
    Ok(())
}

/// 旧库迁移：sync_state 主键 local_path → (sync_id, local_path)。
///
/// 单列主键下，同一个文件同时归属两个同步目录（嵌套目录、目录被移除后
/// 以另一个云端目标重新添加）时后写的行会覆盖前一行，被覆盖的那条
/// remote_file_id 丢失 → 删除联动找不到云端副本。SQLite 不能原地改主键，
/// 只能重建表；重复路径按 updated_at 最新的一条保留（INSERT OR REPLACE 语义）。
fn migrate_sync_state_pk(conn: &Connection) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(sync_state)")?;
    let pk_cols: usize = stmt
        .query_map([], |r| r.get::<_, i64>(5))?
        .flatten()
        .filter(|pk| *pk > 0)
        .count();
    drop(stmt);
    if pk_cols >= 2 {
        return Ok(());
    }
    conn.execute_batch(
        r#"
        BEGIN;
        ALTER TABLE sync_state RENAME TO sync_state_old;
        CREATE TABLE sync_state (
            local_path TEXT NOT NULL,
            sync_id INTEGER NOT NULL,
            size INTEGER NOT NULL,
            mtime_ms INTEGER NOT NULL,
            remote_file_id INTEGER,
            state TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (sync_id, local_path)
        );
        INSERT OR REPLACE INTO sync_state
            (local_path, sync_id, size, mtime_ms, remote_file_id, state, updated_at)
        SELECT local_path, sync_id, size, mtime_ms, remote_file_id, state, updated_at
        FROM sync_state_old ORDER BY updated_at;
        DROP TABLE sync_state_old;
        CREATE INDEX IF NOT EXISTS idx_sync_state_folder ON sync_state(sync_id);
        COMMIT;
        "#,
    )
}

fn serde_state(s: TaskState) -> &'static str {
    match s {
        TaskState::Queued => "queued",
        TaskState::Running => "running",
        TaskState::Paused => "paused",
        TaskState::Done => "done",
        TaskState::Error => "error",
        TaskState::Cancelled => "cancelled",
    }
}

fn serde_kind(k: TaskKind) -> &'static str {
    match k {
        TaskKind::Up => "up",
        TaskKind::Down => "down",
    }
}

fn now_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sync_id 随任务落库，重启恢复后仍能还原（否则同步状态永久卡 pending）。
    #[test]
    fn transfer_roundtrip_keeps_sync_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        let mut t = Task::new(TaskKind::Up, "a.txt".into(), r"C:\x\a.txt".into(), 7, None, 10, 1);
        t.sync_id = Some(3);
        db.transfer_upsert(&t).unwrap();
        let open = db.transfers_load_open().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].sync_id, Some(3));
        assert_eq!(open[0].name, "a.txt");
    }

    /// v1.0.3 及更早的库没有 sync_id 列：打开时自动补列，旧行 sync_id 为 NULL。
    #[test]
    fn migrates_old_transfers_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE transfers (
                    id INTEGER PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL,
                    local_path TEXT NOT NULL, remote_folder INTEGER NOT NULL, file_id INTEGER,
                    size INTEGER NOT NULL, transferred INTEGER NOT NULL, state TEXT NOT NULL,
                    error TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO transfers (id,kind,name,local_path,remote_folder,file_id,size,transferred,state,error,created_at,updated_at)
                 VALUES (1,'up','a','C:/a',5,NULL,10,0,'queued',NULL,'t','t')",
                [],
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let open = db.transfers_load_open().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].sync_id, None);
        // 迁移后新写入带 sync_id 正常
        let mut t = Task::new(TaskKind::Up, "b".into(), "C:/b".into(), 5, None, 1, 9);
        t.sync_id = Some(2);
        db.transfer_upsert(&t).unwrap();
        let open = db.transfers_load_open().unwrap();
        assert_eq!(open.len(), 2);
        assert_eq!(open[1].sync_id, Some(2));
        // 旧行没有 owner 列 → 恢复为 None（等首个登录账号采纳）
        assert_eq!(open[0].owner, None);
    }

    /// 任务归属账号随任务落库：否则重启后 A 的队列会在 B 登录时被执行。
    #[test]
    fn transfer_roundtrip_keeps_owner() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        let mut t = Task::new(TaskKind::Up, "a.txt".into(), r"C:\x\a.txt".into(), 7, None, 10, 1);
        t.owner = Some("18100000000".into());
        db.transfer_upsert(&t).unwrap();
        let open = db.transfers_load_open().unwrap();
        assert_eq!(open[0].owner.as_deref(), Some("18100000000"));
        assert_eq!(open[0].created_at, t.created_at);
    }

    /// 同一路径归属两个同步目录时互不覆盖（单列主键时后写的会顶掉前一条，
    /// 被顶掉的 remote_file_id 丢失 → 删除联动失效）。
    #[test]
    fn sync_state_is_scoped_per_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        db.sync_state_upsert("C:/x/a.txt", 1, 10, 100, Some(11), "synced").unwrap();
        db.sync_state_upsert("C:/x/a.txt", 2, 10, 100, Some(22), "synced").unwrap();
        assert_eq!(db.sync_state_list(1).unwrap()[0].remote_file_id, Some(11));
        assert_eq!(db.sync_state_list(2).unwrap()[0].remote_file_id, Some(22));
        // 删除/标错也只影响本目录
        db.sync_state_mark_error(1, "C:/x/a.txt").unwrap();
        assert_eq!(db.sync_state_list(1).unwrap()[0].state, "error");
        assert_eq!(db.sync_state_list(2).unwrap()[0].state, "synced");
        db.sync_state_delete(1, "C:/x/a.txt").unwrap();
        assert!(db.sync_state_list(1).unwrap().is_empty());
        assert_eq!(db.sync_state_list(2).unwrap().len(), 1);
    }

    /// 旧库 sync_state 是单列主键：打开时重建为复合主键并保留数据。
    #[test]
    fn migrates_old_sync_state_pk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sync_state (
                    local_path TEXT PRIMARY KEY, sync_id INTEGER NOT NULL,
                    size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL, remote_file_id INTEGER,
                    state TEXT NOT NULL, updated_at TEXT NOT NULL
                 );
                 INSERT INTO sync_state VALUES ('C:/x/a.txt',1,10,100,11,'synced','t1');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.sync_state_list(1).unwrap()[0].remote_file_id, Some(11));
        // 迁移后同路径不同目录可以共存
        db.sync_state_upsert("C:/x/a.txt", 2, 10, 100, Some(22), "synced").unwrap();
        assert_eq!(db.sync_state_list(1).unwrap()[0].remote_file_id, Some(11));
        assert_eq!(db.sync_state_list(2).unwrap()[0].remote_file_id, Some(22));
    }

    /// 重复添加同一本地目录：更新云端目标而不是沉默复用旧配置。
    #[test]
    fn sync_add_folder_updates_remote_target() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        let a = db.sync_add_folder("C:/x", 5, "全部文件/同步/x", false, "A").unwrap();
        let b = db.sync_add_folder("C:/x", 9, "全部文件/同步/x2", true, "A").unwrap();
        assert_eq!(a, b);
        let rows = db.sync_folders().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].remote_folder_id, 9);
        assert_eq!(rows[0].remote_path, "全部文件/同步/x2");
        assert!(rows[0].delete_remote);
        assert_eq!(rows[0].owner.as_deref(), Some("A"), "归属账号要随目录落库");
    }

    /// H1：任务 id 撞号时 upsert 必须覆盖全部列。旧实现不更新
    /// kind/name/local_path/remote_folder，撞号后新旧任务的字段混在一起。
    #[test]
    fn transfer_upsert_conflict_updates_all_columns() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        let t = Task::new(TaskKind::Up, "a.txt".into(), r"C:\x\a.txt".into(), 5, None, 10, 1);
        db.transfer_upsert(&t).unwrap();
        // 同 id 的新任务（撞号）：全部字段都要覆盖旧行
        let t2 = Task::new(TaskKind::Down, "b.zip".into(), r"D:\y\b.zip".into(), 9, Some(42), 20, 1);
        db.transfer_upsert(&t2).unwrap();
        let open = db.transfers_load_open().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].kind, TaskKind::Down);
        assert_eq!(open[0].name, "b.zip");
        assert_eq!(open[0].local_path, r"D:\y\b.zip");
        assert_eq!(open[0].remote_folder, 9);
        assert_eq!(open[0].file_id, Some(42));
    }

    /// H1：next_id 的种子必须覆盖含终态行的全表最大 id——只看未完成任务时，
    /// 历史最大 id 会被重用，新任务 upsert 直接踩掉同号旧记录。
    #[test]
    fn transfers_max_id_covers_finished_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        assert_eq!(db.transfers_max_id().unwrap(), 0, "空表为 0");
        let mut done = Task::new(TaskKind::Up, "a".into(), "C:/a".into(), 5, None, 10, 7);
        done.state = TaskState::Done;
        db.transfer_upsert(&done).unwrap();
        let queued = Task::new(TaskKind::Up, "b".into(), "C:/b".into(), 5, None, 10, 2);
        db.transfer_upsert(&queued).unwrap();
        assert_eq!(db.transfers_max_id().unwrap(), 7, "已完成的历史行也参与取最大值");
    }

    /// F：同步目录归属账号。旧库无 owner 列 → 打开时补列，旧行 owner 为 NULL；
    /// 首个登录账号认领（UPDATE 写回），别的账号看不到也抢不走。
    #[test]
    fn migrates_old_sync_folders_and_claims_by_first_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sync_folders (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    local_path TEXT UNIQUE NOT NULL,
                    remote_folder_id INTEGER NOT NULL,
                    remote_path TEXT NOT NULL,
                    delete_remote INTEGER NOT NULL DEFAULT 0,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL
                );
                INSERT INTO sync_folders(local_path, remote_folder_id, remote_path, delete_remote, enabled, created_at)
                 VALUES ('C:/legacy', 5, '全部文件/同步/legacy', 0, 1, 't');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.sync_folders().unwrap()[0].owner, None, "旧行迁移后无归属");
        // 首个登录账号认领无归属行，并持久化
        let mine = db.sync_folders_for("A").unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].owner.as_deref(), Some("A"));
        assert_eq!(db.sync_folders().unwrap()[0].owner.as_deref(), Some("A"), "认领要落库");
        // 另一个账号看不到、也抢不走
        assert!(db.sync_folders_for("B").unwrap().is_empty());
        assert_eq!(db.sync_folders_for("A").unwrap().len(), 1, "重复认领幂等");
    }

    /// F：sync_folder_exists 供扫描途中廉价复查目录是否已被移除。
    #[test]
    fn sync_folder_exists_tracks_removal() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        let id = db.sync_add_folder("C:/x", 5, "全部文件/同步/x", false, "A").unwrap();
        assert!(db.sync_folder_exists(id).unwrap());
        db.sync_remove_folder(id).unwrap();
        assert!(!db.sync_folder_exists(id).unwrap());
    }
}
