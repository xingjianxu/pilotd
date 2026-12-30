import { useMemo, useState } from "react";
import { Button, Card, Input, Tag } from "@bixlab/mtone";
import type { NftObject, NftRule, NftSetType, Ruleset as RulesetData, Verdict } from "../../api/firewall";
import type { DetailColumn } from "../../components/DetailTable";
import { column, PagedDetailTable } from "../../components/PagedDetailTable";
import { formatChartTime } from "../../components/charts/chartDisplay";
import { type Change, ruleKey, verdictLabels } from "./data";

const kinds = [
  { id: "rules", label: "规则" }, { id: "tables", label: "表" },
  { id: "chains", label: "链" }, { id: "sets", label: "集合与映射" },
  { id: "objects", label: "其他对象" },
] as const;
type Kind = typeof kinds[number]["id"];

function countLabel(value: string) {
  return /^\d{1,24}$/.test(value) ? BigInt(value).toLocaleString("zh-CN") : "—";
}

function RuleExpression({ expressions }: { expressions: unknown[] }) {
  return <details className="firewall-expression">
    <summary>查看表达式</summary>
    <pre>{expressions.map(expr => JSON.stringify(expr)).join("\n")}</pre>
  </details>;
}

function VerdictOverview({ data }: { data: RulesetData["verdicts"] }) {
  return <Card className="page-stack">
    <h2 className="section-title">按规则判决统计</h2>
    <div className="firewall-verdicts">
      {(Object.keys(verdictLabels) as Verdict[]).map((verdict) => {
        const sum = data[verdict];
        return <div className="firewall-verdict" key={verdict}>
          <div className="topbar-group">
            <strong>{verdictLabels[verdict]}</strong>
            <Tag tone={sum.counted_rules < sum.rules ? "warning" : "neutral"}>
              {sum.counted_rules} / {sum.rules} 条已计量
            </Tag>
          </div>
          <div className="firewall-verdict-count tabular">
            {sum.counted_rules ? <>{countLabel(sum.packets)} <small>包</small></> : "—"}
          </div>
          <div className="muted tabular">{sum.counted_rules ? `${countLabel(sum.bytes)} B` : "无可归属计数"}</div>
        </div>;
      })}
    </div>
    <p className="muted firewall-note">
      汇总可归属于直接判决的独立计数器。同一包可经过多条规则。{data.unknown_rules > 0 &&
        `另有 ${data.unknown_rules} 条规则无可直接归类的判决。`}
    </p>
  </Card>;
}

export function RuleBrowser({ snapshot, changes, onTrend }: {
  snapshot: RulesetData;
  changes: Change[];
  onTrend: (rule: NftRule) => void;
}) {
  const [kind, setKind] = useState<Kind>("rules");
  const [filter, setFilter] = useState("");
  const query = filter.trim().toLowerCase();
  const rows = useMemo(() => snapshot[kind].filter(row => {
    return !query || JSON.stringify(row).toLowerCase().includes(query);
  }), [kind, query, snapshot]);
  const empty = query ? "没有符合筛选条件的条目" : "本次快照未包含此类条目";
  const ruleColumns: DetailColumn<NftRule>[] = [
    column("chain", "位置", 190, row => <code>{row.family} {row.table} › {row.chain}</code>, "label"),
    column("handle", "规则", 290, row => <>
      <div className="firewall-rule-id"><code>#{row.handle}</code> {row.comment && <span>{row.comment}</span>}</div>
      <RuleExpression expressions={row.expr} />
    </>, "summary"),
    column("verdict", "判决", 95, row => row.verdict
      ? <Tag tone={row.verdict === "accept" ? "success" : "warning"}>{verdictLabels[row.verdict]}</Tag>
      : "—", "badge"),
    column("counter", "包 / 字节", 190, row => row.counter ? <span className="tabular">
      {countLabel(row.counter.packets)} 包<br />{countLabel(row.counter.bytes)} B
    </span> : <span className="muted">无独立计数</span>, "summary"),
    column("expr", "趋势", 95, row => row.counter &&
      <Button size="small" variant="ghost" onClick={() => onTrend(row)}
        aria-label={`查看规则 ${row.family} ${row.table} ${row.chain} #${row.handle} 趋势`}>查看趋势</Button>, "summary"),
  ];
  return <>
    <VerdictOverview data={snapshot.verdicts} />
    <div className="topbar">
      <div className="firewall-filters">
        <select className="detail-select" aria-label="规则集对象" value={kind} onChange={e => setKind(e.target.value as Kind)}>
          {kinds.map(item => <option key={item.id} value={item.id}>
            {item.label} · {snapshot[item.id].length}
          </option>)}
        </select>
        <Input aria-label="筛选规则集" autoComplete="off" maxLength={160}
          placeholder="表、链、名称或表达式" value={filter} onChange={e => setFilter(e.target.value)} />
      </div>
      <span className="muted tabular">{rows.length} / {snapshot[kind].length} 条</span>
    </div>
    {kind === "rules" && <PagedDetailTable key={query} rows={rows as NftRule[]}
      columns={ruleColumns} rowKey={ruleKey} empty={empty} />}
    {kind === "objects" && <OtherObjects key={query} objects={rows as NftObject[]} empty={empty} />}
    {kind !== "rules" && kind !== "objects" && <ObjectTable key={kind + query} kind={kind} rows={rows as ObjectRow[]} empty={empty} />}
    <Card className="page-stack">
      <h2 className="section-title">观测到的规则集变更</h2>
      <p className="muted firewall-note">比较可见期间连续取得的完整规则集。命中计数变化不计入，采样之间可能有未观察到的操作。</p>
      {changes.length === 0 ? <span className="muted">当前会话尚未观测到变化</span> : (
        <ul className="firewall-changes tabular">
          {[...changes].reverse().map(({ after, at, groups, reordered }, i) => <li key={`${at}/${i}`}>
            {formatChartTime(after / 1000)} 至 {formatChartTime(at / 1000)}
            <div className="module-badges">
              {groups.map(group => <Tag key={group.label}>
                {group.label} {[
                  group.added > 0 && `新增 ${group.added}`,
                  group.removed > 0 && `移除 ${group.removed}`,
                  group.modified > 0 && `修改 ${group.modified}`,
                ].filter(Boolean).join(" · ")}
              </Tag>)}
              {reordered > 0 && <Tag>{reordered} 条链的规则顺序变化</Tag>}
              {!groups.length && !reordered && <Tag>规则集定义变化</Tag>}
            </div>
          </li>)}
        </ul>
      )}
    </Card>
  </>;
}

