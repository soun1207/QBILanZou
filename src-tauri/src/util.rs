//! 零散工具。

use std::sync::{Mutex, MutexGuard};

/// 取锁，中毒也继续用。
///
/// `Mutex::lock().unwrap()` 的问题：任何一个持锁线程 panic 之后，这把锁就永久
/// 中毒，之后**每一次**取锁都 panic。对本应用来说这意味着某个 worker 里一次
/// 越界访问，就能让传输队列、同步引擎、数据库连接全部连锁失效，应用彻底砖化，
/// 而用户看到的只是"点什么都没反应"。
///
/// 这里守的都是"panic 也不会逻辑损坏"的东西——任务列表、活动账号、SQLite
/// 连接句柄——所以中毒后拿 `into_inner()` 接着用，比整体崩掉划算得多。
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// settings 表里那几个"整行 JSON 读→改→写"的项（accounts / remembered_users /
/// official_ids / auth_fail）共用的串行锁。
///
/// 每一项都是单独一行 JSON，SQLite 的行锁管不到"读出来—改—写回去"这个跨语句
/// 过程：两条命令同时改，后写的那次会把前一次的改动整个盖掉（掉一个账号、
/// 掉一次失败计数）。持锁期间只做同步的读改写，不跨 await。
pub static SETTINGS_JSON: Mutex<()> = Mutex::new(());
