import type {
  ApiResponse,
  PaginatedResponse,
  Pool,
  PortfolioSummary,
  Position,
  Strategy,
  StrategyConfig,
  Trade,
  Alert,
} from './types';

const API_BASE = '/api/v1';

class ApiError extends Error {
  constructor(
    public status: number,
    message: string
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

async function request<T>(
  endpoint: string,
  options: RequestInit = {}
): Promise<T> {
  const token = localStorage.getItem('auth_token');

  const headers: HeadersInit = {
    'Content-Type': 'application/json',
    ...options.headers,
  };

  if (token) {
    (headers as Record<string, string>)['Authorization'] = `Bearer ${token}`;
  }

  const response = await fetch(`${API_BASE}${endpoint}`, {
    ...options,
    headers,
  });

  if (!response.ok) {
    const error = await response.json().catch(() => ({ error: 'Unknown error' }));
    throw new ApiError(response.status, error.error || `HTTP ${response.status}`);
  }

  return response.json();
}

// Portfolio endpoints
export async function getPortfolioSummary(): Promise<PortfolioSummary> {
  const res = await request<ApiResponse<PortfolioSummary>>('/portfolio/summary');
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch portfolio');
  return res.data;
}

// Position endpoints
export async function getPositions(
  page = 1,
  pageSize = 20
): Promise<PaginatedResponse<Position>> {
  return request<PaginatedResponse<Position>>(
    `/positions?page=${page}&page_size=${pageSize}`
  );
}

export async function getPosition(id: string): Promise<Position> {
  const res = await request<ApiResponse<Position>>(`/positions/${id}`);
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch position');
  return res.data;
}

export async function closePosition(id: string): Promise<void> {
  await request(`/positions/${id}/close`, { method: 'POST' });
}

export async function rebalancePosition(
  id: string,
  newLowerTick: number,
  newUpperTick: number
): Promise<Position> {
  const res = await request<ApiResponse<Position>>(`/positions/${id}/rebalance`, {
    method: 'POST',
    body: JSON.stringify({ lower_tick: newLowerTick, upper_tick: newUpperTick }),
  });
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to rebalance position');
  return res.data;
}

// Pool endpoints
export async function getPools(protocol?: string): Promise<Pool[]> {
  const query = protocol ? `?protocol=${protocol}` : '';
  const res = await request<ApiResponse<Pool[]>>(`/pools${query}`);
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch pools');
  return res.data;
}

export async function getPool(id: string): Promise<Pool> {
  const res = await request<ApiResponse<Pool>>(`/pools/${id}`);
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch pool');
  return res.data;
}

// Strategy endpoints
export async function getStrategies(): Promise<Strategy[]> {
  const res = await request<ApiResponse<Strategy[]>>('/strategies');
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch strategies');
  return res.data;
}

export async function getStrategy(id: string): Promise<Strategy> {
  const res = await request<ApiResponse<Strategy>>(`/strategies/${id}`);
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch strategy');
  return res.data;
}

export async function createStrategy(
  name: string,
  type: string,
  config: StrategyConfig
): Promise<Strategy> {
  const res = await request<ApiResponse<Strategy>>('/strategies', {
    method: 'POST',
    body: JSON.stringify({ name, type, config }),
  });
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to create strategy');
  return res.data;
}

export async function updateStrategy(
  id: string,
  updates: Partial<{ name: string; config: StrategyConfig }>
): Promise<Strategy> {
  const res = await request<ApiResponse<Strategy>>(`/strategies/${id}`, {
    method: 'PATCH',
    body: JSON.stringify(updates),
  });
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to update strategy');
  return res.data;
}

export async function startStrategy(id: string): Promise<void> {
  await request(`/strategies/${id}/start`, { method: 'POST' });
}

export async function stopStrategy(id: string): Promise<void> {
  await request(`/strategies/${id}/stop`, { method: 'POST' });
}

export async function deleteStrategy(id: string): Promise<void> {
  await request(`/strategies/${id}`, { method: 'DELETE' });
}

// Trade endpoints
export async function getTrades(
  strategyId?: string,
  page = 1,
  pageSize = 50
): Promise<PaginatedResponse<Trade>> {
  const params = new URLSearchParams({
    page: String(page),
    page_size: String(pageSize),
  });
  if (strategyId) params.set('strategy_id', strategyId);

  return request<PaginatedResponse<Trade>>(`/trades?${params}`);
}

// Alert endpoints
export async function getAlerts(acknowledged?: boolean): Promise<Alert[]> {
  const query = acknowledged !== undefined ? `?acknowledged=${acknowledged}` : '';
  const res = await request<ApiResponse<Alert[]>>(`/alerts${query}`);
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to fetch alerts');
  return res.data;
}

export async function acknowledgeAlert(id: string): Promise<void> {
  await request(`/alerts/${id}/acknowledge`, { method: 'POST' });
}

// Auth endpoints
export async function connectWallet(walletAddress: string, signature: string): Promise<{ token: string }> {
  const res = await request<ApiResponse<{ token: string }>>('/auth/connect', {
    method: 'POST',
    body: JSON.stringify({ wallet_address: walletAddress, signature }),
  });
  if (!res.success || !res.data) throw new Error(res.error || 'Failed to connect wallet');
  return res.data;
}

export async function disconnectWallet(): Promise<void> {
  await request('/auth/disconnect', { method: 'POST' });
}

export { ApiError };
