import { useState, type ReactNode } from "react";
import { Button } from "@bixlab/mtone";
import { useCompactLayout } from "../../components/CompactList";
import { DetailTable, type DetailColumn } from "../../components/DetailTable";

const DESKTOP_ROWS = 40;

export function column<T>(
  key: keyof T & string,
  title: string,
  width: number,
  render?: (row: T) => ReactNode,
  compact?: DetailColumn<T>["compact"],
): DetailColumn<T> {
  return {
    key, title, width, compact, dataIndex: key,
    render: render && ((_value, row) => render(row)),
  };
}

export function DaeTable<T extends object>({ rows, columns, rowKey, empty }: {
  rows: T[];
  columns: DetailColumn<T>[];
  rowKey: (row: T) => string;
  empty?: string;
}) {
  const compact = useCompactLayout();
  const [page, setPage] = useState(1);
  if (!rows.length) return <p className="muted" role="status">{empty ?? "暂无记录"}</p>;
  const pageCount = Math.ceil(rows.length / DESKTOP_ROWS);
  const current = Math.min(page, pageCount);
  return <>
    <DetailTable rowKey={rowKey} columns={columns}
      width={columns.reduce((sum, item) => sum + item.width, 0)}
      dataSource={compact ? rows : rows.slice((current - 1) * DESKTOP_ROWS, current * DESKTOP_ROWS)}
    />
    {!compact && pageCount > 1 && <div className="module-badges">
      <Button size="small" disabled={current === 1} onClick={() => setPage(current - 1)}>上一页</Button>
      <span className="muted tabular" aria-live="polite">{current} / {pageCount} 页</span>
      <Button size="small" disabled={current === pageCount} onClick={() => setPage(current + 1)}>下一页</Button>
    </div>}
  </>;
}
