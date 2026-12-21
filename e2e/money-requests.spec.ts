import { expect, test, type Page, type Route } from "@playwright/test"

const ALICE_ADDRESS = "GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5"
const BOB_ADDRESS = "GDVEU3DD4KOFECV66VIHWEZOYX4ZKR3WV27L464SIIPOU2IUI3JCZA57"

type UserTag = "alice" | "bob"
type RequestStatus = "pending" | "accepted" | "declined" | "cancelled"

interface MoneyRequest {
  id: string
  requester: UserTag
  recipient: UserTag
  amount: string
  asset: "USDC"
  note: string | null
  status: RequestStatus
}

interface MoneyRequestRow {
  id: string
  requester_tag: UserTag
  recipient_tag: UserTag
  asset: "USDC"
  amount: string
  note: string | null
  status: RequestStatus
  expires_at: string
  created_at: string
  sent_by_me: boolean
}

/** A small in-memory API model shared by the two browser contexts. */
class MoneyRequestApi {
  private nextId = 1
  private readonly requests: MoneyRequest[] = []
  private readonly balances: Record<UserTag, number> = { alice: 10, bob: 100 }

  private userForToken(token: string | undefined): UserTag {
    if (token === "session-alice") return "alice"
    if (token === "session-bob") return "bob"
    throw new Error(`Unknown test session: ${token ?? "missing"}`)
  }

  private responseBody(user: UserTag): MoneyRequestRow[] {
    return this.requests
      .filter((request) => request.requester === user || request.recipient === user)
      .slice()
      .reverse()
      .map((request) => ({
        id: request.id,
        requester_tag: request.requester,
        recipient_tag: request.recipient,
        asset: request.asset,
        amount: request.amount,
        note: request.note,
        status: request.status,
        expires_at: new Date(Date.now() + 48 * 60 * 60 * 1000).toISOString(),
        created_at: new Date().toISOString(),
        sent_by_me: request.requester === user,
      }))
  }

  private json(route: Route, body: unknown, status = 200) {
    return route.fulfill({
      status,
      contentType: "application/json",
      body: JSON.stringify(body),
    })
  }

  async handle(route: Route): Promise<void> {
    const request = route.request()
    const url = new URL(request.url())
    const path = url.pathname.replace(/^\/api(?=\/v1\/)/, "")
    if (!path.startsWith("/v1/")) {
      await route.continue()
      return
    }

    const token = request.headers()["authorization"]?.replace(/^Bearer\s+/i, "")
    const user = this.userForToken(token)

    if (path === "/v1/money-requests" && request.method() === "GET") {
      await this.json(route, this.responseBody(user))
      return
    }

    if (path === "/v1/money-requests" && request.method() === "POST") {
      const body = request.postDataJSON() as {
        recipient_tag: UserTag
        amount: string
        asset: "USDC"
        note?: string
      }
      const created: MoneyRequest = {
        id: `money-request-${this.nextId++}`,
        requester: user,
        recipient: body.recipient_tag,
        amount: body.amount,
        asset: body.asset,
        note: body.note ?? null,
        status: "pending",
      }
      this.requests.push(created)
      await this.json(
        route,
        { id: created.id, expires_at: new Date(Date.now() + 48 * 60 * 60 * 1000).toISOString() },
        201
      )
      return
    }

    const action = path.match(/^\/v1\/money-requests\/([^/]+)\/(accept|decline|cancel)$/)
    if (action && request.method() === "POST") {
      const [, id, operation] = action
      const moneyRequest = this.requests.find((item) => item.id === id)
      if (!moneyRequest) {
        await this.json(route, { error: { message: "request not found" } }, 404)
        return
      }

      if (operation === "accept") {
        moneyRequest.status = "accepted"
        const amount = Number(moneyRequest.amount)
        this.balances.bob -= amount
        this.balances.alice += amount
      } else if (operation === "decline") {
        moneyRequest.status = "declined"
      } else {
        moneyRequest.status = "cancelled"
      }
      await route.fulfill({ status: 204 })
      return
    }

    if (path === "/v1/balances" && request.method() === "GET") {
      await this.json(route, {
        balances: [{ asset: "USDC", available: this.balances[user].toFixed(2), held: "0.00" }],
      })
      return
    }

    // Keep unrelated authenticated widgets quiet while this flow is under test.
    if (path === "/v1/payment-requests" && request.method() === "GET") {
      await this.json(route, [])
      return
    }
    if (path.startsWith("/v1/transactions") && request.method() === "GET") {
      await this.json(route, { items: [], next_cursor: null })
      return
    }

    await this.json(route, {})
  }
}

