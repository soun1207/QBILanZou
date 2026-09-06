//! 文件日志：rolling daily 写入 %APPDATA%\com.qbilanzou.desktop\logs\
//!
//! 写盘前统一给手机号打码。诊断日志里到处是 `登录成功(138xxxxxxxx)` 这类语句，
//! 而用户导出诊断包之前，这些文件已经在磁盘上躺了几个月——只在导出时打码，
//! 等于把明文手机号一直留在盘上。所以打码放在 writer 层，源头就不落明文。

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use tracing_subscriber::fmt::MakeWriter;

/// non_blocking writer 的 guard：存全局，退出路径（托盘"退出"）调 `flush()`
/// 显式 drop——直接 forget 的话缓冲区里最后几行日志会随进程一起消失（L20）。
static GUARD: Mutex<Option<tracing_appender::non_blocking::WorkerGuard>> = Mutex::new(None);

pub fn log_dir() -> PathBuf {
    match std::env::var("APPDATA") {
        Ok(base) if !base.trim().is_empty() => PathBuf::from(base)
            .join("com.qbilanzou.desktop")
            .join("logs"),
        // APPDATA 缺失的极端环境：退回当前目录（init 里会有 stderr 提示）
        _ => PathBuf::from(".").join("com.qbilanzou.desktop").join("logs"),
    }
}

/// 把中国大陆手机号（1[3-9] 开头的 11 位数字，前后非数字）打码为 `123****8901`。
pub fn mask_phones(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            let b = run.as_bytes();
            if run.len() == 11 && b[0] == b'1' && (b'3'..=b'9').contains(&b[1]) {
                out.push_str(&format!("{}****{}", &run[..3], &run[7..]));
            } else {
                out.push_str(&run);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// 打码后再转交给真正的 writer。
/// fmt 层是「整条事件格式化完一次性 write_all」，所以按 write 调用打码不会把
/// 一个号码劈成两半漏掉。非 UTF-8 的字节原样透传（正常路径不会出现）。
struct MaskWriter<W: Write>(W);

impl<W: Write> Write for MaskWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match std::str::from_utf8(buf) {
            Ok(s) => {
                self.0.write_all(mask_phones(s).as_bytes())?;
                Ok(buf.len())
            }
            Err(_) => self.0.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

struct Masking(tracing_appender::non_blocking::NonBlocking);

impl<'a> MakeWriter<'a> for Masking {
    type Writer = MaskWriter<tracing_appender::non_blocking::NonBlocking>;

    fn make_writer(&'a self) -> Self::Writer {
        MaskWriter(self.0.clone())
    }
}

pub fn init() {
    // 回退与失败都要在 stderr 留明确提示（L22）：日志没落盘时，
    // 静默降级会让排查变成"为什么 logs 目录是空的"。
    if std::env::var("APPDATA").map(|v| v.trim().is_empty()).unwrap_or(true) {
        eprintln!("警告：APPDATA 环境变量缺失，日志将写入当前目录下");
    }
    let mut dir = log_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("创建日志目录失败（{}）：{e}，改写到当前目录 ./logs", dir.display());
        dir = PathBuf::from(".").join("logs");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("当前目录下仍无法创建日志目录（{}）：{e}，日志将无法落盘", dir.display());
        }
    }
    let appender = tracing_appender::rolling::daily(&dir, "app.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    *crate::util::lock(&GUARD) = Some(guard);
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,qbilanzou_core=info".into()),
        )
        .with_ansi(false)
        .with_writer(Masking(writer))
        .init();
    tracing::info!("=== 应用启动 ===");
}

/// 退出前冲刷日志（L20）：drop guard 会阻塞等工作线程把缓冲区写完。
/// 进程退出的所有显式路径（如托盘"退出"）都要先调它。
pub fn flush() {
    drop(crate::util::lock(&GUARD).take());
}

#[cfg(test)]
mod tests {
    use super::mask_phones;

    #[test]
    fn masks_only_phone_shaped_runs() {
        assert_eq!(mask_phones("登录成功(13812345678)"), "登录成功(138****5678)");
        // 长度不对 / 号段不对 / 纯序号，都不动
        assert_eq!(mask_phones("1381234567"), "1381234567");
        assert_eq!(mask_phones("12812345678"), "12812345678");
        assert_eq!(mask_phones("任务 42 完成"), "任务 42 完成");
        // 前后有数字（更长的数字串，如 file_id）不算手机号
        assert_eq!(mask_phones("id=138123456789"), "id=138123456789");
    }
}
