import { useState } from 'react';
import { Card, CardContent, CardHeader, CardTitle, Button } from '@/components/common';
import { useAuthStore } from '@/stores';

interface NotificationSettings {
  positionAlerts: boolean;
  tradeNotifications: boolean;
  ilWarnings: boolean;
}

interface RiskSettings {
  maxPositionSize: number;
  dailyLossLimit: number;
}

interface ApiSettings {
  rpcEndpoint: string;
}

const STORAGE_KEYS = {
  notifications: 'flowpilot_notifications',
  risk: 'flowpilot_risk',
  api: 'flowpilot_api',
};

function loadSettings<T>(key: string, defaults: T): T {
  try {
    const stored = localStorage.getItem(key);
    if (stored) {
      return { ...defaults, ...JSON.parse(stored) };
    }
  } catch {
    // Ignore parse errors
  }
  return defaults;
}

function saveSettings<T>(key: string, settings: T): void {
  localStorage.setItem(key, JSON.stringify(settings));
}

export function Settings() {
  const { user, isAuthenticated } = useAuthStore();

  const [notifications, setNotifications] = useState<NotificationSettings>(() =>
    loadSettings(STORAGE_KEYS.notifications, {
      positionAlerts: true,
      tradeNotifications: true,
      ilWarnings: true,
    })
  );

  const [risk, setRisk] = useState<RiskSettings>(() =>
    loadSettings(STORAGE_KEYS.risk, {
      maxPositionSize: 10000,
      dailyLossLimit: 500,
    })
  );

  const [api, setApi] = useState<ApiSettings>(() =>
    loadSettings(STORAGE_KEYS.api, {
      rpcEndpoint: 'https://api.mainnet-beta.solana.com',
    })
  );

  const [riskSaved, setRiskSaved] = useState(false);
  const [apiTesting, setApiTesting] = useState(false);
  const [apiStatus, setApiStatus] = useState<'idle' | 'success' | 'error'>('idle');

  const handleNotificationChange = (key: keyof NotificationSettings) => {
    const updated = { ...notifications, [key]: !notifications[key] };
    setNotifications(updated);
    saveSettings(STORAGE_KEYS.notifications, updated);
  };

  const handleSaveRisk = () => {
    saveSettings(STORAGE_KEYS.risk, risk);
    setRiskSaved(true);
    setTimeout(() => setRiskSaved(false), 2000);
  };

  const handleTestConnection = async () => {
    setApiTesting(true);
    setApiStatus('idle');
    try {
      const response = await fetch(api.rpcEndpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: 1,
          method: 'getHealth',
        }),
      });
      if (response.ok) {
        setApiStatus('success');
        saveSettings(STORAGE_KEYS.api, api);
      } else {
        setApiStatus('error');
      }
    } catch {
      setApiStatus('error');
    } finally {
      setApiTesting(false);
    }
  };

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold">Settings</h1>
        <p className="text-[hsl(var(--muted-foreground))]">
          Configure your flowpilot preferences
        </p>
      </div>

      <div className="grid gap-6 md:grid-cols-2">
        <Card>
          <CardHeader>
            <CardTitle>Wallet Connection</CardTitle>
          </CardHeader>
          <CardContent>
            {isAuthenticated && user ? (
              <div className="space-y-4">
                <div>
                  <label className="text-sm text-[hsl(var(--muted-foreground))]">
                    Connected Wallet
                  </label>
                  <p className="font-mono text-sm">{user.wallet_address}</p>
                </div>
                <Button variant="outline">Disconnect Wallet</Button>
              </div>
            ) : (
              <div className="space-y-4">
                <p className="text-sm text-[hsl(var(--muted-foreground))]">
                  Connect your Solana wallet to manage positions and strategies
                </p>
                <Button>Connect Wallet</Button>
              </div>
            )}
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>Notifications</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="space-y-4">
              <div className="flex items-center justify-between">
                <label htmlFor="position-alerts" className="cursor-pointer">
                  <p className="font-medium">Position Alerts</p>
                  <p className="text-sm text-[hsl(var(--muted-foreground))]">
                    Notify when positions go out of range
                  </p>
                </label>
                <input
                  type="checkbox"
                  id="position-alerts"
                  checked={notifications.positionAlerts}
                  onChange={() => handleNotificationChange('positionAlerts')}
                  className="h-4 w-4"
                />
              </div>
              <div className="flex items-center justify-between">
                <label htmlFor="trade-notifications" className="cursor-pointer">
                  <p className="font-medium">Trade Notifications</p>
                  <p className="text-sm text-[hsl(var(--muted-foreground))]">
                    Notify on strategy trade executions
                  </p>
                </label>
                <input
                  type="checkbox"
                  id="trade-notifications"
                  checked={notifications.tradeNotifications}
                  onChange={() => handleNotificationChange('tradeNotifications')}
                  className="h-4 w-4"
                />
              </div>
              <div className="flex items-center justify-between">
                <label htmlFor="il-warnings" className="cursor-pointer">
                  <p className="font-medium">IL Warnings</p>
                  <p className="text-sm text-[hsl(var(--muted-foreground))]">
                    Warn when impermanent loss exceeds threshold
                  </p>
                </label>
                <input
                  type="checkbox"
                  id="il-warnings"
                  checked={notifications.ilWarnings}
                  onChange={() => handleNotificationChange('ilWarnings')}
                  className="h-4 w-4"
                />
              </div>
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>Risk Settings</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="space-y-4">
              <div>
                <label htmlFor="max-position-size" className="text-sm text-[hsl(var(--muted-foreground))]">
                  Max Position Size (USD)
                </label>
                <input
                  type="number"
                  id="max-position-size"
                  value={risk.maxPositionSize}
                  onChange={(e) =>
                    setRisk({ ...risk, maxPositionSize: Number(e.target.value) })
                  }
                  className="mt-1 w-full rounded-md border bg-[hsl(var(--input))] px-3 py-2"
                />
              </div>
              <div>
                <label htmlFor="daily-loss-limit" className="text-sm text-[hsl(var(--muted-foreground))]">
                  Daily Loss Limit (USD)
                </label>
                <input
                  type="number"
                  id="daily-loss-limit"
                  value={risk.dailyLossLimit}
                  onChange={(e) =>
                    setRisk({ ...risk, dailyLossLimit: Number(e.target.value) })
                  }
                  className="mt-1 w-full rounded-md border bg-[hsl(var(--input))] px-3 py-2"
                />
              </div>
              <Button variant="secondary" onClick={handleSaveRisk}>
                {riskSaved ? 'Saved!' : 'Save Settings'}
              </Button>
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>API Configuration</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="space-y-4">
              <div>
                <label htmlFor="rpc-endpoint" className="text-sm text-[hsl(var(--muted-foreground))]">
                  RPC Endpoint
                </label>
                <input
                  type="text"
                  id="rpc-endpoint"
                  value={api.rpcEndpoint}
                  onChange={(e) => setApi({ ...api, rpcEndpoint: e.target.value })}
                  className="mt-1 w-full rounded-md border bg-[hsl(var(--input))] px-3 py-2 font-mono text-sm"
                />
              </div>
              <div className="flex items-center gap-3">
                <Button
                  variant="secondary"
                  onClick={handleTestConnection}
                  disabled={apiTesting}
                >
                  {apiTesting ? 'Testing...' : 'Test Connection'}
                </Button>
                {apiStatus === 'success' && (
                  <span className="text-sm text-green-400">Connection successful</span>
                )}
                {apiStatus === 'error' && (
                  <span className="text-sm text-red-400">Connection failed</span>
                )}
              </div>
            </div>
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
