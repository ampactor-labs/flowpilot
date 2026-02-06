import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { RefreshCw, AlertCircle } from 'lucide-react';
import { Card, CardContent, CardHeader, CardTitle, Button, ConfirmDialog, Spinner } from '@/components/common';
import { usePositionsStore } from '@/stores';
import type { Position } from '@/api/types';
import { PositionCard } from './PositionCard';

interface DialogState {
  type: 'close' | 'rebalance' | null;
  position: Position | null;
}

export function PositionsList() {
  const navigate = useNavigate();
  const { positions, fetchPositions, closePosition, rebalancePosition, isLoading, error, setError } = usePositionsStore();
  const [dialog, setDialog] = useState<DialogState>({ type: null, position: null });
  const [rebalanceRange, setRebalanceRange] = useState({ lower: 0, upper: 0 });
  const [actionLoading, setActionLoading] = useState(false);

  useEffect(() => {
    fetchPositions();
  }, [fetchPositions]);

  const openCloseDialog = (position: Position) => {
    setDialog({ type: 'close', position });
  };

  const openRebalanceDialog = (position: Position) => {
    setRebalanceRange({
      lower: Number(position.lower_tick),
      upper: Number(position.upper_tick),
    });
    setDialog({ type: 'rebalance', position });
  };

  const closeDialog = () => {
    setDialog({ type: null, position: null });
  };

  const handleConfirmClose = async () => {
    if (!dialog.position) return;
    setActionLoading(true);
    try {
      await closePosition(dialog.position.id);
      closeDialog();
    } finally {
      setActionLoading(false);
    }
  };

  const handleConfirmRebalance = async () => {
    if (!dialog.position) return;
    setActionLoading(true);
    try {
      await rebalancePosition(dialog.position.id, rebalanceRange.lower, rebalanceRange.upper);
      closeDialog();
    } finally {
      setActionLoading(false);
    }
  };

  if (isLoading && positions.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>LP Positions</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex items-center justify-center py-12">
            <Spinner size="lg" />
          </div>
        </CardContent>
      </Card>
    );
  }

  if (error && positions.length === 0) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>LP Positions</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex flex-col items-center gap-4 py-8 text-center">
            <AlertCircle className="h-8 w-8 text-red-400" />
            <div>
              <p className="font-medium text-red-400">Failed to load positions</p>
              <p className="mt-1 text-sm text-[hsl(var(--muted-foreground))]">{error}</p>
            </div>
            <Button
              variant="outline"
              onClick={() => {
                setError(null);
                fetchPositions();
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

  const activePositions = positions.filter((p) => p.status !== 'closed');

  return (
    <>
      <Card>
        <CardHeader className="flex flex-row items-center justify-between">
          <CardTitle>LP Positions</CardTitle>
          <div className="flex items-center gap-2">
            <Button size="sm" variant="ghost" onClick={() => fetchPositions()} aria-label="Refresh positions list">
              <RefreshCw className="h-4 w-4" aria-hidden="true" />
            </Button>
            <Button size="sm" variant="outline" onClick={() => navigate('/lp/new')}>
              New Position
            </Button>
          </div>
        </CardHeader>
        <CardContent>
          {activePositions.length === 0 ? (
            <div className="py-8 text-center text-[hsl(var(--muted-foreground))]">
              <p>No active LP positions</p>
              <p className="text-sm">Open a position to start earning fees</p>
            </div>
          ) : (
            <div className="space-y-4">
              {activePositions.map((position) => (
                <PositionCard
                  key={position.id}
                  position={position}
                  onClose={openCloseDialog}
                  onRebalance={openRebalanceDialog}
                />
              ))}
            </div>
          )}
        </CardContent>
      </Card>

      <ConfirmDialog
        open={dialog.type === 'close'}
        onClose={closeDialog}
        onConfirm={handleConfirmClose}
        title="Close Position"
        description={
          dialog.position
            ? `Are you sure you want to close your ${dialog.position.pair.base}/${dialog.position.pair.quote} position? This will withdraw all liquidity.`
            : ''
        }
        confirmLabel="Close Position"
        variant="destructive"
        isLoading={actionLoading}
      />

      <ConfirmDialog
        open={dialog.type === 'rebalance'}
        onClose={closeDialog}
        onConfirm={handleConfirmRebalance}
        title="Rebalance Position"
        description={
          dialog.position
            ? `Adjust the price range for your ${dialog.position.pair.base}/${dialog.position.pair.quote} position.`
            : ''
        }
        confirmLabel="Rebalance"
        isLoading={actionLoading}
      >
        <div className="space-y-4">
          <div>
            <label htmlFor="lower-tick" className="text-sm text-[hsl(var(--muted-foreground))]">
              Lower Price
            </label>
            <input
              type="number"
              id="lower-tick"
              value={rebalanceRange.lower}
              onChange={(e) => setRebalanceRange({ ...rebalanceRange, lower: Number(e.target.value) })}
              className="mt-1 w-full rounded-md border bg-[hsl(var(--input))] px-3 py-2"
            />
          </div>
          <div>
            <label htmlFor="upper-tick" className="text-sm text-[hsl(var(--muted-foreground))]">
              Upper Price
            </label>
            <input
              type="number"
              id="upper-tick"
              value={rebalanceRange.upper}
              onChange={(e) => setRebalanceRange({ ...rebalanceRange, upper: Number(e.target.value) })}
              className="mt-1 w-full rounded-md border bg-[hsl(var(--input))] px-3 py-2"
            />
          </div>
        </div>
      </ConfirmDialog>
    </>
  );
}
