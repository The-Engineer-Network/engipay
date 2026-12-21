/**
 * Unit tests for lib/api-client.ts.
 *
 * Sets NEXT_PUBLIC_API_URL before dynamically importing api.ts and api-client.ts
 * so API_BASE_URL is configured for fetch-based tests, and stubs window,
 * localStorage and fetch per test.
 */
import { after, afterEach, before, describe, it } from "node:test"
import assert from "node:assert/strict"
import { installHookEnv } from "./test-hook-env.ts"

type ApiModule = typeof import("./api.ts")
type ApiClientModule = typeof import("./api-client.ts")

let api: ApiModule
let apiClient: ApiClientModule
let env: ReturnType<typeof installHookEnv> | undefined

const originalApiUrl = process.env.NEXT_PUBLIC_API_URL

before(async () => {
  process.env.NEXT_PUBLIC_API_URL = "http://test.local"
  api = await import("./api.ts")
  apiClient = await import("./api-client.ts")
})

afterEach(() => {
  env?.restore()
  env = undefined
})

after(() => {
  if (originalApiUrl === undefined) delete process.env.NEXT_PUBLIC_API_URL
  else process.env.NEXT_PUBLIC_API_URL = originalApiUrl
})

// ── Helper: build a minimal Response ─────────────────────────────────────────

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  })
}

function unexpectedFetch(): Response {
  throw new Error("fetch must not be called")
}

// ── Session token helpers ────────────────────────────────────────────────────

describe("readSessionToken and writeSessionToken", () => {
  it("returns null and does not throw when window is unavailable", () => {
    assert.equal(apiClient.readSessionToken(), null)
    assert.doesNotThrow(() => apiClient.writeSessionToken("session-token"))
  })

  it("writes a valid token under engipay-token and reads it back", () => {
    env = installHookEnv(null, unexpectedFetch)

    assert.equal(apiClient.readSessionToken(), null)

    apiClient.writeSessionToken("session-token")
    assert.equal(window.localStorage.getItem(api.SESSION_TOKEN_KEY), "session-token")
    assert.equal(apiClient.readSessionToken(), "session-token")
  })

  it("returns null when the token is missing", () => {
    env = installHookEnv(null, unexpectedFetch)
    assert.equal(apiClient.readSessionToken(), null)
  })

  it("returns null when the stored token is empty or malformed", () => {
    env = installHookEnv(null, unexpectedFetch)

    for (const malformed of ["", "   ", "\t\n", "bad token", "line1\nline2"]) {
      window.localStorage.setItem(api.SESSION_TOKEN_KEY, malformed)
      assert.equal(
        apiClient.readSessionToken(),
        null,
        `expected null for malformed token ${JSON.stringify(malformed)}`
      )
    }

    // Non-string value from a corrupted storage implementation.
    const originalGetItem = window.localStorage.getItem
    window.localStorage.getItem = (() => ({ bad: true })) as unknown as Storage["getItem"]
    try {
      assert.equal(apiClient.readSessionToken(), null)
    } finally {
      window.localStorage.getItem = originalGetItem
    }
  })

  it("clears any existing token instead of storing a blank or malformed token", () => {
    env = installHookEnv("session-token", unexpectedFetch)
    assert.equal(apiClient.readSessionToken(), "session-token")

    for (const malformed of ["", "   ", "bad token"]) {
      apiClient.writeSessionToken("session-token")
      apiClient.writeSessionToken(malformed)
      assert.equal(apiClient.readSessionToken(), null)
      assert.equal(window.localStorage.getItem(api.SESSION_TOKEN_KEY), null)
    }
  })

  it("handles localStorage failures gracefully", () => {
    env = installHookEnv("session-token", unexpectedFetch)
    window.localStorage.getItem = () => {
      throw new Error("storage blocked")
    }
    window.localStorage.setItem = () => {
      throw new Error("storage blocked")
    }

    assert.equal(apiClient.readSessionToken(), null)
    assert.doesNotThrow(() => apiClient.writeSessionToken("session-token"))
  })
})

