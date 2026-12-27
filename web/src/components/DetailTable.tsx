import { useState, type ReactNode } from "react";
import { DataTable } from "@bixlab/mtone";
import { CompactDetails, CompactFields, CompactList, CompactRow, useCompactLayout, type CompactField } from "./CompactList";

// Use the same labels, units and state renderers in the table and the narrow list.
export type DetailColumn<T> = {
  key: string;
  dataIndex: keyof T;
  title: string;
  width: number;
  render?: (value: unknown, row: T) => ReactNode;
  rawLabel?: string;
  compact?: "label" | "badge" | "summary";
};

export function DetailTable<T extends object>({ columns, dataSource, rowKey, width }: {
  columns: DetailColumn<T>[];
  dataSource: T[];
  rowKey: (row: T) => string;
  width: number;
}) {
  const compact = useCompactLayout();
  const [page, setPage] = useState(1);
  if (!compact) {
    return <DataTable<T> rowKey={rowKey} size="small" columns={columns} dataSource={dataSource}
      scroll={{ x: width }} pagination={false} />;
  }

  return <CompactList rows={dataSource} rowKey={rowKey} page={page} onPageChange={setPage}
    pageSize={10} emptyText="暂无记录" render={row => {
      let label: ReactNode;
      let badge: ReactNode;
      const summary: CompactField[] = [];
      const details: CompactField[] = [];
      for (const column of columns) {
        const value = row[column.dataIndex];
        const content = column.render ? column.render(value, row) : String(value ?? "—");
        if (column.rawLabel) details.push([column.rawLabel, String(value ?? "—")]);
        if (column.compact === "label") label = content;
        else if (column.compact === "badge") badge = content;
        else (column.compact === "summary" ? summary : details).push([column.title, content]);
      }
      return <CompactRow label={label} badge={badge} details={<CompactDetails fields={details} />}>
        {summary.length > 0 && <CompactFields fields={summary} />}
      </CompactRow>;
    }} />;
}
