import { useMemo, useState } from "react";
import { Alert, Tag } from "@bixlab/mtone";
import { MonitorChart, type MonitorProps, type MonitorSeries } from "./SystemMonitor";

const temperatureReading = "sys.temp.millicelsius";
const fanReading = "sys.hwmon.fan_rpm";
const temperatureLimit = "sys.hwmon.temp_limit_millicelsius";
const fanLimit = "sys.hwmon.fan_limit_rpm";
const alarmMetric = "sys.hwmon.alarm";

const limitNames: Record<string, string> = {
  min: "下限",
  max: "上限",
  lcrit: "临界下限",
  crit: "临界上限",
  emergency: "紧急上限",
  input: "通道告警",
  fault: "传感器故障",
};

type Sensor = {
  key: string;
  name: string;
  kind: "fan" | "temp";
  reading?: MonitorSeries;
  limits: MonitorSeries[];
  alarms: MonitorSeries[];
};

function metricKind(series: MonitorSeries): Sensor["kind"] | undefined {
  switch (series.metricId) {
    case temperatureReading:
    case temperatureLimit:
      return "temp";
    case fanReading:
    case fanLimit:
      return "fan";
    case alarmMetric:
      if (series.labels.kind === "temp" || series.labels.kind === "fan") return series.labels.kind;
  }
}

export function sensorKey(item: MonitorSeries) {
  const { chip, sensor, device, channel } = item.labels;
  return JSON.stringify([metricKind(item), chip, sensor, device, channel]);
}

function groupSensors(series: MonitorSeries[]): Sensor[] {
  const groups = new Map<string, Sensor>();
  for (const item of series) {
    const kind = metricKind(item);
    if (!kind) continue;
    const { chip, sensor, device, channel } = item.labels;
    const legacy = device == null && channel == null;
    const key = sensorKey(item);
    let group = groups.get(key);
    if (!group) {
      const type = kind === "temp" ? "温度" : "风扇";
      const label = [chip, sensor, device, sensor === channel ? undefined : channel]
        .filter(Boolean)
        .join(" · ");
      group = {
        key,
        name: `${label || type}${legacy ? " · 旧标签" : ""}`,
        kind,
        limits: [],
        alarms: [],
      };
      groups.set(key, group);
    }
    if (item.metricId === temperatureReading || item.metricId === fanReading) {
      group.reading = item;
    } else if (item.metricId === alarmMetric) {
      group.alarms.push(item);
    } else {
      group.limits.push(item);
    }
  }
  return [...groups.values()].sort((a, b) => a.name.localeCompare(b.name, "zh-CN", { numeric: true }));
}

function nameOfLimit(series: MonitorSeries): string {
  return limitNames[series.labels.limit] ?? "阈值";
}

function latestValue(series: MonitorSeries | undefined): number | null {
  return series?.points.at(-1)?.value ?? null;
}

function alarmActive(series: MonitorSeries, live: boolean): boolean {
  return live ? latestValue(series) === 1 : series.points.some((point) => point.value === 1);
}

function alarmStatus(series: MonitorSeries, live: boolean): string {
  if (alarmActive(series, live)) return live ? "触发" : "时段内触发";
  const seen = live ? latestValue(series) === 0 : series.points.some((point) => point.value === 0);
  return seen ? "观测时未触发" : "未知";
}

export function HardwarePanel({ series, theme, live, historyKey, selectHistory }: MonitorProps) {
  const [selectedKey, setSelectedKey] = useState("");
  const sensors = useMemo(() => groupSensors(series), [series]);
  const alerts = sensors.filter((sensor) => sensor.alarms.some((alarm) => alarmActive(alarm, live)));
  const selected = sensors.find((sensor) => sensor.key === (historyKey || selectedKey))
    ?? alerts[0]
    ?? sensors.find((sensor) => latestValue(sensor.reading) !== null)
    ?? sensors[0];
  if (!selected) {
    return <p className="muted">暂无温度或风扇数据。虚拟机和部分驱动可能不提供传感器。</p>;
  }
  const scale = selected.kind === "temp" ? 0.001 : 1;
  const unit = selected.kind === "temp" ? "°C" : "RPM";
  const digits = selected.kind === "temp" ? 1 : 0;
  const unitValue = (value: number | null) =>
    value === null ? "无数据" : `${(value * scale).toFixed(digits)} ${unit}`;
  const reading = latestValue(selected.reading);
  const alarmTitle = live ? "最新采样告警" : "所选传感器时段内告警";

  return <section aria-label="硬件健康传感器">
    {alerts.length > 0 && <Alert tone="warning" title={`${alarmTitle} · ${alerts.length} 个传感器`} />}
    <div className="topbar-group">
      <label htmlFor="hardware-sensor">传感器</label>
      <select id="hardware-sensor" className="detail-select" value={selected.key}
        onChange={(event) => (selectHistory ?? setSelectedKey)(event.target.value)}>
        {sensors.map((sensor) =>
          <option key={sensor.key} value={sensor.key}>
            {sensor.name}{alerts.includes(sensor) ? " · 告警" : ""}
          </option>
        )}
      </select>
      <span className="tabular">{live ? "采样值" : "末桶均值"} {unitValue(reading)}</span>
    </div>
    <div className="topbar-group tabular">
      {selected.limits.map((limit) =>
        <Tag key={limit.labels.limit}>{nameOfLimit(limit)} {unitValue(latestValue(limit))}</Tag>
      )}
      {selected.alarms.length === 0 && <span className="muted">无驱动告警数据</span>}
      {selected.alarms.map((alarm) =>
        <Tag key={alarm.labels.limit} tone={alarmActive(alarm, live) ? "warning" : undefined}>
          {nameOfLimit(alarm)} {alarmStatus(alarm, live)}
        </Tag>
      )}
    </div>
    <MonitorChart
      title={selected.kind === "temp" ? "温度和阈值" : "风扇转速和阈值"}
      unit={unit}
      theme={theme}
      lines={[
        { name: selected.kind === "temp" ? "温度" : "转速", series: selected.reading, scale },
        ...selected.limits.map((limit) => ({ name: nameOfLimit(limit), series: limit, scale })),
      ]}
    />
    {selected.alarms.length > 0 && <MonitorChart
      title="驱动告警"
      unit="状态"
      theme={theme}
      lines={selected.alarms.map((alarm) => ({ name: nameOfLimit(alarm), series: alarm }))}
    />}
    <p className="muted">历史查询按所选传感器读取。告警位由驱动提供，1 表示触发，0 表示观测时未触发。历史告警显示桶内最大值。</p>
  </section>;
}
