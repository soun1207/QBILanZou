//! 优享版协议客户端：登录态、公共参数、single-flight 重登、CDN 质询处理。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::header::{ACCEPT_LANGUAGE, ORIGIN, REFERER};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio::sync::{Mutex, RwLock};

use crate::endpoints::{self, paths};
use crate::error::{Error, Result};
use crate::sign;
use crate::types::{AccountMap, AccountMapResp, ListResp, ListItem, LoginResp, UuidResp};

/// 自动翻页硬上限。服务端漏回 `totalPage` 或返回异常值时兜底，
/// 避免"进行中…"永不结束（按 100 条/页算，够 10 万个文件）。
const MAX_PAGES: i64 = 1000;

/// 分页端点的每页条数（list/recycle/search 三处共用）。
const PAGE_SIZE: i64 = 60;

/// 分页完整性判定：服务端漏回 `totalPage`（serde default 0）时
/// `page < total_page` 首轮即假，被截断的清单会被当成完整清单静默返回。
/// 仅"totalPage 缺失/异常且当页条目满页"才判疑似截断；
/// 正常空目录（0 条）与非满页（本来就是末页）不误报。
fn page_truncated(total_page: i64, page_len: usize) -> bool {
    total_page <= 0 && page_len as i64 >= PAGE_SIZE
}

/// 查询参数编码集：与官网控制台逐字节对齐——保留字母数字与 `-._~:` 字面量，
/// 其余转义（尤其 appToken 中的 `:` 和 `-` 不能被转义，服务端疑似未完全解码）。
const QUERY_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b':')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(crate) fn enc(v: &str) -> String {
    utf8_percent_encode(v, QUERY_SET).to_string()
}

pub(crate) fn excerpt(s: &str) -> String {
    let t: String = s.chars().take(240).collect();
    t.replace(['\n', '\r'], " ")
}

/// 打印 URL 前抹掉敏感查询参数的值。`ILZ_DEBUG_URL` 打的是完整请求 URL，
/// 里面带 `appToken`（会话凭证）——原样打到 stderr 就等于把会话贴进日志/终端记录里。
fn mask_secrets(url: &str) -> String {
    const SECRET_KEYS: &[&str] = &["appToken", "uuid", "password", "passwd"];
    let Some((head, qs)) = url.split_once('?') else {
        return url.to_string();
    };
    let masked: Vec<String> = qs
        .split('&')
        .map(|kv| match kv.split_once('=') {
            Some((k, _)) if SECRET_KEYS.contains(&k) => format!("{k}=***"),
            _ => kv.to_string(),
        })
        .collect();
    format!("{head}?{}", masked.join("&"))
}

/// 客户端配置。
#[derive(Debug, Clone)]
pub struct Conf {
    pub base: String,
    pub site: String,
    pub bucket: String,
    pub proved: String,
    pub unproved: String,
    pub dev_version: String,
    /// 七牛表单直传阈值（字节），超过走 resumable 分片。
    pub part_size: usize,
}

impl Default for Conf {
    fn default() -> Self {
        Self {
            base: endpoints::DEFAULT_BASE.to_string(),
            site: endpoints::SITE.to_string(),
            bucket: endpoints::BUCKET.to_string(),
            proved: endpoints::PROVED.to_string(),
            unproved: endpoints::UNPROVED.to_string(),
            dev_version: endpoints::DEV_VERSION.to_string(),
            part_size: endpoints::DEFAULT_PART_SIZE,
        }
    }
}

/// 本会话内缓存的一个账号会话（切号免密切回；仅内存，不落盘）。
#[derive(Clone)]
pub(crate) struct CachedSession {
    pub uuid: Option<String>,
    pub token: Option<String>,
    pub creds: Option<(String, String)>,
    pub user_id: Option<String>,
    pub account: Option<String>,
}

/// 优享版客户端。
pub struct QbIlanZouClient {
    pub(crate) conf: Conf,
    pub(crate) api: reqwest::Client,
    pub(crate) up: reqwest::Client,
    pub(crate) link: reqwest::Client,
    pub(crate) dl: reqwest::Client,
    uuid: RwLock<Option<String>>,
    token: RwLock<Option<String>>,
    token_gen: AtomicU64,
    login_lock: Mutex<()>,
    creds: RwLock<Option<(String, String)>>,
    user_id: RwLock<Option<String>>,
    account: RwLock<Option<String>>,
    /// 本会话内登录过的账号 → 会话快照
    sessions: RwLock<HashMap<String, CachedSession>>,
}

