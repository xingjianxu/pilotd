import { useEffect, useMemo, useRef, useState } from "react";
import { Alert, Button, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { requestJson } from "../api/client";
import type { LanPeerRowDto as Row, LanPeersDto } from "../generated";
import { formatBytes } from "../stores/overviewStore";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type uPlot from "uplot";

type Props = { nodeId: string; days: number; hidden: boolean; theme: string };
const rate = (v: number | null) => v == null ? "—" : formatBytes(v) + "/s";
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
        if (!controller.signal.aborted) setResult({ url, error: "暂时无法读取对端流量" });
      } finally {
        if (!days && !controller.signal.aborted) timer = window.setTimeout(load, 5000);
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
    points.map(p => p.ts / 1000), points.map(p => p.up_bps == null ? null : p.up_bps / 1024),
    points.map(p => p.down_bps == null ? null : p.down_bps / 1024),
  ], [points]);
  useEffect(() => { chart.current?.setData(aligned); }, [aligned]);
  if (!points.length) return <span className="muted">所选区间暂无采样</span>;
  return <div>
    <div className="module-badges tabular">
      <span style={{ color: "var(--mt-accent-blue)" }}>↑ 发送</span>
      <span style={{ color: "var(--mt-accent-teal)" }}>↓ 接收</span>
      <span className="muted">{cursor || "移动指针查看收发速率"}</span>
    </div>
    <UPlotBridge ref={chart} title={peer + " · KiB/s"} themeKey={theme} syncKey="lan-peer"
      height={220} labels={["发送", "接收"]} unit="" initialData={aligned}
      onCursorReadout={(ts, up, down) => setCursor(ts == null ? "" :
        new Date(ts * 1000).toLocaleString() + "   ↑ " + rate(up == null ? null : up * 1024)
        + "   ↓ " + rate(down == null ? null : down * 1024))} />
  </div>;
}

export function LanPeers(props: Props) {
  const { nodeId, days, theme } = props;
  const [client, setClient] = useState<Row | null>(null);
  const [peer, setPeer] = useState("");
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState("total");
  const [asc, setAsc] = useState(false);
  const [offset, setOffset] = useState(0);
  useEffect(() => { setOffset(0); }, [days]);
  const endpoint = "/api/v1/nodes/" + encodeURIComponent(nodeId) + "/lan_clients/peers" + (days ? "/history?" : "?");
  const selection = { days: String(days), scope: client?.scope ?? "", ip: client?.ip ?? "", mac: client?.mac ?? "" };
  const result = usePeers(endpoint + new URLSearchParams({ ...selection, search: search.trim().toLowerCase(),
    sort, asc: String(asc), offset: String(offset) }), props);
  const trend = usePeers(peer ? endpoint + new URLSearchParams({ ...selection, peer }) : null, props);
  const data = result?.data;
  function select(row: Row | null) {
    setClient(row);
    setSearch("");
    setOffset(0);
    setPeer("");
  }
  const fields = [
    ["up_bps", "↑ 发送", "发送速率"], ["down_bps", "↓ 接收", "接收速率"],
    ["upload", "已发送", "已发送"], ["download", "已接收", "已接收"], ["total", "合计", "合计"],
  ] as const;
  const columns: DataTableColumn<Row>[] = [
    { key: "address", title: client ? "对端 IP" : "终端 IP", width: 200, render: (_, r) =>
      r.ip === "other" ? <Tag>其他终端（归并）</Tag> : r.peer === "other" ? <Tag>其他对端（归并）</Tag> :
      <Button size="small" aria-pressed={!!peer && r.peer === peer}
        onClick={() => client ? setPeer(peer === r.peer ? "" : r.peer) : select(r)}>
        {r.peer || r.ip}
      </Button> },
  ];
  if (!client) columns.push(
    { key: "scope", title: "网络", dataIndex: "scope", width: 90 },
    { key: "identity", title: "主机名 / MAC", width: 165, render: (_, r) =>
      <div>{r.ip !== "other" && r.hostname !== "unknown" && <div>{r.hostname}</div>}
        <span className="muted tabular">{r.mac === "unknown" ? "未知身份" : r.mac}</span></div> },
  );
  for (const [key, title] of fields) {
    columns.push({ key, title, width: 120, render: (_, r) => <span className="tabular">{
      key === "up_bps" || key === "down_bps" ? rate(r[key])
        : formatBytes(key === "total" ? r.upload + r.download : r[key])}</span> });
  }
  return <section aria-label="终端通信" className="page-stack">
    <div className="module-badges">
      {client && <Button size="small" onClick={() => select(null)}>返回终端排行</Button>}
      <h3 className="section-title">{client ? client.ip + " · " + client.scope + " · " + client.mac : "终端通信"}</h3>
      <Tag>{days ? (days === 1 ? "24 小时 · 分钟均速" : days + " 天 · 小时均速") : "实时速率 · 近 15 分钟流量"}</Tag>
      {data && <Tag>{data.total} {client ? "个对端" : "台终端"}</Tag>}
      {data?.offline && <Tag>节点离线</Tag>}
      {!days && !!data?.last_ms && <span className="muted tabular">采样于 {new Date(data.last_ms).toLocaleTimeString()}</span>}
      {data?.partial && <Tag>部分覆盖或采样缺口</Tag>}
      <span className="muted">{client ? "点击对端 IP 查看双向曲线" : "点击终端 IP 展开对端"} · {days ? "速率按有效观测时间平均" : "约 5 秒刷新"}</span>
    </div>
    <div className="module-badges">
      {client && <div style={{ width: 240 }}><Input aria-label="搜索对端 IP" placeholder="搜索对端 IP" value={search}
        onChange={event => { setSearch(event.target.value); setOffset(0); }} /></div>}
      <span className="muted">排序</span>
      {fields.map(([id, , name]) => {
        return <Button key={id} size="small" aria-pressed={sort === id}
          onClick={() => { setAsc(sort === id && !asc); setSort(id); setOffset(0); }}>
          {name}{sort === id ? (asc ? " ↑" : " ↓") : ""}
        </Button>;
      })}
    </div>
    {result?.error && <Alert tone="error" title={result.error} />}
    {trend?.error && <Alert tone="error" title={trend.error} />}
    {peer && trend?.data && <Trend key={peer} data={trend.data} peer={peer} theme={theme} />}
    {!result && <span className="muted">正在读取通信数据…</span>}
    {data && !data.total && <span className="muted">{search ? "没有匹配的对端" :
      data.last_ms ? "所选区间没有观测到通信" : "暂无对端采样，请检查 Agent 版本、LAN 观测点和采集授权。"}</span>}
    {data && data.total > 0 && <DataTable<Row> rowKey={keyOf} size="small" columns={columns}
      dataSource={data.rows} pagination={false} scroll={{ x: client ? 800 : 1050 }} />}
    {data?.rows.some(r => r.merged > 0) && <Alert tone="info"
      title={"本页有 " + data.rows.reduce((n, r) => n + r.merged, 0) + " 条超出预算的对端增量归入其他对端。"} />}
    {(offset > 0 || (data?.total ?? 0) > 50) && <div className="module-badges">
      <Button size="small" disabled={!offset} onClick={() => setOffset(offset - 50)}>上一页</Button>
      <span>第 {offset / 50 + 1} 页</span>
      <Button size="small" disabled={offset + 50 >= (data?.total ?? 0)} onClick={() => setOffset(offset + 50)}>下一页</Button>
    </div>}
  </section>;
}
