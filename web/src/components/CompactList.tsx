import { Fragment, useMemo, useSyncExternalStore, type Key, type ReactNode } from "react";
import { Button } from "@bixlab/mtone";
import "./compact-list.css";

export function useCompactLayout(maxWidth = 760) {
  const media = useMemo(() => {
    const query = window.matchMedia(`(max-width: ${maxWidth}px)`);
    return {
      subscribe(callback: () => void) {
        query.addEventListener("change", callback);
        return () => query.removeEventListener("change", callback);
      },
      matches: () => query.matches,
    };
  }, [maxWidth]);
  return useSyncExternalStore(media.subscribe, media.matches, () => false);
}

export type CompactField = [label: string, value: ReactNode];

export function CompactFields({ fields }: { fields: CompactField[] }) {
  return (
    <dl className="compact-fields">
      {fields.map(([label, value]) => (
        <div key={label}>
          <dt className="muted">{label}</dt>
          <dd>{value === "" || value == null ? "—" : value}</dd>
        </div>
      ))}
    </dl>
  );
}

export function CompactDetails({ fields, children }: { fields: CompactField[]; children?: ReactNode }) {
  return (
    <details className="compact-details">
      <summary>详情</summary>
      <CompactFields fields={fields} />
      {children}
    </details>
  );
}

export function CompactRow({
  label, badge, children, details,
}: {
  label: ReactNode;
  badge?: ReactNode;
  children?: ReactNode;
  details?: ReactNode;
}) {
  return (
    <li className="compact-row">
      <div className="compact-row-heading">
        <strong>{label}</strong>
        {badge}
      </div>
      {children}
      {details}
    </li>
  );
}

export function CompactList<T>({
  rows, rowKey, render, page, onPageChange, pageSize, emptyText,
}: {
  rows: readonly T[];
  rowKey: (row: T) => Key;
  render: (row: T) => ReactNode;
  page: number;
  onPageChange: (page: number) => void;
  pageSize: number;
  emptyText: string;
}) {
  if (!rows.length) return <p className="compact-empty muted" role="status">{emptyText}</p>;
  const pageCount = Math.ceil(rows.length / pageSize);
  const current = Math.min(page, pageCount);
  return (
    <>
      <ul className="compact-list" role="list">
        {rows.slice((current - 1) * pageSize, current * pageSize).map((row) => (
          <Fragment key={rowKey(row)}>{render(row)}</Fragment>
        ))}
      </ul>
      {pageCount > 1 && (
        <div className="compact-pagination">
          <Button size="small" disabled={current === 1} onClick={() => onPageChange(current - 1)}>上一页</Button>
          <span className="muted tabular" aria-live="polite">{current} / {pageCount} 页</span>
          <Button size="small" disabled={current === pageCount} onClick={() => onPageChange(current + 1)}>下一页</Button>
        </div>
      )}
    </>
  );
}
