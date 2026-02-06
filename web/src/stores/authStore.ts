import { create } from 'zustand';
import { persist } from 'zustand/middleware';
import type { User } from '@/api/types';
import { connectWallet, disconnectWallet } from '@/api/client';

interface AuthStore {
  user: User | null;
  token: string | null;
  isAuthenticated: boolean;
  isConnecting: boolean;
  error: string | null;

  connect: (walletAddress: string, signature: string) => Promise<void>;
  disconnect: () => Promise<void>;
  setError: (error: string | null) => void;
}

export const useAuthStore = create<AuthStore>()(
  persist(
    (set) => ({
      user: null,
      token: null,
      isAuthenticated: false,
      isConnecting: false,
      error: null,

      connect: async (walletAddress: string, signature: string) => {
        set({ isConnecting: true, error: null });
        try {
          const { token } = await connectWallet(walletAddress, signature);
          localStorage.setItem('auth_token', token);
          set({
            user: { id: walletAddress, wallet_address: walletAddress, created_at: new Date().toISOString() },
            token,
            isAuthenticated: true,
            isConnecting: false,
          });
        } catch (err) {
          const message = err instanceof Error ? err.message : 'Failed to connect';
          set({ error: message, isConnecting: false });
          throw err;
        }
      },

      disconnect: async () => {
        try {
          await disconnectWallet();
        } catch {
          // Ignore errors on disconnect
        }
        localStorage.removeItem('auth_token');
        set({
          user: null,
          token: null,
          isAuthenticated: false,
          error: null,
        });
      },

      setError: (error) => set({ error }),
    }),
    {
      name: 'flowpilot-auth',
      partialize: (state) => ({
        user: state.user,
        token: state.token,
        isAuthenticated: state.isAuthenticated,
      }),
    }
  )
);
