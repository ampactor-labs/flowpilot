import { Play, Pause, Square, AlertCircle, MoreVertical } from 'lucide-react';
import { Button, Badge, Spinner } from '@/components/common';
import { formatCurrency, formatPercent, formatTimeAgo, cn } from '@/lib/utils';
import type { Strategy, StrategyStatus, StrategyType } from '@/api/types';

const statusConfig: Record<StrategyStatus, { label: string; variant: 'success' | 'warning' | 'destructive' | 'outline' }> = {
  running: { label: 'Running', variant: 'success' },
  paused: { label: 'Paused', variant: 'warning' },
  stopped: { label: 'Stopped', variant: 'outline' },
  error: { label: 'Error', variant: 'destructive' },
};

const typeLabels: Record<StrategyType, string> = {
  grid: 'Grid Trading',
  arb: 'Arbitrage',
  lp: 'LP Management',
  dca: 'DCA',
};

interface StrategyCardProps {
  strategy: Strategy;
  onToggle: (id: string, status: StrategyStatus) => void;
  isToggling?: boolean;
}

export function StrategyCard({ strategy, onToggle, isToggling = false }: StrategyCardProps) {
  const config = statusConfig[strategy.status];
  const pnl = parseFloat(strategy.pnl);

  return (
    <div className="flex items-center justify-between rounded-lg border p-4">
      <div className="flex items-center gap-4">
        <div
          className={cn(
            'flex h-10 w-10 items-center justify-center rounded-full',
            strategy.status === 'running'
              ? 'bg-green-500/20'
              : strategy.status === 'error'
              ? 'bg-red-500/20'
              : 'bg-[hsl(var(--muted))]'
          )}
        >
          {strategy.status === 'running' ? (
            <Play className="h-4 w-4 text-green-400" />
          ) : strategy.status === 'error' ? (
            <AlertCircle className="h-4 w-4 text-red-400" />
          ) : (
            <Square className="h-4 w-4 text-[hsl(var(--muted-foreground))]" />
          )}
        </div>
        <div>
          <div className="flex items-center gap-2">
            <span className="font-medium">{strategy.name}</span>
            <Badge variant={config.variant}>{config.label}</Badge>
          </div>
          <div className="flex items-center gap-2 text-sm text-[hsl(var(--muted-foreground))]">
            <span>{typeLabels[strategy.type]}</span>
            {strategy.config.pair && (
              <>
                <span>-</span>
                <span>
                  {strategy.config.pair.base}/{strategy.config.pair.quote}
                </span>
              </>
            )}
          </div>
        </div>
      </div>

      <div className="flex items-center gap-6">
        <div className="text-right">
          <div className={cn('font-medium', pnl >= 0 ? 'text-green-400' : 'text-red-400')}>
            {formatCurrency(strategy.pnl)}
          </div>
          <div className="text-sm text-[hsl(var(--muted-foreground))]">
            {formatPercent(strategy.pnl_percent)}
          </div>
        </div>

        <div className="text-right text-sm text-[hsl(var(--muted-foreground))]">
          {strategy.last_trade_at ? (
            <span>Last trade {formatTimeAgo(strategy.last_trade_at)}</span>
          ) : (
            <span>No trades yet</span>
          )}
        </div>

        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="ghost"
            onClick={() => onToggle(strategy.id, strategy.status)}
            disabled={strategy.status === 'error' || isToggling}
            aria-label={strategy.status === 'running' ? `Pause ${strategy.name}` : `Start ${strategy.name}`}
          >
            {isToggling ? (
              <Spinner size="sm" />
            ) : strategy.status === 'running' ? (
              <Pause className="h-4 w-4" aria-hidden="true" />
            ) : (
              <Play className="h-4 w-4" aria-hidden="true" />
            )}
          </Button>
          <Button size="sm" variant="ghost" aria-label={`More options for ${strategy.name}`}>
            <MoreVertical className="h-4 w-4" aria-hidden="true" />
          </Button>
        </div>
      </div>
    </div>
  );
}
