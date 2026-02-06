import { Card, CardContent, CardHeader, CardTitle } from '@/components/common';

export function Arbitrage() {
  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold">Arbitrage</h1>
        <p className="text-[hsl(var(--muted-foreground))]">
          Monitor cross-DEX arbitrage opportunities
        </p>
      </div>

      <Card>
        <CardHeader>
          <CardTitle>Arbitrage Monitor</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
            <p>Arbitrage monitoring interface coming soon</p>
            <p className="text-sm">View real-time price discrepancies across Solana DEXs</p>
          </div>
        </CardContent>
      </Card>
    </div>
  );
}
