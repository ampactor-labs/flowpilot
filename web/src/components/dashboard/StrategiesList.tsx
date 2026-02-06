import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Card, CardContent, CardHeader, CardTitle, Button, Spinner } from '@/components/common';
import { useStrategiesStore } from '@/stores';
import { AlertCircle, RefreshCw } from 'lucide-react';
import type { StrategyStatus } from '@/api/types';
import { StrategyCard } from './StrategyCard';

export function StrategiesList() {
  const navigate = useNavigate();
  const { strategies, fetchStrategies, startStrategy, stopStrategy, isLoading, error, setError } = useStrategiesStore();
  const [togglingId, setTogglingId] = useState<string | null>(null);

  useEffect(() => {
    fetchStrategies();
  }, [fetchStrategies]);

  const handleToggle = async (id: string, status: StrategyStatus) => {
    setTogglingId(id);
    try {
      if (status === 'running') {
        await stopStrategy(id);
      } else if (status === 'stopped' || status === 'paused') {
        await startStrategy(id);
      }
    } finally {
      setTogglingId(null);
    }
  };

  const handleNewStrategy = () => {
    navigate('/strategies/new');
  };

  if (isLoading && strategies.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Active Strategies</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex items-center justify-center py-12">
            <Spinner size="lg" />
          </div>
        </CardContent>
      </Card>
    );
  }

  if (error && strategies.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Active Strategies</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex flex-col items-center gap-4 py-8 text-center">
            <AlertCircle className="h-8 w-8 text-red-400" />
            <div>
              <p className="font-medium text-red-400">Failed to load strategies</p>
              <p className="mt-1 text-sm text-[hsl(var(--muted-foreground))]">{error}</p>
            </div>
            <Button
              variant="outline"
              onClick={() => {
                setError(null);
                fetchStrategies();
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
        <CardTitle>Active Strategies</CardTitle>
        <Button size="sm" variant="outline" onClick={handleNewStrategy}>
          New Strategy
        </Button>
      </CardHeader>
      <CardContent>
        {strategies.length === 0 ? (
          <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
            <p>No strategies configured</p>
            <p className="text-sm">Create a strategy to start trading</p>
          </div>
        ) : (
          <div className="space-y-4">
            {strategies.map((strategy) => (
              <StrategyCard
                key={strategy.id}
                strategy={strategy}
                onToggle={handleToggle}
                isToggling={togglingId === strategy.id}
              />
            ))}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
