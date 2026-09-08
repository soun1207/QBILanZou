import React from "react";
import ReactDOM from "react-dom/client";
import { ConfigProvider, theme, App as AntApp } from "antd";
import zhCN from "antd/locale/zh_CN";
import dayjs from "dayjs";
import "dayjs/locale/zh-cn";
import "./styles.css";
import App from "./App";

dayjs.locale("zh-cn");

// 禁用 WebView2 默认右键菜单（返回/刷新/另存为/打印/更多——桌面应用无意义，
// "刷新"还会整页重载导致回到登录窗）。复制粘贴仍可用 Ctrl+C / Ctrl+V。
window.addEventListener("contextmenu", (e) => e.preventDefault());

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <ConfigProvider
      locale={zhCN}
      theme={{
        algorithm: theme.defaultAlgorithm,
        token: { colorPrimary: "#2f8af8", borderRadius: 8 },
      }}
    >
      <AntApp>
        <App />
      </AntApp>
    </ConfigProvider>
  </React.StrictMode>
);
