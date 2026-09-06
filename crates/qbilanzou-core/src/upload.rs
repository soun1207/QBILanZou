//! 上传：MD5 秒传判定 → 七牛表单直传 / resumable 分片 → 结果确认。
//!
//! M0 说明：分片状态（uploadId/已传片）仅在单次调用内存中维持；
//! 跨会话断点续传的状态持久化在 M1 TransferEngine 落 SQLite 实现。

use std::path::Path;

/// 瞬时故障判定：CDN 5xx（524 边缘超时等）/ 网络层错误才值得重试。
/// 注意"上传结果确认超时"也算瞬时——那一步只是服务端最终一致还没到，
/// 重试会先走 MD5 秒传直接拿到 fileId，代价极低；不列进来会让一次
/// 已经成功上传的传输被判为失败（历史 bug：该文案不命中任何一个子串分支）。
fn is_transient(msg: &str) -> bool {
    msg.contains("HTTP 5")
        || msg.contains("网络错误")
        || msg.contains("timed out")
        || msg.contains("connection")
        || msg.contains("Connection")
        || msg.contains("上传结果确认超时")
}

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine;
use chrono::Datelike;
use md5::{Digest, Md5};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use crate::client::{excerpt, QbIlanZouClient};
use crate::endpoints::{paths, QINIU_UPLOAD_HOST};
use crate::error::{Error, Result};
use crate::types::{UploadResultResp, UploadTokenResp};

/// 上传结果。
#[derive(Debug, Clone)]
pub enum UploadOutcome {
    /// MD5 命中秒传，服务端直接建档。
    Rapid { file_id: i64 },
    /// 实际上传完成并确认。
    Uploaded { file_id: i64, md5: String },
}

