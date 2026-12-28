import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { HoverCard } from "@bixlab/mtone";
import { fetchDhcpLeases, requestJson } from "../api/client";
import type { DhcpLeaseDto } from "../generated";

const empty = new Map<string, DhcpLeaseDto>();
const Leases = createContext(empty);

// Never reuse today's lease for a historical address or across nodes.
export function NetworkNames({ node, children }: { node?: string; children: ReactNode }) {
  const [book, setBook] = useState<{ node: string; leases: Map<string, DhcpLeaseDto> }>();
  useEffect(() => {
    if (!node) return;
    const controller = new AbortController();
    let timer: number;
    async function load(id: string) {
      const result = await fetchDhcpLeases(id, controller.signal).catch(() => null);
      if (controller.signal.aborted) return;
      const leases = new Map<string, DhcpLeaseDto>();
      if (result) for (const lease of result.leases) {
        if (!lease.expires_at_secs || lease.expires_at_secs > result.collected_at_secs) leases.set(lease.ip, lease);
      }
      setBook({ node: id, leases });
      timer = window.setTimeout(() => load(id), 60000);
    }
    void load(node);
    return () => { controller.abort(); clearTimeout(timer); };
  }, [node]);
  return <Leases.Provider value={book && book.node === node ? book.leases : empty}>{children}</Leases.Provider>;
}

type Answer = { name?: string; until: number };
const cache = new Map<string, Answer>();
const waiting = new Map<string, Set<(a: Answer) => void>>();
let running = false;

// Batch visible rows and coalesce duplicate addresses, including across tables.
async function drain() {
  if (running) return;
  running = true;
  while (waiting.size) {
    const ips = [...waiting.keys()].slice(0, 8);
    const answers = await requestJson<Record<string, string | null>>(
      "/api/v1/network/names?" + new URLSearchParams({ ips: ips.join(",") }),
      { signal: AbortSignal.timeout(3500), cache: "no-store" },
    ).catch(() => null);
    for (const ip of ips) {
      const name = answers?.[ip] ?? undefined;
      const answer = { name, until: Date.now() + (name ? 600000 : 60000) };
      cache.set(ip, answer);
      if (cache.size > 2048) cache.delete(cache.keys().next().value!);
      const callbacks = waiting.get(ip);
      waiting.delete(ip);
      callbacks?.forEach(cb => cb(answer));
    }
  }
  running = false;
}

function useReverse(ip: string) {
  const ref = useRef<HTMLSpanElement>(null);
  const [answer, setAnswer] = useState<{ ip: string; name?: string }>();
  useEffect(() => {
    if (!ip || !ref.current) return;
    let timer: number;
    function receive(a: Answer) {
      setAnswer({ ip, name: a.name });
      timer = window.setTimeout(load, Math.max(100, a.until - Date.now()));
    }
    function load() {
      const hit = cache.get(ip);
      if (hit && hit.until > Date.now()) return receive(hit);
      if (!waiting.has(ip)) waiting.set(ip, new Set());
      waiting.get(ip)!.add(receive);
      queueMicrotask(drain);
    }
    function stop() {
      clearTimeout(timer);
      const callbacks = waiting.get(ip);
      callbacks?.delete(receive);
      if (!callbacks?.size) waiting.delete(ip);
    }
    const observer = new IntersectionObserver(([entry]) => entry.isIntersecting ? load() : stop());
    observer.observe(ref.current);
    return () => { observer.disconnect(); stop(); };
  }, [ip]);
  return { ref, name: answer?.ip === ip ? answer.name : undefined };
}

type Props = {
  ip: string; mac?: string; hostname?: string; scope?: string; port?: number;
  ips?: string[]; scopes?: string[];
  reverse?: boolean; onClick?: () => void; selected?: boolean; detail?: ReactNode;
  expanded?: boolean;
};
const known = (s?: string) => s && s !== "unknown" && s !== "*" && s !== "-" ? s : undefined;

function useLease(ip: string, ips?: string[], mac?: string) {
  const leases = useContext(Leases);
  return (ips?.length ? ips : [ip]).map(addr => leases.get(addr)).find(lease =>
    lease && (!known(mac) || mac?.toLowerCase() === lease.mac.toLowerCase()));
}

export function useDeviceHostname({ ip, ips, mac, hostname }: Pick<Props, "ip" | "ips" | "mac" | "hostname">) {
  const local = useLease(ip, ips, mac);
  return known(hostname) ?? known(local?.hostname);
}

export function DeviceAddress({ ip, ips, mac, hostname, scope, scopes, port, reverse, onClick, selected, expanded, detail }: Props) {
  const local = useLease(ip, ips, mac);
  const addresses = ips?.length ? ips : [ip];
  const network = scopes?.length ? scopes.join("、") : scope;
  const ipList = addresses.join("、");
  const host = known(hostname) ?? known(local?.hostname);
  const { ref, name } = useReverse(reverse && !host && !local ? ip : "");
  const label = host ?? name;
  const address = port != null ? `${ip.includes(":") ? "[" + ip + "]" : ip}:${port}` : ipList;
  const text = <>{label && <strong>{label}</strong>}<span className={label ? "muted" : ""}>{address}</span></>;
  const hardware = known(mac) ?? known(local?.mac);
  return <span ref={ref} className="device-address">
    <HoverCard withArrow openDelay={180} align="start"
      trigger={onClick
        ? <button type="button" className="device-link" aria-pressed={selected} aria-expanded={expanded}
          onClick={onClick}>{text}</button>
        : <span tabIndex={0} className="device-label">{text}</span>}
      title={label ?? (addresses.length > 1 ? mac : ip)}
      content={<div className="device-facts tabular">
        {host && <><span>主机名</span><b>{host}</b></>}
        {name && <><span>反向 DNS</span><b>{name}</b></>}
        <span>IP 地址</span><b>{ipList}</b>
        {port != null && <><span>端口</span><b>{port}</b></>}
        {hardware && <><span>MAC</span><b>{hardware}</b></>}
        {network && <><span>网络</span><b>{network}</b></>}
        {local && addresses.length > 1 && <><span>租约 IP</span><b>{local.ip}</b></>}
        {local && <><span>租约到期</span><b>{local.expires_at_secs ? new Date(local.expires_at_secs * 1000).toLocaleString() : "永久"}</b></>}
        {detail}
      </div>} />
  </span>;
}
