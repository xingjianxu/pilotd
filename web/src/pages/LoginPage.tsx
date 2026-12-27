import { useState, type FormEvent } from "react";
import { Button, Card, Input } from "@bixlab/mtone";
import { login, ApiError } from "../api/client";
import type { SessionResponseDto } from "../generated";
import "./login.css";

type Props = {
  onLoggedIn: (session: SessionResponseDto) => void;
};

export function LoginPage({ onLoggedIn }: Props) {
  const [password, setPassword] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [invalid, setInvalid] = useState(false);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (submitting || !password) return;
    setSubmitting(true);
    setError(null);
    setInvalid(false);
    try {
      const sess = await login(password);
      onLoggedIn(sess);
    } catch (err) {
      if (err instanceof ApiError && err.status === 429) {
        setError("登录尝试过于频繁，请稍后重试");
      } else if (err instanceof ApiError && err.status === 401) {
        setError("密码错误");
        setInvalid(true);
      } else {
        setError("无法登录，请检查与 Hub 的连接后重试");
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <main className="login-shell pilotd-login">
      <Card className="login-card">
        <div className="login-brand">
          <img src="/logo.svg" alt="" width={48} height={48} />
          <div>
            <h1>pilotd</h1>
            <p>分布式系统与软路由监控台</p>
          </div>
        </div>
        <form className="login-form" onSubmit={handleSubmit} aria-busy={submitting}>
          <div className="login-field">
            <label htmlFor="access-password">访问密码</label>
            <Input
              id="access-password"
              name="password"
              type="password"
              autoComplete="current-password"
              placeholder="输入访问密码"
              aria-invalid={invalid}
              aria-describedby={error ? "login-error" : undefined}
              status={invalid ? "error" : undefined}
              value={password}
              onChange={(e) => {
                setPassword(e.target.value);
                setError(null);
                setInvalid(false);
              }}
              readOnly={submitting}
              autoFocus
              required
            />
            {error && <div id="login-error" className="error-text" role="alert">{error}</div>}
          </div>
          <Button type="submit" tone="accent" variant="solid" disabled={submitting}>
            {submitting ? "登录中…" : "登录"}
          </Button>
        </form>
      </Card>
    </main>
  );
}
