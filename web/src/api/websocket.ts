import type {
  WsMessage,
  WsPriceUpdate,
  WsPositionUpdate,
  WsTradeExecuted,
  WsStrategyUpdate,
  WsAlert,
  WsPortfolioUpdate,
} from './types';

type MessageHandler = (message: WsMessage) => void;

interface WebSocketClientOptions {
  url?: string;
  reconnectInterval?: number;
  maxReconnectAttempts?: number;
}

class WebSocketClient {
  private ws: WebSocket | null = null;
  private handlers: Set<MessageHandler> = new Set();
  private reconnectAttempts = 0;
  private reconnectTimeout: number | null = null;
  private isConnecting = false;
  private shouldReconnect = true;

  private url: string;
  private reconnectInterval: number;
  private maxReconnectAttempts: number;

  constructor(options: WebSocketClientOptions = {}) {
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    this.url = options.url || `${protocol}//${window.location.host}/ws`;
    this.reconnectInterval = options.reconnectInterval || 3000;
    this.maxReconnectAttempts = options.maxReconnectAttempts || 10;
  }

  connect(): void {
    if (this.ws?.readyState === WebSocket.OPEN || this.isConnecting) {
      return;
    }

    this.isConnecting = true;
    this.shouldReconnect = true;

    const token = localStorage.getItem('auth_token');
    const url = token ? `${this.url}?token=${token}` : this.url;

    this.ws = new WebSocket(url);

    this.ws.onopen = () => {
      console.log('[WS] Connected');
      this.isConnecting = false;
      this.reconnectAttempts = 0;
    };

    this.ws.onmessage = (event) => {
      try {
        const message = JSON.parse(event.data) as WsMessage;
        this.handlers.forEach((handler) => handler(message));
      } catch (err) {
        console.error('[WS] Failed to parse message:', err);
      }
    };

    this.ws.onclose = (event) => {
      console.log('[WS] Disconnected:', event.code, event.reason);
      this.isConnecting = false;
      this.ws = null;

      if (this.shouldReconnect && this.reconnectAttempts < this.maxReconnectAttempts) {
        this.scheduleReconnect();
      }
    };

    this.ws.onerror = (error) => {
      console.error('[WS] Error:', error);
    };
  }

  disconnect(): void {
    this.shouldReconnect = false;
    if (this.reconnectTimeout) {
      clearTimeout(this.reconnectTimeout);
      this.reconnectTimeout = null;
    }
    if (this.ws) {
      this.ws.close(1000, 'Client disconnect');
      this.ws = null;
    }
  }

  private scheduleReconnect(): void {
    if (this.reconnectTimeout) return;

    this.reconnectAttempts++;
    const delay = this.reconnectInterval * Math.pow(1.5, this.reconnectAttempts - 1);

    console.log(`[WS] Reconnecting in ${Math.round(delay)}ms (attempt ${this.reconnectAttempts})`);

    this.reconnectTimeout = window.setTimeout(() => {
      this.reconnectTimeout = null;
      this.connect();
    }, delay);
  }

  subscribe(handler: MessageHandler): () => void {
    this.handlers.add(handler);
    return () => this.handlers.delete(handler);
  }

  send(message: unknown): void {
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(message));
    } else {
      console.warn('[WS] Cannot send message, not connected');
    }
  }

  get isConnected(): boolean {
    return this.ws?.readyState === WebSocket.OPEN;
  }
}

// Singleton instance
export const wsClient = new WebSocketClient();

// Type guards for message types
export function isPriceUpdate(msg: WsMessage): msg is WsPriceUpdate {
  return msg.type === 'price_update';
}

export function isPositionUpdate(msg: WsMessage): msg is WsPositionUpdate {
  return msg.type === 'position_update';
}

export function isTradeExecuted(msg: WsMessage): msg is WsTradeExecuted {
  return msg.type === 'trade_executed';
}

export function isStrategyUpdate(msg: WsMessage): msg is WsStrategyUpdate {
  return msg.type === 'strategy_update';
}

export function isAlert(msg: WsMessage): msg is WsAlert {
  return msg.type === 'alert';
}

export function isPortfolioUpdate(msg: WsMessage): msg is WsPortfolioUpdate {
  return msg.type === 'portfolio_update';
}

export { WebSocketClient };
