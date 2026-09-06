// 全局状态（zustand）
import { create } from "zustand";
import { message } from "antd";
import { api, AccountInfo, FileNode, SyncFolderStatus, Task } from "./api";

export type ViewKind = "files" | "recycle" | "sync" | "settings";

interface Crumb {
  id: number;
  name: string;
}

interface AppStore {
  booted: boolean;
  loggedIn: boolean;
  account: AccountInfo | null;
  view: ViewKind;
  folderId: number;
  crumbs: Crumb[];
  items: FileNode[];
  loading: boolean;
  transfers: Task[];
  transferOpen: boolean;
  syncStatuses: SyncFolderStatus[];
  /** 目录树刷新信号：新建/重命名/删除/移动/恢复 后 +1 */
  treeVersion: number;
  /** 冷启动自动登录进行中（登录窗显示取消按钮） */
  autoLoggingIn: boolean;
  /** 已登录状态下打开登录窗换号（QQ 式"登录其他账号"，取消可返回原会话） */
  reloginMode: boolean;
  /** 打开登录窗时要求预填的账号（未保存密码的历史账号点"登录"） */
  reloginUser: string | null;

  boot: () => Promise<void>;
  login: (username: string, password: string, remember?: boolean) => Promise<void>;
  logout: () => Promise<void>;
  refreshAccount: () => Promise<void>;
  setView: (v: ViewKind) => void;
  openFolder: (id: number, name: string) => Promise<void>;
  jumpTo: (index: number) => Promise<void>;
  refresh: () => Promise<void>;
  setTransfers: (t: Task[]) => void;
  toggleTransferPanel: (open?: boolean) => void;
  setSyncStatuses: (s: SyncFolderStatus[]) => void;
  refreshSyncStatuses: () => Promise<void>;
  bumpTree: () => void;
  /** 树节点点击：面包屑重置为完整链路 全部文件/…/目标 */
  openFolderFromTree: (id: number, name: string, chain?: { id: number; name: string }[]) => Promise<void>;
  cancelAutoLogin: () => void;
  setReloginMode: (v: boolean) => void;
  /** 打开登录窗；user 非空则预填账号、光标落密码框 */
  openRelogin: (user?: string) => void;
}

/** 自动登录轮次：取消后使仍在途的登录结果作废 */
let autoLoginEpoch = 0;

/**
 * 目录导航序号（参照 FilesPage 的 previewSeqRef）：每次导航/刷新 +1，
 * 响应落地时序号已变说明用户去了别的目录，慢响应不得覆盖新状态。
 */
let navSeq = 0;

