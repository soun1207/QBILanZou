# CLAUDE.md

面向 AI 协作（Claude Code / Kimi 等）与后续维护者的项目要点。先读这里，再读代码。

## 项目是什么

QBILanZou —— 蓝奏云优享版（ilanzou.com）第三方桌面客户端，Tauri 2 架构：Rust 核心 + React 前端。MIT。**clean-room**：协议纯手工逆向，不复制任何 AGPL 代码。与官方无关。（前身为 ILanZou-Desktop，2026-09 更名；`QbIlanZouClient` 等类型名中的 ilanzou 指服务端 ilanzou.com，保留不改。）

## 目录结构与职责

```
crates/qbilanzou-core/ 协议内核（纯 Rust，无 Tauri 依赖）
  client.rs            QbIlanZouClient：登录/会话/列目录/上传/删除/回收站/分享/搜索
  sign.rs              请求签名（AES-128/ECB + PKCS7、md5 时间戳）
  upload.rs            秒传/直传/分片三分流 + 结果轮询（最终一致）
  download.rs          流式下载（302 重定向直链）
  types.rs             API DTO（serde rename camelCase 对齐官方字段）
  endpoints.rs         域名/路径/UA 常量（devVersion 跟随官网）
src-tauri/src/
  commands.rs          全部 Tauri 命令（IPC 面），lib.rs 统一注册
  engine.rs            传输引擎：3 并发、持久化队列、transfer://updated 事件
  sync.rs              同步引擎：watcher(2s去抖) + 扫描（Fast/Audit/Repair 三模式）
  db.rs                SQLite（rusqlite）：settings / accounts / transfers / sync_folders / sync_state
  creds.rs             keyring 凭据（SERVICE="QBILanZou"，条目=<登录手机号>.QBILanZou）
  tray.rs / logging.rs / state.rs
src/                   React 18 + AntD 5 前端
  api.ts               invoke 封装（唯一 IPC 面，类型与 Rust 对齐）
  store.ts             zustand 全局态（crumbs/items/syncStatuses/reloginMode…）
  pages/Login.tsx      登录窗（QQ 式：记住密码默认开、自动登录联动、可取消）
  components/          FilesPage / SharesView / RecordsView / SyncView / RecycleView / SettingsView / TransferPanel / Shell / CloudFolderTree
docs/                  技术方案 / 协议速查手册（协议真值来源）/ RELEASE.md（发版流程）
scripts/               pack-portable.ps1（绿色版打包）、make-icons.ps1
```

## 关键设计（改动前必读）

### 同步三模式（sync.rs `ScanMode`）
- **Fast**：watcher/登录触发。纯本地比对（size+mtime），变化才传；本地消失按 delete_remote 删云端。不碰云端列表。
- **Audit**（"云端对账"按钮，只读）：递归列云端（`cloud_walk`，分页+300ms 限速）建"相对路径→file_id"清单，三方核对（本地/账本/云端）。**不排队上传、不执行云端删除、不删本地账本行**。云端同名仍在但 ID 变了 → 采纳新 ID 免重复上传。
- **Repair**（"重新同步"按钮）：对账 + 补传缺失。凭证：sync_state 的 remote_file_id 不在云端清单 → 补传；同时治愈卡住的账本行。
- **同目录扫描互斥**：scan_inner 按 sync_id 持 tokio Mutex 串行。
- **sync_state 主键是 (sync_id, local_path)**：`sync_state_delete` / `sync_state_mark_error` 都必须带 sync_id。
- **本地清单不完整时绝不判"本地消失"**：`walk_local` 返回 `unreadable` 非空 → 本轮跳过删除联动。
- **云端清单不完整时同样绝不判"云端消失"**：`cloud_walk_turn(page, total_page, page_len)` 判定截断（翻页达 CLOUD_WALK_MAX_PAGES，或 totalPage<=0 且当页满 60 条疑似服务端漏回 totalPage）→ 本轮 scan_run 直接 Err 作废，gone 判定/补传/cloud_stats 一律不执行。正常空目录（零条目）不误报。
- 云端删除与账本行的顺序：**先删云端、成功后才删账本行**；删除联动按 200/块分块，每块前复查目录仍存在。
- 对账结果持久化在 settings 表 `cloud_stats`；**自动对账**：task-done 且该目录无剩余 pending → 1.5s 后 spawn 一次 Audit。
- **移除同步目录与在途扫描互斥**：scan_inner 拿锁后才读目录行；scan_run 在关键副作用点（cloud_walk 后/删除联动/入队上传/写 cloud_stats/emit 前）用 `sync_folder_exists` 复查，目录已删即中止；stop_watcher 连带清理 Inner.locks 条目。

