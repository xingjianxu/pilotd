import { useState, type FormEvent } from "react";
import { Button, Card, Input } from "@bixlab/mtone";
import { login, ApiError } from "../api/client";
import type { SessionResponseDto } from "../generated";

type Props = {
  onLoggedIn: (session: SessionResponseDto) => void;
};

export function LoginPage({ onLoggedIn }: Props) {
  const [password, setPassword] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setSubmitting(true);
    setError(null);
    try {
      const sess = await login(password);
      onLoggedIn(sess);
    } catch (err) {
      if (err instanceof ApiError && err.status === 429) {
        setError("登录尝试过于频繁，请稍后重试");
      } else if (err instanceof ApiError && err.status === 401) {
        setError("密码错误");
      } else {
        setError(err instanceof Error ? err.message : "登录失败");
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="login-shell">
      <Card className="login-card">
        <form onSubmit={handleSubmit} style={{ display: "grid", gap: 12 }}>
          <div>
            <h1 className="brand-title">pilotd</h1>
            <div className="muted">分布式系统与软路由监控台</div>
          </div>
          <Input
            type="password"
            placeholder="输入访问密码"
            aria-label="访问密码"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            autoFocus
          />
          {error && <div className="error-text" role="alert">{error}</div>}
          <Button type="submit" disabled={submitting}>
            {submitting ? "登录中..." : "登录"}
          </Button>
        </form>
      </Card>
    </div>
  );
}
