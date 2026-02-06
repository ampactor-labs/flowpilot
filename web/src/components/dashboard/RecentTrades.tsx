import { useEffect } from 'react';
import { ArrowUpRight, ArrowDownRight, ExternalLink } from 'lucide-react';
import { Card, CardContent, CardHeader, CardTitle, Badge } from '@/components/common';
import { useStrategiesStore } from '@/stores';
import { formatCurrency, formatNumber, formatTimeAgo, cn } from '@/lib/utils';

export function RecentTrades() {
  const { trades, fetchTrades, isLoading } = useStrategiesStore();

  useEffect(() => {
    fetchTrades();
  }, [fetchTrades]);

  if (isLoading && trades.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Recent Trades</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="space-y-3">
            {[...Array(5)].map((_, i) => (
              <div key={i} className="h-12 animate-pulse rounded bg-[hsl(var(--muted))]" />
            ))}
          </div>
        </CardContent>
      </Card>
    );
  }

  const recentTrades = trades.slice(0, 10);

  return (
    <Card>
      <CardHeader>
        <CardTitle>Recent Trades</CardTitle>
      </CardHeader>
      <CardContent>
        {recentTrades.length === 0 ? (
          <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
            <p>No trades yet</p>
            <p className="text-sm">Trades will appear here when strategies execute</p>
          </div>
        ) : (
          <div className="space-y-3">
            {recentTrades.map((trade) => (
              <div
                key={trade.id}
                className="flex items-center justify-between rounded-lg border p-3"
              >
                <div className="flex items-center gap-3">
                  <div
                    className={cn(
                      'flex h-8 w-8 items-center justify-center rounded-full',
                      trade.side === 'buy' ? 'bg-green-500/20' : 'bg-red-500/20'
                    )}
                  >
                    {trade.side === 'buy' ? (
                      <ArrowDownRight className="h-4 w-4 text-green-400" />
                    ) : (
                      <ArrowUpRight className="h-4 w-4 text-red-400" />
                    )}
                  </div>
                  <div>
                    <div className="flex items-center gap-2">
                      <Badge variant={trade.side === 'buy' ? 'success' : 'destructive'}>
                        {trade.side.toUpperCase()}
                      </Badge>
                      <span className="font-medium">
                        {trade.pair.base}/{trade.pair.quote}
                      </span>
                    </div>
                    <div className="text-sm text-[hsl(var(--muted-foreground))]">
                      {formatNumber(trade.quantity)} @ {formatCurrency(trade.price, 4)}
                    </div>
                  </div>
                </div>

                <div className="flex items-center gap-4">
                  <div className="text-right">
                    <div className="font-medium">
                      {formatCurrency(
                        parseFloat(trade.quantity) * parseFloat(trade.price)
                      )}
                    </div>
                    <div className="text-sm text-[hsl(var(--muted-foreground))]">
                      {formatTimeAgo(trade.timestamp)}
                    </div>
                  </div>

                  {trade.tx_signature && (
                    <a
                      href={`https://solscan.io/tx/${trade.tx_signature}`}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="text-[hsl(var(--muted-foreground))] hover:text-[hsl(var(--foreground))]"
                    >
                      <ExternalLink className="h-4 w-4" />
                    </a>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
