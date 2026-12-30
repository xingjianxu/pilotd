import { Button, Input } from "@bixlab/mtone";
import type { ReactNode } from "react";

export type Rule = {
  chain: "input" | "forward" | "output";
  action: "accept" | "drop" | "reject";
  protocol: "any" | "tcp" | "udp";
  source?: string | null;
  destination?: string | null;
  port?: number | null;
};

export type Forward = {
  ingress: string;
  protocol: "tcp" | "udp";
  listen_port: number;
  destination: string;
  destination_port: number;
};

export type FirewallConfig = {
  rules: Rule[];
  forwards: Forward[];
  allowlist: string[];
  denylist: string[];
};

type Row<T> = { id: number; value: T };
export type Draft = {
  rules: Row<Rule>[];
  forwards: Row<Forward>[];
  allowlist: string;
  denylist: string;
};

export function makeDraft(config: FirewallConfig): Draft {
  const rows = <T,>(values: T[]) => values.map((value, index) => ({ id: -index - 1, value }));
  return {
    rules: rows(config.rules),
    forwards: rows(config.forwards),
    allowlist: config.allowlist.join("\n"),
    denylist: config.denylist.join("\n"),
  };
}

function addresses(text: string) {
  return text.split("\n").map(line => line.trim()).filter(Boolean);
}

export function candidate(draft: Draft): FirewallConfig {
  return {
    rules: draft.rules.map(({ value }) => ({
      ...value, source: value.source?.trim() || null, destination: value.destination?.trim() || null,
      port: value.port ?? null,
    })),
    forwards: draft.forwards.map(({ value }) => ({
      ...value, ingress: value.ingress.trim(), destination: value.destination.trim(),
    })),
    allowlist: addresses(draft.allowlist),
    denylist: addresses(draft.denylist),
  };
}

const maxRules = 128;
const maxForwards = 32;
const maxAddresses = 128;

export function invalidConfig(config: FirewallConfig): string | undefined {
  const validPort = (port: number) => Number.isInteger(port) && port >= 1 && port <= 65_535;
  const invalidRule = config.rules.findIndex(r => r.port != null && !validPort(r.port));
  if (invalidRule >= 0) return `规则 ${invalidRule + 1} 的目标端口必须在 1–65535 之间。`;
  const invalidForward = config.forwards.findIndex(f =>
    !f.ingress || !f.destination || !validPort(f.listen_port) || !validPort(f.destination_port));
  if (invalidForward >= 0) return `转发 ${invalidForward + 1} 需要入站接口、目标 IP 和两个有效端口。`;
  if (config.allowlist.length > maxAddresses || config.denylist.length > maxAddresses) {
    return `每个名单最多 ${maxAddresses} 个地址或网段。`;
  }
  return undefined;
}

const chains = { input: "入站", forward: "转发", output: "出站" };
const actions = { accept: "放行", drop: "丢弃", reject: "拒绝" };
const protocols = { any: "任意", tcp: "TCP", udp: "UDP" };

function Choice<T extends string>({ label, options, value, onChange }: {
  label: string; options: Record<T, string>; value: T; onChange: (value: T) => void;
}) {
  return (
    <label>
      <span>{label}</span>
      <select value={value} onChange={event => onChange(event.target.value as T)}>
        {(Object.keys(options) as T[]).map(key => <option key={key} value={key}>{options[key]}</option>)}
      </select>
    </label>
  );
}

function Address({ label, value, onChange, placeholder }: {
  label: string; value: string; onChange: (value: string) => void; placeholder: string;
}) {
  return <label>
    <span>{label}</span>
    <Input value={value} placeholder={placeholder} autoComplete="off" spellCheck={false}
      onChange={event => onChange(event.target.value)} maxLength={49} />
  </label>;
}

function Port({ label, value, onChange, disabled }: {
  label: string; value: number | null; onChange: (value: number | null) => void; disabled?: boolean;
}) {
  return <label>
    <span>{label}</span>
    <Input type="number" min={1} max={65_535} step={1} value={value ?? ""} placeholder="—"
      disabled={disabled} onChange={event => onChange(event.target.value ? Number(event.target.value) : null)} />
  </label>;
}