// ── getMe ────────────────────────────────────────────────────────────────────

describe("getMe", () => {
  it("throws 401 ApiError without calling fetch when no session token is stored", async () => {
    env = installHookEnv(null, unexpectedFetch)

    await assert.rejects(apiClient.getMe, (err: unknown) => {
      assert.ok(err instanceof apiClient.ApiError, `expected ApiError, got ${String(err)}`)
      assert.ok(err instanceof api.ApiRequestError)
      assert.equal(err.status, 401)
      assert.equal(err.code, "unauthorized")
      return true
    })
    assert.equal(env.calls.length, 0)
  })

  it("calls GET /v1/me with the bearer token and returns account info", async () => {
    const profile = { tag: "@ada", tier: 2, daily_limit: "500 USDC" }
    env = installHookEnv("session-token", () => jsonResponse(profile))

    const me = await apiClient.getMe()

    assert.deepEqual(me, profile)
    assert.equal(env.calls.length, 1)
    assert.equal(env.calls[0].url, "http://test.local/v1/me")
    assert.equal(env.calls[0].init?.method ?? "GET", "GET")
    assert.equal(
      new Headers(env.calls[0].init?.headers).get("Authorization"),
      "Bearer session-token"
    )
  })

  it("clears the session and emits session_expired on 401 from GET /v1/me", async () => {
    const events: string[] = []
    env = installHookEnv("expired-token", () =>
      jsonResponse({ error: { code: "unauthorized", message: "bad token" } }, 401)
    )
    window.dispatchEvent = ((event: Event) => {
      events.push(event.type)
      return true
    }) as Window["dispatchEvent"]

    await assert.rejects(apiClient.getMe, (err: unknown) => {
      assert.ok(err instanceof apiClient.ApiError)
      assert.equal(err.status, 401)
      assert.equal(err.code, "session_expired")
      return true
    })
    assert.equal(apiClient.readSessionToken(), null)
    assert.deepEqual(events, [api.SESSION_EXPIRED_EVENT])
  })

  it("throws when GET /v1/me returns 204 No Content", async () => {
    env = installHookEnv("session-token", () => new Response(null, { status: 204 }))

    await assert.rejects(apiClient.getMe, /API did not return account info\./)
  })
})

// ── Convert endpoints — pending #801 ──────────────────────────────────────────

type ConvertClient = Partial<{
  getConvertQuote: (req: { from_asset: string; to_asset: string; amount: string }) => Promise<unknown>
  executeConversion: (req: { from_asset: string; to_asset: string; amount: string }) => Promise<unknown>
}>

describe("getConvertQuote without a session", () => {
  it("throws 401 ApiRequestError when no session token is stored", async (t) => {
    const convertClient = apiClient as ConvertClient
    if (typeof convertClient.getConvertQuote !== "function") {
      t.skip("getConvertQuote is tracked separately in #801")
      return
    }
    await assert.rejects(
      () => convertClient.getConvertQuote!({ from_asset: "USDC", to_asset: "EURC", amount: "10" }),
      (err: unknown) => {
        assert.ok(err instanceof api.ApiRequestError, `expected ApiRequestError, got ${String(err)}`)
        assert.equal(err.status, 401)
        assert.equal(err.code, "unauthorized")
        return true
      }
    )
  })
})

describe("executeConversion without a session", () => {
  it("throws 401 ApiRequestError when no session token is stored", async (t) => {
    const convertClient = apiClient as ConvertClient
    if (typeof convertClient.executeConversion !== "function") {
      t.skip("executeConversion is tracked separately in #801")
      return
    }
    await assert.rejects(
      () => convertClient.executeConversion!({ from_asset: "USDC", to_asset: "EURC", amount: "10" }),
      (err: unknown) => {
        assert.ok(err instanceof api.ApiRequestError, `expected ApiRequestError, got ${String(err)}`)
        assert.equal(err.status, 401)
        assert.equal(err.code, "unauthorized")
        return true
      }
    )
  })
})

