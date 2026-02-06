import { PortfolioSummary, StrategiesList, RecentTrades, AlertsList } from '@/components/dashboard';

export function Dashboard() {
  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold">Dashboard</h1>
        <p className="text-[hsl(var(--muted-foreground))]">
          Monitor your portfolio and trading strategies
        </p>
      </div>

      <PortfolioSummary />

      <div className="grid gap-6 lg:grid-cols-3">
        <div className="lg:col-span-2">
          <StrategiesList />
        </div>
        <div>
          <AlertsList />
        </div>
      </div>

      <RecentTrades />
    </div>
  );
}