### 账号隔离（2026-09 修复后确立，勿退回）
- **sync_folders 有 owner 列**（旧库 ensure_column 迁移；sync_state 经 sync_id 关联归属，不加列）。旧库 NULL/空串行由首个登录账号 UPDATE 认领（语义同 transfers.owner）。
- **切号事务**：`auth_login`/`account_switch`/`auth_logout` 统一顺序——`sync.stop_all_watchers()` → `engine.deactivate()` → 切会话 → 成功后 `account_info` 里 `activate(新账号)` + `start_all_watchers(新账号)`。account_switch 失败走 `rollback_session`：restore A 会话 + activate(A) + 重启 A 的 watcher，保证"UI 显示谁、client 就是谁"。
- `start_all_watchers(owner)` 只起当前账号目录；`sync_add_folder` 写入当前账号 owner；扫描/对账/修复/删除联动经 `folder_belongs` 按归属过滤。
- **logout() 持 login_lock**，且 relogin 路径写回 token/creds 前校验 gen 未变（退出登录后会话绝不"复活"）。`restore_session` 单批持锁写完并 gen++，在途旧 gen 请求不再重放（gen 变但凭据未变的并发重登完成场景仍放行——否则会误杀并发上传，见 client.rs 注释）。

### 账号与凭据
- 两套列表：settings `accounts`（会话清单）与 `remembered_users`（记住过密码的账号）。
- **账号行四分语义**（右上角菜单）：当前账号 → 红字+退出登录；历史+有密码 → 点击切换；本会话登录过（session=true）→ 点击切换；历史+无密码未登录过 → 打开登录窗预填。
- **会话缓存**（client.rs `sessions`，仅内存）：切换/登录前 stash 当前会话；缓存不落盘。
- 登录窗下拉 ✕ = account_remove（删凭据 + 两列表移除）。auth_login `remember:false` → delete_for + remembered_remove。
- official_ids 映射在 account_info 成功后写 settings。
- **auth_auto 分段持锁**：读 auth_fail 计数、成功清零（auto_fail_clear）、失败+1 各为 SETTINGS_JSON 锁内同步段，写回前重读最新 map，不整段持锁跨 await。

### 传输
- **任务 ID 全表递增**：`next_id` 种子 = `max(transfers 全表 MAX(id), 恢复任务 MAX)+1`（只取未完成行会撞历史已完成行 → 幽灵任务覆盖用户文件，2026-09 H1）；`transfer_upsert` ON CONFLICT 更新**全部**列。
- **拖拽上传走 `transfer_add_drop`**（不是 transfer_add_uploads）：路径可为文件或文件夹，文件夹用 sync.rs 的 `walk_local` 递归展开、`ensure_cloud_dir` 在当前目录下镜像同名子目录。这三个符号为此从私有提为 `pub(crate)`——**跳过规则（隐藏/系统属性、`.` 开头、符号链接）必须与同步共用一份实现，别在 commands.rs 里另写一套**。一次拖拽共享 dir_cache；单个顶层项失败只记 warn 计入 skipped，不中断整批。
- engine.add_uploads_with_sync 先 upsert sync_state(pending)，task-done 再写 synced/error；**error 必须用 sync_state_mark_error（保留 remote_file_id）**。
- **归属账号（Task.owner）**：任务只在自己账号活动时执行；activate/deactivate 语义见上。「启动时不派发」。
- **begin_job 单一临界区**（engine.rs 自由函数）：取消判断、归属校验、置 Running、移出 in_channel 在一次持锁内完成，三条出路（Run/Cancelled/Deferred）都移出 in_channel——否则会被重复派发（云端双副本）或永远卡 Queued。
- **取消路径必须继续调 finish**；且 `mark_cancelled` 对**不在 channel 的排队同步任务**返回 Some(Task)，由 cancel 补发 ok=false 的 task-done（否则账本行永久 pending）。
- **暂停语义按方向分**（`TaskState::Paused`）：**下载真续传**——`mark_paused` 置 `keep_part` 让 `download_inner` 保留 `.part`（否则取消路径会删掉它），`transferred` 原样留着；`resume` 走 `requeue(keep_progress=true)`，从 `.part` 的**实际文件长度**重算进度并发 `Range: bytes=N-`。**续传偏移一律取磁盘长度，不信任内存里记的字节数**——进度回调有 200ms 节流，用滞后的数字续传会在文件中间漏掉一段，长度却看着正常。服务端必须**同时**回 206 + `Content-Range` 才算接受 Range，否则退回从头下载（只回 200 就 append 会拼出双倍长度的坏文件，UI 还显示"完成"）。**上传仍是从头传**——分片状态只在单次调用内有效，所以 `mark_paused` 对上传把 `transferred` 归零；UI 也不给上传显示暂停按钮（官方上传同样只有取消）。
- 暂停与取消**共用同一个 cancel 标志**（核心库只认这一个），靠 `keep_part: Arc<AtomicBool>` 区分：暂停时**先置 keep_part 再置 cancel**，取消时**先清 keep_part 再置 cancel**，顺序反了会把该留的 `.part` 删掉或把该删的留下。run_job 收尾必须过 `settle_state` 把 Cancelled 还原回 Paused，否则刚点的暂停被覆盖成"已取消"。`cancel`/`remove` 要用 `take_stale_part` 把暂停遗留的 `.part` 删掉（`remove` 里必须在 `detach` **之前**取）——没有在途 worker 会替它收尾。
- **`part_path` 必须落库**：不然重启后"已暂停"的下载找不回自己那半截文件，启动时的 `.part` 清扫还会当垃圾删掉。
- **paused 行重启后保持 paused**：`transfers_load_open` 读 state 列，只把 queued/running 归一成 Queued——paused 也归一的话，登录时 activate 会把它派发出去，用户上次按的暂停自己失效了。`clear_finished` 同理不清 paused。
- 下载走 `<目标>.<序号>.part` + 完成后 rename；add_download 查重+入队同一段锁。
- 下载 token 过期：resolve_download_link 的 200 JSON code=-1/-2 → 持 login_lock relogin 后**锁外**重放一次（锁内重放会经 user_id→account_map→proved_request 再抢锁，tokio Mutex 不可重入死锁）。
- 上传 MD5：每次重试重新计算（文件可能在重试窗口内变化）；`md5_file_hex` 按块检查取消标志，取消返回 `Error::Cancelled`（Display 保持"已取消"，engine 归类不受影响）。

