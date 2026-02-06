import { create } from 'zustand';
import type { PriceUpdate, Alert } from '@/api/types';
import { getAlerts, acknowledgeAlert as apiAcknowledgeAlert } from '@/api/client';

interface PricesStore {
  prices: Map<string, PriceUpdate>;
  alerts: Alert[];
  isLoading: boolean;
  error: string | null;

  // Actions
  updatePrice: (update: PriceUpdate) => void;
  getPrice: (base: string, quote: string) => PriceUpdate | undefined;
  fetchAlerts: () => Promise<void>;
  addAlert: (alert: Alert) => void;
  acknowledgeAlert: (id: string) => Promise<void>;
  setError: (error: string | null) => void;
}

function pairKey(base: string, quote: string): string {
  return `${base}/${quote}`;
}

export const usePricesStore = create<PricesStore>((set, get) => ({
  prices: new Map(),
  alerts: [],
  isLoading: false,
  error: null,

  updatePrice: (update: PriceUpdate) => {
    const key = pairKey(update.pair.base, update.pair.quote);
    const prices = new Map(get().prices);
    prices.set(key, update);
    set({ prices });
  },

  getPrice: (base: string, quote: string) => {
    return get().prices.get(pairKey(base, quote));
  },

  fetchAlerts: async () => {
    set({ isLoading: true, error: null });
    try {
      const alerts = await getAlerts(false);
      set({ alerts, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to fetch alerts';
      set({ error: message, isLoading: false });
    }
  },

  addAlert: (alert: Alert) => {
    set({ alerts: [alert, ...get().alerts] });
  },

  acknowledgeAlert: async (id: string) => {
    try {
      await apiAcknowledgeAlert(id);
      const alerts = get().alerts.map((a) =>
        a.id === id ? { ...a, acknowledged: true } : a
      );
      set({ alerts });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to acknowledge alert';
      set({ error: message });
      throw err;
    }
  },

  setError: (error) => set({ error }),
}));
