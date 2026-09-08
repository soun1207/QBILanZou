// 我的分享：分享历史 / 编辑链接 / 取消链接 / 复制链接 / 清空失效链接
import { useCallback, useEffect, useState } from "react";
import {
  App as AntApp,
  Button,
  Empty,
  Input,
  message,
  Modal,
  Space,
  Spin,
  Table,
  Tag,
  Tooltip,
  Typography,
} from "antd";
import {
  CloseOutlined,
  CopyOutlined,
  DeleteOutlined,
  EditOutlined,
  ClearOutlined,
  ReloadOutlined,
} from "@ant-design/icons";
import { api, ShareNode } from "../api";
import { fmtSize } from "../format";
import { copyText, randomCode, shareUrlWithCode, termLabel, TERM_OPTIONS } from "../share";

/**
 * 编辑分享。用的是创建分享同一个端点（带上非空 shareId 即为就地修改，
 * shareUrl 不变）。fileIds/folderIds 必须原样回传——端点是"整体保存"，
 * 漏传等于把这条分享的内容清空。
 */
function EditModal({ target, onDone }: { target: ShareNode | null; onDone: (ok: boolean) => void }) {
  const [term, setTerm] = useState(7);
  const [code, setCode] = useState("");
  const [useCode, setUseCode] = useState(false);
  const [loading, setLoading] = useState(false);

  // 打开时把当前值填进去：编辑框显示的必须是这条分享现在的设置，
  // 不是上一次编辑别的分享留下的残值。
  useEffect(() => {
    if (!target) return;
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setTerm(target.term);
    setCode(target.code);
    setUseCode(!!target.code);
  }, [target]);

  const submit = async () => {
    if (!target) return;
    const c = useCode ? code.trim() : "";
    if (useCode && c.length !== 4) {
      void message.error("提取码需为 4 位");
      return;
    }
    setLoading(true);
    try {
      await api.shareEdit(target.shareId, target.fileIds, target.folderIds, c, term);
      void message.success("已保存");
      onDone(true);
    } catch (e) {
      void message.error(`保存失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  };

  return (
    <Modal
      title={`编辑「${target?.name ?? ""}」的分享`}
      open={!!target}
      onCancel={() => onDone(false)}
      footer={null}
      width={460}
      destroyOnHidden
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
        <div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            有效期（从现在重新计算）
          </Typography.Text>
          <div style={{ marginTop: 4 }}>
            {TERM_OPTIONS.map((o) => (
              <Button
                key={o.value}
                size="small"
                type={term === o.value ? "primary" : "default"}
                style={{ marginRight: 8 }}
                onClick={() => setTerm(o.value)}
              >
                {o.label}
              </Button>
            ))}
          </div>
        </div>
        <div>
          {useCode ? (
            <Space>
              <Input
                maxLength={4}
                style={{ width: 120 }}
                placeholder="提取码"
                value={code}
                onChange={(e) => setCode(e.target.value)}
              />
              <Button size="small" onClick={() => setUseCode(false)}>
                不使用提取码
              </Button>
            </Space>
          ) : (
            <Button
              size="small"
              onClick={() => {
                setCode(randomCode());
                setUseCode(true);
              }}
            >
              添加提取码
            </Button>
          )}
        </div>
        <Button type="primary" loading={loading} onClick={submit} block>
          保存
        </Button>
      </div>
    </Modal>
  );
}

export default function SharesView() {
  const { modal } = AntApp.useApp();
  const [items, setItems] = useState<ShareNode[]>([]);
  const [loading, setLoading] = useState(false);
  const [selected, setSelected] = useState<React.Key[]>([]);
  const [editing, setEditing] = useState<ShareNode | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setItems(await api.shareList());
    } catch (e) {
      void message.error(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    // 挂载即拉分享列表（与外部系统同步，setLoading 只是它的加载态）
    // eslint-disable-next-line react-hooks/set-state-in-effect
    void load();
  }, [load]);

  const copy = (s: ShareNode) => {
    copyText(shareUrlWithCode(s.url, s.code)).then(
      () => void message.success(s.code ? "已复制（链接含提取码）" : "已复制"),
      () => void message.error("复制失败"),
    );
  };

  const doCancel = (rows: ShareNode[]) => {
    if (!rows.length) return;
    modal.confirm({
      title: "取消分享后链接立即失效，确认？",
      content: `共 ${rows.length} 条。文件本身不会被删除。`,
      okButtonProps: { danger: true },
      okText: "取消分享",
      onOk: async () => {
        try {
          await api.shareCancel(rows.map((r) => r.shareId));
          void message.success("已取消分享");
          setSelected([]);
          await load();
        } catch (e) {
          void message.error(`取消失败：${String(e)}`);
        }
      },
    });
  };

  const expiredCount = items.filter((i) => i.expired).length;

  const doClearExpired = () => {
    modal.confirm({
      title: "清空失效链接？",
      content: `将取消 ${expiredCount} 条已过期的分享。文件本身不会被删除。`,
      okText: "清空",
      onOk: async () => {
        try {
          const n = await api.shareClearExpired();
          void message.success(n > 0 ? `已清理 ${n} 条` : "没有失效链接");
          setSelected([]);
          await load();
        } catch (e) {
          void message.error(`清理失败：${String(e)}`);
        }
      },
    });
  };

  const columns = [
    {
      key: "name",
      title: "文件名",
      dataIndex: "name",
      render: (_: unknown, r: ShareNode) => (
        <Space size={6}>
          <Typography.Text ellipsis={{ tooltip: r.name }} style={{ maxWidth: 200 }}>
            {r.name}
          </Typography.Text>
          {r.code && <Tag>提取码 {r.code}</Tag>}
          {r.expired && <Tag color="error">已失效</Tag>}
        </Space>
      ),
    },
    {
      key: "createdAt",
      title: "分享时间",
      dataIndex: "createdAt",
      align: "center",
      width: 125,
      render: (v: string | null) => v ?? "-",
    },
    {
      key: "expiresAt",
      title: "过期时间",
      width: 125,
      align: "center",
      render: (_: unknown, r: ShareNode) =>
        r.term === 0 ? <Tag color="success">永久</Tag> : (r.expiresAt ?? termLabel(r.term)),
    },
    {
      key: "size",
      title: "大小",
      width: 70,
      align: "center",
      render: (_: unknown, r: ShareNode) => fmtSize(r.size),
    },
    { key: "downloads", title: "下载数", dataIndex: "downloads", width: 65, align: "center" },
    {
      key: "actions",
      title: "操作",
      width: 110,
      align: "center",
      render: (_: unknown, r: ShareNode) => (
        <Space size={4}>
          <Tooltip title="复制链接">
            <Button type="text" icon={<CopyOutlined />} onClick={() => copy(r)} />
          </Tooltip>
          <Tooltip title="编辑链接">
            <Button type="text" icon={<EditOutlined />} onClick={() => setEditing(r)} />
          </Tooltip>
          <Tooltip title="取消链接">
            <Button type="text" danger icon={<DeleteOutlined />} onClick={() => doCancel([r])} />
          </Tooltip>
        </Space>
      ),
    },
  ];

  const selRows = items.filter((i) => selected.includes(i.shareId));

  return (
    <div style={{ padding: 12, display: "flex", flexDirection: "column", gap: 10, height: "100%", overflow: "hidden", minHeight: 0 }}>
      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
        <Typography.Text strong style={{ whiteSpace: "nowrap" }}>我的分享（取消分享只会让链接失效，不会删除文件）</Typography.Text>
      </div>
      {selRows.length > 0 ? (
        <Space wrap>
          <Typography.Text strong>已选 {selRows.length} 项</Typography.Text>
          <Button danger icon={<DeleteOutlined />} onClick={() => doCancel(selRows)}>
            取消分享
          </Button>
          <Button icon={<CloseOutlined />} onClick={() => setSelected([])}>
            取消选择
          </Button>
        </Space>
      ) : (
        <Space wrap>
          <Button icon={<ClearOutlined />} disabled={!expiredCount} onClick={doClearExpired}>
            清空失效链接 {expiredCount || ""}
          </Button>
          <Button icon={<ReloadOutlined />} onClick={() => void load()}>
            刷新
          </Button>
        </Space>
      )}
      <div className="table-scroll" style={{ flex: 1, minHeight: 0, overflowY: "auto", overflowX: "hidden" }}>
        <Spin spinning={loading}>
          <Table
            rowKey={(r: ShareNode) => r.shareId}
            className="nowrap-table"
            size="middle"
            columns={columns as never}
            dataSource={items}
            locale={{ emptyText: <Empty description="还没有分享过文件" /> }}
            rowSelection={{ selectedRowKeys: selected, onChange: (k) => setSelected(k) }}
            pagination={{ pageSize: 50, hideOnSinglePage: true, showSizeChanger: false }}
          />
        </Spin>
      </div>
      <EditModal
        target={editing}
        onDone={(ok) => {
          setEditing(null);
          if (ok) void load();
        }}
      />
    </div>
  );
}