### 分享与操作记录（M4，2026-09-09 真实账号实测后确立）
- **创建与编辑是同一个端点** `POST /proved/share/url`，`shareId` 空=新建、非空=就地改（`shareUrl` 不变，term/提取码即时生效）。core 侧只有一个 `share_save(share_id, file_ids, folder_ids, code, term)`，`share_create` 是它的薄包装。
- **编辑是"整条保存"**：`share_edit` 必须把这条分享原有的 `fileIds`/`folderIds` 原样回传，漏传等于把分享内容清空。前端 `SharesView` 的 EditModal 从行数据里带过去，别只传变更字段。
- `folderIds` 不再硬编码为空串——**分享文件夹**就是往这个字段填 id，不需要新端点。
- 取消分享：`POST /proved/share/cancel`，body `{shareIds:"a,b,c"}`（逗号拼接，同删除/恢复）；空数组不发请求。
- **服务端没有"清空失效链接"端点**（`/share/clear` 之类一律 404），且列表里的 **`status` 字段实测恒为 0**，不能拿来判过期。**过期一律本地算**：`addTime + term 天 <= now`，`term=0` 永久；**解析不出 `addTime` 就判"未过期"**——`share_clear_expired` 会照这个判定去删，宁可漏删也不能误删有效分享。该命令**自己重新拉一次列表**再挑过期项，不信任前端传来的 id。
- 分享列表顶层只有 id 串，**人能看的信息在嵌套 `fileList[]` 里**（fileName/fileSize(KB)/fileDownloads），`to_share_node` 负责摘成一行。
- 操作记录 `/proved/record/open/list` 与 `/proved/record/transfer/list` **共用一套响应信封与字段**，core 侧用 `RecordKind::{Open,Transfer}` 分流到同一个解析路径；两个页签切换即重拉，不缓存（服务端侧行为，缓存只会显示过时内容）。

### 只读检查后引入的不变量（别改回去）