function RuleFields({ value, change }: { value: Rule; change: (value: Rule) => void }) {
  return <div className="firewall-editor-fields">
    <Choice label="链" options={chains} value={value.chain} onChange={chain => change({ ...value, chain })} />
    <Choice label="动作" options={actions} value={value.action} onChange={action => change({ ...value, action })} />
    <Choice label="协议" options={protocols} value={value.protocol} onChange={protocol =>
      change({ ...value, protocol, port: protocol === "any" ? null : value.port })} />
    <Address label="源地址" placeholder="任意" value={value.source ?? ""}
      onChange={source => change({ ...value, source })} />
    <Address label="目标地址" placeholder="任意" value={value.destination ?? ""}
      onChange={destination => change({ ...value, destination })} />
    <Port label="目标端口" value={value.port ?? null} disabled={value.protocol === "any"}
      onChange={port => change({ ...value, port })} />
  </div>;
}

function ForwardFields({ value, change }: { value: Forward; change: (value: Forward) => void }) {
  return <div className="firewall-editor-fields">
    <label>
      <span>入站接口</span>
      <Input value={value.ingress} autoComplete="off" spellCheck={false} maxLength={15}
        onChange={event => change({ ...value, ingress: event.target.value })} placeholder="接口名" />
    </label>
    <Choice label="协议" options={{ tcp: "TCP", udp: "UDP" }} value={value.protocol}
      onChange={protocol => change({ ...value, protocol })} />
    <Port label="监听端口" value={value.listen_port || null}
      onChange={port => change({ ...value, listen_port: port ?? 0 })} />
    <Address label="目标 IP" placeholder="IPv4 或 IPv6" value={value.destination}
      onChange={destination => change({ ...value, destination })} />
    <Port label="目标端口" value={value.destination_port || null}
      onChange={port => change({ ...value, destination_port: port ?? 0 })} />
  </div>;
}

function EditorRows<T>({ name, rows, limit, add, change, fields, reorder }: {
  name: string; rows: Row<T>[]; limit: number; add: () => Row<T>; change: (rows: Row<T>[]) => void;
  fields: (value: T, change: (value: T) => void) => ReactNode; reorder?: boolean;
}) {
  function move(index: number, offset: number) {
    const other = index + offset;
    if (other < 0 || other >= rows.length) return;
    const next = [...rows];
    [next[index], next[other]] = [next[other], next[index]];
    change(next);
  }

  return <>
    {rows.length === 0 && <p className="muted">暂无{name}。</p>}
    {rows.map(({ id, value }, index) => (
      <fieldset key={id} className="firewall-editor-row">
        <legend>{name} {index + 1}</legend>
        {fields(value, next => change(rows.map(row => row.id === id ? { id, value: next } : row)))}
        <div className="topbar-group firewall-editor-buttons">
          {reorder && <>
            <Button type="button" size="small" disabled={index === 0} onClick={() => move(index, -1)}>上移</Button>
            <Button type="button" size="small" disabled={index === rows.length - 1} onClick={() => move(index, 1)}>下移</Button>
          </>}
          <Button type="button" size="small" onClick={() => change(rows.filter(row => row.id !== id))}>删除</Button>
        </div>
      </fieldset>
    ))}
    <Button type="button" size="small" disabled={rows.length >= limit} onClick={() => change([...rows, add()])}>
      添加{name}
    </Button>
  </>;
}

