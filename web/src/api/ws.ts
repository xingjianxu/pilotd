import type { WsClientMessage, WsServerMessage } from "../generated";

export type WsConnectionState = "connecting" | "connected" | "reconnecting" | "closed";
export type SubscribeMessage = Extract<WsClientMessage, { type: "subscribe" }>;
type JournalRequest = Extract<WsClientMessage, { type: "journal_follow" }>;
type SystemJournalRequest = Extract<WsClientMessage, { type: "system_journal_follow" }>;
type JournalMessage = Extract<WsServerMessage, { type: "journal" | "system_journal" }>;
export type FollowJournal = (
  request: Omit<JournalRequest, "type"> | Omit<SystemJournalRequest, "type" | "subscription_id">,
  onMessage: (message: JournalMessage) => void,
) => (() => void) | null;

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
  private nextJournalId = 0;
  private journalListener: ((message: JournalMessage) => void) | null = null;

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

  followJournal: FollowJournal = (request, onMessage) => {
    const ws = this.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) return null;
    const follow: JournalRequest | SystemJournalRequest = "unit" in request
      ? { type: "journal_follow", ...request }
      : { type: "system_journal_follow", subscription_id: ++this.nextJournalId, ...request };
    const listen = (message: JournalMessage) => {
      if (message.node_id !== request.node_id) return;
      if (follow.type === "journal_follow" && message.type === "journal" && message.unit === follow.unit) onMessage(message);
      if (follow.type === "system_journal_follow" && message.type === "system_journal"
          && message.subscription_id === follow.subscription_id) onMessage(message);
    };
    this.journalListener = listen;
    ws.send(JSON.stringify(follow));
    return () => {
      if (this.journalListener !== listen) return;
      this.journalListener = null;
      if (this.ws === ws && ws.readyState === WebSocket.OPEN) {
        const cancel: WsClientMessage = { type: "journal_cancel" };
        ws.send(JSON.stringify(cancel));
      }
    };
  };

  reconnectNow(): void {
    if (this.closed) return;
    if (this.timer !== null) {
      window.clearTimeout(this.timer);
      this.timer = null;
    }
    this.retryMs = 500;
    this.journalListener = null;
    if (this.ws) {
      this.ws.close();
      this.ws = null;
    }
    this.openSocket(true);
  }

  close(): void {
    this.closed = true;
    this.journalListener = null;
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
        if (parsed.type === "journal" || parsed.type === "system_journal") {
          this.journalListener?.(parsed);
        } else {
          this.handlers.onMessage(parsed);
        }
      } catch {
        // ignore non-JSON frames
      }
    };

    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.journalListener = null;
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
