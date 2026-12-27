import { useState } from "react";
import { Button } from "@bixlab/mtone";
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
  return (
    <div className="monitor-stack">
      <div className="monitor-toolbar">
        <div className="topbar-group monitor-switches" role="group" aria-label="资源">
          {resources.map(([id, text]) => (
            <Button key={id} size="small" aria-pressed={resource === id} onClick={() => setResource(id)}>
              {text}
            </Button>
          ))}
        </div>
        {views.every(({ lines }) => lines.every(({ series }) => !series?.points.some((p) => p.value != null))) &&
          <span className="muted">所选资源暂无压力采样。</span>}
      </div>
      <div className="charts-grid">
        {views.map(({ id, name, lines }) => (
          <MonitorChart key={id} title={name} unit="%" theme={theme} live={live} lines={lines} />
        ))}
      </div>
      <details className="monitor-fold">
        <summary>了解 PSI 停顿范围</summary>
        <p className="muted">
          PSI 表示任务因资源竞争发生停顿的时间占比。some 包含至少一个任务停顿的时段，full 表示所有非空闲任务同时停顿。
          {resource === "cpu" && " 整机 CPU 仅显示 some。"}
          {!live && " 历史读数按采样桶内的有效覆盖时长计算。"}
        </p>
      </details>
    </div>
  );
}
