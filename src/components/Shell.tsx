// 应用外壳：左侧视图菜单 + 文件树，内容区按视图切换
import { Layout, Menu, Typography } from "antd";
import {
  CloudOutlined,
  DeleteOutlined,
  FileOutlined,
  HistoryOutlined,
  SettingOutlined,
  ShareAltOutlined,
  SyncOutlined,
} from "@ant-design/icons";
import { useStore, ViewKind } from "../store";
import CloudFolderTree from "./CloudFolderTree";
import FilesPage from "./FilesPage";
import RecordsView from "./RecordsView";
import RecycleView from "./RecycleView";
import SettingsView from "./SettingsView";
import SharesView from "./SharesView";
import SyncView from "./SyncView";

const { Sider, Content } = Layout;

export default function Shell() {
  const view = useStore((s) => s.view);
  const setView = useStore((s) => s.setView);
  const goRoot = useStore((s) => s.goRoot);
  const folderId = useStore((s) => s.folderId);
  const fileNavVersion = useStore((s) => s.fileNavVersion);
  const openFolderFromTree = useStore((s) => s.openFolderFromTree);

  return (
    <Layout style={{ height: "100%", minHeight: 0, background: "#fff", overflow: "hidden" }}>
      <Sider width={220} theme="light" style={{ borderRight: "1px solid #f0f0f0", overflow: "hidden", display: "flex", flexDirection: "column" }}>
        <div style={{ flex: "none", padding: "14px 12px", fontWeight: 600, display: "flex", gap: 8, alignItems: "center" }}>
          <CloudOutlined style={{ color: "#2f8af8", fontSize: 18 }} />
          蓝奏云优享版
        </div>
        <Menu
          mode="inline"
          selectedKeys={[view]}
          onClick={({ key }) => (key === "files" ? void goRoot() : setView(key as ViewKind))}
          items={[
            { key: "files", icon: <FileOutlined />, label: "我的文件" },
            { key: "shares", icon: <ShareAltOutlined />, label: "我的分享" },
            { key: "records", icon: <HistoryOutlined />, label: "操作记录" },
            { key: "recycle", icon: <DeleteOutlined />, label: "回收站" },
            { key: "sync", icon: <SyncOutlined />, label: "自动同步" },
            { key: "settings", icon: <SettingOutlined />, label: "设置" },
          ]}
        />
        {view === "files" && (
          <div className="directory-scroll" style={{ flex: 1, minHeight: 0, overflowY: "auto" }}>
            <Typography.Text type="secondary" style={{ padding: "10px 12px 4px", display: "block", fontSize: 12 }}>
              目录
            </Typography.Text>
            <CloudFolderTree
              selectedId={folderId}
              onSelect={(id, name, chain) => openFolderFromTree(id, name, chain).catch(() => {})}
            />
          </div>
        )}
      </Sider>
      <Content style={{ background: "#fff", display: "flex", flexDirection: "column", minWidth: 0, minHeight: 0, overflow: "hidden" }}>
        {view === "files" && <FilesPage key={fileNavVersion} />}
        {view === "shares" && <SharesView />}
        {view === "records" && <RecordsView />}
        {view === "recycle" && <RecycleView />}
        {view === "sync" && <SyncView />}
        {view === "settings" && <SettingsView />}
      </Content>
    </Layout>
  );
}
