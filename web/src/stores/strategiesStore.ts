import { create } from 'zustand';
import type { Strategy, StrategyConfig, Trade } from '@/api/types';
import {
  getStrategies,
  getStrategy,
  createStrategy as apiCreateStrategy,
  updateStrategy as apiUpdateStrategy,
  startStrategy as apiStartStrategy,
  stopStrategy as apiStopStrategy,
  deleteStrategy as apiDeleteStrategy,
  getTrades,
} from '@/api/client';

interface StrategiesStore {
  strategies: Strategy[];
  selectedStrategy: Strategy | null;
  trades: Trade[];
  isLoading: boolean;
  error: string | null;

  // Actions
  fetchStrategies: () => Promise<void>;
  fetchStrategy: (id: string) => Promise<void>;
  createStrategy: (name: string, type: string, config: StrategyConfig) => Promise<Strategy>;
  updateStrategy: (id: string, updates: Partial<{ name: string; config: StrategyConfig }>) => Promise<void>;
  startStrategy: (id: string) => Promise<void>;
  stopStrategy: (id: string) => Promise<void>;
  deleteStrategy: (id: string) => Promise<void>;
  fetchTrades: (strategyId?: string) => Promise<void>;
  updateStrategyFromWs: (strategy: Strategy) => void;
  addTrade: (trade: Trade) => void;
  setError: (error: string | null) => void;
}

export const useStrategiesStore = create<StrategiesStore>((set, get) => ({
  strategies: [],
  selectedStrategy: null,
  trades: [],
  isLoading: false,
  error: null,

  fetchStrategies: async () => {
    set({ isLoading: true, error: null });
    try {
      const strategies = await getStrategies();
      set({ strategies, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch strategies';
      set({ error: message, isLoading: false });
    }
  },

  fetchStrategy: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      const strategy = await getStrategy(id);
      set({ selectedStrategy: strategy, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch strategy';
      set({ error: message, isLoading: false });
    }
  },

  createStrategy: async (name: string, type: string, config: StrategyConfig) => {
    set({ isLoading: true, error: null });
    try {
      const strategy = await apiCreateStrategy(name, type, config);
      set({ strategies: [...get().strategies, strategy], isLoading: false });
      return strategy;
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to create strategy';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  updateStrategy: async (id: string, updates: Partial<{ name: string; config: StrategyConfig }>) => {
    set({ isLoading: true, error: null });
    try {
      const updated = await apiUpdateStrategy(id, updates);
      const strategies = get().strategies.map((s) => (s.id === id ? updated : s));
      set({ strategies, selectedStrategy: updated, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to update strategy';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  startStrategy: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      await apiStartStrategy(id);
      const strategies = get().strategies.map((s) =>
        s.id === id ? { ...s, status: 'running' as const } : s
      );
      set({ strategies, isLoading: false });
      if (get().selectedStrategy?.id === id) {
        set({ selectedStrategy: { ...get().selectedStrategy!, status: 'running' } });
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to start strategy';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  stopStrategy: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      await apiStopStrategy(id);
      const strategies = get().strategies.map((s) =>
        s.id === id ? { ...s, status: 'stopped' as const } : s
      );
      set({ strategies, isLoading: false });
      if (get().selectedStrategy?.id === id) {
        set({ selectedStrategy: { ...get().selectedStrategy!, status: 'stopped' } });
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to stop strategy';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  deleteStrategy: async (id: string) => {
    set({ isLoading: true, error: null });
    try {
      await apiDeleteStrategy(id);
      const strategies = get().strategies.filter((s) => s.id !== id);
      set({ strategies, isLoading: false });
      if (get().selectedStrategy?.id === id) {
        set({ selectedStrategy: null });
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to delete strategy';
      set({ error: message, isLoading: false });
      throw err;
    }
  },

  fetchTrades: async (strategyId?: string) => {
    set({ isLoading: true, error: null });
    try {
      const response = await getTrades(strategyId);
      set({ trades: response.items, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch trades';
      set({ error: message, isLoading: false });
    }
  },

  updateStrategyFromWs: (strategy: Strategy) => {
    const strategies = get().strategies;
    const index = strategies.findIndex((s) => s.id === strategy.id);
    if (index >= 0) {
      strategies[index] = strategy;
      set({ strategies: [...strategies] });
    }
    if (get().selectedStrategy?.id === strategy.id) {
      set({ selectedStrategy: strategy });
    }
  },

  addTrade: (trade: Trade) => {
    set({ trades: [trade, ...get().trades] });
  },

  setError: (error) => set({ error }),
}));
