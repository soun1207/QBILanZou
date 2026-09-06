import { useMemo } from "react";
import { Button, Progress, Space, Tag, Tooltip, Typography } from "antd";
import {
  ArrowDownOutlined,
  ArrowUpOutlined,
  CaretDownOutlined,
  CloseOutlined,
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
  done: { text: "完成", color: "success" },
  error: { text: "失败", color: "error" },
  cancelled: { text: "已取消", color: "warning" },
};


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

  return (
    <div style={{ padding: "6px 14px", borderBottom: "1px solid #f5f5f5" }}>
      <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
        {icon}
        <Typography.Text ellipsis style={{ flex: 1, maxWidth: 420 }}>
          {t.name}
        </Typography.Text>
        <span style={{ color: "#8c8c8c", fontSize: 12 }}>
          {t.state === "running" && t.size > 0
            ? `${fmtSize(t.transferred)} / ${fmtSize(t.size)}`
            : t.state === "done" || (t.kind === "up" && t.state !== "queued")
              ? fmtSize(t.size)
              : ""}
        </span>
        {t.state === "running" && (
          <span style={{ color: "#2f8af8", fontSize: 12, minWidth: 130, textAlign: "right" }}>
            {t.speedBps > 0 ? fmtSpeed(t.speedBps) : "…"}
            {t.speedBps > 0 && t.size > t.transferred
              ? ` · 剩余 ${fmtEta((t.size - t.transferred) / t.speedBps)}`
              : ""}
          </span>
        )}
        <Tag color={meta.color} style={{ marginInlineEnd: 0 }}>
          {meta.text}
        </Tag>
        <Space size={0}>
          {(t.state === "running" || t.state === "queued") && (
            <Tooltip title="取消">
              <Button
                type="text"
                size="small"
                icon={<CloseOutlined />}
                onClick={() => api.transferCancel(t.id).catch(() => {})}
              />
            </Tooltip>
          )}
          {(t.state === "error" || t.state === "cancelled") && (
            <Tooltip title="重试">
              <Button
                type="text"
                size="small"
                icon={<RedoOutlined />}
                onClick={() => api.transferRetry(t.id).catch(() => {})}
              />
            </Tooltip>
          )}
          {t.state === "done" && t.kind === "down" && (
            <Tooltip title="打开所在文件夹">
              <Button
                type="text"
                size="small"
                icon={<FolderOpenOutlined />}
                onClick={() => api.revealInExplorer(t.localPath).catch(() => {})}
              />
            </Tooltip>
          )}
          {(t.state === "done" || t.state === "error" || t.state === "cancelled") && (
            <Tooltip title="从列表移除">
              <Button
                type="text"
                size="small"
                icon={<CloseOutlined />}
                onClick={() => api.transferRemove(t.id).catch(() => {})}
              />
            </Tooltip>
          )}
          {t.state === "error" && t.error && (
            <Tooltip title={t.error}>
              <Typography.Text type="danger" style={{ fontSize: 12 }}>
                详情
              </Typography.Text>
            </Tooltip>
          )}
        </Space>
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

  const active = useMemo(() => transfers.filter((t) => t.state === "running" || t.state === "queued").length, [transfers]);
  const hasError = useMemo(() => transfers.some((t) => t.state === "error"), [transfers]);

  if (!open) {
    return (
      <Tooltip title={`传输 ${active > 0 ? `(${active} 进行中)` : ""}`}>
        <Button
          shape="circle"
          size="large"
          style={{ position: "fixed", right: 24, bottom: 24, boxShadow: "0 6px 20px rgba(0,0,0,.15)" }}
          icon={
            <span style={{ position: "relative", display: "inline-flex" }}>
              <SwapVerticalIcon />
              {active > 0 && (
                <span
                  style={{
                    position: "absolute",
                    top: -6,
                    right: -8,
                    background: "#2f8af8",
                    color: "#fff",
                    borderRadius: 8,
                    fontSize: 10,
                    padding: "0 4px",
                    lineHeight: "14px",
                  }}
                >
                  {active}
                </span>
              )}
            </span>
          }
          onClick={() => toggle(true)}
        />
      </Tooltip>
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
        {active > 0 && <Tag color="processing">{active} 进行中</Tag>}
        {hasError && <Tag color="error">有失败任务</Tag>}
        <span style={{ flex: 1 }} />
        {transfers.some((t) => t.state !== "running" && t.state !== "queued") && (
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
      <div style={{ flex: 1, overflow: "auto" }}>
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
  return (
    <span style={{ fontSize: 18, color: "#2f8af8" }}>
      <ArrowUpOutlined /> <ArrowDownOutlined style={{ color: "#52c41a" }} />
    </span>
  );
}
