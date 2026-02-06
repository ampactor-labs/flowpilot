import { Plus, TrendingUp } from 'lucide-react';
import { Button, Badge } from '@/components/common';
import { formatCurrency, formatNumber, formatPercent } from '@/lib/utils';
import type { Pool, LpProtocol } from '@/api/types';

const protocolConfig: Record<LpProtocol, { label: string; color: string }> = {
  orca: { label: 'Orca', color: 'bg-purple-500/20 text-purple-400' },
  raydium: { label: 'Raydium', color: 'bg-blue-500/20 text-blue-400' },
  meteora: { label: 'Meteora', color: 'bg-cyan-500/20 text-cyan-400' },
};

interface PoolRowProps {
  pool: Pool;
  onAddLiquidity: (poolId: string) => void;
}

export function PoolRow({ pool, onAddLiquidity }: PoolRowProps) {
  const protocol = protocolConfig[pool.protocol];

  return (
    <tr className="border-b last:border-0">
      <td className="py-4">
        <span className="font-medium">
          {pool.pair.base}/{pool.pair.quote}
        </span>
      </td>
      <td className="py-4">
        <Badge className={protocol.color}>{protocol.label}</Badge>
      </td>
      <td className="py-4 text-right">{formatCurrency(pool.tvl)}</td>
      <td className="py-4 text-right">{formatCurrency(pool.volume_24h)}</td>
      <td className="py-4 text-right">
        <div className="flex items-center justify-end gap-1">
          <TrendingUp className="h-3 w-3 text-green-400" />
          <span className="text-green-400">{formatPercent(pool.apr)}</span>
        </div>
      </td>
      <td className="py-4 text-right text-[hsl(var(--muted-foreground))]">
        {(pool.fee_rate * 100).toFixed(2)}%
      </td>
      <td className="py-4 text-right">{formatNumber(pool.current_price, 6)}</td>
      <td className="py-4 text-right">
        <Button
          size="sm"
          variant="ghost"
          onClick={() => onAddLiquidity(pool.id)}
          aria-label={`Add liquidity to ${pool.pair.base}/${pool.pair.quote} pool`}
        >
          <Plus className="h-4 w-4" aria-hidden="true" />
        </Button>
      </td>
    </tr>
  );
}
