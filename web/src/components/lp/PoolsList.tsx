import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { RefreshCw, AlertCircle } from 'lucide-react';
import { Card, CardContent, CardHeader, CardTitle, Button, Spinner } from '@/components/common';
import { usePositionsStore } from '@/stores';
import { cn } from '@/lib/utils';
import type { LpProtocol } from '@/api/types';
import { PoolRow } from './PoolRow';

const protocolLabels: Record<LpProtocol, string> = {
  orca: 'Orca',
  raydium: 'Raydium',
  meteora: 'Meteora',
};

export function PoolsList() {
  const navigate = useNavigate();
  const { pools, fetchPools, isLoading, error, setError } = usePositionsStore();
  const [filter, setFilter] = useState<LpProtocol | 'all'>('all');

  useEffect(() => {
    fetchPools(filter === 'all' ? undefined : filter);
  }, [fetchPools, filter]);

  const filteredPools = filter === 'all' ? pools : pools.filter((p) => p.protocol === filter);

  const handleNewPosition = (poolId: string) => {
    navigate(`/lp/new?pool=${poolId}`);
  };

  if (isLoading && pools.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Available Pools</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex items-center justify-center py-12">
            <Spinner size="lg" />
          </div>
        </CardContent>
      </Card>
    );
  }

  if (error && pools.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Available Pools</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex flex-col items-center gap-4 py-8 text-center">
            <AlertCircle className="h-8 w-8 text-red-400" />
            <div>
              <p className="font-medium text-red-400">Failed to load pools</p>
              <p className="mt-1 text-sm text-[hsl(var(--muted-foreground))]">{error}</p>
            </div>
            <Button
              variant="outline"
              onClick={() => {
                setError(null);
                fetchPools();
              }}
            >
              <RefreshCw className="mr-2 h-4 w-4" />
              Try Again
            </Button>
          </div>
        </CardContent>
      </Card>
    );
  }

  return (
    <Card>
      <CardHeader className="flex flex-row items-center justify-between">
        <CardTitle>Available Pools</CardTitle>
        <div className="flex items-center gap-2">
          <div className="flex rounded-lg border p-1">
            <button
              onClick={() => setFilter('all')}
              className={cn(
                'rounded px-3 py-1 text-sm transition-colors',
                filter === 'all'
                  ? 'bg-[hsl(var(--primary))] text-[hsl(var(--primary-foreground))]'
                  : 'text-[hsl(var(--muted-foreground))] hover:text-[hsl(var(--foreground))]'
              )}
            >
              All
            </button>
            {(['orca', 'raydium', 'meteora'] as const).map((protocol) => (
              <button
                key={protocol}
                onClick={() => setFilter(protocol)}
                className={cn(
                  'rounded px-3 py-1 text-sm transition-colors',
                  filter === protocol
                    ? 'bg-[hsl(var(--primary))] text-[hsl(var(--primary-foreground))]'
                    : 'text-[hsl(var(--muted-foreground))] hover:text-[hsl(var(--foreground))]'
                )}
              >
                {protocolLabels[protocol]}
              </button>
            ))}
          </div>
          <Button size="sm" variant="ghost" onClick={() => fetchPools()} aria-label="Refresh pools list">
            <RefreshCw className="h-4 w-4" aria-hidden="true" />
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        {filteredPools.length === 0 ? (
          <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
            <p>No pools found</p>
          </div>
        ) : (
          <div className="overflow-x-auto" role="region" aria-label="Available pools table">
            <table className="w-full" aria-label="Liquidity pools">
              <thead>
                <tr className="border-b text-left text-sm text-[hsl(var(--muted-foreground))]">
                  <th className="pb-3 font-medium">Pool</th>
                  <th className="pb-3 font-medium">Protocol</th>
                  <th className="pb-3 font-medium text-right">TVL</th>
                  <th className="pb-3 font-medium text-right">24h Volume</th>
                  <th className="pb-3 font-medium text-right">APR</th>
                  <th className="pb-3 font-medium text-right">Fee</th>
                  <th className="pb-3 font-medium text-right">Price</th>
                  <th className="pb-3 font-medium"></th>
                </tr>
              </thead>
              <tbody>
                {filteredPools.map((pool) => (
                  <PoolRow key={pool.id} pool={pool} onAddLiquidity={handleNewPosition} />
                ))}
              </tbody>
            </table>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
