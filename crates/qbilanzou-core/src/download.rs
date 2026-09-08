//! 下载：`/unproved/file/redirect` 解析直链 → 流式落盘。

use std::path::Path;

use futures_util::StreamExt;
use reqwest::header::{CONTENT_RANGE, LOCATION, ORIGIN, RANGE, REFERER};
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

/// `download_with` 的可选项。字段多是因为下载有三种用法（整文件 / 只取头部 /
/// 续传），拆成独立函数会有大段重复；用结构体也避开 too_many_arguments。
#[derive(Default)]
pub struct DownloadOpts<'a> {
    /// 续传：已有的 `.part` 路径。断点偏移取该文件的**实际长度**，
    /// 不信任调用方记的字节数——两者不一致时以磁盘为准才不会拼出坏文件。
    pub part: Option<&'a Path>,
    /// 新建 `.part` 后立即回调其路径，供上层持久化（暂停后才找得回来）。
    pub on_part: Option<&'a (dyn Fn(&Path) + Send + Sync)>,
    /// 每收到一个数据块回调（**累计**字节数，含续传的起始偏移）。
    pub progress: Option<&'a (dyn Fn(u64) + Send + Sync)>,
    /// 置 true 后尽快中止（返回"已取消"错误）。
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    /// 中止时保留 `.part`（"暂停"用）。是**动态**标志而非 bool：暂停发生在
    /// 传输途中，开始时决定不了这一次停下来算暂停还是算取消。
    pub keep_part: Option<&'a std::sync::atomic::AtomicBool>,
    /// 只取开头这么多字节（预览用）。与 `part` 互斥——截断的文件不能当续传基础。
    pub max_bytes: Option<u64>,
}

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
        self.download_with(
            file_id,
            out,
            DownloadOpts {
                progress,
                cancel,
                ..Default::default()
            },
        )
        .await
    }

    /// 只取文件开头 `max_bytes` 字节（写完即断开连接）。
    /// 给"看一眼"的场景用：文本预览只显示前 256KB，却把 4MB 的文件整个拉下来，
    /// 剩下的流量和等待全是白费的。返回的文件是**截断的**，别当完整文件用。
    pub async fn download_head(&self, file_id: i64, out: &Path, max_bytes: u64) -> Result<u64> {
        self.download_with(
            file_id,
            out,
            DownloadOpts {
                max_bytes: Some(max_bytes),
                ..Default::default()
            },
        )
        .await
    }

    /// 带选项的下载：续传、保留 `.part`、进度、取消、头部截断。
    /// 三种用法共用一条实现，见 [`DownloadOpts`]。
    pub async fn download_with(
        &self,
        file_id: i64,
        out: &Path,
        opts: DownloadOpts<'_>,
    ) -> Result<u64> {
        self.download_inner(file_id, out, opts).await
    }

    async fn download_inner(
        &self,
        file_id: i64,
        out: &Path,
        opts: DownloadOpts<'_>,
    ) -> Result<u64> {
        use std::sync::atomic::Ordering;
        let DownloadOpts {
            part,
            on_part,
            progress,
            cancel,
            keep_part,
            max_bytes,
        } = opts;
        let cancelled_now = || cancel.is_some_and(|f| f.load(Ordering::Relaxed));
        if cancelled_now() {
            return Err(Error::Cancelled);
        }

        // 断点偏移取 .part 的**实际长度**：调用方记的字节数可能停在最后一次
        // 进度回调上（回调是节流的，比落盘少），照那个数续传会丢中间一段，
        // 而文件长度不变、看起来还"完成"了——坏文件比报错难发现得多。
        // 截断下载（max_bytes）永远不做续传：它的 .part 本来就不完整。
        let resume_from: u64 = match (part, max_bytes) {
            (Some(p), None) => tokio::fs::metadata(p).await.map(|m| m.len()).unwrap_or(0),
            _ => 0,
        };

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
        let mut req = self.dl.get(&url).header(REFERER, format!("{}/", self.conf.site));
        if resume_from > 0 {
            req = req.header(RANGE, format!("bytes={resume_from}-"));
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            // 416 = 请求的区间越界，通常是 .part 已经等于/超过完整长度
            // （上次其实传完了、或云端换了个更小的文件）。丢掉 .part 从头来，
            // 比把一个长度对不上的文件 rename 成成品安全。
            let text = resp.text().await.unwrap_or_default();
            return Err(Error::Other(format!(
                "下载 HTTP {status}: {}",
                excerpt(&text)
            )));
        }
        // 服务端认不认 Range 要看**它怎么答**，不能看我们怎么问：
        // 只有 206 + Content-Range 才是真续传，返 200 表示它无视了 Range、
        // 正在从头发整个文件。此时必须从 0 重写，否则新数据接在旧数据后面
        // = 一个长度翻倍的坏文件，而 UI 还会显示"完成"。
        let ranged = resume_from > 0
            && status == StatusCode::PARTIAL_CONTENT
            && resp.headers().contains_key(CONTENT_RANGE);
        if resume_from > 0 && !ranged {
            tracing::info!("服务端未接受 Range（HTTP {status}），本次从头下载");
        }

        // 目标目录可能尚不存在（预览缓存目录、用户手输的下载路径），
        // 不建目录 File::create 会直接失败。
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }
        let tmp = match part {
            Some(p) => p.to_path_buf(),
            None => std::path::PathBuf::from(format!(
                "{}.{}.part",
                out.display(),
                PART_SEQ.fetch_add(1, Ordering::Relaxed)
            )),
        };
        // 续传时以 append 打开；其余情况一律截断重建（含"问了 Range 但服务端没给"）
        let mut file = if ranged {
            tokio::fs::OpenOptions::new().append(true).open(&tmp).await?
        } else {
            tokio::fs::File::create(&tmp).await?
        };
        if let Some(cb) = on_part {
            cb(&tmp);
        }
        let mut stream = resp.bytes_stream();
        let mut total: u64 = if ranged { resume_from } else { 0 };
        let mut err: Option<Error> = None;
        let mut cancelled = false;
        if let Some(cb) = progress {
            cb(total);
        }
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
            // 暂停要把已传的字节留在 .part 里，下次接着传；真正的取消/出错
            // 仍然删干净，不给用户留半截文件。keep_part 是传输途中才置上的。
            let keep = cancelled && keep_part.is_some_and(|f| f.load(Ordering::Relaxed));
            if !keep {
                let _ = tokio::fs::remove_file(&tmp).await;
            }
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

    /// 直链指向 mock 服务器自己的 /cdn/f.bin，方便测下载体本身。
    async fn mount_redirect_to(server: &MockServer) {
        let target = format!("{}/cdn/f.bin", server.uri());
        Mock::given(method("GET"))
            .and(path("/unproved/file/redirect"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", target.as_str()))
            .mount(server)
            .await;
    }

    async fn logged_in(server: &MockServer) -> QbIlanZouClient {
        mount_login_flow(server).await;
        mount_redirect_to(server).await;
        let conf = Conf {
            base: server.uri(),
            ..Conf::default()
        };
        let c = QbIlanZouClient::new(conf).unwrap();
        c.login("user", "pass").await.unwrap();
        c
    }

    /// 续传正常路径：带着 4 字节的 .part 去下载，服务端答 206 + Content-Range，
    /// 剩余部分**追加**在后面，最终文件是完整的 8 字节。
    #[tokio::test]
    async fn resume_appends_when_server_honors_range() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cdn/f.bin"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 4-7/8")
                    .set_body_bytes(b"EFGH".to_vec()),
            )
            .mount(&server)
            .await;
        let c = logged_in(&server).await;

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = dir.path().join("f.bin.0.part");
        tokio::fs::write(&part, b"ABCD").await.unwrap();

        let n = c
            .download_with(
                1,
                &out,
                DownloadOpts {
                    part: Some(&part),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(n, 8, "返回值是完整字节数，含续传起点");
        assert_eq!(tokio::fs::read(&out).await.unwrap(), b"ABCDEFGH");
        assert!(!part.exists(), "成功后 .part 已改名");
    }

    /// 服务端**无视 Range 返 200**（整个文件从头发）时必须截断重写。
    /// 照续传路径追加的话会拼出一个长度翻倍的坏文件，而 UI 还显示"完成"。
    #[tokio::test]
    async fn resume_falls_back_to_full_when_server_ignores_range() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cdn/f.bin"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ABCDEFGH".to_vec()))
            .mount(&server)
            .await;
        let c = logged_in(&server).await;

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = dir.path().join("f.bin.0.part");
        tokio::fs::write(&part, b"ABCD").await.unwrap();

        let n = c
            .download_with(
                1,
                &out,
                DownloadOpts {
                    part: Some(&part),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(n, 8);
        assert_eq!(
            tokio::fs::read(&out).await.unwrap(),
            b"ABCDEFGH",
            "必须是完整内容，不是 ABCD+ABCDEFGH"
        );
    }

    /// 206 但**缺 Content-Range** 同样按"没接受 Range"处理：拿不到区间信息就
    /// 无法确认它从哪一字节开始发，追加是在赌。
    #[tokio::test]
    async fn resume_requires_content_range_header() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cdn/f.bin"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(b"ABCDEFGH".to_vec()))
            .mount(&server)
            .await;
        let c = logged_in(&server).await;

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = dir.path().join("f.bin.0.part");
        tokio::fs::write(&part, b"ABCD").await.unwrap();

        c.download_with(
            1,
            &out,
            DownloadOpts {
                part: Some(&part),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(tokio::fs::read(&out).await.unwrap(), b"ABCDEFGH");
    }

    /// 断点偏移取 .part 的**实际长度**，不信任调用方记的进度：
    /// 进度回调是节流的，比落盘少，照那个数续传会丢中间一段。
    /// 这里 .part 有 4 字节，就必须请求 bytes=4-。
    #[tokio::test]
    async fn resume_offset_comes_from_part_file_length() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cdn/f.bin"))
            .and(wiremock::matchers::header("Range", "bytes=4-"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 4-7/8")
                    .set_body_bytes(b"EFGH".to_vec()),
            )
            .mount(&server)
            .await;
        let c = logged_in(&server).await;

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = dir.path().join("f.bin.0.part");
        tokio::fs::write(&part, b"ABCD").await.unwrap();

        // Range 头不是 bytes=4- 的话 mock 不匹配，请求会 404 → 这里就会失败
        c.download_with(
            1,
            &out,
            DownloadOpts {
                part: Some(&part),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read(&out).await.unwrap(), b"ABCDEFGH");
    }

    /// 暂停（keep_part 已置位）保留 .part 供续传；普通取消删干净。
    #[tokio::test]
    async fn keep_part_flag_decides_whether_part_survives_cancel() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for (keep, should_exist) in [(true, true), (false, false)] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/cdn/f.bin"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ABCDEFGH".to_vec()))
                .mount(&server)
                .await;
            let c = logged_in(&server).await;

            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("f.bin");
            // 进度一来就取消：确保在流处理中途停下
            let cancel = AtomicBool::new(false);
            let keep_flag = AtomicBool::new(keep);
            let seen = std::sync::Mutex::new(Vec::<std::path::PathBuf>::new());
            let on_part = |p: &std::path::Path| seen.lock().unwrap().push(p.to_path_buf());
            let progress = |_n: u64| cancel.store(true, Ordering::Relaxed);

            let r = c
                .download_with(
                    1,
                    &out,
                    DownloadOpts {
                        on_part: Some(&on_part),
                        progress: Some(&progress),
                        cancel: Some(&cancel),
                        keep_part: Some(&keep_flag),
                        ..Default::default()
                    },
                )
                .await;
            assert!(matches!(r, Err(Error::Cancelled)), "应当以取消结束");

            let part = seen.lock().unwrap().first().cloned().expect("on_part 必须回调");
            assert_eq!(part.exists(), should_exist, "keep_part={keep} 时 .part 存留应为 {should_exist}");
            assert!(!out.exists(), "中止的下载不能产出成品文件");
        }
    }

    /// 截断下载（预览）永不续传：它的 .part 本来就不完整，
    /// 拿来当续传基础会产出一个中间缺一段的文件。
    #[tokio::test]
    async fn head_download_never_resumes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cdn/f.bin"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ABCDEFGH".to_vec()))
            .mount(&server)
            .await;
        let c = logged_in(&server).await;

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = dir.path().join("f.bin.0.part");
        tokio::fs::write(&part, b"ABCD").await.unwrap();

        let n = c
            .download_with(
                1,
                &out,
                DownloadOpts {
                    part: Some(&part),
                    max_bytes: Some(3),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(n, 3, "从 0 开始截断，不是从 .part 的 4 字节接着数");
        assert_eq!(tokio::fs::read(&out).await.unwrap(), b"ABC");
    }
}
