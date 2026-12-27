import { useState } from "react";
import { MonitorChart, type MonitorProps, type MonitorSeries } from "./SystemMonitor";

export function diskKey({ labels }: MonitorSeries) {
  return `${labels.device} · ${labels.devno}`;
}

export function DiskIoPanel({ series, theme, live, historyKey, selectHistory }: MonitorProps) {
  const [selected, setSelected] = useState("");
  const devices = series.filter((row) =>
    row.metricId === "sys.disk_io.in_flight" && row.labels.device && row.labels.devno,
  );
  const keys = devices.map(diskKey).sort((a, b) => a.localeCompare(b, "zh-CN", { numeric: true }));
  const current = devices.find((row) => row.points.at(-1)?.value != null);
  const device = historyKey || (keys.includes(selected) ? selected : current ? diskKey(current) : keys[0]);
  if (!device) return null;

  const metrics = new Map(
    series.filter((row) => diskKey(row) === device).map((row) => [row.metricId, row]),
  );
  const line = (id: string, name: string, scale?: number) => ({
    name, series: metrics.get(`sys.disk_io.${id}`), scale,
  });

  return <div className="monitor-stack">
    <div className="monitor-toolbar">
      <label htmlFor="disk-io-device">块设备</label>
      <select id="disk-io-device" className="detail-select" value={device}
        onChange={(e) => (selectHistory ?? setSelected)(e.target.value)}>
        {keys.map((key) => <option key={key} value={key}>{key}</option>)}
      </select>
      {live && metrics.get("sys.disk_io.in_flight")?.points.at(-1)?.value == null &&
        <span className="muted">设备当前不可用，显示已有采样</span>}
    </div>
    <div className="charts-grid">
      <MonitorChart title="读写吞吐" unit="B/s" theme={theme} live={live}
        lines={[line("read_bytes_rate", "读取"), line("write_bytes_rate", "写入")]} />
      <MonitorChart title="读写 IOPS" unit="次/s" theme={theme} live={live}
        lines={[line("read_ops_rate", "读取"), line("write_ops_rate", "写入")]} />
      <MonitorChart title="平均等待时间" unit="ms" theme={theme} live={live}
        lines={[line("read_await_ms", "读取"), line("write_await_ms", "写入")]} />
      <MonitorChart title="设备繁忙度" unit="%" theme={theme} live={live}
        lines={[line("busy_pct", "繁忙度")]} />
      <MonitorChart title="队列与正在处理的请求" unit="个" theme={theme} live={live}
        lines={[line("queue_depth", "平均队列长度"), line("in_flight", live ? "采样在途" : "平均在途")]} />
    </div>
    <details className="monitor-fold">
      <summary>了解等待时间与繁忙度</summary>
      <p className="muted">等待时间包含排队和处理时间。没有完成相应读写的区间留空。繁忙度表示设备有 I/O 请求在处理的时间占比。</p>
    </details>
  </div>;
}
