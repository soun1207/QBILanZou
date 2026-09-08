# 发布流程（Release）

本文档描述 QBILanZou 从构建到发布的完整流程。

## 0. 前置条件

- Node 20+ / pnpm 10+、Rust stable（MSVC）、WebView2（Win10/11 自带）
- GitHub 仓库（用于 Releases 托管更新包）
- 更新签名密钥对：`.updater-keys/qbilanzou.key`（私钥）+ `.qbilanzou.key.pub`（公钥）
  - 生成命令：`pnpm tauri signer generate -w .updater-keys/qbilanzou.key --password "" --ci`
  - **私钥绝不能提交/泄露**（已在 .gitignore）；丢失后已发布的更新链无法继续签名，
    只能换密钥对并引导用户手动重装
  - 公钥已写入 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`

## 1. 发版准备

1. 确定新版本号，改三处：
   - `src-tauri/tauri.conf.json` → `version`
   - `src-tauri/Cargo.toml` → `[package] version`
   - `package.json` → `version`
2. 确认 `tauri.conf.json` 的 `plugins.updater.endpoints` 指向真实仓库：
   `https://github.com/asounm1027/QBILanZou/releases/latest/download/latest.json`
3. 更新 `README.md` 功能清单与 `docs/技术方案.md` 里程碑状态。

## 2. 构建与打包（只出绿色版）

**发布物只有绿色版 zip**，不再产出 NSIS / MSI 安装包。构建跳过 bundle，快得多，
也不用管签名环境变量：

```bash
pnpm tauri build --no-bundle < /dev/null
pwsh scripts/pack-portable.ps1
```

产出：`Release/QBILanZou-<ver>-win.zip`（脚本内只压单个 `QBILanZou.exe`；
每次会先删掉旧版本的 zip）。**除此之外的构建产物一律删掉**，
`target/release/bundle/`、`target/release/nsis/`、`target/release/wix/` 都不保留。

> 打包前先退出正在运行的 QBILanZou.exe，否则 exe 被占用 `Copy-Item` 会失败。

### 什么时候才需要出安装包

只有要走**应用内自动更新**时才需要：updater 校验的是 NSIS 安装包及其 `.sig`，
`--no-bundle` 不产 bundle 也就没有 `.sig`，`latest.json` 无从填写。
真要发更新链时才用完整构建：

```bash
export TAURI_SIGNING_PRIVATE_KEY="$(cat .updater-keys/qbilanzou.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
pnpm tauri build < /dev/null
```

产出 `target/release/bundle/nsis/QBILanZou_<ver>_x64-setup.exe`（+ `.sig`）与
`.../msi/QBILanZou_<ver>_x64_en-US.msi`（+ `.sig`）。

> PowerShell 里 `$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ''` 等于**删除**该变量，
> 签名器读不到密码就转去等 stdin 输入——现象是 msi/nsis 两个 bundle 都已生成、
> 进程却永不退出，看着像"卡在打包最后一步"。`< /dev/null` 是第二道保险：
> 真缺密码时立刻报错，而不是挂死。

> 文件名以 bundle 目录里的**真实文件名**为准：更名前的 `蓝奏云优享版-Desktop`
> 带空格，现在的 `productName` 是 `QBILanZou`、不含空格。**填 `latest.json` 的 URL
> 前对着 bundle 目录核一遍**——名字对不上会让全体用户的应用内更新 404。

## 3. 发布（GitHub Releases）

1. 打 tag：`git tag v<ver> && git push origin v<ver>`
2. 创建 Release（标题 `v<ver>`），上传资产：
   - 绿色版 zip `Release/QBILanZou-<ver>-win.zip`（**常规发布只传这一个**）
   - 仅当本次要走应用内更新时，再补：NSIS 安装包 `*.exe` + 签名 `*.exe.sig` + `latest.json`
3. `latest.json` 模板（Tauri v2 静态 JSON 格式）：

```json
{
  "version": "<ver>",
  "notes": "<本次更新说明>",
  "pub_date": "2026-09-04T12:00:00Z",
  "platforms": {
    "windows-x86_64": {
      "signature": "<*.sig 文件内容原文>",
      "url": "https://github.com/asounm1027/QBILanZou/releases/download/v<ver>/QBILanZou_<ver>_x64-setup.exe"
    }
  }
}
```

> URL 里的文件名要和 Release 页面上的资产名逐字一致：GitHub 上传时会把
> 文件名里的空格换成点。**填之前先在 Release 页面点一下该资产、复制真实
> 下载链接**——名字对不上时应用内更新静默 404，用户端只表现为"一直是最新版"。

4. 应用内"设置 → 检查更新"即可发现新版本；下载安装完成后自动重启。

## 4. 发布前自查清单

- [ ] `cargo test --workspace` 全绿
- [ ] `pnpm exec tsc --noEmit` 零错误
- [ ] dev 运行：登录/上传/下载/分享/回收站/同步冒烟
- [ ] `Release/` 里只有本版本的 zip；`target/release/` 下无 bundle/nsis/wix 残留
- [ ] 版本号三处一致
- [ ] （仅发更新链时）安装包在干净环境可安装并启动；旧版 → 新版升级路径实测；
      latest.json 的 signature 与 .sig 内容一致

## 5. 已知发布限制

- Windows 代码签名证书（ Authenticode）未配置：安装/运行会有 SmartScreen 提示；
  如需消除，购买 EV 证书并在 `bundle.windows` 配置 `signCommand`
- macOS/Linux 包未配置（协议为纯 Windows WebView2 优先，跨平台待 M4+）
- 自动更新依赖 GitHub 网络可达性；国内网络可能需要代理
