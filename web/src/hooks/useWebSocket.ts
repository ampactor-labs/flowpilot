import { useEffect } from 'react';
import {
  wsClient,
  isPriceUpdate,
  isPositionUpdate,
  isTradeExecuted,
  isStrategyUpdate,
  isAlert,
  isPortfolioUpdate,
} from '@/api/websocket';
import { usePositionsStore, useStrategiesStore, usePricesStore } from '@/stores';

export function useWebSocket(): void {
  const updatePosition = usePositionsStore((s) => s.updatePosition);
  const updatePortfolio = usePositionsStore((s) => s.updatePortfolio);
  const updateStrategy = useStrategiesStore((s) => s.updateStrategyFromWs);
  const addTrade = useStrategiesStore((s) => s.addTrade);
  const updatePrice = usePricesStore((s) => s.updatePrice);
  const addAlert = usePricesStore((s) => s.addAlert);

  useEffect(() => {
    wsClient.connect();

    const unsubscribe = wsClient.subscribe((message) => {
      if (isPriceUpdate(message)) {
        updatePrice(message.payload);
      } else if (isPositionUpdate(message)) {
        updatePosition(message.payload);
      } else if (isTradeExecuted(message)) {
        addTrade(message.payload);
      } else if (isStrategyUpdate(message)) {
        updateStrategy(message.payload);
      } else if (isAlert(message)) {
        addAlert(message.payload);
      } else if (isPortfolioUpdate(message)) {
        updatePortfolio(message.payload);
      }
    });

    return () => {
      unsubscribe();
      wsClient.disconnect();
    };
  }, [updatePosition, updatePortfolio, updateStrategy, addTrade, updatePrice, addAlert]);
}
