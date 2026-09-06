import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  App as AntApp,
  Breadcrumb,
  Button,
  Dropdown,
  Empty,
  Input,
  Layout,
  message,
  Modal,
  Space,
  Spin,
  Table,
  Tooltip,
  Typography,
} from "antd";
import {
  DeleteOutlined,
  DownloadOutlined,
  EditOutlined,  EyeOutlined,
  FileOutlined,
  FolderAddOutlined,
  FolderOpenOutlined,
  FolderOutlined,
  LoginOutlined,
  LogoutOutlined,
  ReloadOutlined,
  SearchOutlined,
  ShareAltOutlined,
  SwapOutlined,
  UploadOutlined,
  UserOutlined,
} from "@ant-design/icons";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api, AccountRow, FileNode, nodeKey, PreviewData } from "../api";
import { useStore } from "../store";
import { fmtSize } from "../format";
import CloudFolderTree from "./CloudFolderTree";
import { useResizableColumns } from "./useResizableColumns";

const { Header, Content } = Layout;

function joinPath(dir: string, name: string): string {
  const d = dir.replace(/[\\/]+$/, "");
  return `${d}\\${name}`;
}

/**
 * 远端文件名可能带 Windows 非法字符/保留名，直接拼进下载路径会得到
 * 无法创建的文件名（任务落地成"文件创建失败"）。与后端清洗规则一致：
 * 非法字符替换为 _、去掉结尾点/空格、保留名前加 _、全空兜底为 _。
 */
