//! 下载：`/unproved/file/redirect` 解析直链 → 流式落盘。

use std::path::Path;

use futures_util::StreamExt;
use reqwest::header::{LOCATION, ORIGIN, REFERER};
use reqwest::StatusCode;
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::client::{excerpt, QbIlanZouClient};
use crate::endpoints::paths;
use crate::error::{Error, Result};
use crate::sign;
use crate::types::RedirectResp;

/// 下载临时文件序号，保证同一进程内两个任务不会写同一个 `.part`。
static PART_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl QbIlanZouClient {
    /// 解析文件下载直链（不跟随重定向，取 302 Location 或 200 JSON 中的 url）。
    /// 200 JSON 的 code=-1/-2（登录态失效）按 proved_request 同款规则处理：
    /// 持 login_lock 重登一次并重放一次；在途期间凭据已变（logout/换号）
    /// 则不再重放，报过期让上层以新会话重发。
    pub async fn resolve_download_link(&self, file_id: i64) -> Result<String> {
        let creds0 = self.creds_value().await;
        let gen0 = self.token_gen_value();
        match self.resolve_download_link_once(file_id).await {
            Err(Error::TokenExpired { .. }) => {
                {
                    let _guard = self.login_guard().await;
                    if self.token_gen_value() == gen0 {
                        self.relogin().await?;
                    } else if self.creds_value().await != creds0 {
                        return Err(Error::TokenExpired { code: None });
                    }
                }
                // 重放放在锁外：重放链路要重新拉 userId（account_map→proved_request），
                // 再撞 TokenExpired 会抢 login_lock，tokio Mutex 不可重入 = 死锁。
                self.resolve_download_link_once(file_id).await
            }
            other => other,
        }
    }

    async fn resolve_download_link_once(&self, file_id: i64) -> Result<String> {
        self.ensure_uuid().await?;
        let user_id = self.user_id().await?;
        let token = self
            .token()
            .await
            .ok_or_else(|| Error::Other("未登录，无法解析下载直链".into()))?;

        let now = chrono::Utc::now().timestamp_millis();
        let uuid = self.uuid_value().await;
        // redirect 端点不带 extra 参数（否则 code=-1 参数缺失）
        let mut qs = self.common_params_inner(&uuid, Some(&token), now, false);
        for (k, v) in [
            ("enable", "1".to_string()),
            ("downloadId", sign::download_id_hex(file_id, &user_id)),
            ("auth", sign::download_auth_hex(file_id, now)),
        ] {
            qs.push('&');
            qs.push_str(k);
            qs.push('=');
            qs.push_str(&crate::client::enc(&v));
        }
        let unproved = format!("/{}", self.conf.unproved);
        let full = format!("{}{}{}?{}", self.conf.base, unproved, paths::FILE_REDIRECT, qs);

        let mut attempt = 0u32;
        loop {
            let resp = self
                .link
                .get(&full)
                .header(ORIGIN, &self.conf.site)
                .header(REFERER, format!("{}/", self.conf.site))
                .send()
                .await?;
            let status = resp.status();
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let body = resp.bytes().await?;
            let text = String::from_utf8_lossy(&body);

            if status == StatusCode::CONFLICT && text.contains("403") {
                if attempt == 0 {
                    attempt += 1;
                    continue;
                }
                return Err(Error::CdnChallenge);
            }
            if status.is_redirection() {
                return location.ok_or_else(|| {
                    Error::Other(format!("重定向缺少 Location: HTTP {status}"))
                });
            }
            if status == StatusCode::OK {
                let v: Value = serde_json::from_slice(&body).map_err(|_| {
                    Error::Other(format!("redirect 响应非 JSON: {}", excerpt(&text)))
                })?;
                let url: Option<String> = v
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        let parsed: std::result::Result<RedirectResp, _> =
                            serde_json::from_value(v.clone());
                        parsed.ok().and_then(|r| r.data.and_then(|d| d.url))
                    });
                if let Some(u) = url {
                    return Ok(u);
                }
                let code = v.get("code").and_then(Value::as_i64).unwrap_or(0);
                if code == -1 || code == -2 {
                    return Err(Error::TokenExpired { code: Some(code) });
                }
                let msg = v
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                return Err(Error::Api {
                    code,
                    msg: format!("redirect: {msg}"),
                });
            }
            // 5xx：服务端瞬时故障，与 do_request 同节奏隔 800ms 重试一次
            if status.is_server_error() && attempt == 0 {
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                continue;
            }
            return Err(Error::Other(format!(
                "redirect HTTP {status}: {}",
                excerpt(&text)
            )));
        }
    }

    /// 下载文件到本地路径，返回写入字节数。
    /// 先写**进程内唯一**的 `<目标>.<序号>.part` 临时文件，成功后原子改名——
    /// 取消/失败不残留半截文件，失败时也保留调用方已有的旧文件。
    /// 临时名必须唯一：固定用 `<目标>.part` 时，两个任务下到同一目标
    /// （重复点击下载、不同目录的同名文件）会交错写同一个临时文件，
    /// 两条任务最后都 rename 成功、UI 都显示"完成"，而文件内容是坏的（历史 bug）。
    /// - `progress`：每收到一个数据块回调（累计字节数）
    /// - `cancel`：置 true 后尽快中止（返回"已取消"错误）
    pub async fn download_file(
        &self,
        file_id: i64,
        out: &Path,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<u64> {
        self.download_inner(file_id, out, progress, cancel, None).await
    }

    /// 只取文件开头 `max_bytes` 字节（写完即断开连接）。
    /// 给"看一眼"的场景用：文本预览只显示前 256KB，却把 4MB 的文件整个拉下来，
    /// 剩下的流量和等待全是白费的。返回的文件是**截断的**，别当完整文件用。
    pub async fn download_head(&self, file_id: i64, out: &Path, max_bytes: u64) -> Result<u64> {
        self.download_inner(file_id, out, None, None, Some(max_bytes)).await
    }

    async fn download_inner(
        &self,
        file_id: i64,
        out: &Path,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        max_bytes: Option<u64>,
    ) -> Result<u64> {
        use std::sync::atomic::Ordering;
        let cancelled_now = || cancel.is_some_and(|f| f.load(Ordering::Relaxed));
        if cancelled_now() {
            return Err(Error::Cancelled);
        }

        // 解析直链是一次独立 HTTP 请求（link client 30s 超时），必须可取消——
        // 否则用户点"取消"后最长要等 30s 才真正停下。每 200ms 轮询一次取消标志，
        // future 被丢弃时在途请求随之中止。
        let url = {
            let fut = self.resolve_download_link(file_id);
            tokio::pin!(fut);
            loop {
                tokio::select! {
                    r = &mut fut => break r?,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                        if cancelled_now() {
                            return Err(Error::Cancelled);
                        }
                    }
                }
            }
        };
        let resp = self
            .dl
            .get(&url)
            .header(REFERER, format!("{}/", self.conf.site))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(Error::Other(format!(
                "下载 HTTP {status}: {}",
                excerpt(&text)
            )));
        }
        // 目标目录可能尚不存在（预览缓存目录、用户手输的下载路径），
        // 不建目录 File::create 会直接失败。
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }
        let tmp = std::path::PathBuf::from(format!(
            "{}.{}.part",
            out.display(),
            PART_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = tokio::fs::File::create(&tmp).await?;
        let mut stream = resp.bytes_stream();
        let mut total: u64 = 0;
        let mut err: Option<Error> = None;
        let mut cancelled = false;
        while let Some(chunk) = stream.next().await {
            if let Some(flag) = cancel {
                if flag.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
            }
            match chunk {
                Ok(b) => {
                    // 有上限时最后一块只写到上限为止，然后主动断流（drop stream）
                    let remain = max_bytes.map(|c| c.saturating_sub(total)).unwrap_or(u64::MAX);
                    let take = (b.len() as u64).min(remain) as usize;
                    if let Err(e) = file.write_all(&b[..take]).await {
                        err = Some(e.into());
                        break;
                    }
                    total += take as u64;
                    if let Some(cb) = progress {
                        cb(total);
                    }
                    if take < b.len() {
                        break;
                    }
                }
                Err(e) => {
                    err = Some(e.into());
                    break;
                }
            }
        }
        let _ = file.flush().await;
        if cancelled || err.is_some() {
            let _ = tokio::fs::remove_file(&tmp).await;
            if cancelled {
                return Err(Error::Cancelled);
            }
            return Err(err.unwrap());
        }
        // rename 失败（跨卷、目标被占用）同样不能留下 .part
        if let Err(e) = tokio::fs::rename(&tmp, out).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e.into());
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Conf;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
    async fn redirect_token_expired_triggers_relogin_and_replay() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;

        // 第一次 code=-1（登录态失效），重登后重放返回 302 直链
        Mock::given(method("GET"))
            .and(path("/unproved/file/redirect"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": -1, "msg": "过期"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/unproved/file/redirect"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "Location",
                "https://cdn.example.com/dl/f.zip?sign=abc",
            ))
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();
        let url = c.resolve_download_link(123).await.unwrap();
        assert_eq!(url, "https://cdn.example.com/dl/f.zip?sign=abc");
    }

    #[tokio::test]
    async fn redirect_5xx_retried_once() {
        let server = MockServer::start().await;
        mount_login_flow(&server).await;

        // 第一次 500（瞬时故障），800ms 后重试成功
        Mock::given(method("GET"))
            .and(path("/unproved/file/redirect"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/unproved/file/redirect"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "Location",
                "https://cdn.example.com/dl/f.zip?sign=abc",
            ))
            .mount(&server)
            .await;

        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();
        let url = c.resolve_download_link(123).await.unwrap();
        assert_eq!(url, "https://cdn.example.com/dl/f.zip?sign=abc");
    }
}
