import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { Spin } from "antd";
import { useStore } from "./store";
import { api, SyncFolderStatus, Task } from "./api";
import Login from "./pages/Login";
import Shell from "./components/Shell";
import TransferPanel from "./components/TransferPanel";

export default function App() {
  const booted = useStore((s) => s.booted);
  const loggedIn = useStore((s) => s.loggedIn);
  const account = useStore((s) => s.account);
  const reloginMode = useStore((s) => s.reloginMode);
  const boot = useStore((s) => s.boot);
  const setTransfers = useStore((s) => s.setTransfers);
  const refresh = useStore((s) => s.refresh);
  const setSyncStatuses = useStore((s) => s.setSyncStatuses);
  const refreshSyncStatuses = useStore((s) => s.refreshSyncStatuses);

  useEffect(() => {
    boot();
    let prevRunning = -1;
    const un1 = listen<Task[]>("transfer://updated", (e) => {
      setTransfers(e.payload);
      // 队列清空后自动刷新当前目录
      const running = e.payload.filter((t) => t.state === "running" || t.state === "queued").length;
      if (prevRunning > 0 && running === 0) {
        refresh().catch(() => {});
      }
      prevRunning = running;
    });
    const un2 = listen<SyncFolderStatus>("sync://status", (e) => {
      const s = e.payload;
      const cur = useStore.getState().syncStatuses;
      const merged = cur.some((x) => x.id === s.id)
        ? cur.map((x) => (x.id === s.id ? s : x))
        : [...cur, s];
      setSyncStatuses(merged);
    });
    return () => {
      un1.then((f) => f());
      un2.then((f) => f());
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 登录态变化 → 切换窗口形态（QQ 式小登录窗 ↔ 完整面板）
  useEffect(() => {
    if (!booted) return;
    const mode = loggedIn && !reloginMode ? "main" : "login";
    api.uiWindowMode(mode).catch(() => {});
  }, [booted, loggedIn, reloginMode]);

  // 登录成功后：拉一次传输快照 + 触发各同步目录快速扫描 + 拉取状态。
  // 快照不能省：后端在登录时恢复历史队列并 emit transfer://updated，
  // 但那一刻本组件的 listen 可能还没注册（或刚被登录窗卸载重挂），
  // 事件丢了就只能等下一次状态变化，面板一直是空的。
  // 依赖当前账号标识：切号时 loggedIn 不变，也要重跑，否则同步页
  // 与传输面板展示的是上一个账号的状态。
  useEffect(() => {
    if (!loggedIn) return;
    api.transferSnapshot().then(setTransfers).catch(() => {});
    api.syncRescan().catch(() => {});
    refreshSyncStatuses();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loggedIn, account?.loginUser]);

  if (!booted) {
    return (
      <div style={{ display: "grid", placeItems: "center", height: "100vh" }}>
        <Spin size="large" />
      </div>
    );
  }

  return loggedIn && !reloginMode ? (
    <div style={{ height: "100vh", display: "flex", flexDirection: "column", overflow: "hidden" }}>
      <div style={{ flex: 1, minHeight: 0 }}>
        <Shell />
      </div>
      <TransferPanel />
    </div>
  ) : (
    <Login />
  );
}
