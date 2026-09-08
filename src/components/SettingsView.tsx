// 设置中心：账号外功能设置 + 关于
import { useEffect, useState } from "react";
import { App as AntApp, Button, message, Space, Switch, Typography } from "antd";
import {
  ExportOutlined,
  FolderOpenOutlined,
  SearchOutlined,
} from "@ant-design/icons";
import { getVersion } from "@tauri-apps/api/app";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api, UpdateInfo } from "../api";

export default function SettingsView() {
  const { modal } = AntApp.useApp();
  const [autostart, setAutostart] = useState(false);
  const [downloadDir, setDownloadDir] = useState("");
  const [version, setVersion] = useState("");
  const [checking, setChecking] = useState(false);
  const [update, setUpdate] = useState<UpdateInfo | null>(null);

  useEffect(() => {
    api.autostartStatus().then(setAutostart).catch(() => {});
    api.settingGet("download_dir").then((v) => v && setDownloadDir(v)).catch(() => {});
    getVersion().then(setVersion).catch(() => {});
  }, []);

  const toggleAutostart = async (v: boolean) => {
    try {
      await api.autostartSet(v);
      setAutostart(v);
    } catch (e) {
      void message.error(String(e));
    }
  };

  const pickDownloadDir = async () => {
    const dir = await openDialog({ directory: true, title: "选择默认下载位置" });
    if (!dir || Array.isArray(dir)) return;
    try {
      await api.settingSet("download_dir", dir);
      setDownloadDir(dir);
      void message.success("已保存默认下载位置");
    } catch (e) {
      void message.error(`保存失败：${String(e)}`);
    }
  };

  const checkUpdate = async () => {
    setChecking(true);
    setUpdate(null);
    try {
      const u = await api.updaterCheck();
      if (u) {
        setUpdate(u);
        modal.confirm({
          title: `发现新版本 v${u.version}`,
          content: u.notes || "是否立即下载并安装更新？安装完成后应用将自动重启。",
          okText: "立即更新",
          onOk: () =>
            api
              .updaterInstall()
              .catch((e) => void message.error(String(e))),
        });
      } else {
        void message.success("已是最新版本");
      }
    } catch (e) {
      void message.warning(`检查更新失败（未发布或网络问题）：${String(e)}`);
    } finally {
      setChecking(false);
    }
  };

  const exportDiagnostics = async () => {
    const dir = await openDialog({ directory: true, title: "选择诊断包保存位置" });
    if (!dir || Array.isArray(dir)) return;
    try {
      const out = await api.diagnosticsExport(dir);
      void message.success(`诊断包已导出到：${out}`);
    } catch (e) {
      void message.error(String(e));
    }
  };

  return (
    <div style={{ padding: 16, display: "flex", flexDirection: "column", overflow: "hidden", height: "100%", minHeight: 0 }}>
      <div className="page-scroll" style={{ flex: 1, minHeight: 0, overflow: "auto", display: "flex", flexDirection: "column", gap: 16 }}>
        <Typography.Text strong>设置</Typography.Text>

      <div>
        <Typography.Text>开机自启动</Typography.Text>
        <div style={{ marginTop: 6 }}>
          <Switch checked={autostart} onChange={toggleAutostart} />
          <Typography.Text type="secondary" style={{ marginLeft: 10, fontSize: 12 }}>
            登录 Windows 后自动启动应用（启动到托盘）
          </Typography.Text>
        </div>
      </div>

      <div>
        <Typography.Text>默认下载位置</Typography.Text>
        <div style={{ marginTop: 6 }}>
          <Space.Compact style={{ width: 420 }}>
            <Typography.Text
              code
              ellipsis
              style={{ maxWidth: 320, padding: "4px 8px" }}
            >
              {downloadDir || "未设置（每次下载时选择）"}
            </Typography.Text>
            <Button icon={<FolderOpenOutlined />} onClick={pickDownloadDir}>
              选择…
            </Button>
          </Space.Compact>
        </div>
      </div>

      <div>
        <Typography.Text>软件更新</Typography.Text>
        <div style={{ marginTop: 6 }}>
          <Space>
            <Button icon={<SearchOutlined />} loading={checking} onClick={checkUpdate}>
              检查更新
            </Button>
            {update && (
              <Typography.Text type="warning">
                可更新到 v{update.version}
              </Typography.Text>
            )}
          </Space>
          <Typography.Text type="secondary" style={{ display: "block", marginTop: 4, fontSize: 12 }}>
            通过 GitHub Releases 分发，更新包经 minisign 签名校验
          </Typography.Text>
        </div>
      </div>

      <div>
        <Typography.Text>诊断</Typography.Text>
        <div style={{ marginTop: 6 }}>
          <Space>
            <Button icon={<FolderOpenOutlined />} onClick={() => api.openLogDir().catch((e) => void message.error(String(e)))}>
              打开日志文件夹
            </Button>
            <Button icon={<ExportOutlined />} onClick={exportDiagnostics}>
              导出诊断包
            </Button>
          </Space>
          <Typography.Text type="secondary" style={{ display: "block", marginTop: 4, fontSize: 12 }}>
            日志按天滚动存放在 %APPDATA%\com.qbilanzou.desktop\logs
          </Typography.Text>
        </div>
      </div>

      <div style={{ borderTop: "1px solid #f0f0f0", paddingTop: 12 }}>
        <Typography.Text strong>数据位置</Typography.Text>
        <div style={{ marginTop: 6, fontSize: 12 }}>
          <div style={{ marginBottom: 4 }}>
            - 程序运行数据存放于：
            <Typography.Text copyable={{ text: "%APPDATA%\\com.qbilanzou.desktop\\" }}>
              <code>%APPDATA%\com.qbilanzou.desktop\</code>
            </Typography.Text>
            （SQLite 数据库、日志）；
          </div>
          <div style={{ marginBottom: 0 }}>
            - 彻底删除某账号：方法1&gt;登录窗口的账号下拉中，点该账号右侧的 ✕；方法2&gt;在
            Windows 凭据管理器中（运行{" "}
            <Typography.Text copyable={{ text: "control.exe /name Microsoft.CredentialManager" }}>
              <code>control.exe /name Microsoft.CredentialManager</code>
            </Typography.Text>{" "}
            打开）删除对应条目（<code>登录账号.QBILanZou</code>）；
          </div>
        </div>
      </div>

      <div style={{ borderTop: "1px solid #f0f0f0", paddingTop: 12 }}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          蓝奏云优享版桌面客户端 QBILanZou v{version || "…"} · MIT License ·
          第三方开源项目，与蓝奏云官方无关
        </Typography.Text>
      </div>
      </div>
    </div>
  );
}