export function FirewallEditorFields({ draft, disabled, change, nextId }: {
  draft: Draft; disabled: boolean; change: (draft: Draft) => void; nextId: () => number;
}) {
  return <fieldset className="firewall-editor-form" disabled={disabled}>
    <legend className="firewall-editor-hidden">托管配置</legend>
    <section className="firewall-editor-section">
      <h4>过滤规则</h4>
      <p className="muted">同一条链按列表顺序匹配。地址支持 IPv4、IPv6 或 CIDR，留空匹配任意地址。</p>
      <EditorRows<Rule> name="规则" rows={draft.rules} limit={maxRules} reorder
        change={rules => change({ ...draft, rules })}
        add={() => ({ id: nextId(), value: { chain: "input", action: "accept", protocol: "any" } })}
        fields={(value, onChange) => <RuleFields value={value} change={onChange} />} />
    </section>
    <section className="firewall-editor-section">
      <h4>端口转发</h4>
      <p className="muted">在指定入站接口上为原目标是本机地址的连接创建 DNAT 映射。转发仍由本机转发设置及其他防火墙规则控制。</p>
      <EditorRows<Forward> name="转发" rows={draft.forwards} limit={maxForwards}
        change={forwards => change({ ...draft, forwards })}
        add={() => ({ id: nextId(), value: { ingress: "", protocol: "tcp", listen_port: 0, destination: "", destination_port: 0 } })}
        fields={(value, onChange) => <ForwardFields value={value} change={onChange} />} />
    </section>
    <section className="firewall-editor-section">
      <h4>IP 名单</h4>
      <p className="muted">每行一个源 IP 或 CIDR。名单作用于本表的入站和转发链。白名单优先放行并跳过本表后续过滤，黑名单丢弃其余匹配流量。其他防火墙规则仍可拦截。</p>
      <div className="firewall-editor-addresses">
        <label>
          <span>白名单 · {addresses(draft.allowlist).length} / {maxAddresses}</span>
          <Input.TextArea rows={4} maxLength={maxAddresses * 50} autoComplete="off" spellCheck={false}
            value={draft.allowlist} onChange={event => change({ ...draft, allowlist: event.target.value })} />
        </label>
        <label>
          <span>黑名单 · {addresses(draft.denylist).length} / {maxAddresses}</span>
          <Input.TextArea rows={4} maxLength={maxAddresses * 50} autoComplete="off" spellCheck={false}
            value={draft.denylist} onChange={event => change({ ...draft, denylist: event.target.value })} />
        </label>
      </div>
    </section>
  </fieldset>;
}

const ruleSummary = (row: Rule) =>
  `${chains[row.chain]} · ${actions[row.action]} · ${protocols[row.protocol]} · ${row.source ?? "任意"} → ${row.destination ?? "任意"}${row.port == null ? "" : ` · 端口 ${row.port}`}`;
const forwardSummary = (f: Forward) =>
  `${f.ingress} · ${f.protocol.toUpperCase()} ${f.listen_port} → ${f.destination} · 端口 ${f.destination_port}`;

export function FirewallChanges({ before, after }: { before: FirewallConfig; after: FirewallConfig }) {
  const sections = [
    { name: "过滤规则", old: before.rules.map(ruleSummary), new: after.rules.map(ruleSummary) },
    { name: "端口转发", old: before.forwards.map(forwardSummary), new: after.forwards.map(forwardSummary) },
    { name: "白名单", old: before.allowlist, new: after.allowlist },
    { name: "黑名单", old: before.denylist, new: after.denylist },
  ].filter(section => JSON.stringify(section.old) !== JSON.stringify(section.new));
  if (sections.length === 0) return <p className="muted">结构化配置与当前版本一致。</p>;
  return <div className="firewall-editor-section">
    {sections.map(section => <section key={section.name} className="firewall-editor-section">
      <h4>{section.name}</h4>
      <div className="firewall-editor-addresses">
        {([["当前", section.old], ["试应用", section.new]] satisfies [string, string[]][]).map(([label, rows]) =>
          <div key={label} className="firewall-editor-change">
            <strong>{label} · {rows.length} 项</strong>
            {rows.length > 0
              ? <ol>{rows.map((row, index) => <li key={index}>{row}</li>)}</ol>
              : <p className="muted">无</p>}
          </div>)}
      </div>
    </section>)}
  </div>;
}
