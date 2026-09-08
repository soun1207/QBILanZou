// 分享相关的共用小工具（FilesPage 的创建弹窗与 SharesView 的编辑弹窗共用）

export const TERM_OPTIONS = [
  { value: 1, label: "1 天" },
  { value: 7, label: "7 天" },
  { value: 30, label: "30 天" },
  { value: 0, label: "永久" },
];

/** 有效期天数 → 中文标签（列表里显示用） */
export function termLabel(term: number): string {
  return TERM_OPTIONS.find((o) => o.value === term)?.label ?? `${term} 天`;
}

/**
 * 4 位随机提取码。不用 `Math.random().toString(36).slice(2, 6)`：
 * 那个串长度不固定（尾部 0 会被省掉，极端情况下只有 1 位），
 * 生成出 1~3 位的码，分享链接会因提取码位数不对而打不开。
 * 字母表 32 个字符（去掉易混的 l/o/0/1），256 % 32 === 0，取模无偏。
 */
export function randomCode(): string {
  const ALPHABET = "abcdefghijkmnpqrstuvwxyz23456789";
  const buf = new Uint8Array(4);
  crypto.getRandomValues(buf);
  return Array.from(buf, (b) => ALPHABET[b % ALPHABET.length]).join("");
}

/** 带提取码的分享链接：官网前端的拼法（`?code=`），复制出去可直接打开 */
export function shareUrlWithCode(url: string, code: string): string {
  return code ? `${url}?code=${code}` : url;
}

export function copyText(text: string): Promise<void> {
  return navigator.clipboard.writeText(text);
}