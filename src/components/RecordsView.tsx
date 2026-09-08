// 操作记录：最近打开 / 最近转存（服务端记录，只读）
import { useCallback, useEffect, useState } from "react";
import { Button, Empty, message, Space, Spin, Table, Tabs, Typography } from "antd";
import { ReloadOutlined } from "@ant-design/icons";
import { api, RecordKind, RecordNode } from "../api";
import { fmtSize } from "../format";

const TABS: { key: RecordKind; label: string; timeTitle: string; empty: string }[] = [
  { key: "open", label: "最近打开", timeTitle: "最近打开时间", empty: "还没有打开过文件" },
  { key: "transfer", label: "最近转存", timeTitle: "转存时间", empty: "还没有转存记录" },
];

export default function RecordsView() {
  const [kind, setKind] = useState<RecordKind>("open");
  const [items, setItems] = useState<RecordNode[]>([]);
  const [loading, setLoading] = useState(false);

  const load = useCallback(async (k: RecordKind) => {
    setLoading(true);
    try {
      setItems(await api.recordList(k));
    } catch (e) {
      void message.error(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    // 切页签就重拉（与外部系统同步）。两个页签的数据不缓存：
    // 记录是服务端侧行为，缓存下来只会显示过时内容。
    // eslint-disable-next-line react-hooks/set-state-in-effect
    void load(kind);
  }, [load, kind]);

  const tab = TABS.find((t) => t.key === kind) ?? TABS[0];

  const columns = [
    {
      key: "name",
      title: "文件名",
      dataIndex: "name",
      render: (v: string) => <Typography.Text ellipsis={{ tooltip: v }}>{v}</Typography.Text>,
    },
    {
      key: "time",
      title: tab.timeTitle,
      dataIndex: "time",
      align: "center",
      width: 160,
      render: (v: string | null) => v ?? "-",
    },
    {
      key: "size",
      title: "大小",
      width: 85,
      align: "center",
      render: (_: unknown, r: RecordNode) => fmtSize(r.size),
    },
  ];

  return (
    <div style={{ padding: 12, display: "flex", flexDirection: "column", gap: 10, height: "100%", overflow: "hidden", minHeight: 0 }}>
      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
        <Typography.Text strong>操作记录（服务端记录的历史，只读）</Typography.Text>
      </div>
      <Tabs
        activeKey={kind}
        onChange={(k) => setKind(k as RecordKind)}
        items={TABS.map((t) => ({ key: t.key, label: t.label }))}
        style={{ marginBottom: -8 }}
      />
      <Space wrap>
        <Button icon={<ReloadOutlined />} onClick={() => void load(kind)}>
          刷新
        </Button>
      </Space>
      <div className="table-scroll" style={{ flex: 1, minHeight: 0, overflow: "auto" }}>
        <Spin spinning={loading}>
          <Table
            rowKey={(r: RecordNode, i?: number) => `${r.fileId}:${i ?? 0}`}
            size="middle"
            columns={columns as never}
            dataSource={items}
            locale={{ emptyText: <Empty description={tab.empty} /> }}
            pagination={{ pageSize: 50, hideOnSinglePage: true, showSizeChanger: false }}
          />
        </Spin>
      </div>
    </div>
  );
}