// ── ApiError / ApiRequestError shape ──────────────────────────────────────────

describe("ApiError and ApiRequestError", () => {
  it("exports ApiError as an alias of ApiRequestError", () => {
    assert.equal(apiClient.ApiError, api.ApiRequestError)
    const err = new apiClient.ApiError(503, "service_unavailable", "maintenance")
    assert.ok(err instanceof apiClient.ApiError)
    assert.ok(err instanceof api.ApiRequestError)
    assert.equal(err.status, 503)
  })

  it("carries status, code and message", () => {
    const err = new api.ApiRequestError(400, "bad_request", "that was bad")
    assert.equal(err.status, 400)
    assert.equal(err.code, "bad_request")
    assert.equal(err.message, "that was bad")
    assert.equal(err.name, "ApiRequestError")
    assert.ok(err instanceof Error)
  })

  it("is an instance of Error", () => {
    assert.ok(new api.ApiRequestError(500, "internal", "oops") instanceof Error)
  })

  it("identifies only account_frozen errors", () => {
    assert.equal(
      apiClient.isAccountFrozenError(new api.ApiRequestError(403, "account_frozen", "frozen")),
      true
    )
    assert.equal(
      apiClient.isAccountFrozenError(new api.ApiRequestError(403, "limit_exceeded", "limited")),
      false
    )
    assert.equal(apiClient.isAccountFrozenError(new Error("frozen")), false)
  })

  it("identifies only account_frozen response bodies", () => {
    assert.equal(apiClient.isAccountFrozenResponse({ error: { code: "account_frozen" } }), true)
    assert.equal(apiClient.isAccountFrozenResponse({ error: { code: "limit_exceeded" } }), false)
    assert.equal(apiClient.isAccountFrozenResponse({ error: "account_frozen" }), false)
    assert.equal(apiClient.isAccountFrozenResponse(null), false)
  })
})

// ── Problem+json parsing ──────────────────────────────────────────────────────

describe("problem+json response handling", () => {
  it("extracts code and message from the error body", async () => {
    const original = globalThis.fetch
    globalThis.fetch = async () =>
      jsonResponse({ error: { code: "rate_limited", message: "slow down" } }, 429)

    try {
      await assert.rejects(
        () => api.apiPublicRequest("/v1/test"),
        (err: unknown) => {
          assert.ok(err instanceof api.ApiRequestError)
          assert.equal(err.status, 429)
          assert.equal(err.code, "rate_limited")
          assert.equal(err.message, "slow down")
          return true
        }
      )
    } finally {
      globalThis.fetch = original
    }
  })

  it("produces a generic message when the body is not JSON", async () => {
    const original = globalThis.fetch
    globalThis.fetch = async () =>
      new Response("not json", { status: 500, headers: { "Content-Type": "text/plain" } })

    try {
      await assert.rejects(
        () => api.apiPublicRequest("/v1/test"),
        (err: unknown) => {
          assert.ok(err instanceof api.ApiRequestError)
          assert.equal(err.status, 500)
          assert.equal(err.code, "request_failed")
          return true
        }
      )
    } finally {
      globalThis.fetch = original
    }
  })
})

// ── Network failure ───────────────────────────────────────────────────────────

describe("network failure", () => {
  it("propagates TypeError when fetch itself rejects", async () => {
    const original = globalThis.fetch
    globalThis.fetch = async () => {
      throw new TypeError("fetch failed")
    }

    try {
      await assert.rejects(
        () => api.apiPublicRequest("/v1/test"),
        (err: unknown) => {
          assert.ok(err instanceof TypeError)
          return true
        }
      )
    } finally {
      globalThis.fetch = original
    }
  })
})
