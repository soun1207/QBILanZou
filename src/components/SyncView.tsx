// 同步：目录管理（无对话框直加）/ 云端对账 / 重新同步 / 行内删除联动开关
import { useCallback, useEffect, useState } from "react";
import {
  App as AntApp,
  Button,
  Empty,
  message,
  Space,
  Switch,
  Table,
  Tag,
  Tooltip,
  Typography,
} from "antd";
import { CloudUploadOutlined, DeleteOutlined, PlusOutlined, SyncOutlined } from "@ant-design/icons";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api, SyncFolderStatus } from "../api";
import { useStore } from "../store";

export default function SyncView() {
  const { modal } = AntApp.useApp();
  const statuses = useStore((s) => s.syncStatuses);
  const refreshSyncStatuses = useStore((s) => s.refreshSyncStatuses);
  const [addingBusy, setAddingBusy] = useState(false);
  const [auditing, setAuditing] = useState(false);

  useEffect(() => {
    refreshSyncStatuses();
  }, [refreshSyncStatuses]);

  // 无对话框直加：原生选目录 → 云端目标自动为"全部文件/同名文件夹" → 入列
  const addFolder = async () => {
    const dir = await openDialog({ directory: true, title: "选择要同步的本地文件夹" });
    if (!dir || Array.isArray(dir)) return;
    // 云端目标：全部文件/同步/<同名文件夹>（"同步"层与同名层均自动复用或创建）
    const name = dir.split(/[\\/]/).filter(Boolean).pop() ?? "同步目录";
    setAddingBusy(true);
    try {
      const rootItems = await api.listDir(0);
      const syncRoot = rootItems.find((f) => f.isFolder && f.name === "同步");
      const syncRootId = syncRoot ? syncRoot.id : await api.mkdir(0, "同步");
      const syncChildren = await api.listDir(syncRootId);
      const existing = syncChildren.find((f) => f.isFolder && f.name === name);
      const cloudId = existing ? existing.id : await api.mkdir(syncRootId, name);
      await api.syncAddFolder(dir, cloudId, `全部文件/同步/${name}`, false);
      void message.success("同步目录已添加，开始首次扫描");
      await refreshSyncStatuses();
    } catch (e) {
      void message.error(`添加失败：${String(e)}`);
    } finally {
      setAddingBusy(false);
    }
  };

  // 行内切换"删除联动"（默认关闭）
  const toggleDeleteRemote = async (s: SyncFolderStatus, v: boolean) => {
    try {
      await api.syncUpdateFolder(s.id, v);
      await refreshSyncStatuses();
    } catch (e) {
      void message.error(String(e));
    }
  };

  const doRemove = (s: SyncFolderStatus) => {
    modal.confirm({
      title: "移除同步目录？",
      content: "仅移除同步关系，云端已上传的文件保留。",
      okText: "移除",
      onOk: async () => {
        try {
          await api.syncRemoveFolder(s.id);
          await refreshSyncStatuses();
        } catch (e) {
          void message.error(`移除失败：${String(e)}`);
        }
      },    });
  };

  // 云端对账：三方核对（本地/账本/云端），只读——结果写入状态列
  const doAudit = useCallback(async () => {
    setAuditing(true);
    try {
      await api.syncAudit();
      await refreshSyncStatuses();
      void message.success("云端对账完成");
    } catch (e) {
      void message.error(String(e));
    } finally {
      setAuditing(false);
    }
  }, [refreshSyncStatuses]);

  // 重新同步（全局）：补齐所有同步目录的云端缺失文件
  const doRepairAll = () => {
    modal.confirm({
      title: "重新同步所有目录？",
      content:
        "将对每个同步目录核对并补齐云端缺失的文件（云端同名仍在则采纳，不重复上传）。完成后会自动对账，各行状态随后自动更新。",
      okText: "开始",
      onOk: async () => {
        try {
          await api.syncRepairAll();
          await refreshSyncStatuses();
        } catch (e) {
          void message.error(String(e));
        }
      },
    });
  };

  // 重新同步（单目录）：补齐该目录云端缺失文件
  const doRepairRow = (s: SyncFolderStatus) => {
    modal.confirm({
      title: `重新同步 ${s.localPath}？`,
      content:
        "将核对该目录并补齐云端缺失的文件（云端同名仍在则采纳，不重复上传）。完成后会自动对账，该行状态随后自动更新。",
      okText: "开始",
      onOk: async () => {
        try {
          await api.syncRepairFolder(s.id);
          await refreshSyncStatuses();
        } catch (e) {
          void message.error(String(e));
        }
      },
    });
  };

  const columns = [
    {
      title: "本地文件夹",
      dataIndex: "localPath",
      ellipsis: true,
    },
    { title: "云端位置", dataIndex: "remotePath", ellipsis: true, width: 160 },
    {
      title: "状态",
      key: "st",
      width: 150,
      align: "center",
      render: (_: unknown, s: SyncFolderStatus) => (
        <Space size={4} wrap>
          {s.scanning && <Tag color="processing">进行中…</Tag>}
          <Tag color="success">
            已同步 {s.synced}
            {s.cloudCount != null ? `（云端 ${s.cloudCount}）` : ""}
          </Tag>
          {s.pending > 0 && <Tag color="processing">待同步 {s.pending}</Tag>}
          {s.lastError && <Tag color="error">错误</Tag>}
        </Space>
      ),
    },
    {
      title: (
        <Tooltip title="开启后：本地删除文件/文件夹，自动删除云端对应文件（默认关闭，随时切换）">
          删除联动
        </Tooltip>
      ),
      dataIndex: "deleteRemote",
      width: 85,
      align: "center",
      render: (v: boolean, s: SyncFolderStatus) => (
        <Switch
          size="small"
          checked={v}
          onChange={(checked) => toggleDeleteRemote(s, checked)}
        />
      ),
    },
    {
      title: "操作",
      key: "act",
      width: 110,
      align: "center",
      render: (_: unknown, s: SyncFolderStatus) => (
        <Space size={8}>
          <Tooltip title="重新同步：补齐该目录云端缺失文件">
            <Button
              type="text"
              size="small"
              icon={<CloudUploadOutlined />}
              aria-label="重新同步"
              onClick={() => doRepairRow(s)}
            />
          </Tooltip>
          <Tooltip title="移除同步目录">
            <Button
              type="text"
              size="small"
              danger
              icon={<DeleteOutlined />}
              aria-label="移除同步目录"
              onClick={() => doRemove(s)}
            />
          </Tooltip>
        </Space>
      ),
    },
  ];

  return (
    <div style={{ padding: 12, display: "flex", flexDirection: "column", gap: 10, height: "100%", overflow: "hidden", minHeight: 0 }}>
      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
        <Typography.Text strong>自动同步（本地 → 云端单向）</Typography.Text>
        <Space style={{ marginRight: 8 }}>
          <Button icon={<SyncOutlined />} onClick={doAudit} loading={auditing}>
            云端对账
          </Button>
          <Button icon={<CloudUploadOutlined />} onClick={doRepairAll}>
            重新同步
          </Button>
          <Button icon={<PlusOutlined />} onClick={addFolder} loading={addingBusy}>
            添加同步文件夹
          </Button>
        </Space>
      </div>

      <div className="table-scroll" style={{ flex: 1, minHeight: 0, overflow: "auto" }}>
        <Table
          rowKey="id"
          size="middle"
          columns={columns as never}
          dataSource={statuses}
          locale={{ emptyText: <Empty description="尚未添加同步文件夹" /> }}
          pagination={false}
        />
      </div>
    </div>
  );
}
