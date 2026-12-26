import type { Monitor } from "./SystemMonitor";
import { diskKey, DiskIoPanel } from "./DiskIoPanel";

export const monitors = [
  {
    id: "disk-io", title: "磁盘 I/O", Panel: DiskIoPanel, historyKey: diskKey,
    metrics: [
      "read_bytes_rate", "write_bytes_rate", "read_ops_rate", "write_ops_rate",
      "read_await_ms", "write_await_ms", "busy_pct", "queue_depth", "in_flight",
    ].map((id) => "sys.disk_io." + id),
  },
] as const satisfies readonly Monitor[];

export type MonitorId = typeof monitors[number]["id"];
