import { expect, test, type Page, type Route } from "@playwright/test"

const MOCK_STELLAR_ADDRESS = "GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5"
const SHORT_QUOTE_TTL_MS = 150

interface ConversionQuote {
  id: string
  from_asset: "ETH"
  to_asset: "USDC"
  amount_in: string
  amount_out: string
  fee: string
  rate: string
  expires_at: string
}

interface ConversionHistoryEntry {
  id: string
  type: "conversion"
  direction: "debit"
  amount: string
  asset: "ETH"
  created_at: string
  status: "completed"
  description: string
}

/** An in-memory conversion API shared by the browser flow. */
class ConversionApi {
  quoteRequests = 0
  executeCalls = 0

  private readonly balances = { ETH: 2, USDC: 100 }
  private currentQuote: ConversionQuote | null = null
  private readonly history: ConversionHistoryEntry[] = []

  constructor(private readonly quoteTtlMs: number) {}

  private json(route: Route, body: unknown, status = 200) {
    return route.fulfill({
      status,
      contentType: "application/json",
      body: JSON.stringify(body),
    })
  }

  private makeQuote(): ConversionQuote {
    const quote: ConversionQuote = {
      id: `quote-${++this.quoteRequests}`,
      from_asset: "ETH",
      to_asset: "USDC",
      amount_in: "0.50",
      amount_out: "100.00",
      fee: "0.00",
      rate: "200.00",
      expires_at: new Date(Date.now() + this.quoteTtlMs).toISOString(),
    }
    this.currentQuote = quote
    return quote
  }

  private executeQuote(): { conversion_id: string; status: string; amount_out: string; to_asset: string } {
    if (!this.currentQuote) throw new Error("No quote exists")

    this.balances.ETH -= 0.5
    this.balances.USDC += 100
    this.history.unshift({
      id: "conversion-892",
      type: "conversion",
      direction: "debit",
      amount: "0.50",
      asset: "ETH",
      created_at: new Date().toISOString(),
      status: "completed",
      description: "Converted ETH to USDC",
    })

    return {
      conversion_id: "conversion-892",
      status: "completed",
      amount_out: this.currentQuote.amount_out,
      to_asset: this.currentQuote.to_asset,
    }
  }

  async handle(route: Route): Promise<void> {
    const request = route.request()
    const url = new URL(request.url())
    const path = url.pathname.replace(/^\/api(?=\/v1\/)/, "")

    if (path === "/v1/convert/quote" && request.method() === "POST") {
      await this.json(route, this.makeQuote(), 201)
      return
    }

    if (path === "/v1/convert/execute" && request.method() === "POST") {
      if (!this.currentQuote || Date.parse(this.currentQuote.expires_at) <= Date.now()) {
        await this.json(route, { error: { message: "The conversion quote has expired." } }, 400)
        return
      }
      this.executeCalls += 1
      await this.json(route, this.executeQuote())
      return
    }

    if (path === "/v1/balances" && request.method() === "GET") {
      await this.json(route, [
        { asset: "ETH", available: this.balances.ETH.toFixed(2), held: "0.00" },
        { asset: "USDC", available: this.balances.USDC.toFixed(2), held: "0.00" },
      ])
      return
    }

    if (path === "/v1/transactions" && request.method() === "GET") {
      await this.json(route, { items: this.history, next_cursor: null })
      return
    }

    await this.json(route, { error: { message: `Unhandled test API route: ${path}` } }, 404)
  }
}

