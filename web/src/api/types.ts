// Core trading types matching the Rust backend

export interface TradePair {
  base: string;
  quote: string;
}

export interface Position {
  id: string;
  pool_id: string;
  protocol: LpProtocol;
  pair: TradePair;
  lower_tick: number;
  upper_tick: number;
  liquidity: string;
  tokens_owed_a: string;
  tokens_owed_b: string;
  fees_earned_a: string;
  fees_earned_b: string;
  created_at: string;
  updated_at: string;
  status: PositionStatus;
}

export type LpProtocol = 'orca' | 'raydium' | 'meteora';
export type PositionStatus = 'active' | 'out_of_range' | 'closed';

export interface Pool {
  id: string;
  protocol: LpProtocol;
  pair: TradePair;
  fee_rate: number;
  tvl: string;
  volume_24h: string;
  apr: number;
  current_price: string;
  tick_spacing: number;
}

export interface PortfolioSummary {
  total_value_usd: string;
  total_pnl_usd: string;
  total_pnl_percent: number;
  positions_count: number;
  active_strategies: number;
  unrealized_fees: string;
  impermanent_loss: string;
}

export interface Strategy {
  id: string;
  name: string;
  type: StrategyType;
  status: StrategyStatus;
  config: StrategyConfig;
  pnl: string;
  pnl_percent: number;
  created_at: string;
  last_trade_at: string | null;
}

export type StrategyType = 'grid' | 'arb' | 'lp' | 'dca';
export type StrategyStatus = 'running' | 'paused' | 'stopped' | 'error';

export interface StrategyConfig {
  pair?: TradePair;
  grid_levels?: number;
  grid_spacing?: string;
  min_price?: string;
  max_price?: string;
  amount_per_grid?: string;
  rebalance_threshold?: number;
  // DCA specific
  interval_seconds?: number;
  amount_per_interval?: string;
}

export interface Trade {
  id: string;
  strategy_id: string;
  pair: TradePair;
  side: 'buy' | 'sell';
  price: string;
  quantity: string;
  fee: string;
  timestamp: string;
  tx_signature?: string;
}

export interface PriceUpdate {
  pair: TradePair;
  price: string;
  change_24h: number;
  volume_24h: string;
  timestamp: string;
}

export interface Alert {
  id: string;
  type: AlertType;
  severity: AlertSeverity;
  message: string;
  timestamp: string;
  acknowledged: boolean;
  metadata?: Record<string, unknown>;
}

export type AlertType = 'position_out_of_range' | 'high_il' | 'strategy_error' | 'low_balance' | 'price_alert';
export type AlertSeverity = 'info' | 'warning' | 'critical';

// WebSocket message types
export interface WsMessage {
  type: WsMessageType;
  payload: unknown;
}

export type WsMessageType =
  | 'price_update'
  | 'position_update'
  | 'trade_executed'
  | 'strategy_update'
  | 'alert'
  | 'portfolio_update';

export interface WsPriceUpdate {
  type: 'price_update';
  payload: PriceUpdate;
}

export interface WsPositionUpdate {
  type: 'position_update';
  payload: Position;
}

export interface WsTradeExecuted {
  type: 'trade_executed';
  payload: Trade;
}

export interface WsStrategyUpdate {
  type: 'strategy_update';
  payload: Strategy;
}

export interface WsAlert {
  type: 'alert';
  payload: Alert;
}

export interface WsPortfolioUpdate {
  type: 'portfolio_update';
  payload: PortfolioSummary;
}

// API Response types
export interface ApiResponse<T> {
  success: boolean;
  data?: T;
  error?: string;
}

export interface PaginatedResponse<T> {
  items: T[];
  total: number;
  page: number;
  page_size: number;
}

// Auth types
export interface User {
  id: string;
  wallet_address: string;
  created_at: string;
}

export interface AuthState {
  user: User | null;
  token: string | null;
  isAuthenticated: boolean;
}