impl QbIlanZouClient {
    pub fn new(conf: Conf) -> Result<Self> {
        let ua = endpoints::USER_AGENT;
        // 单元测试走本机 mock 服务器：必须绕开系统代理，否则请求被代理拦成 502
        #[cfg(test)]
        fn test_no_proxy() -> reqwest::Proxy {
            reqwest::Proxy::custom(|_| Option::<reqwest::Url>::None)
        }
        let api = {
            let b = reqwest::Client::builder()
                .user_agent(ua)
                .timeout(std::time::Duration::from_secs(60));
            #[cfg(test)]
            let b = b.proxy(test_no_proxy());
            b.build()?
        };
        let up = {
            let b = reqwest::Client::builder()
                .user_agent(ua)
                .connect_timeout(std::time::Duration::from_secs(30))
                .timeout(std::time::Duration::from_secs(600));
            #[cfg(test)]
            let b = b.proxy(test_no_proxy());
            b.build()?
        };
        let link = {
            let b = reqwest::Client::builder()
                .user_agent(ua)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(30));
            #[cfg(test)]
            let b = b.proxy(test_no_proxy());
            b.build()?
        };
        // 下载专用：**不能**设总超时——reqwest 的 timeout 覆盖到响应体读完为止，
        // 大文件/慢速网络会在传输途中被硬切断（历史 bug：复用 up 的 600s 总超时，
        // 2GB 文件需全程 ≥3.4MB/s 才能完成）。只约束建连与"两个数据块之间的空闲"。
        let dl = {
            let b = reqwest::Client::builder()
                .user_agent(ua)
                .connect_timeout(std::time::Duration::from_secs(30))
                .read_timeout(std::time::Duration::from_secs(120));
            #[cfg(test)]
            let b = b.proxy(test_no_proxy());
            b.build()?
        };
        Ok(Self {
            conf,
            api,
            up,
            link,
            dl,
            uuid: RwLock::new(None),
            token: RwLock::new(None),
            token_gen: AtomicU64::new(0),
            login_lock: Mutex::new(()),
            creds: RwLock::new(None),
            user_id: RwLock::new(None),
            account: RwLock::new(None),
            sessions: RwLock::new(HashMap::new()),
        })
    }

    /// 把当前会话快照存入缓存（切号前调用，供切回时免密）。
    pub async fn stash_session(&self, username: &str) {
        let s = CachedSession {
            uuid: self.uuid.read().await.clone(),
            token: self.token.read().await.clone(),
            creds: self.creds.read().await.clone(),
            user_id: self.user_id.read().await.clone(),
            account: self.account.read().await.clone(),
        };
        self.sessions.write().await.insert(username.to_string(), s);
    }

    /// 恢复某账号的缓存会话；存在返回 true。
    /// 持 login_lock 批量写完再递增 token_gen：在途请求要么看到完整的旧会话、
    /// 要么看到完整的新会话，不会看到"半套"；gen 递增让旧 gen 的在途请求
    /// 在 proved_request 的重放前比对中失效。
    pub async fn restore_session(&self, username: &str) -> bool {
        let Some(s) = self.sessions.read().await.get(username).cloned() else {
            return false;
        };
        let _guard = self.login_lock.lock().await;
        *self.uuid.write().await = s.uuid;
        *self.token.write().await = s.token;
        *self.creds.write().await = s.creds;
        *self.user_id.write().await = s.user_id;
        *self.account.write().await = s.account;
        self.token_gen.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// 本会话是否缓存过该账号的会话。
    pub async fn has_session(&self, username: &str) -> bool {
        self.sessions.read().await.contains_key(username)
    }

    /// 丢弃某账号的缓存会话（退出登录时调用）。
    pub async fn drop_session(&self, username: &str) {
        self.sessions.write().await.remove(username);
    }

    /// 退出登录：清空**当前活动会话**的全部字段。
    /// `drop_session` 只删缓存快照，不清活动会话——只调它会让 token/凭据继续留在
    /// 内存里，后台 watcher 仍能以旧账号成功上传、甚至触发删除联动（历史 bug）。
    /// token_gen 递增：在途请求即使撞上 TokenExpired 也不会用旧凭据自动重登。
    /// 必须持 login_lock 再清理：不持锁的话，清理途中撞上 proved_request 的
    /// 自动重登，login_attempt 成功写回会把刚清掉的 token/creds 复活（会话复活）。
    pub async fn logout(&self) {
        let _guard = self.login_lock.lock().await;
        *self.token.write().await = None;
        *self.uuid.write().await = None;
        *self.creds.write().await = None;
        *self.user_id.write().await = None;
        *self.account.write().await = None;
        self.token_gen.fetch_add(1, Ordering::Relaxed);
    }

    // ---------- 公共参数 ----------

    pub(crate) fn common_params(&self, uuid: &str, token: Option<&str>, now_ms: i64) -> String {
        self.common_params_inner(uuid, token, now_ms, true)
    }

    /// `include_extra=false` 用于 `/unproved/file/redirect`：该端点对参数集严格，
    /// 多带 `extra=2` 会返回 `code=-1 参数缺失`（实测 2026-09）。
    pub(crate) fn common_params_inner(
        &self,
        uuid: &str,
        token: Option<&str>,
        now_ms: i64,
        include_extra: bool,
    ) -> String {
        let mut s = String::new();
        let push = |s: &mut String, k: &str, v: &str| {
            if !s.is_empty() {
                s.push('&');
            }
            s.push_str(k);
            s.push('=');
            s.push_str(&enc(v));
        };
        push(&mut s, "uuid", uuid);
        push(&mut s, "devType", endpoints::DEV_TYPE);
        push(&mut s, "devCode", uuid);
        push(&mut s, "devModel", endpoints::DEV_MODEL);
        push(&mut s, "devVersion", &self.conf.dev_version);
        push(&mut s, "appVersion", "");
        push(&mut s, "timestamp", &sign::timestamp_hex(now_ms));
        if let Some(t) = token {
            push(&mut s, "appToken", t);
        }
        if include_extra {
            push(&mut s, "extra", "2");
        }
        s
    }

    // ---------- 底层请求 ----------

    async fn do_request(
        &self,
        proved: bool,
        path: &str,
        method: Method,
        query: &[(&str, String)],
        json_body: Option<Value>,
    ) -> Result<Value> {
        let prefix = if proved {
            format!("/{}", self.conf.proved)
        } else {
            format!("/{}", self.conf.unproved)
        };
        let url = format!("{}{}{}", self.conf.base, prefix, path);
        let mut attempt = 0u32;
        loop {
            let uuid = self.uuid.read().await.clone().unwrap_or_default();
            let token = if proved {
                self.token.read().await.clone()
            } else {
                None
            };
            let now = chrono::Utc::now().timestamp_millis();
            let mut qs = self.common_params(&uuid, token.as_deref(), now);
            for (k, v) in query {
                qs.push('&');
                qs.push_str(k);
                qs.push('=');
                qs.push_str(&enc(v));
            }
            let full = format!("{url}?{qs}");
            if std::env::var("ILZ_DEBUG_URL").is_ok() {
                eprintln!("[ILZ] {method} {}", mask_secrets(&full));
            }
            let req = match method {
                Method::GET => self.api.get(&full),
                Method::POST => self.api.post(&full),
                m => return Err(Error::Other(format!("不支持的方法 {m}"))),
            };
            let req = req
                .header(ORIGIN, &self.conf.site)
                .header(REFERER, format!("{}/", self.conf.site))
                .header(ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
                .header("Accept", "application/json, text/plain, */*")
                .header("authorization", "Bearer");
            let req = if let Some(b) = &json_body {
                req.json(b)
            } else {
                req
            };
            let resp = req.send().await?;
            let status = resp.status();
            let body = resp.bytes().await?;
            let text = String::from_utf8_lossy(&body);

            // CDN 质询：409 + HTML 403 → 原样重试一次（本 client 未启用 cookie store，
            // 靠立即重试本身绕过边缘的偶发质询；仍失败则报 CdnChallenge）
            if status == reqwest::StatusCode::CONFLICT && text.contains("403") {
                if attempt == 0 {
                    attempt += 1;
                    continue;
                }
                return Err(Error::CdnChallenge);
            }
            if !status.is_success() {
                // 5xx（含 CDN 524 边缘超时）：服务端瞬时故障，隔 800ms 重试一次
                if status.is_server_error() && attempt == 0 {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    continue;
                }
                return Err(Error::Other(format!("HTTP {status}: {}", excerpt(&text))));
            }
            let v: Value = serde_json::from_str(text.trim())?;
            let code = v.get("code").and_then(Value::as_i64).unwrap_or_default();
            if code == 200 {
                return Ok(v);
            }
            if proved && (code == -1 || code == -2) {
                return Err(Error::TokenExpired { code: Some(code) });
            }
            return Err(Error::Api {
                code,
                msg: v
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }

    /// proved 请求 + single-flight 自动重登（每个请求最多重放一次）。
    async fn proved_request(
        &self,
        path: &str,
        method: Method,
        query: &[(&str, String)],
        json_body: Option<Value>,
    ) -> Result<Value> {
        let gen0 = self.token_gen.load(Ordering::Relaxed);
        let creds0 = self.creds.read().await.clone();
        match self
            .do_request(true, path, method.clone(), query, json_body.clone())
            .await
        {
            Err(Error::TokenExpired { .. }) => {
                {
                    let _guard = self.login_lock.lock().await;
                    if self.token_gen.load(Ordering::Relaxed) == gen0 {
                        self.relogin().await?;
                    } else if self.creds.read().await.clone() != creds0 {
                        // 在途期间换了会话（logout/换号/restore_session）：旧请求的
                        // 参数（文件/目录 id）对新账号无意义甚至危险，不重放，
                        // 报过期让上层以新会话重新发起。
                        return Err(Error::TokenExpired { code: None });
                    }
                    // gen 已变但凭据未变 = 并发请求已完成重登，直接落到重放。
                }
                // 重放放在锁外：锁内重放会阻塞其它请求的 single-flight 检查；
                // 且 download 的重放链路会重新拉 userId（account_map→proved_request），
                // 再撞 TokenExpired 要抢这把锁，tokio Mutex 不可重入 = 死锁。
                self.do_request(true, path, method, query, json_body).await
            }
            other => other,
        }
    }

    pub(crate) async fn unproved_request(
        &self,
        path: &str,
        method: Method,
        query: &[(&str, String)],
        json_body: Option<Value>,
    ) -> Result<Value> {
        self.do_request(false, path, method, query, json_body).await
    }

    pub(crate) async fn proved_json<T: DeserializeOwned>(
        &self,
        path: &str,
        method: Method,
        query: &[(&str, String)],
        json_body: Option<Value>,
    ) -> Result<T> {
        let v = self.proved_request(path, method, query, json_body).await?;
        Ok(serde_json::from_value(v)?)
    }

    /// 调试：返回原始 JSON 响应（不做结构解析），供 CLI 排查协议差异。
    pub async fn debug_raw(
        &self,
        proved: bool,
        path: &str,
        method: Method,
        query: Vec<(&str, String)>,
        json_body: Option<Value>,
    ) -> Result<Value> {
        if proved {
            self.proved_request(path, method, &query, json_body).await
        } else {
            self.unproved_request(path, method, &query, json_body).await
        }
    }

    // ---------- 认证 ----------

    /// 探测连通性并获取设备 uuid（无需账号）。
    pub async fn probe_uuid(&self) -> Result<String> {
        let v = self
            .unproved_request(paths::GET_UUID, Method::GET, &[], None)
            .await?;
        let uuid = v
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let parsed: std::result::Result<UuidResp, _> = serde_json::from_value(v.clone());
                parsed.ok().and_then(|r| r.uuid)
            })
            .ok_or_else(|| Error::Other(format!("getUuid 响应缺少 uuid: {}", excerpt(&v.to_string()))))?;
        *self.uuid.write().await = Some(uuid.clone());
        Ok(uuid)
    }

    pub(crate) async fn ensure_uuid(&self) -> Result<()> {
        if self.uuid.read().await.is_none() {
            self.probe_uuid().await?;
        }
        Ok(())
    }

    /// 内部访问器：当前 appToken（可能未登录 = None）。
    pub(crate) async fn token(&self) -> Option<String> {
        self.token.read().await.clone()
    }

    /// 内部访问器：设备 uuid（未初始化时为空串）。
    pub(crate) async fn uuid_value(&self) -> String {
        self.uuid.read().await.clone().unwrap_or_default()
    }

    /// 登录并加载账号信息。串行化：同一时刻只允许一个登录流程。
    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        {
            let _guard = self.login_lock.lock().await;
            self.login_inner(username, password, None).await?;
        }
        // account_map 走 proved_request，而 proved_request 撞到 TokenExpired 时
        // 会自己去抢 login_lock 重登。tokio 的 Mutex 不可重入 —— 在锁里调它，
        // 那一刻就是自己等自己，整个应用挂死。所以必须等 guard 先落地。
        // 代价是这中间可以插进另一次 login()：拿到的账号信息就是后登录那个账号的。
        // 上层（commands::auth_login）本来就是串行触发的，比起死锁这个代价可接受。
        self.account_map().await?;
        Ok(())
    }

    /// 执行登录（**调用方必须已持有 login_lock**）。
    /// 失败时回滚 uuid：probe_uuid 会就地覆盖设备 uuid，若随后登录失败而不回滚，
    /// 当前活动会话就变成"旧账号的 token + 新 uuid"，后续所有 proved 请求都作废。
    /// `expect_gen` 非空时写回前校验会话代数未变（自动重登用），变了则丢弃结果。
    async fn login_inner(&self, username: &str, password: &str, expect_gen: Option<u64>) -> Result<()> {
        let prev_uuid = self.uuid.read().await.clone();
        match self.login_attempt(username, password, expect_gen).await {
            Ok(()) => Ok(()),
            Err(e) => {
                *self.uuid.write().await = prev_uuid;
                Err(e)
            }
        }
    }

    async fn login_attempt(&self, username: &str, password: &str, expect_gen: Option<u64>) -> Result<()> {
        // 每次登录都取全新 uuid，不复用可能已被服务端绑定的旧会话。
        self.probe_uuid().await?;
        let body = json!({ "loginName": username, "loginPwd": password });
        let v = self
            .unproved_request(paths::LOGIN, Method::POST, &[], Some(body))
            .await?;
        let resp: LoginResp = serde_json::from_value(v)?;
        let token = resp
            .data
            .and_then(|d| d.app_token)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Other("登录响应缺少 appToken（账号或密码错误？）".into()))?;
        if let Some(g) = expect_gen {
            if self.token_gen.load(Ordering::Relaxed) != g {
                // 重登在途期间会话被 logout/restore_session 动过：本次结果属于
                // 旧上下文，写回会串号/复活会话——丢弃，报过期让上层重发。
                return Err(Error::TokenExpired { code: None });
            }
        }
        *self.token.write().await = Some(token);
        self.token_gen.fetch_add(1, Ordering::Relaxed);
        *self.creds.write().await = Some((username.to_string(), password.to_string()));
        // 换号成功：上一个账号缓存的 userId/account 必须作废，否则 upload 的
        // objectKey 会沿用旧账号目录（account_value 有缓存短路）。
        *self.user_id.write().await = None;
        *self.account.write().await = None;
        Ok(())
    }

    /// 自动重登（**仅在持有 login_lock 时调用**，不可再加锁）。
    /// download 的直链解析路径与 proved_request 共用本函数。
    pub(crate) async fn relogin(&self) -> Result<()> {
        let (u, p) = self
            .creds
            .read()
            .await
            .clone()
            .ok_or_else(|| Error::Other("无已保存凭据，无法自动重登".into()))?;
        let gen = self.token_gen.load(Ordering::Relaxed);
        self.login_inner(&u, &p, Some(gen)).await
    }

    /// 当前凭据快照（download 直链重登前的在途一致性比对用）。
    pub(crate) async fn creds_value(&self) -> Option<(String, String)> {
        self.creds.read().await.clone()
    }

    /// 会话代数（登录/恢复/注销都会递增）。
    pub(crate) fn token_gen_value(&self) -> u64 {
        self.token_gen.load(Ordering::Relaxed)
    }

    /// login_lock guard：download 的重登路径与 proved_request 共用同一把锁。
    pub(crate) async fn login_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.login_lock.lock().await
    }

    pub async fn is_logged_in(&self) -> bool {
        self.token.read().await.is_some()
    }

    /// 当前登录的账号名（手机号），未登录返回 None。
    pub async fn current_username(&self) -> Option<String> {
        self.creds.read().await.as_ref().map(|(u, _)| u.clone())
    }

    // ---------- 账号 ----------

    /// 拉取账号信息（并缓存 userId/account）。
    pub async fn account_map(&self) -> Result<AccountMap> {
        let v = self
            .proved_request(paths::ACCOUNT_MAP, Method::GET, &[], None)
            .await?;
        let resp: AccountMapResp = serde_json::from_value(v)?;
        let map = resp
            .map
            .ok_or_else(|| Error::Other("账号响应缺少 map".into()))?;
        // userId 缺失/为空时不写缓存：缓存 Some("") 会骗过 user_id() 的
        // "无缓存→拉取"短路，空 userId 一路流到 downloadId 签名才爆，
        // 报错离根因十万八千里。
        let uid = map.user_id_plain();
        if !uid.is_empty() {
            *self.user_id.write().await = Some(uid);
        }
        *self.account.write().await = Some(map.account_plain());
        Ok(map)
    }

    pub(crate) async fn user_id(&self) -> Result<String> {
        if self.user_id.read().await.is_none() {
            self.account_map().await?;
        }
        if let Some(uid) = self.user_id.read().await.clone() {
            return Ok(uid);
        }
        let who = self
            .creds
            .read()
            .await
            .as_ref()
            .map(|(u, _)| u.clone())
            .unwrap_or_else(|| "未登录".to_string());
        Err(Error::Other(format!(
            "账号 {who} 的账号信息缺少 userId（account/map 响应异常）"
        )))
    }

    /// 取 account 字段（七牛 objectKey 用），带缓存短路。
    /// 上传每个文件都要用它，直接调 account_map 会每文件多发一次网络请求。
    /// 登录/换号时 login_attempt 会清空缓存，不会串到旧账号。
    pub(crate) async fn account_value(&self) -> Result<String> {
        if self.account.read().await.is_none() {
            self.account_map().await?;
        }
        self.account
            .read()
            .await
            .clone()
            .ok_or_else(|| Error::Other("缺少 account".into()))
    }

    // ---------- 文件 ----------

    /// 列目录（单页，offset 从 1 开始）。
    pub async fn list_page(&self, folder_id: i64, offset: i64) -> Result<ListResp> {
        let q: Vec<(&str, String)> = vec![
            ("offset", offset.to_string()),
            ("limit", PAGE_SIZE.to_string()),
            ("folderId", folder_id.to_string()),
            ("type", "0".to_string()),
        ];
        self.proved_json(paths::FILE_LIST, Method::GET, &q, None)
            .await
    }

    /// 列目录（自动翻页）。
    pub async fn list_all(&self, folder_id: i64) -> Result<Vec<ListItem>> {
        let mut items = Vec::new();
        let mut page: i64 = 1;
        loop {
            let resp = self.list_page(folder_id, page).await?;
            let page_len = resp.list.len();
            // 用自己的页号判断，不用服务端回显的 offset：offset 带 serde default，
            // 服务端漏回该字段时恒为 0，`0 < total_page` 永真 → 死循环翻页。
            let has_more = page < resp.total_page && page < MAX_PAGES;
            items.extend(resp.list);
            if !has_more {
                if page_truncated(resp.total_page, page_len) {
                    return Err(Error::Other(format!(
                        "列目录结果不完整：服务端未返回 totalPage 且第 {page} 页已满 {page_len} 条，后续条目可能缺失"
                    )));
                }
                if page >= MAX_PAGES {
                    tracing::warn!("列目录翻页达到上限 {MAX_PAGES} 页，结果可能不完整");
                }
                break;
            }
            page += 1;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(items)
    }

    /// 新建文件夹，返回新目录 id。
    pub async fn mkdir(&self, parent_id: i64, name: &str) -> Result<i64> {
        let body = json!({
            "folderDesc": "",
            "folderId": parent_id,
            "folderName": name,
        });
        let resp: crate::types::FolderSaveResp = self
            .proved_json(paths::FOLDER_SAVE, Method::POST, &[], Some(body))
            .await?;
        resp.list
            .first()
            .map(|f| f.id)
            .ok_or_else(|| Error::Other("建目录响应缺少 id".into()))
    }

    /// 重命名文件。
    pub async fn rename_file(&self, file_id: i64, new_name: &str) -> Result<()> {
        let body = json!({ "fileDesc": "", "fileId": file_id, "fileName": new_name });
        self.proved_request(paths::FILE_EDIT, Method::POST, &[], Some(body))
            .await?;
        Ok(())
    }

    /// 重命名文件夹。
    pub async fn rename_folder(&self, folder_id: i64, new_name: &str) -> Result<()> {
        let body = json!({ "folderDesc": "", "folderId": folder_id, "folderName": new_name });
        self.proved_request(paths::FOLDER_EDIT, Method::POST, &[], Some(body))
            .await?;
        Ok(())
    }

    /// 移动到目标目录。
    pub async fn move_objects(
        &self,
        file_ids: &[i64],
        folder_ids: &[i64],
        target_id: i64,
    ) -> Result<()> {
        let body = json!({
            "fileIds": ids_joined(file_ids),
            "folderIds": ids_joined(folder_ids),
            "targetId": target_id,
        });
        self.proved_request(paths::FOLDER_MOVE, Method::POST, &[], Some(body))
            .await?;
        Ok(())
    }

    /// 删除（status=0 进回收站）。
    pub async fn delete(&self, file_ids: &[i64], folder_ids: &[i64]) -> Result<()> {
        let body = json!({
            "fileIds": ids_joined(file_ids),
            "folderIds": ids_joined(folder_ids),
            "status": 0,
        });
        self.proved_request(paths::FILE_DELETE, Method::POST, &[], Some(body))
            .await?;
        Ok(())
    }

    // ---------- 回收站（M2） ----------

    /// 回收站列表（单页，offset 从 1 开始）。
    pub async fn recycle_page(&self, offset: i64) -> Result<crate::types::ListResp> {
        let q: Vec<(&str, String)> = vec![
            ("offset", offset.to_string()),
            ("limit", PAGE_SIZE.to_string()),
        ];
        self.proved_json(paths::RECYCLE_LIST, Method::GET, &q, None)
            .await
    }

    /// 回收站列表（自动翻页）。
    pub async fn recycle_all(&self) -> Result<Vec<crate::types::ListItem>> {
        let mut items = Vec::new();
        let mut page: i64 = 1;
        loop {
            let resp = self.recycle_page(page).await?;
            let page_len = resp.list.len();
            let has_more = page < resp.total_page && page < MAX_PAGES;
            items.extend(resp.list);
            if !has_more {
                if page_truncated(resp.total_page, page_len) {
                    return Err(Error::Other(format!(
                        "回收站列表不完整：服务端未返回 totalPage 且第 {page} 页已满 {page_len} 条，后续条目可能缺失"
                    )));
                }
                if page >= MAX_PAGES {
                    tracing::warn!("回收站翻页达到上限 {MAX_PAGES} 页，结果可能不完整");
                }
                break;
            }
            page += 1;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(items)
    }

    /// 从回收站恢复（文件与目录 id 分列提交，与官网控制台一致）。
    pub async fn recycle_restore(&self, file_ids: &[i64], folder_ids: &[i64]) -> Result<()> {
        let body = json!({
            "fileIds": ids_joined(file_ids),
            "folderIds": ids_joined(folder_ids),
        });
        self.proved_request(paths::FILE_RESUME, Method::POST, &[], Some(body))
            .await?;
        Ok(())
    }

    /// 彻底删除回收站条目（status=-1）。
    pub async fn recycle_purge(&self, file_ids: &[i64], folder_ids: &[i64]) -> Result<()> {
        let body = json!({
            "fileIds": ids_joined(file_ids),
            "folderIds": ids_joined(folder_ids),
            "status": -1,
        });
        self.proved_request(paths::FILE_DELETE, Method::POST, &[], Some(body))
            .await?;
        Ok(())
    }

    /// 清空回收站：先以 -1 通配清文件，再按 id 循环清文件夹（一次点击全清）。
    pub async fn recycle_clear(&self) -> Result<()> {
        self.proved_request(
            paths::FILE_DELETE,
            Method::POST,
            &[],
            Some(json!({ "fileIds": "-1", "folderIds": "", "status": -1 })),
        )
        .await?;
        // 文件夹逐轮清理（服务端要求先清子项，最多 5 轮防死循环）。
        // 轮次耗尽仍有残留必须**报错**：静默 Ok 会让前端提示"回收站已清空"，
        // 而列表刷新后文件夹还在，用户只会以为是界面没刷新。
        for _ in 0..5 {
            let items = self.recycle_all().await?;
            let folder_ids: Vec<i64> = items
                .iter()
                .filter(|i| i.is_folder())
                .map(|i| i.id())
                .collect();
            if folder_ids.is_empty() {
                return Ok(());
            }
            self.recycle_purge(&[], &folder_ids).await?;
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
        let left = self
            .recycle_all()
            .await?
            .iter()
            .filter(|i| i.is_folder())
            .count();
        if left > 0 {
            return Err(Error::Other(format!(
                "回收站仍有 {left} 个文件夹未清空（嵌套层级过深），请再点一次清空"
            )));
        }
        Ok(())
    }

    // ---------- 搜索 / 分享（M2） ----------

    /// 全局搜索（单页）。`folder_id=0` 表示全盘。
    pub async fn search_page(
        &self,
        keyword: &str,
        folder_id: i64,
        offset: i64,
    ) -> Result<crate::types::ListResp> {
        let q: Vec<(&str, String)> = vec![
            ("offset", offset.to_string()),
            ("limit", PAGE_SIZE.to_string()),
            ("search", keyword.to_string()),
            ("folderId", folder_id.to_string()),
            ("type", "0".to_string()),
        ];
        self.proved_json(paths::SEARCH_LIST, Method::GET, &q, None)
            .await
    }

    /// 全局搜索（自动翻页）。
    pub async fn search_all(&self, keyword: &str, folder_id: i64) -> Result<Vec<crate::types::ListItem>> {
        let mut items = Vec::new();
        let mut page: i64 = 1;
        loop {
            let resp = self.search_page(keyword, folder_id, page).await?;
            let page_len = resp.list.len();
            let has_more = page < resp.total_page && page < MAX_PAGES;
            items.extend(resp.list);
            if !has_more {
                if page_truncated(resp.total_page, page_len) {
                    return Err(Error::Other(format!(
                        "搜索结果不完整：服务端未返回 totalPage 且第 {page} 页已满 {page_len} 条，后续条目可能缺失"
                    )));
                }
                if page >= MAX_PAGES {
                    tracing::warn!("搜索翻页达到上限 {MAX_PAGES} 页，结果可能不完整");
                }
                break;
            }
            page += 1;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(items)
    }

    /// 创建文件分享链接。`code` 传 4 位提取码或空串；`term_days`=1/7/30，0=永久。
    pub async fn share_create(&self, file_id: i64, code: &str, term_days: i64) -> Result<String> {
        self.share_save(None, &[file_id], &[], code, term_days).await
    }

    /// 分享的创建与编辑是同一个端点：`share_id=None` 建新的，
    /// `Some(id)` 就地改（term/提取码即时生效，shareUrl 不变——实测 2026-09-08）。
    /// 文件与文件夹分列提交，都用逗号拼接（与删除/恢复同一套约定）。
    pub async fn share_save(
        &self,
        share_id: Option<i64>,
        file_ids: &[i64],
        folder_ids: &[i64],
        code: &str,
        term_days: i64,
    ) -> Result<String> {
        let body = json!({
            "shareId": share_id.map(|i| i.to_string()).unwrap_or_default(),
            "fileIds": ids_joined(file_ids),
            "folderIds": ids_joined(folder_ids),
            "code": code,
            "amt": "",
            "term": term_days,
            "showRecommend": true,
            "showUpTime": true,
            "showDownloads": true,
            "showComments": true,
            "showStars": true,
            "showLikes": true,
        });
        let resp: crate::types::ShareUrlResp = self
            .proved_json(paths::SHARE_URL, Method::POST, &[], Some(body))
            .await?;
        resp.url()
            .map(str::to_string)
            .ok_or_else(|| Error::Other(format!("分享响应缺少 shareUrl: {:?}", resp.msg)))
    }

    /// 我的分享列表（自动翻页）。
    pub async fn share_list(&self) -> Result<Vec<crate::types::ShareItem>> {
        let mut items = Vec::new();
        let mut page: i64 = 1;
        loop {
            let q: Vec<(&str, String)> = vec![
                ("offset", page.to_string()),
                ("limit", PAGE_SIZE.to_string()),
            ];
            let resp: crate::types::ShareListResp = self
                .proved_json(paths::SHARE_LIST, Method::GET, &q, None)
                .await?;
            let page_len = resp.list.len();
            let has_more = page < resp.total_page && page < MAX_PAGES;
            items.extend(resp.list);
            if !has_more {
                if page_truncated(resp.total_page, page_len) {
                    return Err(Error::Other(format!(
                        "分享列表不完整：服务端未返回 totalPage 且第 {page} 页已满 {page_len} 条，后续条目可能缺失"
                    )));
                }
                break;
            }
            page += 1;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(items)
    }

    /// 取消分享（可批量）。body 是逗号拼接的 `shareIds`（实测 2026-09-08）。
    pub async fn share_cancel(&self, share_ids: &[i64]) -> Result<()> {
        if share_ids.is_empty() {
            return Ok(());
        }
        self.proved_request(
            paths::SHARE_CANCEL,
            Method::POST,
            &[],
            Some(json!({ "shareIds": ids_joined(share_ids) })),
        )
        .await?;
        Ok(())
    }

    // ---------- 操作记录（M4） ----------

    /// 最近打开 / 最近转存（自动翻页）。两个端点响应结构相同，共用一份实现。
    pub async fn record_list(&self, kind: RecordKind) -> Result<Vec<crate::types::RecordItem>> {
        let path = match kind {
            RecordKind::Open => paths::RECORD_OPEN_LIST,
            RecordKind::Transfer => paths::RECORD_TRANSFER_LIST,
        };
        let mut items = Vec::new();
        let mut page: i64 = 1;
        loop {
            let q: Vec<(&str, String)> = vec![
                ("offset", page.to_string()),
                ("limit", PAGE_SIZE.to_string()),
            ];
            let resp: crate::types::RecordListResp =
                self.proved_json(path, Method::GET, &q, None).await?;
            let page_len = resp.list.len();
            let has_more = page < resp.total_page && page < MAX_PAGES;
            items.extend(resp.list);
            if !has_more {
                if page_truncated(resp.total_page, page_len) {
                    return Err(Error::Other(format!(
                        "操作记录不完整：服务端未返回 totalPage 且第 {page} 页已满 {page_len} 条，后续条目可能缺失"
                    )));
                }
                break;
            }
            page += 1;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(items)
    }
}

/// 操作记录的两个页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    /// 最近打开
    Open,
    /// 最近转存
    Transfer,
}

fn ids_joined(ids: &[i64]) -> String {
    ids.iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn login_and_list_against_mock() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/unproved/getUuid"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 200, "msg": "成功", "uuid": "u-1"})),
            )
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/unproved/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 200, "data": {"appToken": "tk:abc"}})),
            )
            .mount(&server)
            .await;

        // appToken 必须保留字面量冒号
        Mock::given(method("GET"))
            .and(path("/proved/record/file/list"))
            .and(query_param("appToken", "tk:abc"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({
                    "code": 200, "offset": 1, "totalPage": 1, "total": 1,
                    "list": [{"fileType": 2, "folderId": 7, "folderName": "d"}]
                })),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/proved/user/account/map"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({
                    "code": 200,
                    "map": {"userId": "u1", "account": "acc1", "totalSize": 100}
                })),
            )
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        assert!(!c.is_logged_in().await);
        c.login("user", "pass").await.unwrap();
        assert!(c.is_logged_in().await);

        let items = c.list_all(0).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].is_folder());
        assert_eq!(items[0].name(), "d");
    }

    #[tokio::test]
    async fn token_expired_triggers_relogin() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/unproved/getUuid"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 200, "uuid": "u-1"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/unproved/login"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 200, "data": {"appToken": "t1"}})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/proved/user/account/map"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 200, "map": {"userId": "u1", "account": "a"}})),
            )
            .mount(&server)
            .await;

        // 第一次 code=-1（过期），之后都成功
        Mock::given(method("GET"))
            .and(path("/proved/record/file/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -1, "msg": "过期"
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/proved/record/file/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 200, "offset": 1, "totalPage": 1, "list": []
            })))
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();
        // 触发一次过期 → 应自动重登并重放成功
        let items = c.list_all(0).await.unwrap();
        assert!(items.is_empty());
    }

    #[test]
    fn page_truncated_predicate() {
        // totalPage 缺失/异常 + 当页满页 → 疑似被截断
        assert!(page_truncated(0, PAGE_SIZE as usize));
        assert!(page_truncated(-1, PAGE_SIZE as usize));
        // 正常空目录（0 条）、非满页（本来就是末页）、totalPage 正常 → 不误报
        assert!(!page_truncated(0, 0));
        assert!(!page_truncated(0, (PAGE_SIZE - 1) as usize));
        assert!(!page_truncated(2, PAGE_SIZE as usize));
    }

    /// 挂载登录三件套（getUuid / login / account map）。
    async fn mount_login_flow(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/unproved/getUuid"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 200, "uuid": "u-1"})),
            )
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/unproved/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 200, "data": {"appToken": "t1"}})),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/proved/user/account/map"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"code": 200, "map": {"userId": "u1", "account": "a"}}),
                ),
            )
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn list_all_missing_total_page_full_page_errors() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;

        // 服务端漏回 totalPage 且当页满（60 条）→ 疑似被截断，必须报错而非静默返回
        let items: Vec<Value> = (0..60)
            .map(|i| json!({"fileType": 1, "fileId": i, "fileName": format!("f{i}")}))
            .collect();
        Mock::given(method("GET"))
            .and(path("/proved/record/file/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 200, "offset": 1, "total": 600, "list": items
            })))
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();
        let err = c.list_all(0).await.unwrap_err();
        assert!(err.to_string().contains("不完整"), "unexpected: {err}");
    }

    #[tokio::test]
    async fn list_all_missing_total_page_short_page_ok() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;

        // 同样漏回 totalPage，但当页非满 → 就是末页，正常返回
        Mock::given(method("GET"))
            .and(path("/proved/record/file/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 200, "offset": 1, "total": 2,
                "list": [
                    {"fileType": 1, "fileId": 1, "fileName": "a"},
                    {"fileType": 1, "fileId": 2, "fileName": "b"}
                ]
            })))
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();
        let items = c.list_all(0).await.unwrap();
        assert_eq!(items.len(), 2);
    }

    #[tokio::test]
    async fn missing_user_id_errors_with_account_identity() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/unproved/getUuid"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 200, "uuid": "u-1"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/unproved/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 200, "data": {"appToken": "t1"}})),
            )
            .mount(&server)
            .await;
        // account/map 响应缺 userId
        Mock::given(method("GET"))
            .and(path("/proved/user/account/map"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": 200, "map": {"account": "a"}})),
            )
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("phone1", "pass").await.unwrap();
        // 空 userId 不得缓存为 Some("")：user_id() 必须报出带账号标识的明确错误
        let err = c.user_id().await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("phone1") && msg.contains("userId"), "unexpected: {msg}");
    }

    /// 分享的创建与编辑是同一个端点，靠 `shareId` 空/非空区分（实测 2026-09-08）。
    /// 这里锁住请求体形状：写错就会变成"编辑时又建了一条新分享"。
    #[tokio::test]
    async fn share_save_distinguishes_create_from_edit_by_share_id() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;
        Mock::given(method("POST"))
            .and(path("/proved/share/url"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"code": 200, "shareUrl": "https://www.ilanzou.com/s/X"}),
            ))
            .mount(&server)
            .await;

        let conf = Conf { base: server.uri(), ..Conf::default() };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();

        c.share_create(11, "", 7).await.unwrap();
        c.share_save(Some(99), &[11, 12], &[7], "1a2b", 30).await.unwrap();

        let reqs = server.received_requests().await.unwrap();
        let bodies: Vec<Value> = reqs
            .iter()
            .filter(|r| r.url.path() == "/proved/share/url")
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0]["shareId"], "", "新建时 shareId 必须是空串");
        assert_eq!(bodies[0]["fileIds"], "11");
        assert_eq!(bodies[1]["shareId"], "99", "编辑要带上被改的 shareId");
        assert_eq!(bodies[1]["fileIds"], "11,12", "多个 id 逗号拼接");
        assert_eq!(bodies[1]["folderIds"], "7", "文件夹也能分享");
        assert_eq!(bodies[1]["term"], 30);
        assert_eq!(bodies[1]["code"], "1a2b");
    }

    /// 取消分享的 body 是逗号拼接的 `shareIds`（实测）；空数组不该发请求。
    #[tokio::test]
    async fn share_cancel_joins_ids_and_skips_empty() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;
        Mock::given(method("POST"))
            .and(path("/proved/share/cancel"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 200})))
            .mount(&server)
            .await;

        let conf = Conf { base: server.uri(), ..Conf::default() };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();

        c.share_cancel(&[]).await.unwrap();
        c.share_cancel(&[1, 2, 3]).await.unwrap();

        let reqs = server.received_requests().await.unwrap();
        let bodies: Vec<Value> = reqs
            .iter()
            .filter(|r| r.url.path() == "/proved/share/cancel")
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect();
        assert_eq!(bodies.len(), 1, "空数组不发请求");
        assert_eq!(bodies[0]["shareIds"], "1,2,3");
    }

    /// 分享列表要解出嵌套的 fileList（文件名/大小/下载数都在里面，
    /// 顶层只有 fileIds 这一串 id）。
    #[tokio::test]
    async fn share_list_parses_nested_file_list() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;
        Mock::given(method("GET"))
            .and(path("/proved/record/share/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 200, "offset": 1, "total": 1, "totalPage": 1,
                "list": [{
                    "shareId": 4538150,
                    "shareUrl": "https://www.ilanzou.com/s/UTQ703bG",
                    "code": "", "term": 7, "fileIds": "39905057617", "folderIds": null,
                    "addTime": "2026-09-08 23:02:27",
                    "fileList": [{
                        "fileId": 39905057617_i64, "fileName": "a.rar", "fileSize": 127456,
                        "fileType": 1, "fileDownloads": 3, "updTime": "2026-09-08 23:00:59"
                    }]
                }]
            })))
            .mount(&server)
            .await;

        let conf = Conf { base: server.uri(), ..Conf::default() };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();

        let list = c.share_list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].share_id, 4538150);
        assert_eq!(list[0].term, 7);
        assert_eq!(list[0].file_list.len(), 1);
        assert_eq!(list[0].file_list[0].file_name.as_deref(), Some("a.rar"));
        assert_eq!(list[0].file_list[0].file_downloads, 3);
    }

    /// 最近打开与最近转存是两个端点、同一套字段：kind 必须选对路径。
    #[tokio::test]
    async fn record_list_routes_by_kind() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;
        for p in ["/proved/record/open/list", "/proved/record/transfer/list"] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": 200, "offset": 1, "total": 1, "totalPage": 1,
                    "list": [{
                        "fileId": 1, "fileName": p, "fileSize": 10, "fileType": 1,
                        "updTime": "2026-09-08 23:02:22"
                    }]
                })))
                .mount(&server)
                .await;
        }

        let conf = Conf { base: server.uri(), ..Conf::default() };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();

        let open = c.record_list(RecordKind::Open).await.unwrap();
        let tr = c.record_list(RecordKind::Transfer).await.unwrap();
        assert_eq!(open[0].file_name.as_deref(), Some("/proved/record/open/list"));
        assert_eq!(tr[0].file_name.as_deref(), Some("/proved/record/transfer/list"));
    }
}
