/**
 * Tests for the WebSocketClient class and WS message type guards.
 *
 * Uses a manual mock of the browser WebSocket API (vi.stubGlobal) since
 * jsdom does not ship a real WebSocket implementation.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  WebSocketClient,
  isPriceUpdate,
  isPositionUpdate,
  isTradeExecuted,
  isStrategyUpdate,
  isAlert,
  isPortfolioUpdate,
} from "@/api/websocket";

// ---------------------------------------------------------------------------
// Minimal WebSocket mock
// ---------------------------------------------------------------------------

type WsEventType = "open" | "message" | "close" | "error";

class MockWebSocket {
  static OPEN = 1;
  static CONNECTING = 0;
  static CLOSED = 3;

  readyState: number = MockWebSocket.CONNECTING;
  url: string;

  onopen: ((e: Event) => void) | null = null;
  onmessage: ((e: MessageEvent) => void) | null = null;
  onclose: ((e: CloseEvent) => void) | null = null;
  onerror: ((e: Event) => void) | null = null;

  sentMessages: string[] = [];

  constructor(url: string) {
    this.url = url;
    MockWebSocket.instances.push(this);
  }

  send(data: string): void {
    this.sentMessages.push(data);
  }

  close(code?: number, reason?: string): void {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.({ code: code ?? 1000, reason: reason ?? "" } as CloseEvent);
  }

  /** Test-helper: simulate the server opening the connection. */
  simulateOpen(): void {
    this.readyState = MockWebSocket.OPEN;
    this.onopen?.(new Event("open"));
  }

  /** Test-helper: simulate an inbound message. */
  simulateMessage(data: unknown): void {
    this.onmessage?.({
      data: JSON.stringify(data),
    } as MessageEvent);
  }

  /** Test-helper: simulate an unexpected close (triggering reconnect). */
  simulateClose(code = 1006): void {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.({ code, reason: "" } as CloseEvent);
  }

  static instances: MockWebSocket[] = [];
  static reset(): void {
    MockWebSocket.instances = [];
  }
}

// ---------------------------------------------------------------------------
// Setup / teardown
// ---------------------------------------------------------------------------

beforeEach(() => {
  MockWebSocket.reset();
  vi.useFakeTimers();
  vi.stubGlobal("WebSocket", MockWebSocket);
  // window.location defaults to 'http://localhost/' in jsdom – protocol is http:
  // so the client will use ws:
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

// ---------------------------------------------------------------------------
// Connection behaviour
// ---------------------------------------------------------------------------

describe("WebSocketClient – connection", () => {
  it("creates a WebSocket on connect()", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(MockWebSocket.instances[0].url).toBe("ws://localhost/ws");
  });

  it("appends auth token to URL when token exists in localStorage", () => {
    localStorage.setItem("auth_token", "test-token-abc");
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    expect(MockWebSocket.instances[0].url).toBe(
      "ws://localhost/ws?token=test-token-abc",
    );
    localStorage.removeItem("auth_token");
  });

  it("does not connect twice if already connecting", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    client.connect();
    expect(MockWebSocket.instances).toHaveLength(1);
  });

  it("does not connect twice if already open", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    MockWebSocket.instances[0].simulateOpen();
    client.connect();
    expect(MockWebSocket.instances).toHaveLength(1);
  });

  it("reports isConnected=true after open event", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    expect(client.isConnected).toBe(false);
    MockWebSocket.instances[0].simulateOpen();
    expect(client.isConnected).toBe(true);
  });

  it("disconnect() prevents reconnect and closes socket", () => {
    const client = new WebSocketClient({
      url: "ws://localhost/ws",
      reconnectInterval: 100,
    });
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.simulateOpen();

    client.disconnect();
    expect(client.isConnected).toBe(false);

    // Advance timers – no new WebSocket should be created
    vi.advanceTimersByTime(5000);
    expect(MockWebSocket.instances).toHaveLength(1);
  });
});

// ---------------------------------------------------------------------------
// Reconnection behaviour
// ---------------------------------------------------------------------------

