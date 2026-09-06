// ESLint 扁平配置（ESLint 9）。
// 加它的直接原因：代码里散着 5 处 `// eslint-disable-next-line react-hooks/exhaustive-deps`，
// 而仓库根本没有 ESLint 配置——那些注释一行都没生效，依赖数组从来没人检查过。
import js from "@eslint/js";
import tseslint from "typescript-eslint";
import reactHooks from "eslint-plugin-react-hooks";
import reactRefresh from "eslint-plugin-react-refresh";

export default tseslint.config(
  { ignores: ["dist", "target", "src-tauri", "node_modules"] },
  {
    files: ["src/**/*.{ts,tsx}"],
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    languageOptions: {
      ecmaVersion: 2021,
      globals: {
        window: "readonly",
        document: "readonly",
        crypto: "readonly",
        navigator: "readonly",
        setTimeout: "readonly",
        clearTimeout: "readonly",
        setInterval: "readonly",
        clearInterval: "readonly",
        console: "readonly",
      },
    },
    plugins: {
      "react-hooks": reactHooks,
      "react-refresh": reactRefresh,
    },
    rules: {
      ...reactHooks.configs.recommended.rules,
      "react-refresh/only-export-components": ["warn", { allowConstantExport: true }],
      // 以 `_` 开头的形参是"故意不用"（回调签名对齐），不报
      "@typescript-eslint/no-unused-vars": ["error", { argsIgnorePattern: "^_" }],
    },
  },
  {
    // 自定义 hook 文件（use*.tsx）本就不导出组件，react-refresh 那条规则不适用
    files: ["src/**/use*.tsx"],
    rules: { "react-refresh/only-export-components": "off" },
  },
);
