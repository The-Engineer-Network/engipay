/** Unit tests for withdrawal helpers and types in lib/api-client.ts. */
import { after, afterEach, before, describe, it } from "node:test"
import assert from "node:assert/strict"
import { installHookEnv, jsonResponse, type HookEnv } from "./test-hook-env.ts"

type ApiClientModule = typeof import("./api-client.ts")
type Withdrawal = import("./api-client.ts").Withdrawal
type WithdrawalResponse = import("./api-client.ts").WithdrawalResponse
type WithdrawalStatus = import("./api-client.ts").WithdrawalStatus

let client: ApiClientModule
let env: HookEnv | undefined

const originalApiUrl = process.env.NEXT_PUBLIC_API_URL

before(async () => {
  process.env.NEXT_PUBLIC_API_URL = "http://test.local"
  client = await import("./api-client.ts")
})

afterEach(() => {
  env?.restore()
  env = undefined
})

after(() => {
  if (originalApiUrl === undefined) delete process.env.NEXT_PUBLIC_API_URL
  else process.env.NEXT_PUBLIC_API_URL = originalApiUrl
})

describe("WITHDRAWAL_FINAL_STATUSES", () => {
  it("contains only terminal statuses and excludes cooling_off and pending_manual_review", () => {
    assert.deepEqual([...client.WITHDRAWAL_FINAL_STATUSES], ["completed", "failed"])

    const nonFinal: WithdrawalStatus[] = [
      "pending_broadcast",
      "cooling_off",
      "broadcasting",
      "broadcast_accepted",
      "confirmed",
      "pending_manual_review",
    ]
    for (const status of nonFinal) {
      assert.equal(
        (client.WITHDRAWAL_FINAL_STATUSES as readonly string[]).includes(status),
        false,
        `${status} must not be treated as final`
      )
    }
  })
})

describe("createWithdrawal", () => {
  const sampleRequest = {
    amount: 5_000_000,
    estimated_network_fee: 100,
    destination: "GAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAHV4",
    asset: "USDC",
    chain: "stellar",
  }

  it("throws 401 ApiRequestError without calling fetch when signed out", async () => {
    env = installHookEnv(null, () => {
      throw new Error("fetch must not be called when signed out")
    })

    await assert.rejects(
      () => client.createWithdrawal(sampleRequest),
      (err: unknown) => {
        assert.ok(err instanceof client.ApiRequestError)
        assert.equal(err.status, 401)
        assert.equal(err.code, "unauthorized")
        return true
      }
    )
    assert.equal(env.calls.length, 0)
  })

  it("posts to /v1/withdrawals with an auto-generated Idempotency-Key and returns the created withdrawal", async () => {
    const serverPayload: WithdrawalResponse = {
      id: "wdr_123",
      user_id: "usr_456",
      amount: 5_000_000,
      estimated_network_fee: 100,
      status: "cooling_off",
      receipt: {
        receipt: {
          receipt_id: "rcpt_789",
          receipt_type: "withdrawal",
          ledger_transaction_id: "withdrawal:wdr_123",
          amount_minor: "5000000",
          asset: "USDC",
          timestamp: "2026-12-18T00:00:00Z",
          key_id: "key-1",
        },
        signature: "base64sig==",
      },
    }

    env = installHookEnv("session-token", () => jsonResponse(serverPayload, 201))

    const result = await client.createWithdrawal(sampleRequest)

    assert.deepEqual(result, serverPayload)
    assert.equal(env.calls.length, 1)
    assert.equal(env.calls[0].url, "http://test.local/v1/withdrawals")
    assert.equal(env.calls[0].init?.method, "POST")
    assert.deepEqual(JSON.parse(String(env.calls[0].init?.body)), sampleRequest)

    const headers = new Headers(env.calls[0].init?.headers)
    assert.equal(headers.get("Authorization"), "Bearer session-token")
    assert.equal(headers.get("Content-Type"), "application/json")
    const idempotencyKey = headers.get("Idempotency-Key")
    assert.ok(idempotencyKey && idempotencyKey.length > 0 && idempotencyKey.length <= 255)
  })

  it("generates distinct Idempotency-Key headers across separate calls and honors an explicit key", async () => {
    env = installHookEnv("session-token", () =>
      jsonResponse(
        {
          id: "wdr_1",
          user_id: "usr_1",
          amount: 1000,
          estimated_network_fee: 10,
          status: "pending_broadcast",
          receipt: {
            receipt: {
              receipt_id: "r1",
              receipt_type: "withdrawal",
              ledger_transaction_id: "withdrawal:wdr_1",
              amount_minor: "1000",
              asset: "USDC",
              timestamp: "2026-12-18T00:00:00Z",
              key_id: "k1",
            },
            signature: "sig",
          },
        },
        201
      )
    )

    await client.createWithdrawal(sampleRequest)
    await client.createWithdrawal(sampleRequest)
    await client.createWithdrawal(sampleRequest, "explicit-retry-key-42")

    const key1 = new Headers(env.calls[0].init?.headers).get("Idempotency-Key")
    const key2 = new Headers(env.calls[1].init?.headers).get("Idempotency-Key")
    const key3 = new Headers(env.calls[2].init?.headers).get("Idempotency-Key")

    assert.ok(key1 && key2)
    assert.notEqual(key1, key2)
    assert.equal(key3, "explicit-retry-key-42")
  })

  it("surfaces a 409 error body as a typed ApiRequestError", async () => {
    env = installHookEnv("session-token", () =>
      jsonResponse(
        {
          error: {
            code: "conflict",
            message: "A conflicting withdrawal is already in progress.",
          },
        },
        409
      )
    )

    await assert.rejects(
      () => client.createWithdrawal(sampleRequest, "dup-key"),
      (err: unknown) => {
        assert.ok(err instanceof client.ApiRequestError)
        assert.equal(err.status, 409)
        assert.equal(err.code, "conflict")
        assert.equal(err.message, "A conflicting withdrawal is already in progress.")
        return true
      }
    )
  })

  it("surfaces a 422 idempotency_conflict error body as a typed ApiRequestError", async () => {
    env = installHookEnv("session-token", () =>
      jsonResponse(
        {
          error: {
            code: "idempotency_conflict",
            message:
              "Idempotency-Key has been used with a different request body. Use a new key for a different request.",
          },
        },
        422
      )
    )

    await assert.rejects(
      () => client.createWithdrawal(sampleRequest, "reused-key"),
      (err: unknown) => {
        assert.ok(err instanceof client.ApiRequestError)
        assert.equal(err.status, 422)
        assert.equal(err.code, "idempotency_conflict")
        assert.match(err.message, /Idempotency-Key has been used with a different request body/)
        return true
      }
    )
  })

  it("throws when the API unexpectedly returns 204 No Content", async () => {
    env = installHookEnv("session-token", () => new Response(null, { status: 204 }))

    await assert.rejects(
      () => client.createWithdrawal(sampleRequest),
      /API did not return a withdrawal\./
    )
  })
})

