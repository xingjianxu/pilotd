import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { Alert, Button, Card, Checkbox, Dialog, Input, PageLayout, Tag } from "@bixlab/mtone";
import { fetchTokens, issueToken, revokeToken, rotateToken } from "../api/client";
import type { TokenMetadataDto } from "../generated";
import "./admin.css";

type Props = {
  csrfToken: string;
};

type PendingAction = {
  kind: "rotate" | "revoke";
  target: TokenMetadataDto;
};

type Secret = {
  token_id: string;
  node_id: string;
  token: string;
};

const DATE_FORMAT = new Intl.DateTimeFormat("zh-CN", {
  dateStyle: "medium",
  timeStyle: "medium",
  hour12: false,
});
const ROTATION_GRACE_SECS = 300;

function TokenStatus({ status }: { status: string }) {
  switch (status) {
    case "active": return <Tag tone="success">有效</Tag>;
    case "expired": return <Tag tone="warning">已过期</Tag>;
    case "revoked": return <Tag tone="error">已吊销</Tag>;
    default: return <Tag>未知状态</Tag>;
  }
}

function TokenTime({ value }: { value: number }) {
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return <span className="muted">日期超出显示范围</span>;
  return <time dateTime={date.toISOString()}>{DATE_FORMAT.format(date)}</time>;
}

function TokenSecret({ secret, onHide }: { secret: Secret; onHide: () => void }) {
  const [copyStatus, setCopyStatus] = useState("");
  const plaintext = useRef<HTMLElement>(null);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(secret.token);
      setCopyStatus("已复制 Token");
    } catch {
      // The Clipboard API requires HTTPS or localhost. The text is also
      // selectable on deployments accessed over plain HTTP.
      if (plaintext.current) {
        const range = document.createRange();
        range.selectNodeContents(plaintext.current);
        const selection = window.getSelection();
        selection?.removeAllRanges();
        selection?.addRange(range);
      }
      setCopyStatus("无法直接访问剪贴板，请手动复制明文。");
    }
  };

  return (
    <div className="secret-callout admin-secret" data-testid="issued-token-callout">
      <strong className="admin-wrap">节点 {secret.node_id} 的新 Token</strong>
      <span className="muted">请先复制并保存到安全位置。隐藏或离开此页后将无法再次查看。</span>
      <code className="mono-code" ref={plaintext} data-testid="issued-token-plaintext">
        {secret.token}
      </code>
      <div className="form-row">
        <Button size="small" tone="accent" onClick={() => void copy()}>复制 Token</Button>
        <Button size="small" onClick={onHide}>隐藏明文</Button>
        <span className="muted" role="status">{copyStatus}</span>
      </div>
    </div>
  );
}

function expiryError(value: string): string | null {
  if (!value) return "请输入有效期，或明确选择永不过期。";
  const seconds = Number(value);
  if (!/^\d+$/.test(value) || !Number.isSafeInteger(seconds) || seconds <= 0) {
    return "请输入大于 0 的整数秒数。";
  }
  if (!Number.isFinite(new Date(Date.now() + seconds * 1000).getTime())) {
    return "有效期过长，已超出到期时间的表示范围。";
  }
  return null;
}

