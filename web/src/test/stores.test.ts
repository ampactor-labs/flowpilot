/**
 * Tests for the Zustand stores (pricesStore and positionsStore).
 *
 * Each test resets the store to a clean state via setState to avoid
 * cross-test pollution. The api/client module is mocked at the top level
 * so that store async actions can be exercised without real network calls.
 */
import { describe, it, expect, vi, beforeEach } from "vitest";

// Top-level vi.mock is hoisted above imports. Factory must use no outer variables.
vi.mock("@/api/client", () => ({
  getAlerts: vi.fn(),
  acknowledgeAlert: vi.fn(),
  getPositions: vi.fn(),
  getPosition: vi.fn(),
  closePosition: vi.fn(),
  rebalancePosition: vi.fn(),
  getPools: vi.fn(),
  getPool: vi.fn(),
  getPortfolioSummary: vi.fn(),
}));

import { usePricesStore } from "@/stores/pricesStore";
import { usePositionsStore } from "@/stores/positionsStore";
import type {
  PriceUpdate,
  Alert,
  Position,
  PortfolioSummary,
} from "@/api/types";
import * as apiClient from "@/api/client";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function makePriceUpdate(
  base: string,
  quote: string,
  price: string,
): PriceUpdate {
  return {
    pair: { base, quote },
    price,
    change_24h: 0,
    volume_24h: "0",
    timestamp: new Date().toISOString(),
  };
}

function makeAlert(id: string): Alert {
  return {
    id,
    type: "price_alert",
    severity: "info",
    message: `Alert ${id}`,
    timestamp: new Date().toISOString(),
    acknowledged: false,
  };
}

function makePosition(
  id: string,
  status: Position["status"] = "active",
): Position {
  return {
    id,
    pool_id: `pool-${id}`,
    protocol: "orca",
    pair: { base: "SOL", quote: "USDC" },
    lower_tick: 100,
    upper_tick: 200,
    liquidity: "1000000",
    tokens_owed_a: "0",
    tokens_owed_b: "0",
    fees_earned_a: "0",
    fees_earned_b: "0",
    created_at: new Date().toISOString(),
    updated_at: new Date().toISOString(),
    status,
  };
}

function makePortfolio(): PortfolioSummary {
  return {
    total_value_usd: "10000",
    total_pnl_usd: "500",
    total_pnl_percent: 5,
    positions_count: 2,
    active_strategies: 1,
    unrealized_fees: "50",
    impermanent_loss: "-30",
  };
}

// ---------------------------------------------------------------------------
// pricesStore
// ---------------------------------------------------------------------------

