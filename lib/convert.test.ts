import { after, before, describe, it } from "node:test"
import assert from "node:assert/strict"
import { createServer, type IncomingMessage, type ServerResponse } from "node:http"
import type { AddressInfo } from "node:net"
import {
  canRequestQuote,
  formatConversionRate,
  fromLedgerMinorUnits,
  isQuoteExpired,
  msUntilExpiry,
  scheduleQuote,
  toLedgerMinorUnits,
} from "./convertQuote.ts"

interface StoredQuote {
  id: string
  from_asset: string
  to_asset: string
  amount_in: string
  amount_out: string
  fee: string
  rate: string
  price_sources: string[]
  expires_at: string
  status: "quoted" | "completed"
  expired?: boolean
  executionCount: number
}

function readJsonBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = []
    req.on("data", (chunk: Buffer) => chunks.push(chunk))
    req.on("end", () => {
      try {
        const raw = Buffer.concat(chunks).toString("utf8")
        resolve(raw ? (JSON.parse(raw) as Record<string, unknown>) : {})
      } catch (err) {
        reject(err)
      }
    })
    req.on("error", reject)
  })
}

function sendJson(res: ServerResponse, status: number, body: unknown, extraHeaders?: Record<string, string>) {
  res.writeHead(status, { "Content-Type": "application/json", ...extraHeaders })
  res.end(JSON.stringify(body))
}

