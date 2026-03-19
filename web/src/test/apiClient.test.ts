/**
 * Tests for the API client (web/src/api/client.ts).
 *
 * Uses vi.stubGlobal to replace the browser fetch function with a controlled
 * mock so we can assert on URL construction, headers, body, and error handling
 * without making real network calls.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  getPortfolioSummary,
  getPositions,
  getPosition,
  closePosition,
  rebalancePosition,
  getPools,
  getAlerts,
  acknowledgeAlert,
  ApiError,
} from "@/api/client";

// ---------------------------------------------------------------------------
// Fetch mock helpers
// ---------------------------------------------------------------------------

function makeFetchMock(body: unknown, ok = true, status = 200) {
  return vi.fn().mockResolvedValue({
    ok,
    status,
    json: () => Promise.resolve(body),
  });
}

function successResponse<T>(data: T) {
  return { success: true, data };
}

function failResponse(error: string) {
  return { success: false, error };
}

// ---------------------------------------------------------------------------
// Setup / teardown
// ---------------------------------------------------------------------------

beforeEach(() => {
  localStorage.clear();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

// ---------------------------------------------------------------------------
// Request formation
// ---------------------------------------------------------------------------

describe("API client – request formation", () => {
  it("prefixes all requests with /api/v1", async () => {
    const fetch = makeFetchMock(successResponse({ total_value_usd: "0" }));
    vi.stubGlobal("fetch", fetch);

    await getPortfolioSummary();

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toMatch(/^\/api\/v1\//);
  });

  it("sets Content-Type: application/json by default", async () => {
    const fetch = makeFetchMock(successResponse({ total_value_usd: "0" }));
    vi.stubGlobal("fetch", fetch);

    await getPortfolioSummary();

    const [, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect((init.headers as Record<string, string>)["Content-Type"]).toBe(
      "application/json",
    );
  });

  it("adds Authorization header when auth_token is in localStorage", async () => {
    localStorage.setItem("auth_token", "my-jwt-token");
    const fetch = makeFetchMock(successResponse({ total_value_usd: "0" }));
    vi.stubGlobal("fetch", fetch);

    await getPortfolioSummary();

    const [, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect((init.headers as Record<string, string>)["Authorization"]).toBe(
      "Bearer my-jwt-token",
    );
  });

  it("omits Authorization header when no token is stored", async () => {
    const fetch = makeFetchMock(successResponse({ total_value_usd: "0" }));
    vi.stubGlobal("fetch", fetch);

    await getPortfolioSummary();

    const [, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(
      (init.headers as Record<string, string>)["Authorization"],
    ).toBeUndefined();
  });
});

// ---------------------------------------------------------------------------
// Portfolio
// ---------------------------------------------------------------------------

describe("getPortfolioSummary()", () => {
  it("returns the portfolio data on success", async () => {
    const portfolio = {
      total_value_usd: "5000",
      total_pnl_usd: "200",
      total_pnl_percent: 4,
      positions_count: 3,
      active_strategies: 1,
      unrealized_fees: "20",
      impermanent_loss: "-10",
    };
    vi.stubGlobal("fetch", makeFetchMock(successResponse(portfolio)));

    const result = await getPortfolioSummary();
    expect(result.total_value_usd).toBe("5000");
  });

  it("throws when success=false", async () => {
    vi.stubGlobal("fetch", makeFetchMock(failResponse("db error")));

    await expect(getPortfolioSummary()).rejects.toThrow("db error");
  });
});

// ---------------------------------------------------------------------------
// Positions
// ---------------------------------------------------------------------------

describe("getPositions()", () => {
  it("passes page and page_size as query params", async () => {
    const fetch = makeFetchMock({
      items: [],
      total: 0,
      page: 2,
      page_size: 10,
    });
    vi.stubGlobal("fetch", fetch);

    await getPositions(2, 10);

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toContain("page=2");
    expect(url).toContain("page_size=10");
  });

  it("returns paginated response", async () => {
    vi.stubGlobal(
      "fetch",
      makeFetchMock({
        items: [{ id: "p1" }],
        total: 1,
        page: 1,
        page_size: 20,
      }),
    );

    const result = await getPositions();
    expect(result.items).toHaveLength(1);
    expect(result.total).toBe(1);
  });
});

describe("getPosition(id)", () => {
  it("fetches the correct URL", async () => {
    const fetch = makeFetchMock(successResponse({ id: "pos-42" }));
    vi.stubGlobal("fetch", fetch);

    await getPosition("pos-42");

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/v1/positions/pos-42");
  });
});

describe("closePosition(id)", () => {
  it("sends a POST to /positions/:id/close", async () => {
    const fetch = makeFetchMock({}, true, 200);
    vi.stubGlobal("fetch", fetch);

    await closePosition("pos-99");

    const [url, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/v1/positions/pos-99/close");
    expect(init.method).toBe("POST");
  });
});

describe("rebalancePosition(id, lowerTick, upperTick)", () => {
  it("sends a POST with tick values in the request body", async () => {
    const updated = { id: "pos-1", lower_tick: 50, upper_tick: 150 };
    vi.stubGlobal("fetch", makeFetchMock(successResponse(updated)));

    await rebalancePosition("pos-1", 50, 150);

    const fetch = globalThis.fetch as ReturnType<typeof vi.fn>;
    const [url, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/v1/positions/pos-1/rebalance");
    expect(init.method).toBe("POST");
    expect(JSON.parse(init.body as string)).toEqual({
      lower_tick: 50,
      upper_tick: 150,
    });
  });
});

// ---------------------------------------------------------------------------
// Pools
// ---------------------------------------------------------------------------

describe("getPools()", () => {
  it("fetches pools without a protocol filter", async () => {
    const fetch = makeFetchMock(successResponse([]));
    vi.stubGlobal("fetch", fetch);

    await getPools();

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/v1/pools");
  });

  it("appends protocol query param when provided", async () => {
    const fetch = makeFetchMock(successResponse([]));
    vi.stubGlobal("fetch", fetch);

    await getPools("orca");

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/v1/pools?protocol=orca");
  });
});

// ---------------------------------------------------------------------------
// Alerts
// ---------------------------------------------------------------------------

describe("getAlerts()", () => {
  it("appends acknowledged=false when false is passed", async () => {
    const fetch = makeFetchMock(successResponse([]));
    vi.stubGlobal("fetch", fetch);

    await getAlerts(false);

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toContain("acknowledged=false");
  });

  it("does not append acknowledged param when undefined", async () => {
    const fetch = makeFetchMock(successResponse([]));
    vi.stubGlobal("fetch", fetch);

    await getAlerts(undefined);

    const [url] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).not.toContain("acknowledged");
  });
});

describe("acknowledgeAlert(id)", () => {
  it("sends a POST to /alerts/:id/acknowledge", async () => {
    vi.stubGlobal("fetch", makeFetchMock({}, true, 200));

    await acknowledgeAlert("alert-77");

    const fetch = globalThis.fetch as ReturnType<typeof vi.fn>;
    const [url, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/v1/alerts/alert-77/acknowledge");
    expect(init.method).toBe("POST");
  });
});

// ---------------------------------------------------------------------------
// Error handling
// ---------------------------------------------------------------------------

describe("API client – error handling", () => {
  it("throws ApiError with status code when response is not ok", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: false,
        status: 401,
        json: () => Promise.resolve({ error: "Unauthorized" }),
      }),
    );

    let caught: unknown;
    try {
      await getPortfolioSummary();
    } catch (e) {
      caught = e;
    }

    expect(caught).toBeInstanceOf(ApiError);
    expect((caught as ApiError).status).toBe(401);
    expect((caught as ApiError).message).toBe("Unauthorized");
  });

  it("uses a fallback message when error body cannot be parsed", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: false,
        status: 500,
        json: () => Promise.reject(new Error("bad json")),
      }),
    );

    let caught: unknown;
    try {
      await getPortfolioSummary();
    } catch (e) {
      caught = e;
    }

    expect(caught).toBeInstanceOf(ApiError);
    expect((caught as ApiError).status).toBe(500);
    // client.ts catches json() rejection and returns { error: 'Unknown error' },
    // so error.error resolves to 'Unknown error' (the HTTP fallback is never reached).
    expect((caught as ApiError).message).toBe("Unknown error");
  });
});
