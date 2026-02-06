import { Card, CardContent, CardHeader, CardTitle } from '@/components/common';

export function GridTrading() {
  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold">Grid Trading</h1>
        <p className="text-[hsl(var(--muted-foreground))]">
          Configure and monitor grid trading strategies
        </p>
      </div>

      <Card>
        <CardHeader>
          <CardTitle>Grid Strategies</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
            <p>Grid trading interface coming soon</p>
            <p className="text-sm">Configure grid strategies with custom price ranges and levels</p>
          </div>
        </CardContent>
      </Card>
    </div>
  );
}
