//! 接口响应类型。字段名严格对齐官方 JSON（蛇形命名 = json 原名的 snake_case 映射）。

use serde::{Deserialize, Serialize};

/// 整数/字符串二义性字段（userId 等在不同端点类型不一致）。
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum IdLike {
    Num(i64),
    Text(String),
}

impl IdLike {
    pub fn to_plain(&self) -> String {
        match self {
            IdLike::Num(n) => n.to_string(),
            IdLike::Text(s) => s.clone(),
        }
    }
    pub fn as_i64(&self) -> i64 {
        match self {
            IdLike::Num(n) => *n,
            IdLike::Text(s) => s.parse().unwrap_or(0),
        }
    }
}

// ---------- 认证 / 账号 ----------

#[derive(Debug, Clone, Deserialize)]
pub struct UuidResp {
    #[serde(default)]
    pub uuid: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginData {
    #[serde(rename = "appToken", default)]
    pub app_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginResp {
    #[serde(default)]
    pub data: Option<LoginData>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AccountMap {
    #[serde(rename = "userId", default)]
    pub user_id: Option<IdLike>,
    #[serde(default)]
    pub account: Option<IdLike>,
    #[serde(rename = "totalSize", default)]
    pub total_size: Option<IdLike>,
    #[serde(rename = "vipSize", default)]
    pub vip_size: Option<IdLike>,
    #[serde(rename = "rewardSize", default)]
    pub reward_size: Option<IdLike>,
    #[serde(rename = "usedSize", default)]
    pub used_size: Option<IdLike>,
}

impl AccountMap {
    pub fn user_id_plain(&self) -> String {
        self.user_id.as_ref().map(IdLike::to_plain).unwrap_or_default()
    }
    pub fn account_plain(&self) -> String {
        self.account.as_ref().map(IdLike::to_plain).unwrap_or_default()
    }
    /// 总容量（字节）= (totalSize + vipSize + rewardSize) KB。
    pub fn total_bytes(&self) -> i64 {
        (self.total_size.as_ref().map(IdLike::as_i64).unwrap_or(0)
            + self.vip_size.as_ref().map(IdLike::as_i64).unwrap_or(0)
            + self.reward_size.as_ref().map(IdLike::as_i64).unwrap_or(0))
            * 1024
    }
    pub fn used_bytes(&self) -> i64 {
        self.used_size.as_ref().map(IdLike::as_i64).unwrap_or(0) * 1024
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AccountMapResp {
    #[serde(default)]
    pub map: Option<AccountMap>,
}

// ---------- 文件 ----------

#[derive(Debug, Clone, Deserialize)]
pub struct ListItem {
    #[serde(rename = "fileId", default)]
    pub file_id: i64,
    #[serde(rename = "folderId", default)]
    pub folder_id: i64,
    #[serde(rename = "parentId", default)]
    pub parent_id: i64,
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
    #[serde(rename = "folderName", default)]
    pub folder_name: Option<String>,
    /// 2 = 文件夹
    #[serde(rename = "fileType", default)]
    pub file_type: i64,
    /// 单位 KB
    #[serde(rename = "fileSize", default)]
    pub file_size: i64,
    #[serde(rename = "updTime", default)]
    pub upd_time: Option<String>,
}

impl ListItem {
    pub fn is_folder(&self) -> bool {
        self.file_type == 2
    }
    pub fn name(&self) -> &str {
        if self.is_folder() {
            self.folder_name.as_deref().unwrap_or("")
        } else {
            self.file_name.as_deref().unwrap_or("")
        }
    }
    pub fn id(&self) -> i64 {
        if self.is_folder() {
            self.folder_id
        } else {
            self.file_id
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListResp {
    #[serde(default)]
    pub code: i64,
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub offset: i64,
    #[serde(rename = "totalPage", default)]
    pub total_page: i64,
    #[serde(default)]
    pub list: Vec<ListItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FolderSaveItem {
    #[serde(default)]
    pub id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FolderSaveResp {
    #[serde(default)]
    pub list: Vec<FolderSaveItem>,
}

// ---------- 上传 ----------

#[derive(Debug, Clone, Deserialize)]
pub struct UploadRapidMap {
    #[serde(rename = "fileId", default)]
    pub file_id: i64,
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UploadTokenResp {
    #[serde(default)]
    pub msg: Option<String>,
    /// "-1" 表示 MD5 秒传命中。
    #[serde(rename = "upToken", default)]
    pub up_token: Option<String>,
    #[serde(default)]
    pub map: Option<UploadRapidMap>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UploadResultItem {
    #[serde(rename = "fileId", default)]
    pub file_id: i64,
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub status: i64,
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UploadResultResp {
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(default)]
    pub list: Vec<UploadResultItem>,
}

// ---------- 下载 ----------

#[derive(Debug, Clone, Deserialize)]
pub struct RedirectResp {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub data: Option<RedirectData>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RedirectData {
    #[serde(default)]
    pub url: Option<String>,
}

// ---------- 分享（M2）----------

/// 创建分享请求体（字段与官网控制台一致）。
#[derive(Debug, Clone, Serialize)]
pub struct ShareCreateReq {
    #[serde(rename = "shareId")]
    pub share_id: String,
    #[serde(rename = "fileIds")]
    pub file_ids: String,
    #[serde(rename = "folderIds")]
    pub folder_ids: String,
    /// 4 位提取码，空串 = 无提取码
    pub code: String,
    pub amt: String,
    /// 有效期（天）：1 / 7 / 30 / 0=永久
    pub term: i64,
    #[serde(rename = "showRecommend")]
    pub show_recommend: bool,
    #[serde(rename = "showUpTime")]
    pub show_up_time: bool,
    #[serde(rename = "showDownloads")]
    pub show_downloads: bool,
    #[serde(rename = "showComments")]
    pub show_comments: bool,
    #[serde(rename = "showStars")]
    pub show_stars: bool,
    #[serde(rename = "showLikes")]
    pub show_likes: bool,
}

/// 创建分享响应：shareUrl 可能在顶层或 data 里（两种都兼容）。
#[derive(Debug, Clone, Deserialize)]
pub struct ShareUrlResp {
    #[serde(default)]
    pub code: Option<i64>,
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(rename = "shareUrl", default)]
    pub share_url: Option<String>,
    #[serde(default)]
    pub data: Option<ShareUrlData>,
}

impl ShareUrlResp {
    pub fn url(&self) -> Option<&str> {
        self.share_url
            .as_deref()
            .or_else(|| self.data.as_ref().and_then(|d| d.url.as_deref()))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ShareUrlData {
    #[serde(rename = "shareUrl", default)]
    pub url: Option<String>,
}

/// 我的分享列表里每条分享携带的文件条目（`fileList` 元素）。
/// 字段名与文件列表不同（这里恒为 `fileId`/`fileName`，没有 folder 变体），
/// 所以不复用 `ListItem`。
#[derive(Debug, Clone, Deserialize)]
pub struct ShareFile {
    #[serde(rename = "fileId", default)]
    pub file_id: i64,
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
    /// 单位 KB（同文件列表）
    #[serde(rename = "fileSize", default)]
    pub file_size: i64,
    #[serde(rename = "fileType", default)]
    pub file_type: i64,
    #[serde(rename = "fileDownloads", default)]
    pub file_downloads: i64,
    #[serde(rename = "updTime", default)]
    pub upd_time: Option<String>,
}

/// 我的分享的一行（`GET /proved/record/share/list`）。
#[derive(Debug, Clone, Deserialize)]
pub struct ShareItem {
    #[serde(rename = "shareId", default)]
    pub share_id: i64,
    #[serde(rename = "shareUrl", default)]
    pub share_url: Option<String>,
    /// 提取码，空串 = 无
    #[serde(default)]
    pub code: Option<String>,
    /// 有效期（天）：1 / 7 / 30 / 0=永久
    #[serde(default)]
    pub term: i64,
    #[serde(rename = "fileIds", default)]
    pub file_ids: Option<String>,
    #[serde(rename = "folderIds", default)]
    pub folder_ids: Option<String>,
    #[serde(rename = "addTime", default)]
    pub add_time: Option<String>,
    #[serde(rename = "updTime", default)]
    pub upd_time: Option<String>,
    #[serde(rename = "fileList", default)]
    pub file_list: Vec<ShareFile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ShareListResp {
    #[serde(default)]
    pub total: i64,
    #[serde(rename = "totalPage", default)]
    pub total_page: i64,
    #[serde(default)]
    pub list: Vec<ShareItem>,
}

// ---------- 操作记录 ----------

/// 最近打开 / 最近转存的一行（`/proved/record/open/list`、
/// `/proved/record/transfer/list`）。两个端点同一套字段。
#[derive(Debug, Clone, Deserialize)]
pub struct RecordItem {
    #[serde(rename = "fileId", default)]
    pub file_id: i64,
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
    /// 单位 KB（同文件列表）
    #[serde(rename = "fileSize", default)]
    pub file_size: i64,
    #[serde(rename = "fileType", default)]
    pub file_type: i64,
    /// 记录时间（打开时间 / 转存时间）
    #[serde(rename = "updTime", default)]
    pub upd_time: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecordListResp {
    #[serde(default)]
    pub total: i64,
    #[serde(rename = "totalPage", default)]
    pub total_page: i64,
    #[serde(default)]
    pub list: Vec<RecordItem>,
}