describe("convert API client (quote, execute, expiry, replay)", () => {
  const quotes = new Map<string, StoredQuote>()
  const idempotencyCache = new Map<string, { bodyHash: string; status: number; response: unknown }>()
  const seenHeaders: Array<{ path: string; idempotencyKey?: string; body: Record<string, unknown> }> = []
  let server: ReturnType<typeof createServer>
  let storageToken: string | null = "test-jwt-token"
  let quoteCounter = 0

  let getConvertQuote: typeof import("./api-client.ts").getConvertQuote
  let executeConversion: typeof import("./api-client.ts").executeConversion
  let convertIdempotencyKey: typeof import("./api-client.ts").convertIdempotencyKey
  let ApiRequestError: typeof import("./api.ts").ApiRequestError

  before(async () => {
    server = createServer(async (req, res) => {
      const auth = req.headers.authorization
      if (auth !== "Bearer test-jwt-token") {
        sendJson(res, 401, { error: { code: "unauthorized", message: "Unauthorized" } })
        return
      }

      if (req.method === "POST" && req.url === "/v1/convert/quote") {
        const body = await readJsonBody(req)
        const allowedKeys = new Set(["from_asset", "to_asset", "amount"])
        if (Object.keys(body).some((k) => !allowedKeys.has(k))) {
          sendJson(res, 422, { error: { code: "bad_request", message: "Unknown field in quote request" } })
          return
        }

        const from = String(body.from_asset ?? "")
        const to = String(body.to_asset ?? "")
        const amount = String(body.amount ?? "")

        if (from === to) {
          sendJson(res, 400, { error: { code: "bad_request", message: "Cannot convert an asset to itself." } })
          return
        }
        if (!/^\d+$/.test(amount) || BigInt(amount) <= 0n) {
          sendJson(res, 400, {
            error: {
              code: "bad_request",
              message: `amount must be a positive integer string (smallest unit of ${from})`,
            },
          })
          return
        }

        quoteCounter += 1
        const id = `00000000-0000-4000-8000-${String(quoteCounter).padStart(12, "0")}`
        const amountIn = BigInt(amount)
        const fee = (amountIn * 50n + 9999n) / 10000n
        const net = amountIn - fee
        const amountOut = net * 10n
        const stored: StoredQuote = {
          id,
          from_asset: from,
          to_asset: to,
          amount_in: amountIn.toString(),
          amount_out: amountOut.toString(),
          fee: fee.toString(),
          rate: "10/1",
          price_sources: ["fake"],
          expires_at: new Date(Date.now() + 30_000).toISOString(),
          status: "quoted",
          executionCount: 0,
        }
        quotes.set(id, stored)
        sendJson(res, 201, {
          id: stored.id,
          from_asset: stored.from_asset,
          to_asset: stored.to_asset,
          amount_in: stored.amount_in,
          amount_out: stored.amount_out,
          fee: stored.fee,
          rate: stored.rate,
          price_sources: stored.price_sources,
          expires_at: stored.expires_at,
        })
        return
      }

      if (req.method === "POST" && req.url === "/v1/convert/execute") {
        const body = await readJsonBody(req)
        const idempotencyKeyHeader = req.headers["idempotency-key"]
        const idempotencyKey = Array.isArray(idempotencyKeyHeader)
          ? idempotencyKeyHeader[0]
          : idempotencyKeyHeader

        seenHeaders.push({ path: req.url, idempotencyKey, body })

        // Enforce #[serde(deny_unknown_fields)] on ExecuteRequest { quote_id }
        const keys = Object.keys(body)
        if (keys.length !== 1 || keys[0] !== "quote_id") {
          sendJson(res, 422, { error: { code: "bad_request", message: "ExecuteRequest only accepts quote_id" } })
          return
        }

        const serialized = JSON.stringify(body)
        if (idempotencyKey) {
          const cached = idempotencyCache.get(idempotencyKey)
          if (cached) {
            if (cached.bodyHash !== serialized) {
              sendJson(res, 422, {
                error: { code: "idempotency_conflict", message: "Idempotency-Key reused with different body" },
              })
              return
            }
            sendJson(res, cached.status, cached.response, { "idempotent-replayed": "true" })
            return
          }
        }

        const quoteId = String(body.quote_id ?? "")
        const stored = quotes.get(quoteId)
        if (!stored) {
          sendJson(res, 404, { error: { code: "not_found", message: "Not found" } })
          return
        }

        if (stored.status === "completed") {
          sendJson(res, 200, {
            conversion_id: stored.id,
            status: "completed",
            amount_out: stored.amount_out,
            to_asset: stored.to_asset,
          })
          return
        }

        if (stored.expired || Date.parse(stored.expires_at) <= Date.now()) {
          sendJson(res, 409, {
            error: { code: "conflict", message: "This quote has expired. Get a new quote." },
          })
          return
        }

        stored.status = "completed"
        stored.executionCount += 1
        const response = {
          conversion_id: stored.id,
          status: "completed",
          amount_out: stored.amount_out,
          to_asset: stored.to_asset,
        }
        if (idempotencyKey) {
          idempotencyCache.set(idempotencyKey, {
            bodyHash: serialized,
            status: 201,
            response,
          })
        }
        sendJson(res, 201, response)
        return
      }

      sendJson(res, 404, { error: { code: "not_found", message: "Unknown route" } })
    })

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
    const addr = server.address() as AddressInfo
    process.env.NEXT_PUBLIC_API_URL = `http://127.0.0.1:${addr.port}`

    const mockWindow = {
      localStorage: {
        getItem: (key: string) => (key === "engipay-token" ? storageToken : null),
        setItem: (_key: string, value: string) => {
          storageToken = value
        },
        removeItem: () => {
          storageToken = null
        },
      },
      dispatchEvent: () => true,
    }
    ;(globalThis as unknown as { window: typeof mockWindow }).window = mockWindow

    const apiMod = await import("./api.ts")
    const clientMod = await import("./api-client.ts")
    ApiRequestError = apiMod.ApiRequestError
    getConvertQuote = clientMod.getConvertQuote
    executeConversion = clientMod.executeConversion
    convertIdempotencyKey = clientMod.convertIdempotencyKey
  })

  after(async () => {
    delete process.env.NEXT_PUBLIC_API_URL
    delete (globalThis as unknown as { window?: unknown }).window
    await new Promise<void>((resolve, reject) => server.close((err) => (err ? reject(err) : resolve())))
  })

  it("requests a quote with rate, fee, amount_out and expires_at", async () => {
    const quote = await getConvertQuote({
      from_asset: "USDC",
      to_asset: "XLM",
      amount: "10000000",
    })

    assert.equal(quote.from_asset, "USDC")
    assert.equal(quote.to_asset, "XLM")
    assert.equal(quote.amount_in, "10000000")
    assert.equal(quote.fee, "50000")
    assert.equal(quote.amount_out, "99500000")
    assert.equal(quote.rate, "10/1")
    assert.deepEqual(quote.price_sources, ["fake"])
    assert.ok(!Number.isNaN(Date.parse(quote.expires_at)))
  })

  it("executes a live quote with an Idempotency-Key derived from the quote id", async () => {
    const quote = await getConvertQuote({
      from_asset: "USDC",
      to_asset: "XLM",
      amount: "10000000",
    })

    const res = await executeConversion({ quote_id: quote.id })
    assert.equal(res.conversion_id, quote.id)
    assert.equal(res.status, "completed")
    assert.equal(res.amount_out, quote.amount_out)
    assert.equal(res.to_asset, "XLM")

    const lastReq = seenHeaders[seenHeaders.length - 1]
    assert.equal(lastReq.idempotencyKey, convertIdempotencyKey(quote.id))
    assert.deepEqual(lastReq.body, { quote_id: quote.id })
    assert.equal(quotes.get(quote.id)?.executionCount, 1)
  })

  it("replays a completed quote without converting twice on double click", async () => {
    const quote = await getConvertQuote({
      from_asset: "USDC",
      to_asset: "XLM",
      amount: "20000000",
    })

    const first = await executeConversion({ quote_id: quote.id })
    const second = await executeConversion({ quote_id: quote.id })

    assert.deepEqual(second, first)
    assert.equal(quotes.get(quote.id)?.executionCount, 1)

    const lastTwo = seenHeaders.slice(-2)
    assert.equal(lastTwo[0].idempotencyKey, lastTwo[1].idempotencyKey)
    assert.equal(lastTwo[0].idempotencyKey, convertIdempotencyKey(quote.id))

    // Also verify backend status==completed replay even if idempotency cache expired.
    idempotencyCache.clear()
    const third = await executeConversion({ quote_id: quote.id })
    assert.deepEqual(third, first)
    assert.equal(quotes.get(quote.id)?.executionCount, 1)
  })

  it("rejects executing an expired quote with 409 Conflict", async () => {
    const quote = await getConvertQuote({
      from_asset: "USDC",
      to_asset: "XLM",
      amount: "10000000",
    })

    const stored = quotes.get(quote.id)
    assert.ok(stored)
    stored.expired = true

    await assert.rejects(
      () => executeConversion({ quote_id: quote.id }),
      (err: unknown) => {
        assert.ok(err instanceof ApiRequestError)
        assert.equal(err.status, 409)
        assert.match(err.message, /expired/i)
        return true
      }
    )
    assert.equal(stored.executionCount, 0)
  })

  it("rejects executeConversion when quote_id is blank or user is signed out", async () => {
    await assert.rejects(
      () => executeConversion({ quote_id: "   " }),
      (err: unknown) => {
        assert.ok(err instanceof ApiRequestError)
        assert.equal(err.status, 400)
        return true
      }
    )

    storageToken = null
    try {
      await assert.rejects(
        () => getConvertQuote({ from_asset: "USDC", to_asset: "XLM", amount: "10000000" }),
        (err: unknown) => {
          assert.ok(err instanceof ApiRequestError)
          assert.equal(err.status, 401)
          return true
        }
      )
    } finally {
      storageToken = "test-jwt-token"
    }
  })
})

