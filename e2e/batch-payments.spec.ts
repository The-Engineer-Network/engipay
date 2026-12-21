import { expect, test, type Page, type Route } from "@playwright/test"
import { resolve } from "node:path"

type UserTag = "alice" | "bob" | "carol"

interface BatchRow {
  row_number: number
  destination: UserTag
  asset: "USDC"
  amount: string
  status: "pending" | "success" | "failed"
  tx_hash: string | null
  error: string | null
}

interface BatchStatus {
  batch_id: string
  status: "pending" | "awaiting_approval" | "processing" | "completed"
  total_rows: number
  processed_rows: number
  successful: number
  failed: number
  requires_approval: boolean
  approved_by: string | null
}

/** A small in-memory API shared by the batch-payment browser flow. */
class BatchPaymentApi {
  readonly batchId = "batch-891"
  executeCalls = 0

  private readonly balances: Record<UserTag, number> = {
    alice: 2_000,
    bob: 100,
    carol: 50,
  }

  private readonly rows: BatchRow[] = [
    {
      row_number: 1,
      destination: "bob",
      asset: "USDC",
      amount: "600.00",
      status: "pending",
      tx_hash: null,
      error: null,
    },
    {
      row_number: 2,
      destination: "carol",
      asset: "USDC",
      amount: "500.00",
      status: "pending",
      tx_hash: null,
      error: null,
    },
  ]

  private status: BatchStatus = {
    batch_id: this.batchId,
    status: "awaiting_approval",
    total_rows: this.rows.length,
    processed_rows: 0,
    successful: 0,
    failed: 0,
    requires_approval: true,
    approved_by: null,
  }

  private userForToken(token: string | undefined): UserTag {
    if (token === "session-alice") return "alice"
    if (token === "session-bob") return "bob"
    if (token === "session-carol") return "carol"
    throw new Error(`Unknown test session: ${token ?? "missing"}`)
  }

  private json(route: Route, body: unknown, status = 200) {
    return route.fulfill({
      status,
      contentType: "application/json",
      body: JSON.stringify(body),
    })
  }

  private executeOnce() {
    if (this.executeCalls > 1) return

    for (const row of this.rows) {
      const amount = Number(row.amount)
      this.balances.alice -= amount
      this.balances[row.destination] += amount
      row.status = "success"
      row.tx_hash = `batch-tx-${row.row_number}`
    }

    this.status = {
      ...this.status,
      status: "completed",
      processed_rows: this.rows.length,
      successful: this.rows.length,
    }
  }

  async handle(route: Route): Promise<void> {
    const request = route.request()
    const url = new URL(request.url())
    const path = url.pathname.replace(/^\/api(?=\/v1\/)/, "")
    const token = request.headers()["authorization"]?.replace(/^Bearer\s+/i, "")
    const user = this.userForToken(token)

    if (path === "/v1/batch-payments" && request.method() === "POST") {
      await this.json(route, this.status, 201)
      return
    }

    if (path === `/v1/batch-payments/${this.batchId}` && request.method() === "GET") {
      await this.json(route, this.status)
      return
    }

    if (path === `/v1/batch-payments/${this.batchId}/rows` && request.method() === "GET") {
      await this.json(route, this.rows)
      return
    }

    if (path === `/v1/batch-payments/${this.batchId}/approve` && request.method() === "POST") {
      if (user === "alice") {
        await this.json(route, { error: { message: "a second signer is required" } }, 400)
        return
      }
      this.status = { ...this.status, status: "pending", approved_by: token ?? null }
      await route.fulfill({ status: 204 })
      return
    }

    if (path === `/v1/batch-payments/${this.batchId}/execute` && request.method() === "POST") {
      this.executeCalls += 1
      this.executeOnce()
      await this.json(route, this.status)
      return
    }

    if (path === "/v1/balances" && request.method() === "GET") {
      await this.json(route, {
        balances: [{ asset: "USDC", available: this.balances[user].toFixed(2), held: "0.00" }],
      })
      return
    }

    if (path.startsWith("/v1/transactions") && request.method() === "GET") {
      await this.json(route, { transactions: [], next_cursor: null })
      return
    }

    await this.json(route, { error: { message: `Unhandled test API route: ${path}` } }, 404)
  }
}

/** Persist a fake Freighter connection and session before app code runs. */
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