/// 流式计算文件 MD5（hex 小写）。`cancel` 按块检查：大文件全量摘要要跑几分钟，
/// 不检查的话用户点了取消也要等算完才停。
pub async fn md5_file_hex(
    path: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String> {
    use std::sync::atomic::Ordering;
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(Error::Cancelled);
        }
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// 对象 key 去重序号：毫秒时间戳在并发上传时会撞（3 个 worker 同时起步），
/// 撞了就是两个文件写同一个七牛对象，后传的覆盖先传的。
static KEY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 生成七牛对象 key（保持官网控制台规则：路径分段 + 时间戳数字 + `.rar` 后缀）。
/// 时间戳后缀挂 4 位循环序号，整体仍是纯数字，不偏离控制台的命名形状。
pub fn qiniu_object_key(account: &str) -> String {
    let now = chrono::Local::now();
    let seq = KEY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 10_000;
    format!(
        "disk/{:04}/{:02}/{:02}/{}/{}{:04}.rar",
        now.year(),
        now.month(),
        now.day(),
        account,
        now.timestamp_millis(),
        seq
    )
}

/// /7n/results 的 tokenTime 参数：模拟 JS `Date.toString()` 风格。
/// 服务端对该字段宽松处理；时区名固定 CST（行为对齐观察到的控制台请求）。
fn js_token_time() -> String {
    let now = chrono::Local::now();
    let off = now.offset().local_minus_utc();
    let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
    format!(
        "{} GMT{}{:02}{:02} (CST)",
        now.format("%a %b %d %Y %H:%M:%S"),
        sign,
        a / 3600,
        (a % 3600) / 60
    )
}

impl QbIlanZouClient {
    /// 上传本地文件到指定目录。自动走：秒传判定 → 直传（≤8MB）或分片续传。
    pub async fn upload_file(&self, local: &Path, folder_id: i64) -> Result<UploadOutcome> {
        self.upload_file_opts(local, folder_id, None, None).await
    }

    /// 同上，带协作式取消：每个阶段边界与每个分片前检查 `cancel` 标志。
    /// `progress`：已上传字节回调（分片路径每片一报；直传路径开始/结束各一报）。
    pub async fn upload_file_opts(
        &self,
        local: &Path,
        folder_id: i64,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<UploadOutcome> {
        use std::sync::atomic::Ordering;
        let cancelled = |c: Option<&std::sync::atomic::AtomicBool>| {
            c.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false)
        };
        // 整体流程重试：CDN 524/网络抖动等瞬时故障（最多再试 2 次）。
        // MD5 每次重试都重算：重试窗口内文件可能已被改写，沿用首次摘要会被
        // 秒传误判（服务端按旧 MD5 建档，本地内容已对不上）。重试次数少，
        // 正确性优先于省一次全量摘要。
        let mut attempt = 0u32;
        loop {
            if cancelled(cancel) {
                return Err(Error::Cancelled);
            }
            let md5_hex = md5_file_hex(local, cancel).await?;
            match self
                .upload_once(local, folder_id, &md5_hex, cancel, progress)
                .await
            {
                Ok(o) => return Ok(o),
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("已取消") || cancelled(cancel) {
                        return Err(e);
                    }
                    if attempt < 2 && is_transient(&msg) {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(
                            if attempt == 1 { 1000 } else { 3000 },
                        ))
                        .await;
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }

    async fn upload_once(
        &self,
        local: &Path,
        folder_id: i64,
        md5_hex: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<UploadOutcome> {
        use std::sync::atomic::Ordering;
        let cancelled = |c: Option<&std::sync::atomic::AtomicBool>| {
            c.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false)
        };
        let file_name = local
            .file_name()
            .ok_or_else(|| Error::Other(format!("路径缺少文件名: {}", local.display())))?
            .to_string_lossy()
            .to_string();
        let meta = tokio::fs::metadata(local).await?;
        let size = meta.len();
        if cancelled(cancel) {
            return Err(Error::Cancelled);
        }
        let size_kib = size.div_ceil(1024).max(1) as i64;

        // 1) 取上传令牌 / 秒传判定
        let token_resp = self
            .get_up_token(&file_name, size_kib, folder_id, md5_hex)
            .await?;
        if token_resp.up_token.as_deref() == Some("-1") {
            let map = token_resp
                .map
                .ok_or_else(|| Error::Other("秒传响应缺少 map".into()))?;
            return Ok(UploadOutcome::Rapid {
                file_id: map.file_id,
            });
        }
        let up_token = token_resp
            .up_token
            .ok_or_else(|| Error::Other("getUpToken 响应缺少 upToken".into()))?;
        if cancelled(cancel) {
            return Err(Error::Cancelled);
        }

        // 2) 上传到七牛（account 走缓存访问器，不必每个文件都发一次请求）
        let account = self.account_value().await?;
        let key = qiniu_object_key(&account);
        let ticket = if size as usize <= self.conf.part_size {
            self.qiniu_form_upload(local, &key, &up_token, &file_name, progress)
                .await?
        } else {
            self.qiniu_resumable_upload(local, &key, &up_token, &file_name, cancel, progress)
                .await?
        };
        if cancelled(cancel) {
            return Err(Error::Cancelled);
        }

        // 3) 结果确认
        let file_id = self.poll_upload_result_cancellable(&ticket, cancel).await?;
        Ok(UploadOutcome::Uploaded {
            file_id,
            md5: md5_hex.to_string(),
        })
    }

    async fn get_up_token(
        &self,
        file_name: &str,
        size_kib: i64,
        folder_id: i64,
        md5_hex: &str,
    ) -> Result<UploadTokenResp> {
        let body = json!({
            "fileId": "",
            "fileName": file_name,
            "fileSize": size_kib,
            "folderId": folder_id,
            "md5": md5_hex,
            "type": 1,
        });
        self.proved_json(paths::GET_UP_TOKEN, reqwest::Method::POST, &[], Some(body))
            .await
    }

    async fn qiniu_form_upload(
        &self,
        local: &Path,
        key: &str,
        up_token: &str,
        name: &str,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<String> {
        // 流式读，不把整个文件装进内存。当前只有 ≤ part_size(8MB) 的文件走这条路，
        // 全量 read 也扛得住；但那是个没人守着的隐式约束——把 DEFAULT_PART_SIZE
        // 调大一档，这里就变成"一个任务吃掉一个文件那么多内存"。
        let total = tokio::fs::metadata(local).await?.len();
        if let Some(p) = progress {
            p(0);
        }
        let file = tokio::fs::File::open(local).await?;
        let stream = futures_util::stream::unfold(Some(file), |state| async move {
            let mut f = state?;
            let mut buf = vec![0u8; 64 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<Vec<u8>, std::io::Error>(buf), Some(f)))
                }
                // 出错就把错误交给 body（reqwest 会中止请求），状态置空防止再读
                Err(e) => Some((Err(e), None)),
            }
        });
        // 必须带 Content-Length：七牛表单直传不接受 chunked 的文件字段
        let file_part =
            reqwest::multipart::Part::stream_with_length(reqwest::Body::wrap_stream(stream), total)
                .file_name(name.to_string());
        let form = reqwest::multipart::Form::new()
            .text("token", up_token.to_string())
            .text("key", key.to_string())
            .text("fname", name.to_string())
            .part("file", file_part);
        let resp = self.up.post(QINIU_UPLOAD_HOST).multipart(form).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(Error::Other(format!(
                "七牛直传失败 HTTP {status}: {}",
                excerpt(&text)
            )));
        }
        // 100% 进度只在服务端确认成功后报：先报满再报错，UI 会闪一下"完成"又变失败
        if let Some(p) = progress {
            p(total);
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| Error::Other(format!("七牛直传响应非 JSON: {}", excerpt(&text))))?;
        v.get("token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Error::Other(format!("七牛直传响应缺少 token: {}", excerpt(&text))))
    }

    async fn qiniu_resumable_upload(
        &self,
        local: &Path,
        key: &str,
        up_token: &str,
        name: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<String> {
        use std::sync::atomic::Ordering;
        let cancelled = |c: Option<&std::sync::atomic::AtomicBool>| {
            c.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false)
        };
        let key_b64 = URL_SAFE.encode(key.as_bytes());
        let base = format!(
            "{}/buckets/{}/objects/{}",
            QINIU_UPLOAD_HOST, self.conf.bucket, key_b64
        );
        let auth = format!("UpToken {up_token}");

        // init
        let resp = self
            .up
            .post(format!("{base}/uploads"))
            .header(AUTHORIZATION, &auth)
            .header(CONTENT_TYPE, "application/json")
            .send()
            .await?;
        let init = qiniu_json(resp, "init").await?;
        let upload_id = init["uploadId"]
            .as_str()
            .ok_or_else(|| Error::Other(format!("七牛 init 缺少 uploadId: {}", init)))?
            .to_string();

        // parts（1 起始）；单片网络失败重试 ×3，期间已传分片不重传（断点续传）
        let mut f = tokio::fs::File::open(local).await?;
        let part_size = self.conf.part_size;
        let mut buf = vec![0u8; part_size];
        let mut part_no: u32 = 1;
        let mut parts: Vec<Value> = Vec::new();
        let mut done: u64 = 0;
        loop {
            if cancelled(cancel) {
                return Err(Error::Cancelled);
            }
            // 填满一片再发：File::read 允许短读，短读会造出一个"中间小片"，
            // 而七牛只准末片小于 part_size。
            let mut n = 0usize;
            while n < part_size {
                let r = f.read(&mut buf[n..]).await?;
                if r == 0 {
                    break;
                }
                n += r;
            }
            if n == 0 {
                break;
            }
            // Bytes 而不是 Vec：重试要把同一片再发一遍，Vec 每次 clone 都是
            // 一次 8MB 拷贝，Bytes::clone 只加引用计数。
            let chunk = bytes::Bytes::copy_from_slice(&buf[..n]);
            let url = format!("{base}/uploads/{upload_id}/{part_no}");
            let mut etag: Option<String> = None;
            let mut last_err: Option<Error> = None;
            for attempt in 0..3 {
                if attempt > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
                }
                let resp = self
                    .up
                    .put(&url)
                    .header(AUTHORIZATION, &auth)
                    .body(chunk.clone())
                    .send()
                    .await;
                match resp {
                    Ok(r) => match qiniu_json(r, &format!("part {part_no}")).await {
                        Ok(v) => {
                            // 200 但缺 etag 不能当成功：带空 etag 的 complete 会被
                            // 七牛拒掉。按可重试错误处理，三次都缺才报错。
                            match v["etag"].as_str().filter(|e| !e.is_empty()) {
                                Some(e) => {
                                    etag = Some(e.to_string());
                                    break;
                                }
                                None => {
                                    last_err = Some(Error::Other(format!(
                                        "七牛 part {part_no} 响应缺少 etag: {v}"
                                    )));
                                }
                            }
                        }
                        Err(e) => last_err = Some(e),
                    },
                    Err(e) => last_err = Some(e.into()),
                }
            }
            let etag = etag.ok_or_else(|| {
                last_err.unwrap_or_else(|| Error::Other(format!("七牛 part {part_no} 缺少 etag")))
            })?;
            parts.push(json!({"partNumber": part_no, "etag": etag}));
            part_no += 1;
            done += n as u64;
            if let Some(p) = progress {
                p(done);
            }
        }
        if parts.is_empty() {
            return Err(Error::Other("空文件不应走分片路径".into()));
        }

        // complete
        let body = json!({ "parts": parts, "fname": name });
        let resp = self
            .up
            .post(format!("{base}/uploads/{upload_id}"))
            .header(AUTHORIZATION, &auth)
            .json(&body)
            .send()
            .await?;
        let done = qiniu_json(resp, "complete").await?;
        done["token"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Other(format!("七牛 complete 缺少 token: {done}")))
    }

    /// 轮询 /7n/results 确认建档（服务端最终一致，1s 间隔 × 10），带协作式取消。
    pub async fn poll_upload_result_cancellable(
        &self,
        ticket: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<i64> {
        use std::sync::atomic::Ordering;
        let q: Vec<(&str, String)> = vec![
            ("tokenList", ticket.to_string()),
            ("tokenTime", js_token_time()),
        ];
        for _ in 0..10 {
            if let Some(f) = cancel {
                if f.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
            }
            let v = self
                .unproved_request(paths::UPLOAD_RESULTS, reqwest::Method::POST, &q, None)
                .await?;
            let resp: UploadResultResp = serde_json::from_value(v)?;
            if let Some(item) = resp.list.first() {
                if item.status == 1 {
                    return Ok(item.file_id);
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        Err(Error::Other("上传结果确认超时（服务端最终一致延迟）".into()))
    }
}

async fn qiniu_json(resp: reqwest::Response, stage: &str) -> Result<Value> {
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(Error::Other(format!(
            "七牛 {stage} 失败 HTTP {status}: {}",
            excerpt(&text)
        )));
    }
    serde_json::from_str(&text)
        .map_err(|_| Error::Other(format!("七牛 {stage} 响应非 JSON: {}", excerpt(&text))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn md5_file_hex_matches_known_digest() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        tokio::fs::write(&p, b"hello world").await.unwrap();
        let got = md5_file_hex(&p, None).await.unwrap();
        assert_eq!(got, "5eb63bbbe01eeed093cb22bb8f5acdc3");
    }

    #[tokio::test]
    async fn md5_file_hex_honors_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        tokio::fs::write(&p, vec![7u8; 4 * 1024 * 1024]).await.unwrap();
        let flag = AtomicBool::new(true);
        let err = md5_file_hex(&p, Some(&flag)).await.unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        // 文案必须保持"已取消"：上层 engine 靠它把任务归类为取消而非失败
        assert_eq!(err.to_string(), "已取消");
    }
}