describe("WebSocketClient – reconnection", () => {
  it("schedules a reconnect after unexpected close", () => {
    const client = new WebSocketClient({
      url: "ws://localhost/ws",
      reconnectInterval: 1000,
      maxReconnectAttempts: 3,
    });
    client.connect();
    MockWebSocket.instances[0].simulateOpen();
    MockWebSocket.instances[0].simulateClose(1006);

    expect(MockWebSocket.instances).toHaveLength(1); // not yet reconnected

    vi.advanceTimersByTime(1100);
    expect(MockWebSocket.instances).toHaveLength(2); // reconnected
  });

  it("uses exponential backoff (factor 1.5) for successive attempts", () => {
    const client = new WebSocketClient({
      url: "ws://localhost/ws",
      reconnectInterval: 1000,
      maxReconnectAttempts: 3,
    });
    client.connect();

    // Attempt 1 → delay = 1000 * 1.5^0 = 1000 ms
    MockWebSocket.instances[0].simulateClose(1006);
    vi.advanceTimersByTime(999);
    expect(MockWebSocket.instances).toHaveLength(1);
    vi.advanceTimersByTime(2);
    expect(MockWebSocket.instances).toHaveLength(2);

    // Attempt 2 → delay = 1000 * 1.5^1 = 1500 ms
    MockWebSocket.instances[1].simulateClose(1006);
    vi.advanceTimersByTime(1499);
    expect(MockWebSocket.instances).toHaveLength(2);
    vi.advanceTimersByTime(2);
    expect(MockWebSocket.instances).toHaveLength(3);
  });

  it("stops reconnecting after maxReconnectAttempts", () => {
    const client = new WebSocketClient({
      url: "ws://localhost/ws",
      reconnectInterval: 100,
      maxReconnectAttempts: 2,
    });
    client.connect();

    for (let i = 0; i < 3; i++) {
      const ws = MockWebSocket.instances[i];
      ws.simulateClose(1006);
      vi.advanceTimersByTime(10000); // advance well past any backoff
    }

    // Should only have attempted 1 (initial) + 2 reconnects = 3 total
    expect(MockWebSocket.instances).toHaveLength(3);
    // No 4th attempt
    vi.advanceTimersByTime(30000);
    expect(MockWebSocket.instances).toHaveLength(3);
  });
});

// ---------------------------------------------------------------------------
// Message handling
// ---------------------------------------------------------------------------

describe("WebSocketClient – message handling", () => {
  it("calls subscribers with parsed message", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.simulateOpen();

    const handler = vi.fn();
    client.subscribe(handler);

    ws.simulateMessage({
      type: "price_update",
      payload: { pair: { base: "SOL", quote: "USDC" } },
    });

    expect(handler).toHaveBeenCalledOnce();
    expect(handler.mock.calls[0][0]).toMatchObject({ type: "price_update" });
  });

  it("calls all subscribers", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.simulateOpen();

    const h1 = vi.fn();
    const h2 = vi.fn();
    client.subscribe(h1);
    client.subscribe(h2);

    ws.simulateMessage({ type: "alert", payload: {} });

    expect(h1).toHaveBeenCalledOnce();
    expect(h2).toHaveBeenCalledOnce();
  });

  it("unsubscribe() removes the handler", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.simulateOpen();

    const handler = vi.fn();
    const unsub = client.subscribe(handler);
    unsub();

    ws.simulateMessage({ type: "alert", payload: {} });

    expect(handler).not.toHaveBeenCalled();
  });

  it("silently ignores malformed JSON messages", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.simulateOpen();

    const handler = vi.fn();
    client.subscribe(handler);

    // Directly trigger onmessage with invalid JSON
    ws.onmessage?.({ data: "{invalid json}" } as MessageEvent);

    expect(handler).not.toHaveBeenCalled();
  });

  it("send() serialises the message and passes it to the socket", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    const ws = MockWebSocket.instances[0];
    ws.simulateOpen();

    client.send({ type: "ping" });

    expect(ws.sentMessages).toHaveLength(1);
    expect(JSON.parse(ws.sentMessages[0])).toEqual({ type: "ping" });
  });

  it("send() does nothing when not connected", () => {
    const client = new WebSocketClient({ url: "ws://localhost/ws" });
    client.connect();
    // Don't open – still CONNECTING
    client.send({ type: "ping" });
    expect(MockWebSocket.instances[0].sentMessages).toHaveLength(0);
  });
});

// ---------------------------------------------------------------------------
// Type guards
// ---------------------------------------------------------------------------

describe("WS message type guards", () => {
  it("isPriceUpdate", () => {
    expect(isPriceUpdate({ type: "price_update", payload: {} })).toBe(true);
    expect(isPriceUpdate({ type: "alert", payload: {} })).toBe(false);
  });

  it("isPositionUpdate", () => {
    expect(isPositionUpdate({ type: "position_update", payload: {} })).toBe(
      true,
    );
    expect(isPositionUpdate({ type: "alert", payload: {} })).toBe(false);
  });

  it("isTradeExecuted", () => {
    expect(isTradeExecuted({ type: "trade_executed", payload: {} })).toBe(true);
    expect(isTradeExecuted({ type: "alert", payload: {} })).toBe(false);
  });

  it("isStrategyUpdate", () => {
    expect(isStrategyUpdate({ type: "strategy_update", payload: {} })).toBe(
      true,
    );
    expect(isStrategyUpdate({ type: "alert", payload: {} })).toBe(false);
  });

  it("isAlert", () => {
    expect(isAlert({ type: "alert", payload: {} })).toBe(true);
    expect(isAlert({ type: "price_update", payload: {} })).toBe(false);
  });

  it("isPortfolioUpdate", () => {
    expect(isPortfolioUpdate({ type: "portfolio_update", payload: {} })).toBe(
      true,
    );
    expect(isPortfolioUpdate({ type: "price_update", payload: {} })).toBe(
      false,
    );
  });
});
