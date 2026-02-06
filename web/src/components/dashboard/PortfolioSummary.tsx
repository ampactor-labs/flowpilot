import { useEffect } from 'react';
import { TrendingUp, TrendingDown, Wallet, Activity, DollarSign, AlertTriangle } from 'lucide-react';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/common';
import { usePositionsStore } from '@/stores';
import { formatCurrency, formatPercent, cn } from '@/lib/utils';

export function PortfolioSummary() {
  const { portfolio, fetchPortfolio, isLoading } = usePositionsStore();

  useEffect(() => {
    fetchPortfolio();
  }, [fetchPortfolio]);

  if (isLoading && !portfolio) {
    return (
      <div className="grid gap-4 md:grid-cols-2 lg:grid-cols-4">
        {[...Array(4)].map((_, i) => (
          <Card key={i}>
            <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-2">
              <div className="h-4 w-24 animate-pulse rounded bg-[hsl(var(--muted))]" />
            </CardHeader>
            <CardContent>
              <div className="h-8 w-32 animate-pulse rounded bg-[hsl(var(--muted))]" />
            </CardContent>
          </Card>
        ))}
      </div>
    );
  }

  const stats = [
    {
      title: 'Total Value',
      value: formatCurrency(portfolio?.total_value_usd || '0'),
      icon: Wallet,
      description: 'Portfolio value in USD',
    },
    {
      title: 'Total P&L',
      value: formatCurrency(portfolio?.total_pnl_usd || '0'),
      change: portfolio?.total_pnl_percent || 0,
      icon: portfolio && parseFloat(portfolio.total_pnl_usd) >= 0 ? TrendingUp : TrendingDown,
      description: formatPercent(portfolio?.total_pnl_percent || 0),
    },
    {
      title: 'Active Positions',
      value: portfolio?.positions_count || 0,
      icon: Activity,
      description: `${portfolio?.active_strategies || 0} strategies running`,
    },
    {
      title: 'Unrealized Fees',
      value: formatCurrency(portfolio?.unrealized_fees || '0'),
      icon: DollarSign,
      description: 'Pending fee collection',
    },
  ];

  const ilValue = parseFloat(portfolio?.impermanent_loss || '0');
  const hasSignificantIL = ilValue < -100;

  return (
    <div className="space-y-4">
      <div className="grid gap-4 md:grid-cols-2 lg:grid-cols-4">
        {stats.map((stat) => (
          <Card key={stat.title}>
            <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-2">
              <CardTitle className="text-sm font-medium text-[hsl(var(--muted-foreground))]">
                {stat.title}
              </CardTitle>
              <stat.icon className="h-4 w-4 text-[hsl(var(--muted-foreground))]" />
            </CardHeader>
            <CardContent>
              <div
                className={cn(
                  'text-2xl font-bold',
                  stat.change !== undefined && stat.change >= 0
                    ? 'text-green-400'
                    : stat.change !== undefined
                    ? 'text-red-400'
                    : ''
                )}
              >
                {stat.value}
              </div>
              <p className="text-xs text-[hsl(var(--muted-foreground))]">{stat.description}</p>
            </CardContent>
          </Card>
        ))}
      </div>

      {hasSignificantIL && (
        <Card className="border-yellow-500/30 bg-yellow-500/10">
          <CardContent className="flex items-center gap-3 py-4">
            <AlertTriangle className="h-5 w-5 text-yellow-400" />
            <div>
              <p className="font-medium text-yellow-400">Impermanent Loss Warning</p>
              <p className="text-sm text-[hsl(var(--muted-foreground))]">
                Your positions have {formatCurrency(Math.abs(ilValue))} in impermanent loss.
                Consider rebalancing out-of-range positions.
              </p>
            </div>
          </CardContent>
        </Card>
      )}
    </div>
  );
}