/** Persist a fake Freighter connection and session before app code runs. */
async function installTestAccount(page: Page) {
  await page.addInitScript((address) => {
    localStorage.setItem("engipay-token", "session-alice")
    localStorage.setItem("engipay-stellar-connected", "true")
    Object.defineProperty(window, "freighter", { value: true, configurable: true })

    const globalProcess = (globalThis as unknown as {
      process?: { env?: Record<string, string> }
    }).process
    if (globalProcess?.env) {
      Object.defineProperty(globalProcess.env, "NEXT_PUBLIC_API_URL", {
        configurable: true,
        enumerable: true,
        value: "/api",
        writable: true,
      })
    } else {
      Object.defineProperty(globalThis, "process", {
        configurable: true,
        value: { env: { NEXT_PUBLIC_API_URL: "/api" } },
      })
    }

    window.addEventListener("message", (event: MessageEvent) => {
      if (event.source !== window) return
      const data = event.data
      if (!data || data.source !== "FREIGHTER_EXTERNAL_MSG_REQUEST") return

      let response: Record<string, unknown> = {}
      switch (data.type) {
        case "REQUEST_CONNECTION_STATUS":
          response = { isConnected: true }
          break
        case "REQUEST_PUBLIC_KEY":
          response = { publicKey: address }
          break
        case "REQUEST_NETWORK_DETAILS":
          response = {
            networkDetails: {
              network: "testnet",
              networkName: "Testnet",
              networkUrl: "https://horizon-testnet.stellar.org",
              networkPassphrase: "Test SDF Network ; September 2015",
            },
          }
          break
      }

      window.postMessage(
        {
          source: "FREIGHTER_EXTERNAL_MSG_RESPONSE",
          messagedId: data.messageId,
          ...response,
        },
        window.location.origin
      )
    })
  }, MOCK_STELLAR_ADDRESS)
}

async function installApiMocks(page: Page, api: ConversionApi) {
  await page.route("**/v1/**", (route) => api.handle(route))
  await page.route("**/horizon-testnet.stellar.org/**", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ balances: [] }) })
  )
}

async function readBalances(page: Page): Promise<Record<string, string>> {
  return page.evaluate(async () => {
    const response = await fetch("/api/v1/balances", {
      headers: { Authorization: "Bearer session-alice" },
    })
    const body = (await response.json()) as Array<{ asset: string; available: string }>
    return Object.fromEntries(body.map((balance) => [balance.asset, balance.available]))
  })
}

test("#892 gets a quote, executes the conversion, and records both effects", async ({ page }) => {
  const api = new ConversionApi(5_000)
  await installTestAccount(page)
  await installApiMocks(page, api)

  await page.goto("/convert")
  await expect(page.getByRole("heading", { name: "Convert" })).toBeVisible()

  // The mock starts with 2 ETH and 100 USDC; the conversion spends 0.5 ETH.
  await page.getByLabel("You pay").fill("0.5")
  await expect(page.getByLabel("You receive")).toHaveValue("100.00", { timeout: 5_000 })
  await expect(page.getByText("Rate", { exact: true }).locator("..")).toContainText("200.00")

  await page.getByRole("button", { name: "Convert" }).click()
  await expect(page.getByText(/Converted 0\.5 ETH to/)).toBeVisible()
  expect(api.executeCalls).toBe(1)

  await expect.poll(() => readBalances(page)).toEqual({ ETH: "1.50", USDC: "200.00" })

  await page.goto("/activity")
  await expect(page.getByRole("heading", { name: "Activity" })).toBeVisible()
  await expect(page.getByText("Converted ETH to USDC", { exact: true })).toBeVisible()
  await expect(page.getByText("-0.50 ETH", { exact: true })).toBeVisible()
})

test("#892 does not execute an expired quote", async ({ page }) => {
  const api = new ConversionApi(SHORT_QUOTE_TTL_MS)
  await installTestAccount(page)
  await installApiMocks(page, api)

  await page.goto("/convert")
  await page.getByLabel("You pay").fill("0.5")
  await expect(page.getByLabel("You receive")).toHaveValue("100.00", { timeout: 5_000 })
  await expect(page.getByText("This quote has expired. Refresh to get a new one.")).toBeVisible({
    timeout: 5_000,
  })
  await expect(page.getByRole("button", { name: "Convert" })).toBeDisabled()
  expect(api.executeCalls).toBe(0)
  await expect.poll(() => readBalances(page)).toEqual({ ETH: "2.00", USDC: "100.00" })
})
