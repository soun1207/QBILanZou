use std::sync::Arc;

use serde::Serialize;

use crate::db::Db;
use crate::engine::Engine;
use crate::sync::SyncEngine;

/// 账号概要（容量单位：字节）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub user_id: String,
    /// 官方 ID（优享版账号）
    pub account: String,
    /// 登录用的账号名（手机号）
    pub login_user: String,
    pub total_bytes: i64,
    pub used_bytes: i64,
}

pub struct AppState {
    pub client: Arc<qbilanzou_core::client::QbIlanZouClient>,
    pub engine: Arc<Engine>,
    pub sync: Arc<SyncEngine>,
    pub db: Arc<Db>,
    pub account: tokio::sync::RwLock<Option<AccountInfo>>,
}
