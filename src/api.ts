// 类型化 IPC 封装：与 src-tauri 命令签名一一对应
import { invoke } from "@tauri-apps/api/core";

export interface AccountInfo {
  userId: string;
  account: string;
  loginUser: string;
  totalBytes: number;
  usedBytes: number;
}

/** 历史账号（officialId 登录过才有） */
export interface AccountRow {
  user: string;
  officialId: string | null;
  /** 是否保存了密码 */
  saved: boolean;
  /** 本会话内是否登录过（切走后可免密切回） */
  session: boolean;
}

export interface FileNode {
  id: number;
  name: string;
  isFolder: boolean;
  size: number;
  updatedAt: string | null;
  parentId: number;
}

/**
 * 表格行主键。文件 ID 和文件夹 ID 是**两套独立的编号**，服务端完全可能
 * 给一个文件夹和一个文件发同一个数字。直接拿 `id` 当 rowKey，同一目录里
 * 撞号的那对行会共用一个 key：勾选其中一个，另一个也跟着被选中（进而被
 * 一起删除/移动），React 也会报 duplicate key。加上类型前缀才唯一。
 */
export const nodeKey = (n: FileNode): string => `${n.isFolder ? "d" : "f"}:${n.id}`;

export type TaskKind = "up" | "down";
export type TaskState = "queued" | "running" | "done" | "error" | "cancelled";

export interface Task {
  id: number;
  kind: TaskKind;
  name: string;
  localPath: string;
  remoteFolder: number;
  fileId: number | null;
  size: number;
  transferred: number;
  state: TaskState;
  error: string | null;
  speedBps: number;
  createdAt: string;
  /** 关联同步目录 id（仅同步任务有；重启恢复后仍保留） */
  syncId?: number | null;
}

export const api = {
  authLogin: (username: string, password: string, remember?: boolean) =>
    invoke<AccountInfo>("auth_login", { username, password, remember: remember ?? true }),
  authGetSaved: (username: string) => invoke<string | null>("auth_get_saved", { username }),
  authAuto: () => invoke<AccountInfo | null>("auth_auto"),
  authLogout: () => invoke<void>("auth_logout"),
  accountRefresh: () => invoke<AccountInfo>("account_refresh"),
  listDir: (folderId: number) => invoke<FileNode[]>("list_dir", { folderId }),
  mkdir: (parentId: number, name: string) => invoke<number>("mkdir", { parentId, name }),
  renameEntry: (isFolder: boolean, id: number, newName: string) =>
    invoke<void>("rename_entry", { isFolder, id, newName }),
  moveEntries: (fileIds: number[], folderIds: number[], targetId: number) =>
    invoke<void>("move_entries", { fileIds, folderIds, targetId }),
  deleteEntries: (fileIds: number[], folderIds: number[]) =>
    invoke<void>("delete_entries", { fileIds, folderIds }),
  transferAddUploads: (paths: string[], folderId: number) =>
    invoke<number[]>("transfer_add_uploads", { paths, folderId }),
  transferAddDownload: (fileId: number, name: string, destPath: string, size: number) =>
    invoke<number>("transfer_add_download", { fileId, name, destPath, size }),
  transferCancel: (id: number) => invoke<void>("transfer_cancel", { id }),
  transferRetry: (id: number) => invoke<void>("transfer_retry", { id }),
  transferSnapshot: () => invoke<Task[]>("transfer_snapshot"),
  transferRemove: (id: number) => invoke<void>("transfer_remove", { id }),
  transferClearFinished: () => invoke<void>("transfer_clear_finished"),
  revealInExplorer: (path: string) => invoke<void>("reveal_in_explorer", { path }),
  // M2
  recycleList: () => invoke<FileNode[]>("recycle_list"),
  recycleRestore: (fileIds: number[], folderIds: number[]) =>
    invoke<void>("recycle_restore", { fileIds, folderIds }),
  recyclePurge: (fileIds: number[], folderIds: number[]) =>
    invoke<void>("recycle_purge", { fileIds, folderIds }),
  recycleClear: () => invoke<void>("recycle_clear"),
  searchAll: (keyword: string, folderId: number) =>
    invoke<FileNode[]>("search_all", { keyword, folderId }),
  shareCreate: (fileId: number, code: string, termDays: number) =>
    invoke<string>("share_create", { fileId, code, termDays }),
  autostartSet: (enabled: boolean) => invoke<void>("autostart_set", { enabled }),
  autostartStatus: () => invoke<boolean>("autostart_status"),
  syncAddFolder: (localPath: string, remoteFolderId: number, remotePath: string, deleteRemote: boolean) =>
    invoke<number>("sync_add_folder", { localPath, remoteFolderId, remotePath, deleteRemote }),
  syncRemoveFolder: (id: number) => invoke<void>("sync_remove_folder", { id }),
  syncUpdateFolder: (id: number, deleteRemote: boolean) =>
    invoke<void>("sync_update_folder", { id, deleteRemote }),
  syncAudit: () => invoke<void>("sync_audit"),
  syncRepairAll: () => invoke<void>("sync_repair_all"),
  syncRepairFolder: (id: number) => invoke<void>("sync_repair_folder", { id }),
  syncStatuses: () => invoke<SyncFolderStatus[]>("sync_statuses"),
  syncRescan: () => invoke<void>("sync_rescan"),
  previewFile: (fileId: number, name: string, size: number) =>
    invoke<PreviewData>("preview_file", { fileId, name, size }),
  // M3
  accountsList: () => invoke<AccountRow[]>("accounts_list"),
  authRememberedUsers: () => invoke<string[]>("auth_remembered_users"),
  accountSwitch: (username: string) => invoke<AccountInfo>("account_switch", { username }),
  accountRemove: (username: string) => invoke<void>("account_remove", { username }),
  accountDetach: (username: string) => invoke<void>("account_detach", { username }),
  settingGet: (key: string) => invoke<string | null>("setting_get", { key }),
  uiWindowMode: (mode: "login" | "main") => invoke<void>("ui_window_mode", { mode }),
  settingSet: (key: string, value: string) => invoke<void>("setting_set", { key, value }),
  updaterCheck: () => invoke<UpdateInfo | null>("updater_check"),
  updaterInstall: () => invoke<void>("updater_install"),
  openLogDir: () => invoke<void>("open_log_dir"),
  diagnosticsExport: (destDir: string) => invoke<string>("diagnostics_export", { destDir }),
};

export interface UpdateInfo {
  version: string;
  notes: string | null;
}

export interface SyncFolderStatus {
  id: number;
  localPath: string;
  remotePath: string;
  remoteFolderId: number;
  deleteRemote: boolean;
  enabled: boolean;
  total: number;
  synced: number;
  pending: number;
  lastError: string | null;
  scanning: boolean;
  cloudCount: number | null;
  missingCloud: number | null;
}

export interface PreviewData {
  kind: "image" | "text" | "none";
  dataUrl: string | null;
  content: string | null;
  truncated: boolean;
}