type ObjectRow = {
  family: string; name: string; table?: string; hook?: string; prio?: number; policy?: string;
  type?: NftSetType; map?: NftSetType; elem?: unknown[]; kind?: string; elements_omitted?: number;
};

function ObjectTable({ kind, rows, empty }: { kind: Exclude<Kind, "rules" | "objects">; rows: ObjectRow[]; empty: string }) {
  const columns: DetailColumn<ObjectRow>[] = [
    column("name", "名称", 220, row => <code>{row.name}</code>, "label"),
    column("family", "协议族", 105, undefined, "badge"),
  ];
  if (kind !== "tables") columns.push(column("table", "表", 155, row => <code>{row.table}</code>, "summary"));
  if (kind === "chains") columns.push(
    column("hook", "挂载点与优先级", 155, row => row.hook ? `${row.hook} / ${row.prio ?? "—"}` : "—", "summary"),
    column("policy", "默认策略", 110, row => row.policy ? verdictLabels[row.policy as Verdict] ?? row.policy : "—"),
  );
  if (kind === "sets") columns.push(
    column("kind", "对象", 78),
    column("type", "类型", 190, row => [row.type, row.map].filter(Boolean).map(value =>
      Array.isArray(value) ? value.join(" . ") : typeof value === "object" ? JSON.stringify(value) : value).join(" → ") || "—", "summary"),
    column("elem", "元素", 125, row => <>
      {row.elem?.length ? <details className="firewall-expression">
        <summary>{row.elem.length} 项</summary><pre>{row.elem.map(elem => JSON.stringify(elem)).join("\n")}</pre>
      </details> : "—"}
      {!!row.elements_omitted && <span className="muted">省略 {row.elements_omitted} 项</span>}
    </>, "summary"),
  );
  columns.push({ ...column<ObjectRow>("name", "定义", 180, row => <ObjectDefinition data={row} />), key: "definition" });
  return <PagedDetailTable rows={rows} columns={columns} empty={empty}
    rowKey={row => JSON.stringify([row.family, row.table, row.name, row.kind])} />;
}

function ObjectDefinition({ data }: { data: object }) {
  return <details className="firewall-expression">
    <summary>查看定义</summary><pre>{JSON.stringify(data, null, 2)}</pre>
  </details>;
}

type OtherRow = {
  kind: string;
  location: string;
  name: string;
  definition: NftObject;
};

const otherColumns = [
  column<OtherRow>("name", "名称", 200, row => <code>{row.name}</code>, "label"),
  column<OtherRow>("kind", "类型", 115, undefined, "badge"),
  column<OtherRow>("location", "位置", 160, row => <code>{row.location}</code>, "summary"),
  column<OtherRow>("definition", "定义", 245, row => <ObjectDefinition data={row.definition} />),
];

function OtherObjects({ objects, empty }: { objects: NftObject[]; empty: string }) {
  const rows: OtherRow[] = objects.flatMap(definition => Object.entries(definition).map(([kind, item]) => ({
    kind, name: item.name ?? String(item.handle ?? "—"),
    location: [item.family, item.table].filter(Boolean).join(" "), definition,
  })));
  return <PagedDetailTable rows={rows} columns={otherColumns} empty={empty}
    rowKey={row => JSON.stringify([row.kind, row.location, row.name])} />;
}
