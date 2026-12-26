import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import { Button, Card, DataTable, PageLayout, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { fetchTokens, issueToken, revokeToken, rotateToken } from "../api/client";
import type { TokenMetadataDto } from "../generated";

type Props = {
  csrfToken: string;
};

export function TokensPage({ csrfToken }: Props) {
  const [tokens, setTokens] = useState<TokenMetadataDto[]>([]);
  const [nodeId, setNodeId] = useState("");
  const [label, setLabel] = useState("");
  const [ttlSecs, setTtlSecs] = useState("");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [issuedSecret, setIssuedSecret] = useState<{
    token_id: string;
    node_id: string;
    token: string;
  } | null>(null);

  const reload = useCallback(async () => {
    setError(null);
    try {
      const res = await fetchTokens();
      setTokens(res.tokens);
    } catch (err) {
      setError(err instanceof Error ? err.message : "加载 Token 列表失败");
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const handleIssue = async (e: FormEvent) => {
    e.preventDefault();
    if (!nodeId.trim()) {
      setError("请输入节点 ID");
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const parsedTtl = ttlSecs.trim() ? Number(ttlSecs.trim()) : null;
      const res = await issueToken(csrfToken, {
        node_id: nodeId.trim(),
        label: label.trim(),
        ttl_secs: parsedTtl && Number.isFinite(parsedTtl) && parsedTtl > 0 ? parsedTtl : null,
      });
      setIssuedSecret({
        token_id: res.token_id,
        node_id: res.node_id,
        token: res.token,
      });
      setNodeId("");
      setLabel("");
      setTtlSecs("");
      await reload();
    } catch (err) {
      setError(err instanceof Error ? err.message : "签发失败");
    } finally {
      setLoading(false);
    }
  };

  const handleRotate = useCallback(
    async (tokenId: string) => {
      setError(null);
      try {
        const res = await rotateToken(csrfToken, tokenId, { grace_ttl_secs: 300, label: null });
        setIssuedSecret({
          token_id: res.token_id,
          node_id: res.node_id,
          token: res.token,
        });
        await reload();
      } catch (err) {
        setError(err instanceof Error ? err.message : "轮换失败");
      }
    },
    [csrfToken, reload],
  );

  const handleRevoke = useCallback(
    async (tokenId: string) => {
      setError(null);
      try {
        await revokeToken(csrfToken, tokenId);
        await reload();
      } catch (err) {
        setError(err instanceof Error ? err.message : "吊销失败");
      }
    },
    [csrfToken, reload],
  );

  const columns: DataTableColumn<TokenMetadataDto>[] = useMemo(
    () => [
      { key: "node_id", title: "节点 ID", dataIndex: "node_id", width: 170 },
      { key: "label", title: "备注", dataIndex: "label", width: 140 },
      {
        key: "fingerprint_prefix",
        title: "摘要前缀",
        dataIndex: "fingerprint_prefix",
        width: 110,
        render: (v) => <span className="mono-code">{String(v)}</span>,
      },
      {
        key: "status",
        title: "状态",
        dataIndex: "status",
        width: 96,
        render: (v) => <Tag>{String(v)}</Tag>,
      },
      {
        key: "created_at_ms",
        title: "签发时间",
        dataIndex: "created_at_ms",
        width: 175,
        render: (v) => <span className="tabular">{new Date(Number(v)).toLocaleString()}</span>,
      },
      {
        key: "actions",
        title: "操作",
        dataIndex: "token_id",
        width: 170,
        render: (_v, row) => (
          <div className="form-row">
            <Button
              size="small"
              disabled={row.status !== "active"}
              onClick={() => void handleRotate(row.token_id)}
            >
              轮换
            </Button>
            <Button
              size="small"
              disabled={row.status === "revoked"}
              onClick={() => void handleRevoke(row.token_id)}
            >
              吊销
            </Button>
          </div>
        ),
      },
    ],
    [handleRevoke, handleRotate],
  );

  return (
    <PageLayout title="节点 Token">
      <div className="page-stack">
        <Card>
          <div className="section-header">
            <h2 className="section-title">签发节点 Token</h2>
            <span className="muted">明文仅在签发或轮换时显示一次，服务端仅保存 SHA-256 摘要</span>
          </div>
          <form className="form-row" onSubmit={handleIssue}>
            <Input
              placeholder="节点 ID（如 router-main）"
              aria-label="节点 ID"
              value={nodeId}
              onChange={(e) => setNodeId(e.target.value)}
              style={{ width: 210 }}
            />
            <Input
              placeholder="备注（可选）"
              aria-label="备注"
              value={label}
              onChange={(e) => setLabel(e.target.value)}
              style={{ width: 170 }}
            />
            <Input
              placeholder="有效期秒数（留空永不过期）"
              aria-label="有效期秒数"
              value={ttlSecs}
              onChange={(e) => setTtlSecs(e.target.value)}
              style={{ width: 200 }}
            />
            <Button type="submit" disabled={loading}>
              {loading ? "签发中..." : "签发 Token"}
            </Button>
          </form>
          {error && (
            <div className="error-text" style={{ marginTop: 8 }} role="alert">
              {error}
            </div>
          )}
          {issuedSecret && (
            <div className="secret-callout" style={{ marginTop: 12 }} data-testid="issued-token-callout">
              <div className="muted">
                {`节点 ${issuedSecret.node_id} 新 Token（${issuedSecret.token_id}），关闭页面后不再显示：`}
              </div>
              <div className="mono-code" data-testid="issued-token-plaintext">
                {issuedSecret.token}
              </div>
            </div>
          )}
        </Card>

        <Card>
          <div className="section-header">
            <h2 className="section-title">节点凭据列表</h2>
            <Button size="small" onClick={() => void reload()}>
              刷新
            </Button>
          </div>
          <DataTable<TokenMetadataDto>
            rowKey="token_id"
            size="small"
            pagination={false}
            columns={columns}
            dataSource={tokens}
            scroll={{ x: 860 }}
          />
        </Card>
      </div>
    </PageLayout>
  );
}
