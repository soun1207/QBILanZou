import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const root = process.cwd().replace(/\\/g, "/");

// Tauri 前端：固定端口，禁用浏览器自动打开（窗口由 Tauri 提供）
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    // 只监视前端源码：workspace 里的 Rust 构建产物、打包脚本临时文件
    // 都可能被 cargo/写盘工具短暂锁定，fs.watch 撞上会 EBUSY 崩溃
    watch: {
      ignored: (p: string) => {
        const s = p.replace(/\\/g, "/");
        if (s === root) return false; // 项目根，允许遍历
        if (s.startsWith(`${root}/src/`)) return false;
        if (s === `${root}/index.html`) return false;
        if (s === `${root}/vite.config.ts`) return false;
        if (s === `${root}/tsconfig.json` || s === `${root}/package.json`) return false;
        return true;
      },
    },
  },
  build: {
    target: "chrome105",
    outDir: "dist",
  },
});