- **不写 `.lock().unwrap()`**，一律用 `util::lock(&m)`。
- **settings 表"整行 JSON 读→改→写"的项**（accounts / remembered_users / official_ids / auth_fail）必须先取 `util::SETTINGS_JSON`，持锁不跨 await。
- **手机号打码在 writer 层**（logging.rs MaskWriter）；`Error::Http` Display 只保留 `scheme://host/path`（去 query），签名直链不落日志。
- **启动时清 `.part`**：预览缓存整目录扫（不跟随符号链接/junction）；下载目录只按恢复任务目标清扫。
- **`login()` 里不能持着 `login_lock` 调 `account_map()`**（proved_request 会自抢这把锁重登 → 死锁）。
- **自动登录连续失败 3 次即停手**（settings `auth_fail`），手动登录成功或删账号时清零。
- **文本预览用 `download_head`**（前 256KB+1 字节）。
- **`walk_local` 跳过 Windows 隐藏/系统属性文件**。
- **表格 rowKey 用 `api.ts` 的 `nodeKey(n)`**（`d:`/`f:` 前缀）。
- **状态机逻辑与 `AppHandle` 分离**：engine.rs 的 `begin_job` / `owner_mismatch` / `adopt_and_collect` / `abort_running` / `mark_cancelled` / `reuse_download` / `detach` / `is_redundant` 和 sync.rs 的 `task_done_outcome` / `classify_missing` / `cloud_walk_turn` / `folder_belongs` 都是自由函数。**新增状态判定要写进这些函数**（MockRuntime 单测覆盖）。
- **启动 panic 有迹可循**：lib.rs 在 logging::init() 后装 panic hook，panic 信息走 tracing::error! 落盘。
- **路径安全**：`sanitize_file_name`（非法字符/保留名/结尾点空格）清洗下载文件名；`diagnostics_export` 拒绝 `..` 分量；下载目标必须落在用户所选目录内。前端 FilesPage 有同源清洗。
- **凭据可观测性**：creds 读取失败与"没存过"分开（NoEntry 静默、其余 warn）；删除失败 warn。
- **退出前 flush 日志**：托盘退出先 `logging::flush()` 再 `app.exit(0)`。
- **托盘菜单只用普通 `MenuItem`，别换成 `IconMenuItem`**（tray.rs 有注释）：菜单项左侧那条留白确实是系统给图标/勾选预留的栏位，但拿图标去填的代价是整个菜单掉进 Windows 旧版（非主题化）绘制路径——muda 的 `to_hbitmap()` 造的是 `BI_RGB` 的 DIB、没做 alpha 预乘，配上 `MIIM_BITMAP`/`hbmpItem` 后系统就不按主题化 metrics 排版，表现为字号变小、项间距被压扁、更难点中（2026-09-08 实测后退回）。要既有图标又保住 metrics 只能自绘菜单（`WM_MEASUREITEM`/`WM_DRAWITEM`），为两个菜单项不值当。

## 构建 / 检查 / 打包

```powershell
pnpm exec tsc --noEmit          # 前端必须 0 错误
pnpm lint                       # eslint 9 flat config，必须 0 错误 0 警告
cargo clippy --workspace --all-targets   # 必须 0 警告（保持住）
cargo test --workspace          # 71 个测试必须全绿（core 26 + src-tauri 45）
```

**发布物只有绿色版 zip**（用户要求，2026-09-08 起）：构建跳过 bundle，
不产 NSIS/MSI，也就不需要签名环境变量：

```bash
pnpm tauri build --no-bundle < /dev/null
pwsh scripts/pack-portable.ps1  # → Release\QBILanZou-<ver>-win.zip（只压单个 exe）
```

打完包**把安装包类产物删干净**：`target/release/bundle/`、`target/release/nsis/`、
`target/release/wix/`，`Release/` 里只留当前版本的 zip。

只有要发**应用内自动更新**时才做完整构建（updater 校验 NSIS 包 + `.sig`，
`--no-bundle` 不产 `.sig`，latest.json 无从填）：

```bash
export TAURI_SIGNING_PRIVATE_KEY="$(cat .updater-keys/qbilanzou.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
pnpm tauri build < /dev/null
```

私钥仅存本机（已 gitignore）。发版三处版本号：tauri.conf.json / src-tauri/Cargo.toml / package.json。

## 已踩过的坑（勿重复）

