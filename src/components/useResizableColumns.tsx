// 可拖拽调宽的表格列（antd Table 通用）
// 用法：
//   const { resColumns, components } = useResizableColumns(columns, { name: 260, size: 110 });
//   <Table columns={resColumns} components={components} ... />
import { useEffect, useState } from "react";

type AnyColumn = { key?: string; dataIndex?: string; width?: number; [k: string]: unknown };

export function ResizableTitle(
  props: React.HTMLAttributes<HTMLTableCellElement> & {
    onResizeStart?: (e: React.MouseEvent) => void;
    width?: number;
  },
) {
  const { onResizeStart, width, ...rest } = props;
  if (!width) return <th {...rest} />;
  return (
    <th {...rest} style={{ ...rest.style, position: "relative" }}>
      {rest.children}
      <span
        onMouseDown={(e) => {
          e.preventDefault();
          e.stopPropagation();
          onResizeStart?.(e);
        }}
        style={{ position: "absolute", right: -4, top: 0, bottom: 0, width: 9, cursor: "col-resize", zIndex: 2 }}
      />
    </th>
  );
}

export function useResizableColumns(cols: AnyColumn[], defaults: Record<string, number>) {
  const [widths, setWidths] = useState<Record<string, number>>(defaults);
  const [resizing, setResizing] = useState<{ key: string; startX: number; startW: number } | null>(null);

  useEffect(() => {
    if (!resizing) return;
    const move = (e: MouseEvent) =>
      setWidths((w) => ({ ...w, [resizing.key]: Math.max(64, resizing.startW + e.clientX - resizing.startX) }));
    const up = () => setResizing(null);
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
    return () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
  }, [resizing]);

  const resColumns = cols.map((c) => {
    const key = c.key ?? c.dataIndex;
    if (!key || widths[key] === undefined) return c;
    return {
      ...c,
      width: widths[key],
      onHeaderCell: (col: { width?: number }) => ({
        width: col.width,
        onResizeStart: (e: React.MouseEvent) =>
          setResizing({ key, startX: e.clientX, startW: widths[key] }),
      }),
    };
  });

  return { resColumns, components: { header: { cell: ResizableTitle } } };
}
