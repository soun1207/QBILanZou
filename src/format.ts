// 展示层格式化。曾经三个组件各抄了一份 fmtSize，且对 0 的处理不一致
// （文件页返回 "-"、传输面板返回 "0 B"）——0 字节文件在文件页显示成 "-"，
// 与文件夹（同样是 "-"）没法区分。统一到这里，唯一真值。

/** 字节数 → 人类可读。0 显示为 "0 B"；"这行没有大小"的语义由调用方自己渲染 "-"。 */
export function fmtSize(bytes: number): string {
  if (!bytes || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

/** 字节/秒 → 人类可读。 */
export function fmtSpeed(bps: number): string {
  if (!bps || bps < 1024) return `${bps} B/s`;
  if (bps < 1024 * 1024) return `${(bps / 1024).toFixed(0)} KB/s`;
  return `${(bps / 1024 / 1024).toFixed(1)} MB/s`;
}
