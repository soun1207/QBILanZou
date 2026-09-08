//! 全部端点与协议常量。接口变更时只改这里（必要时连带 types.rs）。
//!
//! 注意：域名与 devVersion 经官网控制台实测校准（2026-09）：
//! - `apix.ilanzou.com` + `devVersion=152` 才会返回真实列表；
//!   旧的 `apis.ilanzou.com` + `125` 组合（OpenList 现状）列表恒为空。
//! - 校准方法：浏览器登录 www.ilanzou.com/console 抓包比对。

pub const DEFAULT_BASE: &str = "https://apix.ilanzou.com";
pub const SITE: &str = "https://www.ilanzou.com";
pub const BUCKET: &str = "wpanstore-lanzou";
pub const QINIU_UPLOAD_HOST: &str = "https://upload.qiniup.com";

pub const UNPROVED: &str = "unproved";
pub const PROVED: &str = "proved";

pub const DEV_TYPE: &str = "6";
pub const DEV_MODEL: &str = "chrome";
pub const DEV_VERSION: &str = "152";
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";

/// 七牛分片上传的单片大小（≤ 该值走表单直传）。
pub const DEFAULT_PART_SIZE: usize = 8 * 1024 * 1024;

pub mod paths {
    pub const GET_UUID: &str = "/getUuid";
    pub const LOGIN: &str = "/login";
    pub const ACCOUNT_MAP: &str = "/user/account/map";
    pub const FILE_LIST: &str = "/record/file/list";
    pub const FOLDER_SAVE: &str = "/file/folder/save";
    pub const FOLDER_EDIT: &str = "/file/folder/edit";
    pub const FILE_EDIT: &str = "/file/edit";
    pub const FOLDER_MOVE: &str = "/file/folder/move";
    pub const FILE_DELETE: &str = "/file/delete";
    pub const GET_UP_TOKEN: &str = "/7n/getUpToken";
    pub const UPLOAD_RESULTS: &str = "/7n/results";
    pub const FILE_REDIRECT: &str = "/file/redirect";
    // M2
    pub const RECYCLE_LIST: &str = "/record/recycle/list";
    pub const FILE_RESUME: &str = "/file/resume";
    pub const SEARCH_LIST: &str = "/record/search/list";
    pub const SHARE_URL: &str = "/share/url";
    // M4：我的分享 / 操作记录
    pub const SHARE_LIST: &str = "/record/share/list";
    pub const SHARE_CANCEL: &str = "/share/cancel";
    pub const RECORD_OPEN_LIST: &str = "/record/open/list";
    pub const RECORD_TRANSFER_LIST: &str = "/record/transfer/list";
}