describe("convertQuote helpers", () => {
  it("converts between display decimals and ledger minor units without floating point", () => {
    assert.equal(toLedgerMinorUnits("10", "USDC"), "100000000")
    assert.equal(toLedgerMinorUnits("1.5", "USDC"), "15000000")
    assert.equal(toLedgerMinorUnits("0.0000001", "USDC"), "1")
    assert.equal(toLedgerMinorUnits("0.00000001", "USDC"), null)
    assert.equal(toLedgerMinorUnits("1", "ETH"), "1000000000000000000")
    assert.equal(toLedgerMinorUnits("0", "USDC"), null)

    assert.equal(fromLedgerMinorUnits("99950000", "XLM"), "9.995")
    assert.equal(fromLedgerMinorUnits("5000", "USDC"), "0.0005")
    assert.equal(fromLedgerMinorUnits("34825000000", "USDC"), "3482.5")
    assert.equal(fromLedgerMinorUnits("995000000000000000", "ETH"), "0.995")
  })

  it("formats backend rational minor-unit rates for display", () => {
    assert.equal(formatConversionRate("10/1", "USDC", "XLM"), "1 USDC = 10 XLM")
    assert.equal(formatConversionRate("1/10", "XLM", "USDC"), "1 XLM = 0.1 USDC")
    assert.equal(formatConversionRate("3500/100000000000", "ETH", "USDC"), "1 ETH = 3500 USDC")
    assert.equal(formatConversionRate("100000000000/3500", "USDC", "ETH"), "1 USDC = 0.00028571 ETH")
  })

  it("tracks expiry and validates quote inputs", () => {
    const now = Date.parse("2026-12-20T12:00:00Z")
    const liveQuote = {
      id: "q1",
      from_asset: "USDC",
      to_asset: "XLM",
      amount_in: "10000000",
      amount_out: "99950000",
      fee: "5000",
      rate: "10/1",
      price_sources: ["fake"],
      expires_at: "2026-12-20T12:00:30Z",
    }

    assert.equal(isQuoteExpired(null, now), false)
    assert.equal(isQuoteExpired(liveQuote, now), false)
    assert.equal(msUntilExpiry(liveQuote, now), 30_000)
    assert.equal(isQuoteExpired(liveQuote, now + 30_000), true)
    assert.equal(isQuoteExpired({ ...liveQuote, expires_at: "invalid" }, now), true)

    assert.equal(canRequestQuote({ from: "USDC", to: "XLM", amount: "1" }, true), true)
    assert.equal(canRequestQuote({ from: "USDC", to: "USDC", amount: "1" }, true), false)
    assert.equal(canRequestQuote({ from: "USDC", to: "XLM", amount: "" }, true), false)
  })

  it("debounces quote requests and sends minor units", async () => {
    const calls: Array<{ from_asset: string; to_asset: string; amount: string }> = []
    const states: Array<{ loading: boolean; amountOut?: string }> = []

    const first = scheduleQuote(
      { from: "USDC", to: "XLM", amount: "1" },
      true,
      async (req) => {
        calls.push(req)
        return {
          id: "q-cancelled",
          from_asset: req.from_asset,
          to_asset: req.to_asset,
          amount_in: req.amount,
          amount_out: "99950000",
          fee: "5000",
          rate: "10/1",
          price_sources: ["fake"],
          expires_at: "2026-12-20T12:00:30Z",
        }
      },
      (s) => states.push({ loading: s.loading, amountOut: s.quote?.amount_out }),
      20
    )
    first.cancel()

    scheduleQuote(
      { from: "USDC", to: "XLM", amount: "2" },
      true,
      async (req) => {
        calls.push(req)
        return {
          id: "q-live",
          from_asset: req.from_asset,
          to_asset: req.to_asset,
          amount_in: req.amount,
          amount_out: "199900000",
          fee: "10000",
          rate: "10/1",
          price_sources: ["fake"],
          expires_at: "2026-12-20T12:00:30Z",
        }
      },
      (s) => states.push({ loading: s.loading, amountOut: s.quote?.amount_out }),
      20
    )

    await new Promise((resolve) => setTimeout(resolve, 60))
    assert.deepEqual(calls, [{ from_asset: "USDC", to_asset: "XLM", amount: "20000000" }])
    assert.equal(states[states.length - 1]?.amountOut, "199900000")
  })
})