function sanitizeFileName(name: string): string {
  let n = name.replace(/[\\/:*?"<>|]/g, "_").replace(/[. ]+$/, "");
  const stem = n.split(".")[0];
  if (/^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i.test(stem)) n = `_${n}`;
  return n || "_";
}

export default function FilesPage() {
  const { modal } = AntApp.useApp();
  const account = useStore((s) => s.account);
  const crumbs = useStore((s) => s.crumbs);
  const items = useStore((s) => s.items);
  const loading = useStore((s) => s.loading);
  const folderId = useStore((s) => s.folderId);
  const refresh = useStore((s) => s.refresh);
  const openFolder = useStore((s) => s.openFolder);
  const jumpTo = useStore((s) => s.jumpTo);
  const logout = useStore((s) => s.logout);
  const refreshAccount = useStore((s) => s.refreshAccount);
  const setReloginMode = useStore((s) => s.setReloginMode);
  const openRelogin = useStore((s) => s.openRelogin);
  const toggleTransferPanel = useStore((s) => s.toggleTransferPanel);
  const refreshSyncStatuses = useStore((s) => s.refreshSyncStatuses);
  const bumpTree = useStore((s) => s.bumpTree);
  const openFolderFromTree = useStore((s) => s.openFolderFromTree);

  const [keyword, setKeyword] = useState("");
  const [selected, setSelected] = useState<React.Key[]>([]);
  const [mkdirOpen, setMkdirOpen] = useState(false);
  const [mkdirName, setMkdirName] = useState("");
  const [renaming, setRenaming] = useState<FileNode | null>(null);
  const [renameValue, setRenameValue] = useState("");
  const [uploading, setUploading] = useState(false);
  const [movePicked, setMovePicked] = useState<number | null>(null);
  /** 目标文件夹的祖先链（不含根）：用来拦"把文件夹移进它自己的子孙里" */
  const [movePickedChain, setMovePickedChain] = useState<{ id: number; name: string }[]>([]);
  // M3 多账号（账号变化时重载历史列表）
  const [accounts, setAccounts] = useState<AccountRow[]>([]);
  useEffect(() => {
    api.accountsList().then(setAccounts).catch(() => {});
  }, [account?.account]);

  // 历史行"退出"：仅从右上角清单移除（密码保留，登录窗重新登录后自动回来）。
  // 必须定义在 accountMenuItems 之前：useMemo 的闭包引用它，写在后面时靠的是
  // 函数提升之外的侥幸（每次渲染重建的箭头函数在 memo 命中时会是旧的那个）。
  const doDetachAccount = useCallback(
    (u: string) => {
      modal.confirm({
        title: `退出账号 ${u}？`,
        content: "将从右上角账号列表移除该账号（保存的密码保留，可在登录窗口重新登录后自动恢复）。",
        okText: "退出",
        onOk: async () => {
          try {
            await api.accountDetach(u);
            setAccounts(await api.accountsList());
            void message.success(`已退出 ${u}`);
          } catch (e) {
            void message.error(String(e));
          }
        },
      });
    },
    [modal],
  );

  const accountMenuItems = useMemo(() => {
    const others = accounts.filter((r) => r.user !== account?.loginUser);
    // 行为四分：当前账号=退出登录；历史+有密码=切换+退出图标；
    // 本会话登录过（session，切走后免密切回）=切换+退出图标；
    // 历史+无密码且本会话未登录过（不可切换）="登录"图标 → 登录窗预填账号
    const row = (user: string, officialId: string | null, isCur: boolean, saved = true, session = true) => {
      const loginEntry = !isCur && !saved && !session;
      return {
        key: isCur ? "cur" : loginEntry ? `login:${user}` : `switch:${user}`,
        disabled: isCur,
        label: (
          <span style={{ display: "inline-flex", alignItems: "center", gap: 4, minWidth: 200 }}>
            <span style={isCur ? { color: "#cf1322", fontWeight: 500 } : undefined}>
              {isCur
                ? `${account?.account}（${account?.loginUser}）`
                : officialId
                  ? `${officialId}（${user}）`
                  : user}
            </span>
            <Button
              type="text"
              size="small"
              danger={isCur}
              icon={loginEntry ? <LoginOutlined /> : <LogoutOutlined />}
              title={isCur ? "退出登录" : loginEntry ? "登录该账号" : "退出该账号"}
              style={{ marginLeft: "auto", width: 22, height: 22 }}
              onClick={(e) => {
                e.stopPropagation();
                if (isCur) {
                  logout();
                } else if (loginEntry) {
                  openRelogin(user);
                } else {
                  doDetachAccount(user);
                }
              }}
            />
          </span>
        ),
      };
    };
    return [
      row(account?.loginUser ?? "-", null, true),
      ...(others.length
        ? [
            { type: "divider" as const },
            ...others.map((r) => row(r.user, r.officialId, false, r.saved, r.session)),
          ]
        : []),
      { type: "divider" as const },
      { key: "relogin", label: "登录其他账号…" },
      { key: "logout", label: "退出登录（保留账号）" },
    ];
  }, [accounts, account, logout, openRelogin, doDetachAccount]);

  const onAccountMenu = async ({ key }: { key: string }) => {
    if (key === "logout") {
      await logout();
      return;
    }
    if (key === "relogin") {
      setReloginMode(true);
      return;
    }
    if (key.startsWith("login:")) {
      // 未保存密码的账号：打开登录窗并预填账号，只需输密码
      openRelogin(key.slice(6));
      return;
    }
    if (key.startsWith("switch:")) {
      const u = key.slice(7);
      try {
        await api.accountSwitch(u);
        void message.success(`已切换到 ${u}`);
        setAccounts(await api.accountsList());
        await refreshAccount();
        // 侧栏目录树只在 treeVersion 变化时重拉；不 bump 的话切号后
        // 树里还是上一个账号的文件夹
        bumpTree();
        await openFolder(0, "全部文件");
      } catch (e) {
        void message.error(String(e));
      }
    }
  };
  // M2
  const [searchOpen, setSearchOpen] = useState(false);
  const [shareTarget, setShareTarget] = useState<FileNode | null>(null);
  const [moveTargets, setMoveTargets] = useState<FileNode[] | null>(null);
  const [preview, setPreview] = useState<{
    open: boolean;
    loading: boolean;
    node: FileNode | null;
    data: PreviewData | null;
  }>({ open: false, loading: false, node: null, data: null });
  /** 预览请求序号：关掉弹窗或改看别的文件后，在途结果不能再把窗口顶回来 */
  const previewSeqRef = useRef(0);

  // ---------- 操作 ----------

  const doUpload = async () => {
    const picked = await openDialog({ multiple: true, title: "选择要上传的文件" });
    if (!picked) return;
    const paths = Array.isArray(picked) ? picked : [picked];
    if (!paths.length) return;
    setUploading(true);
    try {
      await api.transferAddUploads(paths, folderId);
      toggleTransferPanel(true);
    } catch (e) {
      void message.error(`加入队列失败：${String(e)}`);
    } finally {
      setUploading(false);
    }
  };

  const doDownload = async (files: FileNode[]) => {
    const real = files.filter((f) => !f.isFolder);
    if (!real.length) {
      void message.info("请选择要下载的文件");
      return;
    }
    const dir = await openDialog({
      directory: true,
      title: "选择保存位置",
      defaultPath: (await api.settingGet("download_dir").catch(() => null)) ?? undefined,
    });
    if (!dir || Array.isArray(dir)) return;
    try {
      for (const f of real) {
        await api.transferAddDownload(f.id, f.name, joinPath(dir, sanitizeFileName(f.name)), f.size);
      }
      toggleTransferPanel(true);
    } catch (e) {
      void message.error(`加入队列失败：${String(e)}`);
    }
  };

  const doMkdir = async () => {
    const name = mkdirName.trim();
    if (!name) return;
    try {
      await api.mkdir(folderId, name);
      setMkdirOpen(false);
      setMkdirName("");
      void message.success("目录已创建");
      bumpTree();
      await refresh();
    } catch (e) {
      void message.error(`创建失败：${String(e)}`);
    }
  };

  const doRename = async () => {
    if (!renaming) return;
    const name = renameValue.trim();
    if (!name || name === renaming.name) {
      setRenaming(null);
      return;
    }
    try {
      await api.renameEntry(renaming.isFolder, renaming.id, name);
      setRenaming(null);
      bumpTree();
      await refresh();
    } catch (e) {
      void message.error(`重命名失败：${String(e)}`);
    }
  };

  const doDelete = (targets: FileNode[]) => {
    if (!targets.length) return;
    const folderCount = targets.filter((t) => t.isFolder).length;
    modal.confirm({
      title: `确认删除 ${targets.length} 项？`,
      content: folderCount
        ? `包含 ${folderCount} 个文件夹，删除后可在回收站恢复。`
        : "删除后可在回收站恢复。",
      okButtonProps: { danger: true },
      okText: "删除",
      onOk: async () => {
        try {
          await api.deleteEntries(
            targets.filter((t) => !t.isFolder).map((t) => t.id),
            targets.filter((t) => t.isFolder).map((t) => t.id),
          );
          void message.success("已删除");
          setSelected([]);
          bumpTree();
          await refresh();
          await refreshSyncStatuses();
        } catch (e) {
          void message.error(`删除失败：${String(e)}`);
        }
      },
    });
  };

  const doMove = async (targetId: number, targetChain: { id: number; name: string }[] = []) => {
    if (!moveTargets?.length) return;
    // 把文件夹移进它自己（或它的子孙）会让这棵子树从目录树上脱链：
    // 服务端照做，之后谁也进不去，只能靠回收站或网页端捞回来。
    const folders = moveTargets.filter((t) => t.isFolder);
    const self = folders.find((f) => f.id === targetId);
    if (self) {
      void message.error(`不能把文件夹“${self.name}”移动到它自己里面`);
      return;
    }
    const ancestor = folders.find((f) => targetChain.some((c) => c.id === f.id));
    if (ancestor) {
      void message.error(`不能把文件夹“${ancestor.name}”移动到它自己的子目录里`);
      return;
    }
    try {
      await api.moveEntries(
        moveTargets.filter((t) => !t.isFolder).map((t) => t.id),
        moveTargets.filter((t) => t.isFolder).map((t) => t.id),
        targetId,
      );
      setMoveTargets(null);
      void message.success("已移动");
      bumpTree();
      await refresh();
    } catch (e) {
      void message.error(`移动失败：${String(e)}`);
    }
  };

  const closePreview = () => {
    previewSeqRef.current++;
    setPreview({ open: false, loading: false, node: null, data: null });
  };

  const openPreview = (node: FileNode) => {
    // 大文件预览要先下载，期间用户完全可能已经关掉弹窗或点了别的文件；
    // 不带序号校验的话结果回来会把弹窗重新弹出来（还可能是上一个文件的内容）。
    const seq = ++previewSeqRef.current;
    setPreview({ open: true, loading: true, node, data: null });
    api
      .previewFile(node.id, node.name, node.size)
      .then((data) => {
        if (seq !== previewSeqRef.current) return;
        setPreview({ open: true, loading: false, node, data });
      })
      .catch((e) => {
        if (seq !== previewSeqRef.current) return;
        setPreview({ open: false, loading: false, node: null, data: null });
        void message.error(String(e));
      });
  };

  const rowMenu = (record: FileNode) => ({
    items: [
      ...(record.isFolder
        ? []
        : [
            { key: "download", icon: <DownloadOutlined />, label: "下载" },
            { key: "preview", icon: <EyeOutlined />, label: "预览" },
            { key: "share", icon: <ShareAltOutlined />, label: "分享" },
          ]),
      { key: "move", icon: <FolderOpenOutlined />, label: "移动到…" },
      { key: "rename", icon: <EditOutlined />, label: "重命名" },
      { type: "divider" as const },
      { key: "delete", icon: <DeleteOutlined />, label: "删除", danger: true },
    ],
    onClick: ({ key }: { key: string }) => {
      if (key === "download") void doDownload([record]);
      else if (key === "preview") openPreview(record);
      else if (key === "share") setShareTarget(record);
      else if (key === "move") setMoveTargets([record]);
      else if (key === "rename") {
        setRenaming(record);
        setRenameValue(record.name);
      } else if (key === "delete") doDelete([record]);
    },
  });

  // ---------- 表格 ----------

  const filtered = useMemo(() => {
    const kw = keyword.trim().toLowerCase();
    return kw ? items.filter((i) => i.name.toLowerCase().includes(kw)) : items;
  }, [items, keyword]);

  const selectedNodes = useMemo(
    () => items.filter((i) => selected.includes(nodeKey(i))),
    [items, selected],
  );

  const columns = [
    {
      title: "名称",
      dataIndex: "name",
      ellipsis: true,
      render: (_: unknown, r: FileNode) => (
        <Space>
          {r.isFolder ? (
            <FolderOutlined style={{ color: "#2f8af8" }} />
          ) : (
            <FileOutlined style={{ color: "#8c8c8c" }} />
          )}
          {r.isFolder ? (
            <a onClick={() => openFolder(r.id, r.name).catch(() => {})}>{r.name}</a>
          ) : (
            <span>{r.name}</span>
          )}
        </Space>
      ),
    },
    { title: "大小", dataIndex: "size", width: 110, render: (v: number, r: FileNode) => (r.isFolder ? "-" : fmtSize(v)) },
    { title: "修改时间", dataIndex: "updatedAt", width: 180, render: (v: string | null) => v ?? "-" },
    {
      title: "操作",
      key: "actions",
      width: 90,
      render: (_: unknown, r: FileNode) => (
        <Dropdown menu={rowMenu(r)} trigger={["click"]}>
          <Button type="text" size="small" icon={<SwapOutlined rotate={90} />} />
        </Dropdown>
      ),
    },
  ];

  // 列宽状态注入（拖拽手柄）
  const { resColumns, components: resizableComponents } = useResizableColumns(
    columns as Array<{ key?: string; dataIndex?: string; [k: string]: unknown }>,
    { name: 260, size: 110, updatedAt: 180 },
  );

  return (
    <Layout style={{ height: "100%", background: "#fff" }}>
      <Header
        style={{
          background: "#fff",
          borderBottom: "1px solid #f0f0f0",
          padding: "0 16px",
          height: 56,
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
        }}
      >
        <Breadcrumb
          items={crumbs.map((c, i) => ({
            title: i === crumbs.length - 1 ? c.name : <a onClick={() => jumpTo(i).catch(() => {})}>{c.name}</a>,
          }))}
        />
        <Space size={4}>
          <Dropdown
            menu={{
              items: accountMenuItems,
              onClick: onAccountMenu,
            }}
            trigger={["click"]}
          >
            <Button type="text" size="small" icon={<UserOutlined />}>
              {account ? `${account.account}（${account.loginUser}）` : "账号"}
            </Button>
          </Dropdown>
          <Tooltip title="刷新容量">
            <Button type="text" size="small" icon={<ReloadOutlined />} onClick={() => refreshAccount().catch(() => {})} />
          </Tooltip>
        </Space>
      </Header>

      <Content style={{ padding: 12, display: "flex", flexDirection: "column", gap: 10, overflow: "hidden" }}>
        <Space wrap>
          <Button icon={<UploadOutlined />} loading={uploading} onClick={doUpload}>
            上传文件
          </Button>
          <Button icon={<FolderAddOutlined />} onClick={() => setMkdirOpen(true)}>
            新建文件夹
          </Button>
          <Button icon={<ReloadOutlined />} onClick={() => refresh().catch(() => {})} />
          <Input
            allowClear
            prefix={<SearchOutlined />}
            placeholder="搜索当前目录"
            style={{ width: 200 }}
            value={keyword}
            onChange={(e) => setKeyword(e.target.value)}
          />
          <Button icon={<SearchOutlined />} onClick={() => setSearchOpen(true)}>
            全局搜索
          </Button>
          {selectedNodes.length > 0 && (
            <>
              <Button
                icon={<DownloadOutlined />}
                onClick={() => doDownload(selectedNodes)}
                disabled={selectedNodes.every((n) => n.isFolder)}
              >
                下载 {selectedNodes.filter((n) => !n.isFolder).length}
              </Button>
              <Button icon={<FolderOpenOutlined />} onClick={() => setMoveTargets(selectedNodes)}>
                移动 {selectedNodes.length}
              </Button>
              <Button danger icon={<DeleteOutlined />} onClick={() => doDelete(selectedNodes)}>
                删除 {selectedNodes.length}
              </Button>
            </>
          )}
        </Space>

        <div style={{ flex: 1, minHeight: 0, overflow: "auto" }}>
          <Spin spinning={loading}>
            <Table
              rowKey={nodeKey}
              size="middle"
              columns={resColumns as never}
              components={resizableComponents}
              dataSource={filtered}
              locale={{ emptyText: <Empty description="空目录" /> }}
              rowSelection={{ selectedRowKeys: selected, onChange: (keys) => setSelected(keys) }}
              pagination={{ pageSize: 50, showSizeChanger: false, hideOnSinglePage: true }}
              onRow={(r) => ({
                onDoubleClick: () => (r.isFolder ? openFolder(r.id, r.name).catch(() => {}) : openPreview(r)),
              })}
            />
          </Spin>
        </div>
      </Content>

      {/* 新建文件夹 */}
      <Modal title="新建文件夹" open={mkdirOpen} onOk={doMkdir} onCancel={() => setMkdirOpen(false)} okText="创建" destroyOnHidden>
        <Input placeholder="文件夹名称" value={mkdirName} autoFocus onChange={(e) => setMkdirName(e.target.value)} onPressEnter={doMkdir} />
      </Modal>

      {/* 重命名 */}
      <Modal title="重命名" open={!!renaming} onOk={doRename} onCancel={() => setRenaming(null)} okText="确定" destroyOnHidden>
        <Input value={renameValue} autoFocus onChange={(e) => setRenameValue(e.target.value)} onPressEnter={doRename} />
      </Modal>

      {/* 全局搜索 */}
      <SearchModal open={searchOpen} onClose={() => setSearchOpen(false)} onJump={(id, name) => { setSearchOpen(false); openFolderFromTree(id, name).catch(() => {}); }} />

      {/* 分享 */}
      <ShareModal target={shareTarget} onClose={() => setShareTarget(null)} />

      {/* 移动到 */}
      <Modal
        title={`移动 ${moveTargets?.length ?? 0} 项到…`}
        open={!!moveTargets}
        onCancel={() => {
          setMoveTargets(null);
          setMovePicked(null);
          setMovePickedChain([]);
        }}
        onOk={() => {
          if (movePicked !== null) void doMove(movePicked, movePickedChain);
          setMovePicked(null);
          setMovePickedChain([]);
        }}
        okText="移动到此处"
        okButtonProps={{ disabled: movePicked === null }}
        width={420}
      >
        <div style={{ maxHeight: 420, overflow: "auto" }}>
          <CloudFolderTree
            height={400}
            selectedId={movePicked ?? undefined}
            onSelect={(id, _name, chain) => {
              setMovePicked(id);
              setMovePickedChain(chain);
            }}
          />
        </div>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          选中目标文件夹后点击"移动到此处"
        </Typography.Text>
      </Modal>

      {/* 预览 */}
      <Modal
        title={preview.node?.name ?? "预览"}
        open={preview.open}
        onCancel={closePreview}
        footer={null}
        width={preview.data?.kind === "image" ? 860 : 640}
        destroyOnHidden
      >
        {preview.loading ? (
          <div style={{ display: "grid", placeItems: "center", gap: 12, padding: 60 }}>
            {/* Spin 的 tip 只在"包裹子元素"时渲染，独立使用会被 antd 警告 → 文案自己写 */}
            <Spin size="large" />
            <Typography.Text type="secondary">加载预览…</Typography.Text>
          </div>
        ) : preview.data?.kind === "image" && preview.data.dataUrl ? (
          <img src={preview.data.dataUrl} style={{ maxWidth: "100%", maxHeight: "65vh", display: "block", margin: "0 auto" }} />
        ) : preview.data?.kind === "image" && preview.data.truncated ? (
          <Empty description="图片过大（超过 20MB），请下载后查看" />
        ) : preview.data?.kind === "text" ? (
          preview.data.content ? (
            <pre style={{ maxHeight: "60vh", overflow: "auto", fontSize: 12, whiteSpace: "pre-wrap", wordBreak: "break-all" }}>
              {preview.data.content}
              {preview.data.truncated ? "\n…（内容过长已截断）" : ""}
            </pre>
          ) : (
            <Empty description="文件过大（超过 4MB），请下载后查看" />
          )
        ) : (
          <Empty description="该类型不支持预览，请下载后查看" />
        )}
      </Modal>
    </Layout>
  );
}

// ---------- 全局搜索弹窗 ----------

function SearchModal({ open, onClose, onJump }: { open: boolean; onClose: () => void; onJump: (folderId: number, name: string) => void }) {
  const [kw, setKw] = useState("");
  const [loading, setLoading] = useState(false);
  const [results, setResults] = useState<FileNode[]>([]);
  const [searched, setSearched] = useState(false);

  const columns = [
    {
      key: "name",
      title: "文件名",
      dataIndex: "name",
      render: (_: unknown, r: FileNode) => (
        <Space>
          {r.isFolder ? <FolderOutlined style={{ color: "#2f8af8" }} /> : <FileOutlined />}
          <span>{r.name}</span>
        </Space>
      ),
    },
    { key: "size", title: "大小", width: 100, render: (_: unknown, r: FileNode) => (r.isFolder ? "-" : fmtSize(r.size)) },
    { key: "jump", title: "所在目录", width: 120, render: (_: unknown, r: FileNode) => <a onClick={() => onJump(r.parentId, "…")}>打开</a> },
  ];
  const { resColumns, components } = useResizableColumns(
    columns as Array<{ key?: string; dataIndex?: string; [k: string]: unknown }>,
    { name: 320, size: 100, jump: 120 },
  );

  const doSearch = async () => {
    const k = kw.trim();
    if (!k) return;
    setLoading(true);
    try {
      const r = await api.searchAll(k, 0);
      setResults(r);
      setSearched(true);
    } catch (e) {
      void message.error(String(e));
    } finally {
      setLoading(false);
    }
  };

  return (
    <Modal title="全局搜索" open={open} onCancel={onClose} footer={null} width={640} destroyOnHidden>
      <Space.Compact style={{ width: "100%", marginBottom: 12 }}>
        <Input
          placeholder="输入文件或文件夹名"
          value={kw}
          autoFocus
          onChange={(e) => setKw(e.target.value)}
          onPressEnter={doSearch}
        />
        <Button type="primary" loading={loading} onClick={doSearch}>
          搜索
        </Button>
      </Space.Compact>
      <Table
        rowKey={nodeKey}
        size="small"
        columns={resColumns as never}
        components={components}
        dataSource={results}
        loading={loading}
        locale={{ emptyText: <Empty description={searched ? "无结果" : "输入关键字开始搜索"} /> }}
        pagination={{ pageSize: 10, hideOnSinglePage: true }}
        onRow={(r) => ({ onDoubleClick: () => onJump(r.parentId, "…") })}
      />
    </Modal>
  );
}

// ---------- 分享弹窗 ----------

const TERM_OPTIONS = [
  { value: 1, label: "1 天" },
  { value: 7, label: "7 天" },
  { value: 30, label: "30 天" },
  { value: 0, label: "永久" },
];

/**
 * 4 位随机提取码。不用 `Math.random().toString(36).slice(2, 6)`：
 * 那个串长度不固定（尾部 0 会被省掉，极端情况下只有 1 位），
 * 生成出 1~3 位的码，分享链接会因提取码位数不对而打不开。
 * 字母表 32 个字符（去掉易混的 l/o/0/1），256 % 32 === 0，取模无偏。
 */
function randomCode(): string {
  const ALPHABET = "abcdefghijkmnpqrstuvwxyz23456789";
  const buf = new Uint8Array(4);
  crypto.getRandomValues(buf);
  return Array.from(buf, (b) => ALPHABET[b % ALPHABET.length]).join("");
}

function ShareModal({ target, onClose }: { target: FileNode | null; onClose: () => void }) {
  const [term, setTerm] = useState(7);
  const [useCode, setUseCode] = useState(false);
  const [code, setCode] = useState("");
  const [loading, setLoading] = useState(false);
  const [url, setUrl] = useState("");

  const submit = async () => {
    if (!target) return;
    const c = useCode ? code.trim() : "";
    if (useCode && c.length !== 4) {
      void message.error("提取码需为 4 位");
      return;
    }
    setLoading(true);
    try {
      const u = await api.shareCreate(target.id, c, term);
      setUrl(u);
    } catch (e) {
      void message.error(`创建分享失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  };

  const close = () => {
    setUrl("");
    setCode("");
    setUseCode(false);
    setTerm(7);
    onClose();
  };

  return (
    <Modal
      title={`分享「${target?.name ?? ""}」`}
      open={!!target}
      onCancel={close}
      footer={null}
      width={460}
      destroyOnHidden
    >
      {url ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          <Input.TextArea value={url} autoSize readOnly />
          <Button
            type="primary"
            onClick={() => {
              navigator.clipboard.writeText(url).then(
                () => void message.success("已复制"),
                () => void message.error("复制失败"),
              );
            }}
          >
            复制链接
          </Button>
        </div>
      ) : (
        <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              有效期
            </Typography.Text>
            <div style={{ marginTop: 4 }}>
              {TERM_OPTIONS.map((o) => (
                <Button
                  key={o.value}
                  size="small"
                  type={term === o.value ? "primary" : "default"}
                  style={{ marginRight: 8 }}
                  onClick={() => setTerm(o.value)}
                >
                  {o.label}
                </Button>
              ))}
            </div>
          </div>
          <div>
            {useCode ? (
              <Space>
                <Input
                  maxLength={4}
                  style={{ width: 120 }}
                  placeholder="提取码"
                  value={code}
                  onChange={(e) => setCode(e.target.value)}
                />
                <Button size="small" onClick={() => setUseCode(false)}>
                  不使用提取码
                </Button>
              </Space>
            ) : (
              <Button
                size="small"
                onClick={() => {
                  setCode(randomCode());
                  setUseCode(true);
                }}
              >
                添加提取码
              </Button>
            )}
          </div>
          <Button type="primary" loading={loading} onClick={submit} block>
            创建分享链接
          </Button>
        </div>
      )}
    </Modal>
  );
}
