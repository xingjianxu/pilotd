import type { NftObject, NftRule, Ruleset, Verdict } from "../../api/firewall";
import type { FlowEntryDto } from "../../generated";

export const verdictLabels: Record<Verdict, string> = { accept: "放行", drop: "丢弃", reject: "拒绝" };

export const POLL_MS = 10_000;
const MAX_INTERVAL_MS = 2.5 * POLL_MS;
const MAX_TREND_SAMPLES = 60;
const MAX_CHANGES = 12;

type Rates = { packets: number; bytes: number };
export type TrendSample = { at: number; rates: ReadonlyMap<string, Rates> };
type GroupChange = { label: string; added: number; removed: number; modified: number };
export type Change = { after: number; at: number; groups: GroupChange[]; reordered: number };

export type FirewallHistory = {
  previous?: Ruleset;
  trend: TrendSample[];
  changes: Change[];
};

export const emptyHistory: FirewallHistory = { trend: [], changes: [] };

export function ruleKey(rule: NftRule) {
  return JSON.stringify([rule.family, rule.table, rule.chain, rule.handle]);
}

function objectKey(object: NftObject) {
  const [kind, item] = Object.entries(object)[0] ?? [];
  return JSON.stringify([kind, item?.family, item?.table, item?.name ?? item?.handle]);
}

function summarizeChanges(previous: Ruleset, current: Ruleset): Change {
  function compare<T>(
    kind: keyof NonNullable<Ruleset["member_fingerprints"]>, label: string, before: T[], after: T[], key: (item: T) => string,
  ): GroupChange {
    const prior = new Map(before.map((item, i) => [key(item), previous.member_fingerprints?.[kind][i]]));
    let added = 0;
    let modified = 0;
    for (const [i, item] of after.entries()) {
      const id = key(item);
      const oldValue = prior.get(id);
      const newValue = current.member_fingerprints?.[kind][i];
      if (!prior.has(id)) added++;
      else if (oldValue !== undefined && newValue !== undefined && oldValue !== newValue) modified++;
      prior.delete(id);
    }
    return { label, added, removed: prior.size, modified };
  }

  // Compare the relative order of surviving rules so additions and removals do
  // not count as reordering everything after them.
  function sharedOrder(rules: NftRule[], other: Set<string>) {
    const groups = new Map<string, string[]>();
    for (const rule of rules) {
      const id = ruleKey(rule);
      if (!other.has(id)) continue;
      const chain = JSON.stringify([rule.family, rule.table, rule.chain]);
      const order = groups.get(chain);
      if (order) order.push(id);
      else groups.set(chain, [id]);
    }
    return groups;
  }

  const beforeOrder = sharedOrder(previous.rules, new Set(current.rules.map(ruleKey)));
  const afterOrder = sharedOrder(current.rules, new Set(previous.rules.map(ruleKey)));
  const reordered = [...afterOrder].filter(([chain, order]) =>
    order.some((item, i) => item !== beforeOrder.get(chain)?.[i])).length;
  return {
    after: previous.collected_at_ms,
    at: current.collected_at_ms,
    groups: [
      compare("tables", "表", previous.tables, current.tables, row => JSON.stringify([row.family, row.name])),
      compare("chains", "链", previous.chains, current.chains, row => JSON.stringify([row.family, row.table, row.name])),
      compare("sets", "集合与映射", previous.sets, current.sets,
        row => JSON.stringify([row.family, row.table, row.kind, row.name])),
      compare("rules", "规则", previous.rules, current.rules, ruleKey),
      compare("objects", "其他对象", previous.objects, current.objects, objectKey),
    ].filter(group => group.added || group.removed || group.modified),
    reordered,
  };
}

function counterRate(current: string, previous: string, seconds: number): number | undefined {
  if (!/^\d{1,20}$/.test(current) || !/^\d{1,20}$/.test(previous)) return undefined;
  const delta = BigInt(current) - BigInt(previous);
  return delta >= 0n ? Number(delta) / seconds : undefined;
}

export function appendSnapshot(history: FirewallHistory, current: Ruleset): FirewallHistory {
  const last = history.previous;
  const at = current.collected_at_ms;
  const interval = last ? at - last.collected_at_ms : 0;
  const complete = !!current.fingerprint && !current.truncated;
  const comparable = !!last?.fingerprint && !last.truncated && complete
    && interval > 0 && interval <= MAX_INTERVAL_MS;
  const changed = comparable && last?.fingerprint !== current.fingerprint;
  const rates = new Map<string, Rates>();
  if (comparable && !changed) {
    const previousCounters = new Map(last?.rules.map(rule => [ruleKey(rule), rule.counter]));
    for (const rule of current.rules) {
      const key = ruleKey(rule);
      const previous = previousCounters.get(key);
      if (!rule.counter || !previous) continue;
      const packets = counterRate(rule.counter.packets, previous.packets, interval / 1000);
      const bytes = counterRate(rule.counter.bytes, previous.bytes, interval / 1000);
      if (packets !== undefined && bytes !== undefined) rates.set(key, { packets, bytes });
    }
  }
  // A backwards clock cannot share the same x-axis with the previous samples.
  const latest = history.trend.at(-1);
  const trend = latest && at < latest.at ? [] : history.trend;
  return {
    previous: current,
    trend: latest?.at === at ? trend : [...trend.slice(1 - MAX_TREND_SAMPLES), { at, rates }],
    changes: changed && last
      ? [...history.changes.slice(1 - MAX_CHANGES), summarizeChanges(last, current)]
      : history.changes,
  };
}

export type NatMapping = {
  key: string;
  kind: "SNAT" | "DNAT";
  proto: string;
  before: string;
  after: string;
  count: number;
};

function address(ip: string, port: number) {
  return port === 0 ? ip : ip.includes(":") ? `[${ip}]:${port}` : `${ip}:${port}`;
}

export function natMappings(entries: FlowEntryDto[]) {
  const rows = new Map<string, NatMapping>();
  function add(kind: NatMapping["kind"], proto: string, before: string, after: string) {
    const key = JSON.stringify([kind, proto, before, after]);
    const current = rows.get(key);
    if (current) current.count++;
    else rows.set(key, { key, kind, proto, before, after, count: 1 });
  }
  let translated = 0;
  for (const flow of entries) {
    const proto = flow.proto === 6 ? "TCP" : flow.proto === 17 ? "UDP" : String(flow.proto);
    if (flow.nat_src_ip) add("SNAT", proto, address(flow.src_ip, flow.src_port),
      address(flow.nat_src_ip, flow.nat_src_port));
    if (flow.nat_dst_ip) add("DNAT", proto, address(flow.dst_ip, flow.dst_port),
      address(flow.nat_dst_ip, flow.nat_dst_port));
    if (flow.nat_src_ip || flow.nat_dst_ip) translated++;
  }
  return { rows: [...rows.values()].sort((a, b) => b.count - a.count || a.key.localeCompare(b.key)), translated };
}