export const useStore = create<AppStore>((set, get) => ({
  booted: false,
  loggedIn: false,
  account: null,
  view: "files",
  folderId: 0,
  crumbs: [{ id: 0, name: "全部文件" }],
  items: [],
  loading: false,
  transfers: [],
  transferOpen: false,
  syncStatuses: [],
  treeVersion: 0,
  autoLoggingIn: false,
  reloginMode: false,
  reloginUser: null,

  boot: async () => {
    // 先亮出登录窗（固定尺寸），再按勾选决定是否自动登录
    set({ booted: true });
    try {
      const auto = await api.settingGet("auto_login").catch(() => null);
      if (auto !== "1") return;
      const epoch = ++autoLoginEpoch;
      set({ autoLoggingIn: true });
      const acc = await api.authAuto().catch(() => null);
      // 取消后忽略在途结果
      if (!get().autoLoggingIn || epoch !== autoLoginEpoch) return;
      if (acc) {
        set({ loggedIn: true, account: acc });
        await get().refresh();
      }
    } finally {
      set({ autoLoggingIn: false });
    }
  },

  cancelAutoLogin: () => {
    autoLoginEpoch++;
    set({ autoLoggingIn: false });
  },

  setReloginMode: (v) => set({ reloginMode: v, reloginUser: null }),

  openRelogin: (user) => set({ reloginMode: true, reloginUser: user ?? null }),

  login: async (username, password, remember = true) => {
    const acc = await api.authLogin(username, password, remember);
    // 与 logout 对齐：换号重登必须回根目录，否则 refresh 会拿旧账号的
    // 目录 ID 刷新新账号（报错或落进 ID 撞号的陌生目录）
    set({ loggedIn: true, account: acc, reloginMode: false, reloginUser: null, folderId: 0, crumbs: [{ id: 0, name: "全部文件" }] });
    await get().refresh();
  },

  logout: async () => {
    await api.authLogout();
    navSeq++;
    set({ loggedIn: false, account: null, items: [], folderId: 0, crumbs: [{ id: 0, name: "全部文件" }] });
  },

  refreshAccount: async () => {
    const acc = await api.accountRefresh();
    set({ account: acc });
  },

  openFolder: async (id, name) => {
    const seq = ++navSeq;
    // 回根目录 = 重置面包屑，不是往后追加。追加的话切号/点"全部文件"
    // 会得到「全部文件 / 子目录 / 全部文件」这样的路径。
    const crumbs = id === 0 ? [{ id: 0, name: "全部文件" }] : [...get().crumbs];
    if (crumbs[crumbs.length - 1]?.id !== id) crumbs.push({ id, name });
    set({ folderId: id, crumbs, loading: true });
    try {
      const items = await api.listDir(id);
      if (seq !== navSeq) return;
      set({ items });
    } catch (e) {
      if (seq !== navSeq) return;
      set({ items: [] });
      throw e;
    } finally {
      if (seq === navSeq) set({ loading: false });
    }
  },

  jumpTo: async (index) => {
    const seq = ++navSeq;
    const crumbs = get().crumbs.slice(0, index + 1);
    const last = crumbs[crumbs.length - 1];
    set({ crumbs, folderId: last.id, loading: true });
    try {
      const items = await api.listDir(last.id);
      if (seq !== navSeq) return;
      set({ items });
    } finally {
      if (seq === navSeq) set({ loading: false });
    }
  },

  refresh: async () => {
    const seq = ++navSeq;
    const { folderId, crumbs } = get();
    set({ loading: true });
    try {
      const items = await api.listDir(folderId);
      if (seq !== navSeq) return;
      // 面包屑兜底：刷新后保持当前层级
      set({ items, crumbs: crumbs.length ? crumbs : [{ id: 0, name: "全部文件" }] });
    } catch (e) {
      // 失败不得穿透：login()/boot() 里 loggedIn 已置 true，穿透出去
      // 会被调用方当成"登录失败"误报；这里按列表加载失败提示
      if (seq === navSeq) void message.error(`目录加载失败：${String(e)}`);
    } finally {
      if (seq === navSeq) set({ loading: false });
    }
  },

  setTransfers: (t) => set({ transfers: t }),

  setView: (v) => set({ view: v }),

  toggleTransferPanel: (open) =>
    set((s) => ({ transferOpen: open ?? !s.transferOpen })),

  setSyncStatuses: (s) => set({ syncStatuses: s }),

  refreshSyncStatuses: async () => {
    try {
      const s = await api.syncStatuses();
      set({ syncStatuses: s });
    } catch {
      /* 忽略 */
    }
  },

  bumpTree: () => set((s) => ({ treeVersion: s.treeVersion + 1 })),

  openFolderFromTree: async (id, name, chain) => {
    const seq = ++navSeq;
    // chain 为树提供的祖先链（不含根）；无链时退回 [全部文件, 目标]
    let crumbs: Crumb[] = [{ id: 0, name: "全部文件" }];
    if (chain && chain.length) {
      crumbs = [...crumbs, ...chain];
    } else if (id !== 0) {
      crumbs.push({ id, name });
    }
    set({ folderId: id, crumbs, loading: true });
    try {
      const items = await api.listDir(id);
      if (seq !== navSeq) return;
      set({ items });
    } catch (e) {
      if (seq !== navSeq) return;
      set({ items: [] });
      throw e;
    } finally {
      if (seq === navSeq) set({ loading: false });
    }
  },
}));
