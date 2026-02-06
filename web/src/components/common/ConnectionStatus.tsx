import { useEffect, useState } from 'react';
import { Wifi, WifiOff, RefreshCw } from 'lucide-react';
import { wsClient } from '@/api/websocket';
import { cn } from '@/lib/utils';

type ConnectionState = 'connected' | 'connecting' | 'disconnected';

export function ConnectionStatus() {
  const [state, setState] = useState<ConnectionState>(
    wsClient.isConnected ? 'connected' : 'disconnected'
  );

  useEffect(() => {
    const checkConnection = () => {
      setState(wsClient.isConnected ? 'connected' : 'disconnected');
    };

    // Check connection state periodically
    const interval = setInterval(checkConnection, 1000);

    return () => clearInterval(interval);
  }, []);

  const handleReconnect = () => {
    setState('connecting');
    wsClient.disconnect();
    setTimeout(() => {
      wsClient.connect();
    }, 100);
  };

  return (
    <div
      className={cn(
        'flex items-center gap-2 rounded-full px-3 py-1.5 text-xs font-medium transition-colors',
        state === 'connected' && 'bg-green-500/20 text-green-400',
        state === 'connecting' && 'bg-yellow-500/20 text-yellow-400',
        state === 'disconnected' && 'bg-red-500/20 text-red-400'
      )}
      role="status"
      aria-live="polite"
    >
      {state === 'connected' && (
        <>
          <Wifi className="h-3 w-3" />
          <span>Connected</span>
        </>
      )}
      {state === 'connecting' && (
        <>
          <RefreshCw className="h-3 w-3 animate-spin" />
          <span>Connecting...</span>
        </>
      )}
      {state === 'disconnected' && (
        <>
          <WifiOff className="h-3 w-3" />
          <span>Disconnected</span>
          <button
            onClick={handleReconnect}
            className="ml-1 rounded hover:bg-red-500/30 p-0.5"
            aria-label="Reconnect"
          >
            <RefreshCw className="h-3 w-3" />
          </button>
        </>
      )}
    </div>
  );
}
