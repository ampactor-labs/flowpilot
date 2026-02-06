import { ExternalLink, RefreshCw, X } from 'lucide-react';
import { Button, Badge } from '@/components/common';
import { formatCurrency, formatNumber, formatTimeAgo, cn } from '@/lib/utils';
import type { PositionStatus, LpProtocol, Position } from '@/api/types';

const statusConfig: Record<PositionStatus, { label: string; variant: 'success' | 'warning' | 'outline' }> = {
  active: { label: 'In Range', variant: 'success' },
  out_of_range: { label: 'Out of Range', variant: 'warning' },
  closed: { label: 'Closed', variant: 'outline' },
};

const protocolColors: Record<LpProtocol, string> = {
  orca: 'text-purple-400',
  raydium: 'text-blue-400',
  meteora: 'text-cyan-400',
};

interface PositionCardProps {
  position: Position;
  onClose: (position: Position) => void;
  onRebalance: (position: Position) => void;
}

export function PositionCard({ position, onClose, onRebalance }: PositionCardProps) {
  const statusCfg = statusConfig[position.status];
  const totalFees = parseFloat(position.fees_earned_a) + parseFloat(position.fees_earned_b);

  return (
    <div
      className={cn(
        'rounded-lg border p-4',
        position.status === 'out_of_range' && 'border-yellow-500/30'
      )}
    >
      <div className="flex items-start justify-between">
        <div className="flex items-center gap-3">
          <div>
            <div className="flex items-center gap-2">
              <span className="font-medium">
                {position.pair.base}/{position.pair.quote}
              </span>
              <Badge variant={statusCfg.variant}>{statusCfg.label}</Badge>
              <span className={cn('text-sm', protocolColors[position.protocol])}>
                {position.protocol.charAt(0).toUpperCase() + position.protocol.slice(1)}
              </span>
            </div>
            <div className="mt-1 text-sm text-[hsl(var(--muted-foreground))]">
              Range: {formatNumber(position.lower_tick)} - {formatNumber(position.upper_tick)}
            </div>
          </div>
        </div>

        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="ghost"
            onClick={() => onRebalance(position)}
            aria-label={`Rebalance ${position.pair.base}/${position.pair.quote} position`}
          >
            <RefreshCw className="h-4 w-4" aria-hidden="true" />
          </Button>
          <Button
            size="sm"
            variant="ghost"
            aria-label={`Close ${position.pair.base}/${position.pair.quote} position`}
            onClick={() => onClose(position)}
          >
            <X className="h-4 w-4" aria-hidden="true" />
          </Button>
          <a
            href={`https://solscan.io/account/${position.id}`}
            target="_blank"
            rel="noopener noreferrer"
            className="text-[hsl(var(--muted-foreground))] hover:text-[hsl(var(--foreground))]"
            aria-label={`View ${position.pair.base}/${position.pair.quote} position on Solscan (opens in new tab)`}
          >
            <ExternalLink className="h-4 w-4" aria-hidden="true" />
          </a>
        </div>
      </div>

      <div className="mt-4 grid grid-cols-4 gap-4">
        <div>
          <div className="text-sm text-[hsl(var(--muted-foreground))]">Liquidity</div>
          <div className="font-medium">{formatNumber(position.liquidity)}</div>
        </div>
        <div>
          <div className="text-sm text-[hsl(var(--muted-foreground))]">{position.pair.base} Owed</div>
          <div className="font-medium">{formatNumber(position.tokens_owed_a)}</div>
        </div>
        <div>
          <div className="text-sm text-[hsl(var(--muted-foreground))]">{position.pair.quote} Owed</div>
          <div className="font-medium">{formatNumber(position.tokens_owed_b)}</div>
        </div>
        <div>
          <div className="text-sm text-[hsl(var(--muted-foreground))]">Fees Earned</div>
          <div className="font-medium text-green-400">{formatCurrency(totalFees)}</div>
        </div>
      </div>

      <div className="mt-2 text-xs text-[hsl(var(--muted-foreground))]">
        Opened {formatTimeAgo(position.created_at)} - Updated {formatTimeAgo(position.updated_at)}
      </div>
    </div>
  );
}
