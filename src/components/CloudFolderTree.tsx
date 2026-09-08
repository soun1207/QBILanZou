// 云端目录懒加载树（侧栏 / 移动弹窗 / 同步目录选择 共用）
// - 受控展开：treeVersion 变化时重拉根层 + 已展开层，未展开的节点下次展开时重新拉取
import { useCallback, useEffect, useRef, useState } from "react";
import { Tree } from "antd";
import { FolderOutlined } from "@ant-design/icons";
import type { DataNode } from "antd/es/tree";
import { api } from "../api";
import { useStore } from "../store";

interface Props {
  onSelect?: (id: number, name: string, chain: { id: number; name: string }[]) => void;
  selectedId?: number;
  rootTitle?: string;
  height?: number;
}

export default function CloudFolderTree({ onSelect, selectedId, rootTitle = "全部文件", height }: Props) {
  const treeVersion = useStore((s) => s.treeVersion);
  const [treeData, setTreeData] = useState<DataNode[]>([
    { key: 0, title: rootTitle, icon: <FolderOutlined />, children: [] },
  ]);
  const [expandedKeys, setExpandedKeys] = useState<React.Key[]>([0]);
  const loadedRef = useRef<Set<number>>(new Set([0]));
  const expandedRef = useRef<number[]>([0]);

  const loadChildren = useCallback(async (key: number): Promise<DataNode[]> => {
    const list = await api.listDir(key);
    return list
      .filter((i) => i.isFolder)
      .map((i) => ({
        key: i.id,
        title: i.name,
        icon: <FolderOutlined />,
        isLeaf: false,
        children: [],
      }));
  }, []);

  // 初次挂载 + treeVersion 变化时：重拉根层；已展开的层重拉；其余层失效待展开时重拉
  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        const rootChildren = await loadChildren(0);
        if (!alive) return;
        const patches = new Map<number, DataNode[]>();
        for (const k of expandedRef.current) {
          if (k === 0) continue;
          try {
            patches.set(k, await loadChildren(k));
          } catch {
            /* 拉取失败的层保留旧数据 */
          }
        }
        loadedRef.current = new Set([0, ...expandedRef.current]);
        setTreeData((prev) => {
          const walk = (nodes: DataNode[]): DataNode[] =>
            nodes.map((n) => {
              const key = n.key as number;
              const fresh = key === 0 ? rootChildren : patches.get(key);
              const kids = fresh ?? n.children;
              return {
                ...n,
                children: kids ? walk(kids) : kids,
                // 只有刚拉过的层才敢下"没有子目录"的结论；没拉过的层
                // children 也是 []，那是"还没加载"，不是"确实是空的"
                isLeaf: fresh ? fresh.length === 0 : n.isLeaf,
              };
            });
          return walk(prev);
        });
      } catch {
        /* 初始化失败静默 */
      }
    })();
    return () => {
      alive = false;
    };
  }, [treeVersion, loadChildren]);

  const onLoadData = useCallback(
    async (node: DataNode): Promise<void> => {
      const key = node.key as number;
      if (loadedRef.current.has(key)) return;
      const children = await loadChildren(key);
      loadedRef.current.add(key);
      setTreeData((prev) => {
        const walk = (nodes: DataNode[]): DataNode[] =>
          nodes.map((n) =>
            n.key === key
              ? // 拉完才知道这个文件夹底下有没有子目录：空的就标成叶子，
                // 展开箭头收掉，不然用户点了半天什么也不会展开
                { ...n, children, isLeaf: children.length === 0 }
              : { ...n, children: n.children ? walk(n.children) : n.children },
          );
        return walk(prev);
      });
    },
    [loadChildren],
  );

  return (
    <div className={height ? "directory-scroll" : undefined} style={height ? { overflow: "auto", height } : undefined}>
      <Tree
        showIcon
        blockNode
        treeData={treeData}
        loadData={onLoadData}
        expandedKeys={expandedKeys}
        onExpand={(keys) => {
          setExpandedKeys(keys);
          expandedRef.current = keys as number[];
        }}
        selectedKeys={selectedId !== undefined ? [selectedId] : []}
        onSelect={(keys) => {
          const k = keys[0] as number | undefined;
          if (k === undefined) return;
          // 完整祖先链（不含根"全部文件"）：面包屑显示 全部文件/uu/AA 全路径
          const findChain = (
            nodes: DataNode[],
            id: number,
            acc: { id: number; name: string }[],
          ): { id: number; name: string }[] | undefined => {
            for (const n of nodes) {
              const next = [...acc, { id: n.key as number, name: String(n.title) }];
              if (n.key === id) return next;
              if (n.children) {
                const r = findChain(n.children, id, next);
                if (r) return r;
              }
            }
            return undefined;
          };
          const chain = (findChain(treeData, k, []) ?? []).filter((c) => c.id !== 0);
          onSelect?.(k, chain.length ? chain[chain.length - 1].name : "…", chain);
        }}
      />
    </div>
  );
}