describe("pricesStore", () => {
  beforeEach(() => {
    // Reset store state between tests
    usePricesStore.setState({
      prices: new Map(),
      alerts: [],
      isLoading: false,
      error: null,
    });
    vi.clearAllMocks();
  });

  describe("updatePrice", () => {
    it("stores a new price keyed by base/quote pair", () => {
      const update = makePriceUpdate("SOL", "USDC", "150.00");
      usePricesStore.getState().updatePrice(update);

      const stored = usePricesStore.getState().getPrice("SOL", "USDC");
      expect(stored).toBeDefined();
      expect(stored!.price).toBe("150.00");
    });

    it("overwrites an existing price for the same pair", () => {
      usePricesStore
        .getState()
        .updatePrice(makePriceUpdate("SOL", "USDC", "100.00"));
      usePricesStore
        .getState()
        .updatePrice(makePriceUpdate("SOL", "USDC", "200.00"));

      const stored = usePricesStore.getState().getPrice("SOL", "USDC");
      expect(stored!.price).toBe("200.00");
    });

    it("stores multiple distinct pairs independently", () => {
      usePricesStore
        .getState()
        .updatePrice(makePriceUpdate("SOL", "USDC", "150.00"));
      usePricesStore
        .getState()
        .updatePrice(makePriceUpdate("BTC", "USDC", "90000.00"));

      expect(usePricesStore.getState().getPrice("SOL", "USDC")?.price).toBe(
        "150.00",
      );
      expect(usePricesStore.getState().getPrice("BTC", "USDC")?.price).toBe(
        "90000.00",
      );
    });

    it("pair key is order-sensitive (SOL/USDC != USDC/SOL)", () => {
      usePricesStore
        .getState()
        .updatePrice(makePriceUpdate("SOL", "USDC", "150.00"));

      expect(usePricesStore.getState().getPrice("SOL", "USDC")).toBeDefined();
      expect(usePricesStore.getState().getPrice("USDC", "SOL")).toBeUndefined();
    });
  });

  describe("getPrice", () => {
    it("returns undefined for an unknown pair", () => {
      expect(
        usePricesStore.getState().getPrice("UNKNOWN", "USDC"),
      ).toBeUndefined();
    });
  });

  describe("addAlert", () => {
    it("prepends the alert to the beginning of the list", () => {
      const a1 = makeAlert("a1");
      const a2 = makeAlert("a2");
      usePricesStore.getState().addAlert(a1);
      usePricesStore.getState().addAlert(a2);

      const { alerts } = usePricesStore.getState();
      expect(alerts[0].id).toBe("a2");
      expect(alerts[1].id).toBe("a1");
    });

    it("accumulates multiple alerts", () => {
      usePricesStore.getState().addAlert(makeAlert("x"));
      usePricesStore.getState().addAlert(makeAlert("y"));
      expect(usePricesStore.getState().alerts).toHaveLength(2);
    });
  });

  describe("setError", () => {
    it("stores an error message", () => {
      usePricesStore.getState().setError("something went wrong");
      expect(usePricesStore.getState().error).toBe("something went wrong");
    });

    it("clears an error when set to null", () => {
      usePricesStore.getState().setError("oops");
      usePricesStore.getState().setError(null);
      expect(usePricesStore.getState().error).toBeNull();
    });
  });

  describe("fetchAlerts", () => {
    it("populates alerts on success and clears isLoading", async () => {
      const serverAlerts = [makeAlert("server-1")];
      (apiClient.getAlerts as ReturnType<typeof vi.fn>).mockResolvedValueOnce(
        serverAlerts,
      );

      await usePricesStore.getState().fetchAlerts();

      const state = usePricesStore.getState();
      expect(state.isLoading).toBe(false);
      expect(state.alerts).toHaveLength(1);
      expect(state.alerts[0].id).toBe("server-1");
    });

    it("sets error and clears isLoading on failure", async () => {
      (apiClient.getAlerts as ReturnType<typeof vi.fn>).mockRejectedValueOnce(
        new Error("network failure"),
      );

      await usePricesStore.getState().fetchAlerts();

      const state = usePricesStore.getState();
      expect(state.isLoading).toBe(false);
      expect(state.error).toBe("network failure");
    });
  });

  describe("acknowledgeAlert", () => {
    it("marks the alert as acknowledged in local state", async () => {
      (
        apiClient.acknowledgeAlert as ReturnType<typeof vi.fn>
      ).mockResolvedValueOnce(undefined);

      const alert = makeAlert("ack-1");
      usePricesStore.setState({ alerts: [alert] });

      await usePricesStore.getState().acknowledgeAlert("ack-1");

      const found = usePricesStore
        .getState()
        .alerts.find((a) => a.id === "ack-1");
      expect(found?.acknowledged).toBe(true);
    });

    it("sets error and re-throws on failure", async () => {
      (
        apiClient.acknowledgeAlert as ReturnType<typeof vi.fn>
      ).mockRejectedValueOnce(new Error("ack failed"));

      usePricesStore.setState({ alerts: [makeAlert("ack-2")] });

      await expect(
        usePricesStore.getState().acknowledgeAlert("ack-2"),
      ).rejects.toThrow("ack failed");

      expect(usePricesStore.getState().error).toBe("ack failed");
    });
  });
});

