import { useMemo } from "react";
import { Badge, Button, Progress, Space, Tag, Tooltip, Typography } from "antd";
import {
  ArrowDownOutlined,
  ArrowUpOutlined,
  CaretDownOutlined,
  CloseOutlined,
  PauseOutlined,
  PlayCircleOutlined,
  RedoOutlined,
  FolderOpenOutlined,
} from "@ant-design/icons";
import type { Task, TaskState } from "../api";
import { api } from "../api";
import { useStore } from "../store";
import { fmtSize, fmtSpeed } from "../format";

const stateMeta: Record<TaskState, { text: string; color: string }> = {
  queued: { text: "排队中", color: "default" },
  running: { text: "传输中", color: "processing" },
  paused: { text: "已暂停", color: "default" },
  done: { text: "完成", color: "success" },
  error: { text: "失败", color: "error" },
  cancelled: { text: "已取消", color: "warning" },
};


/*
  面板列表的滚动条不显示（overflow 仍是 auto，照样能滚滚轮/触摸板）。
  原因不是"不好看"：鼠标划过最后一列的按钮时，Tooltip 的定位元素会让内容
  宽度瞬时超出容器 → 出现横向滚动条 → 可用高度变小 → 竖向滚动条也跟着
  出现/消失，一路来回抖。把滚动条从布局里拿掉，抖动的源头就没了。
  项目没有 css 文件，这段随组件内联注入。
*/
const SCROLL_CSS = `
.qbz-transfer-scroll { scrollbar-width: none; -ms-overflow-style: none; }
.qbz-transfer-scroll::-webkit-scrollbar { width: 0; height: 0; display: none; }
`;

