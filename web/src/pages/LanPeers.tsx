import { useEffect, useMemo, useRef, useState } from "react";
import { Alert, Button, Input, Tag } from "@bixlab/mtone";
import { requestJson } from "../api/client";
import type { LanPeerRowDto as Row, LanPeersDto } from "../generated";
import { formatBytes, formatSpeed as rate } from "../bytes";
import { DeviceAddress } from "../components/DeviceAddress";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type uPlot from "uplot";

type Props = { nodeId: string; days: number; hidden: boolean; theme: string; tcReason?: string };

const keyOf = (r: Row) => JSON.stringify([r.scope, r.ip, r.mac, r.peer]);

function usePeers(url: string | null, { days, hidden }: Props) {
  const [result, setResult] = useState<{ url: string; data?: LanPeersDto; error?: string }>();
  useEffect(() => {
    if (!url || hidden) return;
    const controller = new AbortController();
    let timer: number | undefined;
    const load = async () => {
      try {
        const data = await requestJson<LanPeersDto>(url, { signal: controller.signal });
        if (!controller.signal.aborted) setResult({ url, data });
      } catch {
        if (!controller.signal.aborted) setResult({ url, error: "暂时无法读取通信流量" });
      } finally {
        if (!days && !controller.signal.aborted) timer = window.setTimeout(load, 1000);
      }
    };
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [url, days, hidden]);
  return result?.url === url ? result : undefined;
}

function Trend({ data, theme, peer }: { data: LanPeersDto; theme: string; peer: string }) {
  const chart = useRef<ChartHandle>(null);
  const [cursor, setCursor] = useState("");
  const { points } = data;
  const aligned = useMemo<uPlot.AlignedData>(() => [
    points.map(p => p.ts / 1000), points.map(p => p.up_bps),
    points.map(p => p.down_bps),
  ], [points]);
  useEffect(() => { chart.current?.setData(aligned); }, [aligned]);
  if (!points.length) return <span className="muted">所选区间暂无采样</span>;
  return <div>
    <div className="module-badges tabular">
      <span style={{ color: "var(--mt-accent-blue)" }}>↑ 发送</span>
      <span style={{ color: "var(--mt-accent-teal)" }}>↓ 接收</span>
      <span className="muted">{cursor || "移动指针查看收发速率"}</span>
    </div>
    <DeviceAddress ip={peer} reverse />
    <UPlotBridge ref={chart} title="" themeKey={theme} syncKey="lan-peer"
      height={220} labels={["发送", "接收"]} unit="B/s" initialData={aligned}
      onCursorReadout={(ts, up, down) => setCursor(ts == null ? "" :
        new Date(ts * 1000).toLocaleString() + "   ↑ " + rate(up)
        + "   ↓ " + rate(down))} />
  </div>;
}

export function LanPeers(props: Props) {
  const { nodeId, days, theme } = props;
  const [client, setClient] = useState<Row | null>(null);
  const [peer, setPeer] = useState("");
  const [via, setVia] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState("total");
  const [asc, setAsc] = useState(false);
  const [offset, setOffset] = useState(0);
  useEffect(() => { setOffset(0); }, [days]);
  const endpoint = "/api/v1/nodes/" + encodeURIComponent(nodeId) + "/lan_clients/peers" + (days ? "/history?" : "?");
  const selection = { ...(!days && via !== null ? { via } : {}), days: String(days), scope: client?.scope ?? "", ip: client?.ip ?? "", mac: client?.mac ?? "" };
  const result = usePeers(endpoint + new URLSearchParams({ ...selection, search: search.trim().toLowerCase(),
    sort, asc: String(asc), offset: String(offset) }), props);
  const trend = usePeers(peer ? endpoint + new URLSearchParams({ ...selection, peer }) : null, props);
  const data = result?.data;
  function select(row: Row | null) {
    setClient(row);
    setVia(null);
    setSearch("");
    setOffset(0);
    setPeer("");
  }
  const fields = [
    ["up_bps", "发送速率"], ["down_bps", "接收速率"],
    ["upload", "发送量"], ["download", "接收量"], ["total", "总流量"],
  ] as const;
  const device = data?.device ?? client;
  const missingInterfaces = !days && props.tcReason?.includes("tc_interfaces_unresolved");
  function choosePath(next: string | null) {
    setVia(next);
    setOffset(0);
    setPeer("");
  }
  function pathButton(row: Row, name: string, path: string | null) {
    return <button type="button" key={JSON.stringify(path)} className="traffic-path tabular"
      aria-pressed={via === path} onClick={() => choosePath(path)}>
      <strong>{name}</strong>
      <span className="path-rate">{rate(row.up_bps == null || row.down_bps == null ? null : row.up_bps + row.down_bps)}</span>
      <span className="traffic-up">↑ {rate(row.up_bps)}</span>
      <span className="traffic-down">↓ {rate(row.down_bps)}</span>
    </button>;
  }
  return <section aria-label="内网设备通信" className="page-stack traffic-panel">
    <div className="module-badges">
      {client && <Button size="small" onClick={() => select(null)}>返回设备排行</Button>}
      <h3 className="section-title">{client ? "对端流量" : "内网设备流量排行"}</h3>
      {device && <DeviceAddress {...device} />}
      <Tag>{days ? (days === 1 ? "24 小时 · 按分钟统计" : days + " 天 · 按小时统计") : "实时速率 · 近 15 分钟流量"}</Tag>
      {data && <Tag>{client ? "对端记录" : "设备记录"} {data.total} 条</Tag>}
      {data?.offline && <Tag>节点离线</Tag>}
      {!days && !!data?.last_ms && <span className="muted tabular">采样于 {new Date(data.last_ms).toLocaleTimeString()}</span>}
      {data?.partial && <Tag tone="warning">部分覆盖或采样缺口</Tag>}
    </div>
    {client && !days && data?.device && <>
      <div className="traffic-paths" aria-label="按转发接口筛选">
        {pathButton(data.device, "设备合计", null)}
        {data.interfaces.map(row => pathButton(row, row.via === ":local" ? "路由器本机地址" : row.via || "未归属", row.via))}
      </div>
      <div className="muted">点击接口筛选对端。↑ 发送按转发出口估算，↓ 接收按实际来向统计。本机地址与无法匹配的流量单列。</div>
    </>}
    <div className="traffic-tools">
      {client && <Input aria-label="搜索对端 IP" placeholder="搜索对端 IP" value={search}
        onChange={event => { setSearch(event.target.value); setOffset(0); setPeer(""); }} />}
      <span className="muted">{client ? "选择对端查看收发曲线" : "选择设备查看通信明细"} · {days ? "有效观测时段均速" : "约每秒刷新"}</span>
    </div>
    {missingInterfaces && <Alert tone="warning"
      title="未确定内网观测接口。请检查网络是否就绪。软路由可在 agent.toml 的 [ebpf] 中指定 tc_lan_ifaces 和 tc_wan_ifaces，然后重启 Agent。" />}
    {result?.error && <Alert tone="error" title={result.error} />}
    {trend?.error && <Alert tone="error" title={trend.error} />}
    {peer && trend?.data && <Trend key={peer} data={trend.data} peer={peer} theme={theme} />}
    {!result && <span className="muted">正在读取通信数据…</span>}
    {data && !data.total && !missingInterfaces && <span className="muted">{search ? "没有匹配的对端" :
      data.last_ms ? "所选区间没有观测到通信" : "暂无通信数据，请检查 Agent 版本、LAN 观测点和采集授权。"}</span>}
    {data && data.total > 0 && <div className="traffic-table tabular" role="table" aria-label={client ? "对端通信" : "设备通信"}>
      <div className="traffic-row traffic-head" role="row">
        <strong role="columnheader">{client ? "对端" : "设备 / 网络"}</strong>
        {fields.map(([id, name]) => <span role="columnheader" key={id} aria-sort={sort === id ? asc ? "ascending" : "descending" : "none"}>
          <button type="button" onClick={() => { setAsc(sort === id && !asc); setSort(id); setOffset(0); }}>
            {name}{sort === id && <span aria-hidden>{asc ? " ↑" : " ↓"}</span>}
          </button>
        </span>)}
      </div>
      {data.rows.map(r => <div role="row" className="traffic-row" key={keyOf(r)} data-active={!!peer && peer === r.peer}>
        <div role="cell" className="traffic-identity">
          {r.ip === "other" ? "其他设备（合并）" : r.peer === "other" ? "其他对端（合并）" :
            <DeviceAddress {...(client ? { ip: r.peer, reverse: true } : r)}
              selected={!!peer && r.peer === peer}
              detail={<><span>发送 / 接收</span><b>{formatBytes(r.upload)} / {formatBytes(r.download)}</b>
                <span>最近通信</span><b>{new Date(r.last_ms).toLocaleString()}</b></>}
              onClick={() => client ? setPeer(peer === r.peer ? "" : r.peer) : select(r)} />}
          {!client && <span className="muted">{r.scope} · {r.mac === "unknown" ? "MAC 未知" : r.mac}</span>}
        </div>
        {fields.map(([key, name]) => <span role="cell" key={key} data-label={name}
          className={key === "up_bps" ? "traffic-up" : key === "down_bps" ? "traffic-down" : ""}>
          {key === "up_bps" || key === "down_bps" ? rate(r[key]) : formatBytes(key === "total" ? r.upload + r.download : r[key])}
        </span>)}
      </div>)}
    </div>}
    {data?.rows.some(r => r.merged > 0) && <Alert tone="info"
      title={"本页有 " + data.rows.reduce((n, r) => n + r.merged, 0) + " 条通信记录因超出统计上限已合并显示。"} />}
    {(offset > 0 || (data?.total ?? 0) > 50) && <div className="module-badges">
      <Button size="small" disabled={!offset} onClick={() => setOffset(offset - 50)}>上一页</Button>
      <span>第 {offset / 50 + 1} 页</span>
      <Button size="small" disabled={offset + 50 >= (data?.total ?? 0)} onClick={() => setOffset(offset + 50)}>下一页</Button>
    </div>}
  </section>;
}