describe("getWithdrawal", () => {
  it("throws 401 ApiRequestError without calling fetch when signed out", async () => {
    env = installHookEnv(null, () => {
      throw new Error("fetch must not be called when signed out")
    })

    await assert.rejects(
      () => client.getWithdrawal("wdr_123"),
      (err: unknown) => {
        assert.ok(err instanceof client.ApiRequestError)
        assert.equal(err.status, 401)
        assert.equal(err.code, "unauthorized")
        return true
      }
    )
    assert.equal(env.calls.length, 0)
  })

  it("fetches /v1/withdrawals/:id and handles every API status including cooling_off and pending_manual_review", async () => {
    const statuses: WithdrawalStatus[] = [
      "pending_broadcast",
      "cooling_off",
      "broadcasting",
      "broadcast_accepted",
      "confirmed",
      "pending_manual_review",
      "completed",
      "failed",
    ]

    for (const status of statuses) {
      const expected: Withdrawal = {
        id: `wdr_${status}`,
        amount: 250_000,
        estimated_network_fee: 50,
        destination: "0x1234567890abcdef1234567890abcdef12345678",
        status,
        cooling_off_until: status === "cooling_off" ? "2026-12-19T00:00:00Z" : null,
        tx_hash:
          status === "broadcast_accepted" || status === "confirmed" || status === "completed"
            ? "0xabc123"
            : null,
      }

      env = installHookEnv("session-token", () => jsonResponse(expected))

      const actual = await client.getWithdrawal(expected.id)

      assert.deepEqual(actual, expected)
      assert.equal(env.calls[0].url, `http://test.local/v1/withdrawals/${expected.id}`)
      assert.equal(
        new Headers(env.calls[0].init?.headers).get("Authorization"),
        "Bearer session-token"
      )
      env.restore()
      env = undefined
    }
  })

  it("URL-encodes the withdrawal id in the request path", async () => {
    env = installHookEnv("session-token", () =>
      jsonResponse({
        id: "wdr/with spaces",
        amount: 100,
        estimated_network_fee: 5,
        destination: "bc1qexample",
        status: "pending_broadcast",
        cooling_off_until: null,
        tx_hash: null,
      })
    )

    await client.getWithdrawal("wdr/with spaces")
    assert.equal(env.calls[0].url, "http://test.local/v1/withdrawals/wdr%2Fwith%20spaces")
  })

  it("surfaces 404, 409 and 422 error bodies as typed ApiRequestError", async () => {
    for (const [status, code, message] of [
      [404, "not_found", "not found"],
      [409, "conflict", "Withdrawal state conflict."],
      [422, "unprocessable_entity", "Withdrawal validation failed."],
    ] as const) {
      env = installHookEnv("session-token", () =>
        jsonResponse({ error: { code, message } }, status)
      )

      await assert.rejects(
        () => client.getWithdrawal("wdr_err"),
        (err: unknown) => {
          assert.ok(err instanceof client.ApiRequestError)
          assert.equal(err.status, status)
          assert.equal(err.code, code)
          assert.equal(err.message, message)
          return true
        }
      )

      env.restore()
      env = undefined
    }
  })

  it("throws when the API unexpectedly returns 204 No Content", async () => {
    env = installHookEnv("session-token", () => new Response(null, { status: 204 }))

    await assert.rejects(
      () => client.getWithdrawal("wdr_empty"),
      /API did not return a withdrawal\./
    )
  })
})