function fmtEta(seconds: number): string {
  if (!isFinite(seconds) || seconds <= 0) return "-";
  if (seconds < 60) return `${Math.ceil(seconds)} 秒`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} 分 ${Math.ceil(seconds % 60)} 秒`;
  return `${Math.floor(seconds / 3600)} 时 ${Math.floor((seconds % 3600) / 60)} 分`;
}

function TaskRow({ t }: { t: Task }) {
  const meta = stateMeta[t.state];
  const percent = t.size > 0 ? Math.min(99, Math.floor((t.transferred / t.size) * 100)) : t.state === "done" ? 100 : 0;
  const icon = t.kind === "up" ? <ArrowUpOutlined style={{ color: "#2f8af8" }} /> : <ArrowDownOutlined style={{ color: "#52c41a" }} />;

  const sizeText =
    t.state === "running" && t.size > 0
      ? `${fmtSize(t.transferred)} / ${fmtSize(t.size)}`
      : t.size > 0
        ? fmtSize(t.size)
        : "";

  return (
    <div style={{ padding: "6px 14px", borderBottom: "1px solid #f5f5f5" }}>
      {/*
        定宽列 + 右对齐：文件名弹性占满剩余宽度，其余各列宽度固定，
        这样不同状态的行（传输中/完成/已取消）里大小、速度、状态标签、
        操作按钮都落在同一条竖线上，右边不会留出一大片空白。
      */}
      <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
        {icon}
        <Typography.Text ellipsis={{ tooltip: t.name }} style={{ flex: 1, minWidth: 0 }}>
          {t.name}
        </Typography.Text>
        <span style={{ color: "#8c8c8c", fontSize: 12, width: 150, textAlign: "right", flexShrink: 0 }}>
          {sizeText}
        </span>
        <span style={{ color: "#2f8af8", fontSize: 12, width: 150, textAlign: "right", flexShrink: 0 }}>
          {t.state === "running"
            ? `${t.speedBps > 0 ? fmtSpeed(t.speedBps) : "…"}${
                t.speedBps > 0 && t.size > t.transferred
                  ? ` · 剩余 ${fmtEta((t.size - t.transferred) / t.speedBps)}`
                  : ""
              }`
            : ""}
        </span>
        <span style={{ width: 62, textAlign: "right", flexShrink: 0 }}>
          <Tag color={meta.color} style={{ marginInlineEnd: 0 }}>
            {meta.text}
          </Tag>
        </span>
        {/*
          操作列定宽：不同状态下按钮个数不同（最多三个：暂停/继续 + 取消 +
          打开文件夹/移除），定宽后按钮仍对齐同一条竖线。
          Space size 给到 4 且按钮不再用 size="small"：小号图标按钮点击区只有
          24px，几个挨在一起很容易点错邻居。
        */}
        <div style={{ width: 116, flexShrink: 0, display: "flex", justifyContent: "flex-end" }}>
          <Space size={4}>
            {/*
              暂停/继续只给下载：下载能发 Range 真续传；上传的分片状态不跨调用
              保留，"继续"其实是从头传——官方客户端上传也只有取消，不做更诚实。
            */}
            {t.kind === "down" && (t.state === "running" || t.state === "queued") && (
              <Tooltip title="暂停">
                <Button
                  type="text"
                  icon={<PauseOutlined />}
                  onClick={() => api.transferPause(t.id).catch(() => {})}
                />
              </Tooltip>
            )}
            {t.state === "paused" && (
              <Tooltip title="继续（断点续传）">
                <Button
                  type="text"
                  icon={<PlayCircleOutlined />}
                  onClick={() => api.transferResume(t.id).catch(() => {})}
                />
              </Tooltip>
            )}
            {(t.state === "running" || t.state === "queued" || t.state === "paused") && (
              <Tooltip title="取消">
                <Button
                  type="text"
                  icon={<CloseOutlined />}
                  onClick={() => api.transferCancel(t.id).catch(() => {})}
                />
              </Tooltip>
            )}
            {(t.state === "error" || t.state === "cancelled") && (
              <Tooltip title="重试">
                <Button
                  type="text"
                  icon={<RedoOutlined />}
                  onClick={() => api.transferRetry(t.id).catch(() => {})}
                />
              </Tooltip>
            )}
            {t.state === "done" && t.kind === "down" && (
              <Tooltip title="打开所在文件夹">
                <Button
                  type="text"
                  icon={<FolderOpenOutlined />}
                  onClick={() => api.revealInExplorer(t.localPath).catch(() => {})}
                />
              </Tooltip>
            )}
            {(t.state === "done" || t.state === "error" || t.state === "cancelled") && (
              <Tooltip title="从列表移除">
                <Button
                  type="text"
                  icon={<CloseOutlined />}
                  onClick={() => api.transferRemove(t.id).catch(() => {})}
                />
              </Tooltip>
            )}
          </Space>
        </div>
      </div>
      {(t.state === "running" || t.state === "done") && t.size > 0 && (
        <Progress
          percent={t.state === "done" ? 100 : percent}
          size="small"
          showInfo={false}
          style={{ margin: 0, height: 4 }}
        />
      )}
      {t.state === "error" && t.error && (
        <Typography.Paragraph type="danger" style={{ fontSize: 12, margin: "2px 0 0 24px" }} ellipsis={{ rows: 2 }}>
          {t.error}
        </Typography.Paragraph>
      )}
    </div>
  );
}

export default function TransferPanel() {
  const transfers = useStore((s) => s.transfers);
  const open = useStore((s) => s.transferOpen);
  const toggle = useStore((s) => s.toggleTransferPanel);

  // 上传/下载分别计数：不打开面板也能看出"在传什么、传几个"
  const { up, down, active } = useMemo(() => {
    let up = 0;
    let down = 0;
    for (const t of transfers) {
      if (t.state !== "running" && t.state !== "queued") continue;
      if (t.kind === "up") up++;
      else down++;
    }
    return { up, down, active: up + down };
  }, [transfers]);
  const hasError = useMemo(() => transfers.some((t) => t.state === "error"), [transfers]);

  if (!open) {
    const tip =
      active > 0
        ? `传输中：上传 ${up}、下载 ${down}`
        : hasError
          ? "传输列表（有失败任务）"
          : "传输列表";
    return (
      <div style={{ position: "fixed", right: 24, bottom: 24, display: "flex", alignItems: "center", gap: 8 }}>
        {/* 数量做成按钮左侧的独立胶囊，而不是压在图标角上：
            两位数也不会糊成一团，上传/下载分开更直观 */}
        {active > 0 && (
          <div
            style={{
              display: "flex",
              alignItems: "center",
              gap: 8,
              height: 28,
              padding: "0 10px",
              borderRadius: 14,
              background: "#fff",
              border: "1px solid #f0f0f0",
              boxShadow: "0 4px 14px rgba(0,0,0,.10)",
              fontSize: 12,
              lineHeight: 1,
            }}
          >
            {up > 0 && (
              <span style={{ color: "#2f8af8" }}>
                <ArrowUpOutlined /> {up}
              </span>
            )}
            {down > 0 && (
              <span style={{ color: "#52c41a" }}>
                <ArrowDownOutlined /> {down}
              </span>
            )}
          </div>
        )}
        <Tooltip title={tip}>
          <Badge dot={hasError} color="#cf1322" offset={[-4, 4]}>
            <Button
              shape="circle"
              size="large"
              style={{ boxShadow: "0 6px 20px rgba(0,0,0,.15)" }}
              icon={<SwapVerticalIcon />}
              onClick={() => toggle(true)}
            />
          </Badge>
        </Tooltip>
      </div>
    );
  }

  const ordered = [...transfers].reverse(); // 新任务在上

  return (
    <div
      style={{
        borderTop: "1px solid #f0f0f0",
        background: "#fff",
        height: 240,
        display: "flex",
        flexDirection: "column",
        flexShrink: 0,
      }}
    >
      <style>{SCROLL_CSS}</style>
      <div
        style={{
          display: "flex",
          alignItems: "center",
          gap: 10,
          padding: "8px 14px",
          borderBottom: "1px solid #f0f0f0",
        }}
      >
        <Typography.Text strong>传输列表</Typography.Text>
        {up > 0 && <Tag color="processing">上传 {up}</Tag>}
        {down > 0 && <Tag color="success">下载 {down}</Tag>}
        {hasError && <Tag color="error">有失败任务</Tag>}
        <span style={{ flex: 1 }} />
        {/* 已暂停不算"已结束"（引擎的 clear_finished 也不清它），否则按钮在
            只剩暂停任务时还亮着，点了却什么都不掉 */}
        {transfers.some(
          (t) => t.state !== "running" && t.state !== "queued" && t.state !== "paused",
        ) && (
          <Button
            type="text"
            size="small"
            onClick={() => api.transferClearFinished().catch(() => {})}
          >
            清除已结束
          </Button>
        )}
        <Button type="text" size="small" icon={<CaretDownOutlined />} onClick={() => toggle(false)} />
      </div>
      <div className="qbz-transfer-scroll" style={{ flex: 1, overflowY: "auto", overflowX: "hidden" }}>
        {ordered.length === 0 ? (
          <div style={{ color: "#bbb", textAlign: "center", paddingTop: 60 }}>暂无传输任务</div>
        ) : (
          ordered.map((t) => <TaskRow key={t.id} t={t} />)
        )}
      </div>
    </div>
  );
}

function SwapVerticalIcon() {
  // 两个箭头挤在 size="large" 的圆里：字号收到 14 并用 gap 2 代替原来的
  // 字面空格（一个空格 ≈ 5px，加上 18px 字号，整体宽度顶到圆的边缘上）。
  return (
    <span style={{ display: "inline-flex", alignItems: "center", gap: 2, fontSize: 14, color: "#2f8af8" }}>
      <ArrowUpOutlined />
      <ArrowDownOutlined style={{ color: "#52c41a" }} />
    </span>
  );
}
