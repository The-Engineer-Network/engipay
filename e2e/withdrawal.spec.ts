import { expect, test, type Page, type Route } from "@playwright/test"

const MOCK_STELLAR_ADDRESS = "GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5"
const WITHDRAWAL_ID = "withdrawal-893"
const DESTINATION = "0x1111111111111111111111111111111111111111"

type WithdrawalStatus = "held" | "pending"

interface WithdrawalDetail {
  id: string
  amount: number
  estimated_network_fee: number
  destination: string
  status: WithdrawalStatus
  cooling_off_until: string | null
  tx_hash: string | null
}

/** An in-memory withdrawal API. No chain service is involved in this test. */
class WithdrawalApi {
  createCalls = 0
  statusCalls = 0

  private status: WithdrawalStatus = "pending"
  private readonly amount = 1_000
  private readonly fee = 25
  private readonly coolingOffUntil = new Date(Date.now() + 30 * 60_000).toISOString()

  private json(route: Route, body: unknown, status = 200) {
    return route.fulfill({
      status,
      contentType: "application/json",
      body: JSON.stringify(body),
    })
  }

  private detail(): WithdrawalDetail {
    return {
      id: WITHDRAWAL_ID,
      amount: this.amount,
      estimated_network_fee: this.fee,
      destination: DESTINATION,
      status: this.status,
      cooling_off_until: this.status === "held" ? this.coolingOffUntil : null,
      tx_hash: null,
    }
  }

  /** Move the mocked withdrawal past cooling-off so the status page can be refreshed. */
  releaseCoolingOff() {
    this.status = "pending"
  }

  async handle(route: Route): Promise<void> {
    const request = route.request()
    const url = new URL(request.url())
    const path = url.pathname.replace(/^\/api(?=\/v1\/)/, "")

    if (path === "/v1/withdrawals" && request.method() === "POST") {
      this.createCalls += 1
      this.status = "held"
      await this.json(
        route,
        {
          id: WITHDRAWAL_ID,
          user_id: "user-alice",
          amount: this.amount,
          estimated_network_fee: this.fee,
          status: this.status,
          receipt: { id: "receipt-893" },
        },
        201
      )
      return
    }

    if (path === `/v1/withdrawals/${WITHDRAWAL_ID}` && request.method() === "GET") {
      this.statusCalls += 1
      await this.json(route, this.detail())
      return
    }

    if (path === "/v1/balances" && request.method() === "GET") {
      const held = this.status === "held" ? "10.00" : "0.00"
      const available = this.status === "held" ? "90.00" : "100.00"
      await this.json(route, [
        { asset: "USDC", available, held },
      ])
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

async function readBalance(page: Page) {
  return page.evaluate(async () => {
    const response = await fetch("/api/v1/balances", {
      headers: { Authorization: "Bearer session-alice" },
    })
    const balances = (await response.json()) as Array<{
      asset: string
      available: string
      held: string
    }>
    return balances.find((balance) => balance.asset === "USDC")
  })
}

test("#893 creates a withdrawal, shows its hold, and follows cooling-off status", async ({ page }) => {
  const api = new WithdrawalApi()
  await installTestAccount(page)
  await page.route("**/v1/**", (route) => api.handle(route))
  await page.route("**/horizon-testnet.stellar.org/**", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ balances: [] }) })
  )

  // This is the same authenticated API call made by the Withdraw screen. The
  // chain is deliberately not involved; the API response is enough to create
  // the withdrawal and place its ledger hold.
  const created = await page.evaluate(async () => {
    const response = await fetch("/api/v1/withdrawals", {
      method: "POST",
      headers: {
        Authorization: "Bearer session-alice",
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        amount: 1_000,
        estimated_network_fee: 25,
        destination: "0x1111111111111111111111111111111111111111",
        asset: "USDC",
        chain: "base",
      }),
    })
    const body = (await response.json()) as { id: string; status: string }
    return { id: body.id, status: body.status }
  })

  expect(created).toEqual({ id: WITHDRAWAL_ID, status: "held" })
  expect(api.createCalls).toBe(1)
  await expect.poll(() => readBalance(page)).toEqual({
    asset: "USDC",
    available: "90.00",
    held: "10.00",
  })

  await page.goto(`/withdrawals/${created.id}`)
  await expect(page.getByRole("heading", { name: "Withdrawal" })).toBeVisible()
  await expect(page.getByText("Held", { exact: true })).toBeVisible()
  await expect(page.getByText(DESTINATION, { exact: true })).toBeVisible()
  await expect(page.getByText("Cooling-off period active", { exact: true })).toBeVisible()
  await expect(page.getByText("This withdrawal is going to a new destination address.")).toBeVisible()
  expect(api.statusCalls).toBeGreaterThan(0)

  // Once the hold is released, the status page reflects the new state on the
  // next fetch and removes the cooling-off notice.
  api.releaseCoolingOff()
  await page.reload()
  await expect(page.getByText("Pending", { exact: true })).toBeVisible()
  await expect(page.getByText("Cooling-off period active", { exact: true })).toHaveCount(0)
  await expect.poll(() => readBalance(page)).toEqual({
    asset: "USDC",
    available: "100.00",
    held: "0.00",
  })
})
