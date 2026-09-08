// 回收站：列表 / 恢复 / 彻底删除 / 清空
import { useCallback, useEffect, useState } from "react";
import {
  App as AntApp,
  Button,
  Empty,
  message,
  Space,
  Spin,
  Table,
  Typography,
} from "antd";
import { CloseOutlined, DeleteOutlined, RedoOutlined, ReloadOutlined, UndoOutlined } from "@ant-design/icons";
import { api, FileNode, nodeKey } from "../api";
import { useStore } from "../store";
import { fmtSize } from "../format";

export default function RecycleView() {
  const { modal } = AntApp.useApp();
  const [items, setItems] = useState<FileNode[]>([]);
  const [loading, setLoading] = useState(false);
  const [selected, setSelected] = useState<React.Key[]>([]);
  const bumpTree = useStore((s) => s.bumpTree);
  const refreshAccount = useStore((s) => s.refreshAccount);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setItems(await api.recycleList());
    } catch (e) {
      void message.error(String(e));
    } finally {
      setLoading(false);
    }
    // 顺带刷容量（彻底删除/清空会腾出空间，右上角数字要跟上）；
    // 与列表无关，失败不影响上面的结果
    await refreshAccount().catch(() => {});
  }, [refreshAccount]);

  useEffect(() => {
    // 挂载即拉回收站列表：这正是"与外部系统同步"，setLoading 只是它的加载态。
    // eslint-disable-next-line react-hooks/set-state-in-effect
    void load();
  }, [load]);

  const selNodes = items.filter((i) => selected.includes(nodeKey(i)));
  const selFiles = selNodes.filter((n) => !n.isFolder).map((n) => n.id);
  const selFolders = selNodes.filter((n) => n.isFolder).map((n) => n.id);

  const doRestore = async () => {
    if (!selNodes.length) return;
    try {
      await api.recycleRestore(selFiles, selFolders);
      void message.success("已恢复，请到我的文件中查看");
      setSelected([]);
      bumpTree();
      await load();
    } catch (e) {
      void message.error(`恢复失败：${String(e)}`);
    }
  };

  const doPurge = (nodes: FileNode[]) => {
    if (!nodes.length) return;
    modal.confirm({
      title: "彻底删除后将无法恢复，确认？",
      content: `共 ${nodes.length} 项。`,
      okButtonProps: { danger: true },
      okText: "彻底删除",
      onOk: async () => {
        try {
          await api.recyclePurge(
            nodes.filter((n) => !n.isFolder).map((n) => n.id),
            nodes.filter((n) => n.isFolder).map((n) => n.id),
          );
          void message.success("已彻底删除");
          setSelected([]);
          await load();
        } catch (e) {
          void message.error(`删除失败：${String(e)}`);
        }
      },
    });
  };

  const doClear = () => {
    modal.confirm({
      title: "清空回收站？",
      content: "所有回收站内容将被彻底删除，无法恢复。",
      okButtonProps: { danger: true },
      okText: "清空",
      onOk: async () => {
        try {
          await api.recycleClear();
          void message.success("已清空");
          setSelected([]);
          await load();
        } catch (e) {
          void message.error(`清空失败：${String(e)}`);
        }
      },
    });
  };

  const columns = [
    {
      key: "name",
      title: "文件名",
      dataIndex: "name",
      render: (_: unknown, r: FileNode) => <span>{r.name}</span>,
    },
    { key: "size", title: "大小", width: 85, align: "center", render: (_: unknown, r: FileNode) => (r.isFolder ? "-" : fmtSize(r.size)) },
    { key: "updatedAt", title: "删除时间", dataIndex: "updatedAt", width: 165, align: "center", render: (v: string | null) => v ?? "-" },
  ];

  return (
    <div style={{ padding: 12, display: "flex", flexDirection: "column", gap: 10, height: "100%", overflow: "hidden", minHeight: 0 }}>
      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
        <Typography.Text strong>回收站（删除的文件保留在这里，可恢复或彻底清除）</Typography.Text>
      </div>
      {selNodes.length > 0 ? (
        <Space wrap>
          <Typography.Text strong>已选 {selNodes.length} 项</Typography.Text>
          <Button icon={<UndoOutlined />} onClick={doRestore}>
            恢复
          </Button>
          <Button danger icon={<DeleteOutlined />} onClick={() => doPurge(selNodes)}>
            彻底删除
          </Button>
          <Button icon={<CloseOutlined />} onClick={() => setSelected([])}>
            取消选择
          </Button>
        </Space>
      ) : (
        <Space wrap>
          <Button danger icon={<RedoOutlined />} onClick={doClear}>
            清空回收站
          </Button>
          <Button icon={<ReloadOutlined />} onClick={() => void load()}>
            刷新
          </Button>
        </Space>
      )}
      <div className="table-scroll" style={{ flex: 1, minHeight: 0, overflow: "auto" }}>
        <Spin spinning={loading}>
          <Table
            rowKey={nodeKey}
            size="middle"
            columns={columns as never}
            dataSource={items}
            locale={{ emptyText: <Empty description="回收站为空" /> }}
            rowSelection={{ selectedRowKeys: selected, onChange: (k) => setSelected(k) }}
            pagination={{ pageSize: 50, hideOnSinglePage: true, showSizeChanger: false }}
          />
        </Spin>
      </div>
    </div>
  );
}
