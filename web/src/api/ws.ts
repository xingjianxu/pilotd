import type { WsClientMessage, WsServerMessage } from "../generated";

export type WsConnectionState = "connecting" | "connected" | "reconnecting" | "closed";
export type SubscribeMessage = Extract<WsClientMessage, { type: "subscribe" }>;

type Handlers = {
  onState: (state: WsConnectionState) => void;
  onMessage: (msg: WsServerMessage) => void;
};

export const DEFAULT_SUBSCRIBE_MSG: SubscribeMessage = {
  type: "subscribe",
  node_ids: [],
  modules: ["sys", "net_if"],
  requests: [],
  view: "overview",
};

export class PilotdWsClient {
  private ws: WebSocket | null = null;
  private handlers: Handlers;
  private closed = false;
  private retryMs = 500;
  private timer: number | null = null;
  private lastSub: SubscribeMessage = DEFAULT_SUBSCRIBE_MSG;

  constructor(handlers: Handlers) {
    this.handlers = handlers;
  }

  connect(): void {
    this.closed = false;
    this.openSocket(false);
  }

  setSubscription(sub: SubscribeMessage): void {
    this.lastSub = sub;
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(sub));
    }
  }

  getLastSubscription(): SubscribeMessage {
    return this.lastSub;
  }

  reconnectNow(): void {
    if (this.closed) return;
    if (this.timer !== null) {
      window.clearTimeout(this.timer);
      this.timer = null;
    }
    this.retryMs = 500;
    if (this.ws) {
      this.ws.close();
      this.ws = null;
    }
    this.openSocket(true);
  }

  close(): void {
    this.closed = true;
    if (this.timer !== null) {
      window.clearTimeout(this.timer);
      this.timer = null;
    }
    if (this.ws) {
      this.ws.close();
      this.ws = null;
    }
    this.handlers.onState("closed");
  }

  private openSocket(isReconnect: boolean): void {
    if (this.closed) return;
    this.handlers.onState(isReconnect ? "reconnecting" : "connecting");
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const url = `${proto}//${window.location.host}/api/v1/ws`;
    const ws = new WebSocket(url);
    this.ws = ws;

    ws.onopen = () => {
      if (this.ws !== ws || this.closed) {
        ws.close();
        return;
      }
      this.retryMs = 500;
      this.handlers.onState("connected");
      ws.send(JSON.stringify(this.lastSub));
    };

    ws.onmessage = (ev) => {
      if (this.ws !== ws || typeof ev.data !== "string") return;
      try {
        const parsed = JSON.parse(ev.data) as WsServerMessage;
        this.handlers.onMessage(parsed);
      } catch {
        // ignore non-JSON frames
      }
    };

    ws.onclose = () => {
      if (this.ws === ws) {
        this.ws = null;
      }
      if (this.closed) {
        this.handlers.onState("closed");
        return;
      }
      this.handlers.onState("reconnecting");
      const delay = this.retryMs;
      this.retryMs = Math.min(this.retryMs * 2, 5000);
      this.timer = window.setTimeout(() => {
        this.timer = null;
        this.openSocket(true);
      }, delay);
    };
  }
}