export function TokensPage({ csrfToken }: Props) {
  const [tokens, setTokens] = useState<TokenMetadataDto[] | null>(null);
  const [nodeId, setNodeId] = useState("");
  const [label, setLabel] = useState("");
  const [ttlSecs, setTtlSecs] = useState("");
  const [neverExpires, setNeverExpires] = useState(false);
  const [loading, setLoading] = useState(true);
  const [writing, setWriting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [nodeError, setNodeError] = useState<string | null>(null);
  const [ttlError, setTtlError] = useState<string | null>(null);
  const [issuedSecret, setIssuedSecret] = useState<Secret | null>(null);
  const [pending, setPending] = useState<PendingAction | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const loadVersion = useRef(0);
  const activeWrite = useRef(false);

  const reload = useCallback(async () => {
    if (activeWrite.current) return;
    const version = ++loadVersion.current;
    setListError(null);
    setLoading(true);
    try {
      const res = await fetchTokens();
      if (version === loadVersion.current) setTokens(res.tokens);
    } catch (err) {
      if (version === loadVersion.current) {
        setListError(err instanceof Error ? err.message : "加载 Token 列表失败");
      }
    } finally {
      if (version === loadVersion.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reload();
    return () => { loadVersion.current += 1; };
  }, [reload]);

  const runWrite = async (task: () => Promise<void>, failure: string) => {
    if (activeWrite.current) return;
    activeWrite.current = true;
    loadVersion.current += 1;
    setLoading(false);
    setWriting(true);
    setError(null);
    setNotice(null);
    try {
      await task();
    } catch (err) {
      setError(err instanceof Error ? err.message : failure);
    } finally {
      activeWrite.current = false;
      setWriting(false);
      void reload();
    }
  };

  const handleIssue = (event: FormEvent) => {
    event.preventDefault();
    if (pending || activeWrite.current) return;
    const trimmedNode = nodeId.trim();
    const ttl = ttlSecs.trim();
    const invalidNode = trimmedNode ? null : "请输入节点 ID。";
    const invalidExpiry = neverExpires ? null : expiryError(ttl);
    setNodeError(invalidNode);
    setTtlError(invalidExpiry);
    if (invalidNode || invalidExpiry) return;

    void runWrite(async () => {
      const result = await issueToken(csrfToken, {
        node_id: trimmedNode,
        label: label.trim(),
        ttl_secs: neverExpires ? null : Number(ttl),
      });
      setIssuedSecret({ token_id: result.token_id, node_id: result.node_id, token: result.token });
      setNodeId("");
      setLabel("");
      setTtlSecs("");
      setNeverExpires(false);
    }, "签发失败");
  };

  const confirmAction = () => {
    if (!pending) return;
    const { kind, target } = pending;
    void runWrite(async () => {
      if (kind === "rotate") {
        const result = await rotateToken(csrfToken, target.token_id, {
          grace_ttl_secs: ROTATION_GRACE_SECS,
          label: null,
        });
        setIssuedSecret({ token_id: result.token_id, node_id: result.node_id, token: result.token });
        setNotice(`旧 Token 到期时间为 ${DATE_FORMAT.format(result.old_expires_at_ms)}，请在到期前更新节点凭据。`);
      } else {
        await revokeToken(csrfToken, target.token_id);
        setIssuedSecret((previous) => previous?.token_id === target.token_id ? null : previous);
        setNotice(`已吊销 ${target.node_id} 的 Token（${target.fingerprint_prefix}）。`);
      }
      setPending(null);
    }, kind === "rotate" ? "轮换失败" : "吊销失败");
  };

  const rotating = pending?.kind === "rotate";
  const actionLabel = rotating ? "轮换" : "吊销";

  return (
    <PageLayout title="节点 Token">
      <div className="page-stack admin-page">
        <Card>
          <div className="section-header">
            <h2 className="section-title">签发节点 Token</h2>
          </div>
          <form className="admin-form" onSubmit={handleIssue}>
            <div className="admin-token-form">
              <div className="admin-field">
                <label htmlFor="token-node-id">节点 ID</label>
                <Input
                  id="token-node-id"
                  placeholder="节点 ID（如 router-main）"
                  value={nodeId}
                  disabled={writing}
                  aria-invalid={!!nodeError}
                  aria-describedby={nodeError ? "token-node-error" : undefined}
                  onChange={(event) => { setNodeId(event.target.value); setNodeError(null); }}
                />
                {nodeError && <span className="admin-field-error" id="token-node-error" role="alert">{nodeError}</span>}
              </div>
              <div className="admin-field">
                <label htmlFor="token-label">备注 <span className="muted">（可选）</span></label>
                <Input
                  id="token-label"
                  value={label}
                  disabled={writing}
                  onChange={(event) => setLabel(event.target.value)}
                />
              </div>
              <div className="admin-field">
                <label htmlFor="token-ttl">有效期秒数</label>
                <Input
                  id="token-ttl"
                  placeholder="如 86400"
                  inputMode="numeric"
                  value={ttlSecs}
                  disabled={writing || neverExpires}
                  aria-invalid={!!ttlError}
                  aria-describedby={ttlError ? "token-ttl-error" : undefined}
                  onChange={(event) => { setTtlSecs(event.target.value); setTtlError(null); }}
                />
                {ttlError && <span className="admin-field-error" id="token-ttl-error" role="alert">{ttlError}</span>}
              </div>
            </div>
            <div className="admin-action-bar">
              <Checkbox
                checked={neverExpires}
                disabled={writing}
                onCheckedChange={(checked) => { setNeverExpires(checked === true); setTtlError(null); }}
              >
                永不过期
              </Checkbox>
              <Button type="submit" tone="accent" loading={writing && !pending} disabled={writing}>
                签发 Token
              </Button>
            </div>
          </form>
          {error && !pending && <Alert tone="error" title={error} className="admin-result admin-wrap" />}
          {notice && <Alert tone="success" title={notice} className="admin-result admin-wrap" />}
          {issuedSecret && (
            <TokenSecret key={issuedSecret.token_id} secret={issuedSecret} onHide={() => setIssuedSecret(null)} />
          )}
        </Card>

        <Card>
          <div className="section-header">
            <h2 className="section-title" id="token-list-title">节点凭据列表</h2>
            <Button size="small" disabled={writing || loading} onClick={() => void reload()}>刷新</Button>
          </div>
          {listError && <Alert tone="error" title={listError} className="admin-wrap" />}
          {tokens === null ? (
            loading && <div className="muted" role="status">正在加载节点凭据</div>
          ) : tokens.length === 0 ? (
            <div className="muted">暂无节点凭据。签发 Token 后即可配置 Agent 接入。</div>
          ) : (
            <ul className="admin-token-list" role="list" aria-labelledby="token-list-title">
              {tokens.map((token) => (
                <li key={token.token_id} className="admin-token-row">
                  <div className="admin-token-identity admin-wrap">
                    <strong>{token.node_id}</strong>
                    <span className="muted">
                      摘要 <code className="mono-code">{token.fingerprint_prefix}</code>
                      {token.label && ` · ${token.label}`}
                    </span>
                  </div>
                  <div className="admin-token-state"><TokenStatus status={token.status} /></div>
                  <div className="admin-token-dates tabular">
                    <span>{token.expires_at_ms === null ? "永不过期" : <>到期 <TokenTime value={token.expires_at_ms} /></>}</span>
                    <span className="muted">签发 <TokenTime value={token.created_at_ms} /></span>
                  </div>
                  <div className="form-row admin-token-actions">
                    <Button
                      size="small"
                      disabled={writing || loading || token.status !== "active"}
                      onClick={() => { setError(null); setPending({ kind: "rotate", target: token }); }}
                    >
                      轮换
                    </Button>
                    <Button
                      size="small"
                      tone="danger"
                      disabled={writing || loading || token.status === "revoked"}
                      onClick={() => { setError(null); setPending({ kind: "revoke", target: token }); }}
                    >
                      吊销
                    </Button>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </Card>
      </div>
      <Dialog
        open={pending !== null}
        onOpenChange={(open) => { if (!open && !activeWrite.current) setPending(null); }}
        title={`确认${actionLabel} Token`}
        description={pending && (
          <span className="admin-wrap">节点 {pending.target.node_id} · 摘要 {pending.target.fingerprint_prefix}</span>
        )}
        footer={pending && (
          <div className="form-row">
            <Button disabled={writing} onClick={() => setPending(null)}>取消</Button>
            <Button
              tone={rotating ? "accent" : "danger"}
              disabled={writing}
              loading={writing}
              onClick={confirmAction}
            >
              确认{actionLabel}
            </Button>
          </div>
        )}
      >
        {rotating
          ? <p>新 Token 永不过期。旧 Token 最多再有效 5 分钟，且不会晚于原到期时间。请在到期前更新节点凭据。</p>
          : <p>吊销后，使用该凭据的连接会断开，节点需要其他有效的 Token 才能重新接入。</p>}
        {error && <Alert tone="error" title={error} className="admin-wrap" />}
      </Dialog>
    </PageLayout>
  );
}
