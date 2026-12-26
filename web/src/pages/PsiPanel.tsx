import { useState } from "react";
import { Button, DataTable, type DataTableColumn } from "@bixlab/mtone";
import { MonitorChart, type MonitorProps } from "./SystemMonitor";

const resources = [
  ["cpu", "CPU"],
  ["memory", "内存"],
  ["io", "I/O"],
] as const;

const windows = [
  ["10 秒", "sys.psi.avg10_pct"],
  ["60 秒", "sys.psi.avg60_pct"],
  ["300 秒", "sys.psi.avg300_pct"],
] as const;

type Resource = typeof resources[number][0];
type Stall = "some" | "full";
type Reading = {
  id: Stall;
  name: string;
  avg10: string;
  avg60: string;
  avg300: string;
};

const columns: DataTableColumn<Reading>[] = [
  { title: "停顿范围", dataIndex: "name" },
  { title: "10 秒", dataIndex: "avg10" },
  { title: "60 秒", dataIndex: "avg60" },
  { title: "300 秒", dataIndex: "avg300" },
];

function percent(value: number | null | undefined) {
  return value == null ? "无数据" : `${value.toFixed(2)}%`;
}

export function PsiPanel({ series, theme, live }: MonitorProps) {
  const [resource, setResource] = useState<Resource>("cpu");
  const stalls: Stall[] = resource === "cpu" ? ["some"] : ["some", "full"];
  const views = stalls.map((stall) => ({
    id: stall,
    name: stall === "some" ? "部分任务（some）" : "全部非空闲任务（full）",
    lines: windows.map(([name, metricId]) => ({
      name,
      series: series.find((entry) =>
        entry.metricId === metricId && entry.labels.resource === resource && entry.labels.stall === stall),
    })),
  }));
  const latestTime = Math.max(...views.flatMap(({ lines }) =>
    lines.map(({ series: entry }) => entry?.points.at(-1)?.time ?? -Infinity),
  ));
  const latestValue = (entry: (typeof series)[number] | undefined) => {
    const point = entry?.points.at(-1);
    return point?.time === latestTime ? point.value : null;
  };
  const readings: Reading[] = views.map(({ id, name, lines }) => ({
    id,
    name,
    avg10: percent(latestValue(lines[0].series)),
    avg60: percent(latestValue(lines[1].series)),
    avg300: percent(latestValue(lines[2].series)),
  }));

  return (
    <section aria-label="系统资源压力 PSI">
      <div className="section-header">
        <div className="topbar-group" role="group" aria-label="资源">
          {resources.map(([id, text]) => (
            <Button key={id} size="small" aria-pressed={resource === id} onClick={() => setResource(id)}>
              {text}
            </Button>
          ))}
        </div>
      </div>
      <p className="muted">
        PSI 表示任务因资源竞争发生停顿的时间占比。some 包含至少一个任务停顿的时段，full 表示所有非空闲任务同时停顿。
        {resource === "cpu" && "整机 CPU 仅显示 some。"}
        {!live && "表格显示最近一个历史采样桶，按有效覆盖时长计算均值。"}
      </p>
      <DataTable<Reading> rowKey="id" size="small" columns={columns} dataSource={readings} pagination={false} />
      {views.map(({ id, name, lines }) => (
        <MonitorChart key={id} title={name} unit="%" theme={theme} lines={lines} />
      ))}
    </section>
  );
}