// ---------------------------------------------------------------------------
// positionsStore
// ---------------------------------------------------------------------------

describe("positionsStore", () => {
  beforeEach(() => {
    usePositionsStore.setState({
      positions: [],
      pools: [],
      portfolio: null,
      selectedPosition: null,
      selectedPool: null,
      isLoading: false,
      error: null,
    });
    vi.clearAllMocks();
  });

  describe("updatePosition", () => {
    it("adds a new position when ID is not in the list", () => {
      const p = makePosition("pos-1");
      usePositionsStore.getState().updatePosition(p);

      expect(usePositionsStore.getState().positions).toHaveLength(1);
      expect(usePositionsStore.getState().positions[0].id).toBe("pos-1");
    });

    it("replaces an existing position in-place when ID matches", () => {
      const original = makePosition("pos-1", "active");
      usePositionsStore.getState().updatePosition(original);

      const updated = { ...original, status: "out_of_range" as const };
      usePositionsStore.getState().updatePosition(updated);

      const positions = usePositionsStore.getState().positions;
      expect(positions).toHaveLength(1);
      expect(positions[0].status).toBe("out_of_range");
    });

    it("also updates selectedPosition when IDs match", () => {
      const p = makePosition("pos-1");
      usePositionsStore.setState({ selectedPosition: p });

      const updated = { ...p, status: "closed" as const };
      usePositionsStore.getState().updatePosition(updated);

      expect(usePositionsStore.getState().selectedPosition?.status).toBe(
        "closed",
      );
    });

    it("does not mutate selectedPosition when IDs differ", () => {
      const selected = makePosition("pos-selected");
      usePositionsStore.setState({ selectedPosition: selected });

      usePositionsStore.getState().updatePosition(makePosition("pos-other"));

      expect(usePositionsStore.getState().selectedPosition?.id).toBe(
        "pos-selected",
      );
    });
  });

  describe("updatePortfolio", () => {
    it("replaces the portfolio summary", () => {
      const p = makePortfolio();
      usePositionsStore.getState().updatePortfolio(p);

      expect(usePositionsStore.getState().portfolio?.total_value_usd).toBe(
        "10000",
      );
    });

    it("overwrites the previous portfolio value", () => {
      usePositionsStore.getState().updatePortfolio(makePortfolio());
      const next: PortfolioSummary = {
        ...makePortfolio(),
        total_value_usd: "99999",
      };
      usePositionsStore.getState().updatePortfolio(next);

      expect(usePositionsStore.getState().portfolio?.total_value_usd).toBe(
        "99999",
      );
    });
  });

  describe("setError", () => {
    it("stores and clears error", () => {
      usePositionsStore.getState().setError("fetch failed");
      expect(usePositionsStore.getState().error).toBe("fetch failed");

      usePositionsStore.getState().setError(null);
      expect(usePositionsStore.getState().error).toBeNull();
    });
  });

  describe("closePosition (async)", () => {
    it("removes the position from state after successful close", async () => {
      (
        apiClient.closePosition as ReturnType<typeof vi.fn>
      ).mockResolvedValueOnce(undefined);

      const p = makePosition("pos-1");
      usePositionsStore.setState({ positions: [p] });

      await usePositionsStore.getState().closePosition("pos-1");

      expect(usePositionsStore.getState().positions).toHaveLength(0);
      expect(usePositionsStore.getState().isLoading).toBe(false);
    });

    it("sets error and re-throws on failure", async () => {
      (
        apiClient.closePosition as ReturnType<typeof vi.fn>
      ).mockRejectedValueOnce(new Error("server error"));

      usePositionsStore.setState({ positions: [makePosition("pos-1")] });

      await expect(
        usePositionsStore.getState().closePosition("pos-1"),
      ).rejects.toThrow("server error");

      expect(usePositionsStore.getState().error).toBe("server error");
    });
  });
});
