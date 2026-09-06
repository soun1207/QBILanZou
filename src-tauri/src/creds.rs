//! 凭据持久化：Windows 凭据管理器（keyring）。
//! M3 多账号：每个用户名一个凭据条目；账号清单存 SQLite settings.accounts。

use crate::db::Db;
use crate::util::{lock, SETTINGS_JSON};

const SERVICE: &str = "QBILanZou";

fn entry_for(username: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, username).map_err(|e| format!("keyring 初始化失败: {e}"))
}

pub fn save_for(username: &str, password: &str) -> Result<(), String> {
    entry_for(username)?
        .set_password(password)
        .map_err(|e| format!("凭据保存失败: {e}"))
}

pub fn load_for(username: &str) -> Option<String> {
    let entry = match entry_for(username) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("keyring 初始化失败({username}): {e}");
            return None;
        }
    };
    match entry.get_password() {
        Ok(p) => Some(p),
        // 没存过：正常路径（L19——与"读取出错"区分开，故障时不能零可观测性）
        Err(keyring::Error::NoEntry) => None,
        Err(e) => {
            tracing::warn!("读取凭据失败({username}): {e}");
            None
        }
    }
}

pub fn delete_for(username: &str) {
    match entry_for(username) {
        Ok(e) => {
            if let Err(err) = e.delete_credential() {
                // 没存过也算达成目的；其它错误要说出来（L18）——凭据残留在
                // 凭据管理器里，UI 和日志却声称已删，会误导排查
                if !matches!(err, keyring::Error::NoEntry) {
                    tracing::warn!("删除凭据失败({username}): {err}");
                }
            }
        }
        Err(e) => tracing::warn!("keyring 初始化失败({username}): {e}"),
    }
}

/// 账号清单（SQLite settings.accounts，JSON 数组）。
pub fn accounts_list(db: &Db) -> Vec<String> {
    db.setting_get("accounts")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
}

pub fn accounts_add(db: &Db, username: &str) -> Result<(), String> {
    let _g = lock(&SETTINGS_JSON);
    let mut list = accounts_list(db);
    if !list.iter().any(|u| u == username) {
        list.push(username.to_string());
    }
    db.setting_set("accounts", &serde_json::to_string(&list).map_err(|e| e.to_string())?)
}

pub fn accounts_remove(db: &Db, username: &str) -> Result<(), String> {
    let _g = lock(&SETTINGS_JSON);
    let list: Vec<String> = accounts_list(db)
        .into_iter()
        .filter(|u| u != username)
        .collect();
    db.setting_set("accounts", &serde_json::to_string(&list).map_err(|e| e.to_string())?)
}
