import { PositionsList, PoolsList } from '@/components/lp';

export function LpManagement() {
  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold">LP Management</h1>
        <p className="text-[hsl(var(--muted-foreground))]">
          Manage your concentrated liquidity positions across Solana DEXs
        </p>
      </div>

      <PositionsList />

      <PoolsList />
    </div>
  );
}
