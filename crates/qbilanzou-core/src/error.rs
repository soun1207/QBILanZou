//! 错误类型。

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    /// 网络层错误。不直接转储 reqwest::Error 本体：其 Display 带完整请求 URL，
    /// 下载签名直链会原样落进日志（签名即临时凭证）。只保留无 query 的 URL 摘要。
    #[error("网络错误: {url}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("接口返回错误 code={code}: {msg}")]
    Api { code: i64, msg: String },

    #[error("登录态失效(code={code:?})")]
    TokenExpired { code: Option<i64> },

    #[error("CDN 质询(409/403)，请稍后重试")]
    CdnChallenge,

    /// 协作式取消。文案保持"已取消"：上层（engine）靠该文案把任务归类为取消。
    #[error("已取消")]
    Cancelled,

    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON 解析错误: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Other(String),
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Http {
            url: url_without_query(e.url()),
            source: e,
        }
    }
}

/// URL 摘要：只留 scheme://host[:port]/path，剥掉 query/fragment。
fn url_without_query(url: Option<&reqwest::Url>) -> String {
    match url {
        Some(u) => {
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!(
                "{}://{}{}{}",
                u.scheme(),
                u.host_str().unwrap_or(""),
                port,
                u.path()
            )
        }
        None => "<url 已省略>".to_string(),
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_error_display_strips_query() {
        let url = reqwest::Url::parse("https://cdn.example.com/dl/file.zip?sign=SECRET&e=123").unwrap();
        assert_eq!(url_without_query(Some(&url)), "https://cdn.example.com/dl/file.zip");
        assert_eq!(url_without_query(None), "<url 已省略>");
    }

    #[test]
    fn cancelled_display_keeps_legacy_text() {
        assert_eq!(Error::Cancelled.to_string(), "已取消");
    }
}