- Rust `///` 文档注释**不能**写在函数参数上（编译错误），用 `//`。
- Tauri v2：JS camelCase 参数自动映射 Rust snake_case；app 内部命令不需要 capability。
- 前端 invoke 事件：`sync://status`（单行状态合并）、`sync://task-done`、`transfer://updated`；App.tsx 里 listen 合并进 zustand。
- 测试环境开着系统代理（如 Clash）时，reqwest 默认走系统代理会把本机 mock 请求拦成 502 → client.rs 已在 `#[cfg(test)]` 给三个 reqwest client 加 no_proxy。新增测试服务器时沿用。
- React：`<Form>` 必须绑 `form={form}`；AutoComplete onChange 有空值抖动用 filledUserRef 守卫；**异步回填密码必须回读当前用户名且不得覆盖手输**（Login.tsx pwdEditedRef）。AutoComplete 是 rc-select 的 combobox 模式，`defaultActiveFirstOption` 恒为 false、backfill 未开——下拉首项不会被回车静默选中，"改账号后报密码错"排查过不是这条路径（2026-09-08）。
- **拖拽的目标目录必须在 drop 那一刻 `useStore.getState()` 现取**：onDragDropEvent 只在挂载时注册一次，闭包捕获的 folderId 会永远停在 0，用户切到子目录后拖入的文件静默传到根目录（看不出来，比报错更糟）。同理遮罩层要 `pointerEvents:none`——原生 drag-drop 不经过 DOM，遮罩接管 onDrop 没有意义，只会挡住表格。
- **右上角只显示账号与容量，刷新入口唯一**：按钮行的「刷新」按钮调 `refreshAll()`（容量+列表+目录树+同步状态），三者走 `Promise.allSettled` 并行：串行 await 时容量请求一失败，列表就永远刷不到。**点击不转圈也不弹提示**（列表与容量数字自身变化即反馈）。回收站页的「刷新」是重拉回收站列表 + `refreshAccount()`，不是 refreshAll（那会刷文件列表，对该页无意义）。
- **上传/下载不自动弹传输面板**：在传数量由右下角悬浮按钮左侧的胶囊分上传/下载显示，有失败任务时按钮上加红点。面板开关状态存 settings 的 `transfer_panel_open`，`boot()` 里 `restoreTransferPanel()` 恢复，默认关闭。
- **文件页按钮行在选中态整条换成"选择工具栏"**（已选 N 项 / 下载 / 移动 / 删除 / 取消选择），不是在常规按钮后面追加：追加时总宽超过窗口最小宽度（960 − 侧栏 220）必然换行。别为了塞按钮去抬 `set_min_size`。
- **store 导航竞态**：openFolder/jumpTo/refresh/openFolderFromTree 走 navSeq 序号，响应落地时序号已变则丢弃；login/logout 重置 folderId/crumbs 并作废在途响应。
- 写工具拒绝重建已删除的文件时，可用 pwsh `[System.IO.File]::WriteAllText`。
- pwsh 调用务必带 `workdir`（项目根 D:\AiWDrectory\QBILanZou），否则 pnpm 找不到 package.json。
- 本机上 `pnpm exec tsc --noEmit` 的输出会被 pnpm 自己的安装日志盖掉，看着像"通过"。直接调 `./node_modules/.bin/tsc --noEmit` 并看退出码。
- 打包时若 release\ 的 exe 被占用（应用正在运行），Copy-Item 会失败——先退出应用再 pack。
- **签名环境变量别在 PowerShell 里用 `$env:X = ''` 设空密码**：PowerShell 赋空串等于删除该变量，签名器读不到就**转去等 stdin 输入密码**——两个 bundle 都出完了却永远不返回，看着像"卡在打包最后一步"。用 bash `export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""`（空值能保留），并且 build 命令挂 `< /dev/null`（2026-09-08 踩过）。
- 批量 sed 改名时替换串含被替换串（如 `IlanZouClient`→`QbIlanZouClient`）不是幂等的，同一文件跑两遍会出现 `QbQb...`——sed 前对文件列表去重。

## 代码约定

- 提交前：tsc + clippy + cargo test 三绿。
- 用户可见文案全部中文；不写"网页端/官方客户端才有"的过时提示。
- 同步页/回收站页表格不使用 useResizableColumns（固定列宽）；文件页与搜索弹窗使用。
- 状态列规范：`已同步 X（云端 Y）` / `待同步 N` / `进行中…` / `错误`，不显示"云端缺失 N"红标。
- 删除联动默认关闭；同步云端目标固定为 `全部文件/同步/<同名文件夹>`。
- 诊断日志用 tracing::info 中文语句（登录/凭据/对账/删除联动），便于读 %APPDATA%\com.qbilanzou.desktop\logs 排查用户问题。

## 测试账号（仅本地验证用）

不写进仓库。账号与密码都在本机凭据管理器里（Windows 凭据管理器 →
"普通凭据"，条目名 `<登录手机号>.QBILanZou`；更名前旧条目 `*.ILanZouDesktop` 不再被读取），
用 `creds::accounts_list` 或应用右上角的账号菜单就能看到有哪些。

> 本仓库是公开的：手机号、密码、token、日志里的 `appToken` 一律不要提交。
