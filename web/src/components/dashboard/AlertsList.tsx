import { useEffect } from 'react';
import { AlertTriangle, Info, AlertCircle, X } from 'lucide-react';
import { Card, CardContent, CardHeader, CardTitle, Button, Badge } from '@/components/common';
import { usePricesStore } from '@/stores';
import { formatTimeAgo, cn } from '@/lib/utils';
import type { AlertSeverity, AlertType } from '@/api/types';

const severityConfig: Record<AlertSeverity, { icon: typeof Info; color: string }> = {
  info: { icon: Info, color: 'text-blue-400' },
  warning: { icon: AlertTriangle, color: 'text-yellow-400' },
  critical: { icon: AlertCircle, color: 'text-red-400' },
};

const typeLabels: Record<AlertType, string> = {
  position_out_of_range: 'Position Out of Range',
  high_il: 'High Impermanent Loss',
  strategy_error: 'Strategy Error',
  low_balance: 'Low Balance',
  price_alert: 'Price Alert',
};

export function AlertsList() {
  const { alerts, fetchAlerts, acknowledgeAlert, isLoading } = usePricesStore();

  useEffect(() => {
    fetchAlerts();
  }, [fetchAlerts]);

  const unacknowledgedAlerts = alerts.filter((a) => !a.acknowledged);

  if (isLoading && alerts.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Alerts</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="space-y-3">
            {[...Array(3)].map((_, i) => (
              <div key={i} className="h-12 animate-pulse rounded bg-[hsl(var(--muted))]" />
            ))}
          </div>
        </CardContent>
      </Card>
    );
  }

  return (
    <Card>
      <CardHeader className="flex flex-row items-center justify-between">
        <CardTitle>Alerts</CardTitle>
        {unacknowledgedAlerts.length > 0 && (
          <Badge variant="warning">{unacknowledgedAlerts.length} new</Badge>
        )}
      </CardHeader>
      <CardContent>
        {unacknowledgedAlerts.length === 0 ? (
          <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
            <p>No active alerts</p>
            <p className="text-sm">You're all caught up</p>
          </div>
        ) : (
          <div className="space-y-3">
            {unacknowledgedAlerts.slice(0, 5).map((alert) => {
              const config = severityConfig[alert.severity];
              const Icon = config.icon;

              return (
                <div
                  key={alert.id}
                  className={cn(
                    'flex items-start justify-between rounded-lg border p-3',
                    alert.severity === 'critical' && 'border-red-500/30 bg-red-500/5',
                    alert.severity === 'warning' && 'border-yellow-500/30 bg-yellow-500/5'
                  )}
                >
                  <div className="flex items-start gap-3">
                    <Icon className={cn('mt-0.5 h-4 w-4', config.color)} />
                    <div>
                      <div className="flex items-center gap-2">
                        <span className="font-medium">{typeLabels[alert.type]}</span>
                        <span className="text-sm text-[hsl(var(--muted-foreground))]">
                          {formatTimeAgo(alert.timestamp)}
                        </span>
                      </div>
                      <p className="text-sm text-[hsl(var(--muted-foreground))]">
                        {alert.message}
                      </p>
                    </div>
                  </div>

                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => acknowledgeAlert(alert.id)}
                  >
                    <X className="h-4 w-4" />
                  </Button>
                </div>
              );
            })}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
