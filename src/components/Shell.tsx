// 应用外壳：左侧视图菜单 + 文件树，内容区按视图切换
import { Layout, Menu, Typography } from "antd";
import { CloudOutlined, DeleteOutlined, FileOutlined, SettingOutlined, SyncOutlined } from "@ant-design/icons";
import { useStore } from "../store";
import CloudFolderTree from "./CloudFolderTree";
import FilesPage from "./FilesPage";
import RecycleView from "./RecycleView";
import SettingsView from "./SettingsView";
import SyncView from "./SyncView";

const { Sider, Content } = Layout;

export default function Shell() {
  const view = useStore((s) => s.view);
  const setView = useStore((s) => s.setView);
  const folderId = useStore((s) => s.folderId);
  const openFolderFromTree = useStore((s) => s.openFolderFromTree);

  return (
    <Layout style={{ height: "100%", background: "#fff" }}>
      <Sider width={220} theme="light" style={{ borderRight: "1px solid #f0f0f0", overflow: "auto" }}>
        <div style={{ padding: "14px 12px", fontWeight: 600, display: "flex", gap: 8, alignItems: "center" }}>
          <CloudOutlined style={{ color: "#2f8af8", fontSize: 18 }} />
          蓝奏云优享版
        </div>
        <Menu
          mode="inline"
          selectedKeys={[view]}
          onClick={({ key }) => setView(key as "files" | "recycle" | "sync" | "settings")}
          items={[
            { key: "files", icon: <FileOutlined />, label: "我的文件" },
            { key: "recycle", icon: <DeleteOutlined />, label: "回收站" },
            { key: "sync", icon: <SyncOutlined />, label: "同步" },
            { key: "settings", icon: <SettingOutlined />, label: "设置" },
          ]}
        />
        {view === "files" && (
          <>
            <Typography.Text type="secondary" style={{ padding: "10px 12px 4px", display: "block", fontSize: 12 }}>
              目录
            </Typography.Text>
            <CloudFolderTree
              selectedId={folderId}
              onSelect={(id, name, chain) => openFolderFromTree(id, name, chain).catch(() => {})}
            />
          </>
        )}
      </Sider>
      <Content style={{ background: "#fff", display: "flex", flexDirection: "column", minWidth: 0 }}>
        {view === "files" && <FilesPage />}
        {view === "recycle" && <RecycleView />}
        {view === "sync" && <SyncView />}
        {view === "settings" && <SettingsView />}
      </Content>
    </Layout>
  );
}
