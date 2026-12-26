import type { Monitor } from "./SystemMonitor";
import { diskKey, DiskIoPanel } from "./DiskIoPanel";
import { PsiPanel } from "./PsiPanel";
import { HardwarePanel, sensorKey } from "./HardwarePanel";

export const monitors = [
  {
    id: "disk-io", title: "磁盘 I/O", Panel: DiskIoPanel, historyKey: diskKey,
    metrics: [
      "read_bytes_rate", "write_bytes_rate", "read_ops_rate", "write_ops_rate",
      "read_await_ms", "write_await_ms", "busy_pct", "queue_depth", "in_flight",
    ].map((id) => "sys.disk_io." + id),
  },
  {
    id: "psi", title: "资源压力 PSI", Panel: PsiPanel,
    metrics: ["sys.psi.avg10_pct", "sys.psi.avg60_pct", "sys.psi.avg300_pct"],
  },
  {
    id: "hardware", title: "硬件健康", Panel: HardwarePanel, historyKey: sensorKey,
    metrics: [
      "sys.temp.millicelsius", "sys.hwmon.fan_rpm", "sys.hwmon.temp_limit_millicelsius",
      "sys.hwmon.fan_limit_rpm", "sys.hwmon.alarm",
    ],
  },
] as const satisfies readonly Monitor[];

export type MonitorId = typeof monitors[number]["id"];