function metric(page: Page, label: string, value: string) {
  return page.getByText(label, { exact: true }).locator("..").getByText(value, { exact: true })
}

async function balanceFor(page: Page, token: string): Promise<string> {
  return page.evaluate(async (session) => {
    const response = await fetch("/api/v1/balances", {
      headers: { Authorization: `Bearer ${session}` },
    })
    const body = (await response.json()) as { balances: Array<{ available: string }> }
    return body.balances[0]?.available ?? "0.00"
  }, token)
}

test("#891 uploads, approves and executes a batch without paying recipients twice", async ({ page }) => {
  const api = new BatchPaymentApi()
  await installTestAccount(
    page,
    "GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5",
    "session-alice"
  )
  await page.route("**/v1/**", (route) => api.handle(route))

  await page.goto("/batch")
  await expect(page.getByRole("heading", { name: "Batch Payments" })).toBeVisible()

  const fileInput = page.locator('input[type="file"]')
  await fileInput.setInputFiles(resolve(__dirname, "fixtures/batch-payments.csv"))

  await expect(metric(page, "Total Rows", "3")).toBeVisible()
  await expect(metric(page, "Valid Rows", "2")).toBeVisible()
  await expect(metric(page, "Invalid Rows", "1")).toBeVisible()
  await expect(page.getByText("Invalid recipient address or handle", { exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: "Upload & Prepare Batch" })).toBeDisabled()

  // The invalid row is corrected before upload; the two valid rows total more
  // than the approval threshold, so the second-signer path is exercised.
  await fileInput.setInputFiles({
    name: "batch-payments-fixed.csv",
    mimeType: "text/csv",
    buffer: Buffer.from([
      "destination,asset,amount,memo",
      "bob,USDC,600.00,first-recipient",
      "carol,USDC,500.00,second-recipient",
    ].join("\n")),
  })

  await expect(metric(page, "Total Rows", "2")).toBeVisible()
  await expect(metric(page, "Valid Rows", "2")).toBeVisible()
  await expect(metric(page, "Invalid Rows", "0")).toBeVisible()
  await expect(page.getByText("Threshold Exceeded:", { exact: false })).toBeVisible()

  await page.getByRole("button", { name: "Upload & Prepare Batch" }).click()
  await expect(page.getByText(/Batch created successfully \(2 rows\)/)).toBeVisible()
  await expect(page.getByText("awaiting_approval", { exact: true })).toBeVisible()

  // Approval is made by a distinct account, as required by the batch API.
  await page.evaluate(() => localStorage.setItem("engipay-token", "session-bob"))
  await page.getByRole("button", { name: "Authorize as 2nd Signer" }).click()
  await expect(page.getByText("Batch approved by second signer! Ready for execution.")).toBeVisible()
  await expect(page.getByText("pending", { exact: true })).toBeVisible()

  await page.evaluate(() => localStorage.setItem("engipay-token", "session-alice"))
  await page.getByRole("button", { name: "Execute Next 2 Row(s)" }).click()
  await expect(page.getByText("Execution finished. Successful: 2, Failed: 0")).toBeVisible()
  await expect(page.getByText("completed", { exact: true })).toBeVisible()
  await expect(page.getByText("Success", { exact: true })).toHaveCount(2)
  expect(api.executeCalls).toBe(1)

  const balancesAfterFirstExecution = {
    bob: await balanceFor(page, "session-bob"),
    carol: await balanceFor(page, "session-carol"),
  }
  expect(balancesAfterFirstExecution).toEqual({ bob: "700.00", carol: "550.00" })

  // The API still accepts a retry of the same batch, but its idempotent rows
  // must not move either recipient's balance a second time.
  const secondExecution = await page.evaluate(async (batchId) => {
    const response = await fetch(`/api/v1/batch-payments/${batchId}/execute`, {
      method: "POST",
      headers: { Authorization: "Bearer session-alice" },
    })
    return (await response.json()) as { successful: number; processed_rows: number }
  }, api.batchId)
  expect(secondExecution).toEqual({ successful: 2, processed_rows: 2 })
  expect(api.executeCalls).toBe(2)
  await expect.poll(() => balanceFor(page, "session-bob")).toBe("700.00")
  await expect.poll(() => balanceFor(page, "session-carol")).toBe("550.00")
})
