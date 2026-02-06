import { create } from 'zustand';
import type { Position, Pool, PortfolioSummary } from '@/api/types';
import {
  getPositions,
  getPosition,
  closePosition as apiClosePosition,
  rebalancePosition as apiRebalancePosition,
  getPools,
  getPool,
  getPortfolioSummary,
} from '@/api/client';

interface PositionsStore {
  positions: Position[];
  pools: Pool[];
  portfolio: PortfolioSummary | null;
  selectedPosition: Position | null;
  selectedPool: Pool | null;
  isLoading: boolean;
  error: string | null;

  // Actions
  fetchPositions: () => Promise<void>;
  fetchPosition: (id: string) => Promise<void>;
  fetchPools: (protocol?: string) => Promise<void>;
  fetchPool: (id: string) => Promise<void>;
  fetchPortfolio: () => Promise<void>;
  closePosition: (id: string) => Promise<void>;
  rebalancePosition: (id: string, lowerTick: number, upperTick: number) => Promise<void>;
  updatePosition: (position: Position) => void;
  updatePortfolio: (portfolio: PortfolioSummary) => void;
  setError: (error: string | null) => void;
}

export const usePositionsStore = create<PositionsStore>((set, get) => ({
  positions: [],
  pools: [],
  portfolio: null,
  selectedPosition: null,
  selectedPool: null,
  isLoading: false,
  error: null,

  fetchPositions: async () => {
    set({ isLoading: true, error: null });
    try {
      const response = await getPositions();
      set({ positions: response.items, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch positions';
      set({ error: message, isLoading: false });
    }
  },

  fetchPosition: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      const position = await getPosition(id);
      set({ selectedPosition: position, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch position';
      set({ error: message, isLoading: false });
    }
  },

  fetchPools: async (protocol?: string) => {
    set({ isLoading: true, error: null });
    try {
      const pools = await getPools(protocol);
      set({ pools, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch pools';
      set({ error: message, isLoading: false });
    }
  },

  fetchPool: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      const pool = await getPool(id);
      set({ selectedPool: pool, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch pool';
      set({ error: message, isLoading: false });
    }
  },

  fetchPortfolio: async () => {
    try {
      const portfolio = await getPortfolioSummary();
      set({ portfolio });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch portfolio';
      set({ error: message });
    }
  },

  closePosition: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      await apiClosePosition(id);
      const positions = get().positions.filter((p) => p.id !== id);
      set({ positions, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to close position';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  rebalancePosition: async (id: string, lowerTick: number, upperTick: number) => {
    set({ isLoading: true, error: null });
    try {
      const updated = await apiRebalancePosition(id, lowerTick, upperTick);
      const positions = get().positions.map((p) => (p.id === id ? updated : p));
      set({ positions, selectedPosition: updated, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to rebalance position';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  updatePosition: (position: Position) => {
    const positions = get().positions;
    const index = positions.findIndex((p) => p.id === position.id);
    if (index >= 0) {
      positions[index] = position;
      set({ positions: [...positions] });
    } else {
      set({ positions: [...positions, position] });
    }
    if (get().selectedPosition?.id === position.id) {
      set({ selectedPosition: position });
    }
  },

  updatePortfolio: (portfolio: PortfolioSummary) => {
    set({ portfolio });
  },

  setError: (error) => set({ error }),
}));