/** Persist a fake Freighter connection and a session before app code runs. */
async function installTestAccount(page: Page, address: string, token: string) {
  await page.addInitScript(({ address: account, token: session }) => {
    localStorage.setItem("engipay-token", session)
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
          response = { publicKey: account }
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
  }, { address, token })
}

async function mockApi(page: Page, api: MoneyRequestApi) {
  await page.route("**/api/v1/**", (route) => api.handle(route))
}

async function dismissOnboarding(page: Page) {
  const skip = page.getByRole("button", { name: "Skip Tour" })
  try {
    await skip.waitFor({ state: "visible", timeout: 2_000 })
    await skip.click()
  } catch {
    // The tour is shown only once per browser context.
  }
}

async function createRequest(page: Page, note: string) {
  await page.goto("/request")
  await expect(page.getByRole("heading", { name: "Request money" })).toBeVisible()
  await dismissOnboarding(page)
  await page.getByLabel("Their EngiPay tag").fill("bob")
  await page.getByLabel("Amount").fill("5")
  await page.getByLabel(/Note/).fill(note)
  await page.keyboard.press("Escape")
  await page.getByRole("button", { name: "Send request" }).click()
  await expect(page.getByText("Money request created")).toBeVisible()
  await page.getByRole("button", { name: "Request again" }).click()
}

test("#890 request money, accept and decline requests, and cancel one", async ({ browser }) => {
  const api = new MoneyRequestApi()
  const aliceContext = await browser.newContext()
  const bobContext = await browser.newContext()
  const alice = await aliceContext.newPage()
  const bob = await bobContext.newPage()

  try {
    await installTestAccount(alice, ALICE_ADDRESS, "session-alice")
    await installTestAccount(bob, BOB_ADDRESS, "session-bob")
    await mockApi(alice, api)
    await mockApi(bob, api)

    await createRequest(alice, "accept")
    await createRequest(alice, "decline")
    await createRequest(alice, "cancel")

    await alice.goto("/request/inbox")
    const aliceCancel = alice.locator("li").filter({ hasText: "cancel" })
    await aliceCancel.getByRole("button", { name: "Cancel request to bob" }).click()
    await expect(aliceCancel.getByText("cancelled", { exact: true })).toBeVisible()

    await bob.goto("/request/inbox")
    await dismissOnboarding(bob)
    const acceptCard = bob.locator("li").filter({ hasText: "accept" })
    await expect(acceptCard.getByText("alice", { exact: true })).toBeVisible()
    await acceptCard.getByRole("button", { name: "Accept request from alice" }).click()
    await expect(acceptCard.getByText("accepted", { exact: true })).toBeVisible()

    const declineCard = bob.locator("li").filter({ hasText: "decline" })
    await declineCard.getByRole("button", { name: "Decline request from alice" }).click()
    await expect(declineCard.getByText("declined", { exact: true })).toBeVisible()

    const cancelledCard = bob.locator("li").filter({ hasText: "cancel" })
    await expect(cancelledCard.getByText("cancelled", { exact: true })).toBeVisible()

    await bob.goto("/dashboard")
    await expect(bob.getByRole("heading", { name: "Available balance" })).toBeVisible()
    await expect(bob.getByText("95.00", { exact: true })).toBeVisible()

    await alice.goto("/dashboard")
    await expect(alice.getByRole("heading", { name: "Available balance" })).toBeVisible()
    await expect(alice.getByText("15.00", { exact: true })).toBeVisible()
  } finally {
    await aliceContext.close()
    await bobContext.close()
  }
})


