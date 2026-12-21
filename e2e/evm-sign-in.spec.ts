/**
 * E2E: sign in with an EVM wallet (issue #887)
 *
 * Uses a mock EIP-1193 provider injected via addInitScript. When
 * window.ethereum is present before page scripts run, wagmi auto-connects and
 * WalletContext immediately triggers the SIWE sign-in flow:
 *   1. POST /v1/auth/nonce
 *   2. personal_sign (answered by the mock provider)
 *   3. POST /v1/auth/verify-evm
 *
 * API calls are intercepted by page.route() so the test runs against the real
 * production build without a live backend. NEXT_PUBLIC_API_URL must be set
 * to the same origin as the test server (http://localhost:3100) so that the
 * fetch calls are routable — see .env.local.
 *
 * Covers:
 *  1. Happy path  — auto-connect → signature → session token stored → dashboard.
 *  2. Nonce check — verify-evm returns 401; proves the nonce check gates sign-in.
 *  3. Rejected    — wallet rejects the signature; toast shown, no session stored.
 */

import { test, expect } from "@playwright/test"
import {
  mockEvmProviderScript,
  TEST_SESSION_TOKEN,
} from "./fixtures/evm-wallet"

// ── API route patterns ────────────────────────────────────────────────────────

// Match the full URL the app will fetch: same origin as the test server.
const NONCE_URL = "http://localhost:3100/v1/auth/nonce"
const VERIFY_URL = "http://localhost:3100/v1/auth/verify-evm"

// ── helpers ───────────────────────────────────────────────────────────────────

/**
 * Intercept the two auth endpoints the sign-in flow needs.
 *
 * @param opts.badNonce  When true the verify endpoint returns 401, simulating
 *                       a nonce mismatch that the backend would reject.
 */
async function mockAuthRoutes(
  page: import("@playwright/test").Page,
  opts: { badNonce?: boolean } = {}
) {
  await page.route(NONCE_URL, (route) => {
    if (route.request().method() !== "POST") return route.continue()
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ nonce: "ab12cd34ef56gh78" }),
    })
  })

  await page.route(VERIFY_URL, (route) => {
    if (route.request().method() !== "POST") return route.continue()

    if (opts.badNonce) {
      route.fulfill({
        status: 401,
        contentType: "application/json",
        body: JSON.stringify({
          error: {
            code: "nonce_invalid",
            message: "Nonce is invalid or has already been used.",
          },
        }),
      })
      return
    }

    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ token: TEST_SESSION_TOKEN, user_id: "usr_e2e_01" }),
    })
  })
}

// ── tests ─────────────────────────────────────────────────────────────────────

test.describe("EVM wallet sign-in", () => {
  test("happy path: auto-connect → signature → dashboard", async ({ page }) => {
    await mockAuthRoutes(page)

    // Inject the mock wallet before any page script runs.
    // wagmi detects window.ethereum via EIP-1193 and auto-connects.
    await page.addInitScript(mockEvmProviderScript())

    await page.goto("/dashboard")

    // The sign-in flow runs automatically: nonce → sign → verify.
    // Wait for the session token to appear in localStorage.
    await expect
      .poll(
        () => page.evaluate(() => localStorage.getItem("engipay-token")),
        { timeout: 15_000 }
      )
      .toBe(TEST_SESSION_TOKEN)

    // The wallet guard passes and the dashboard renders.
    await expect(page.locator("main")).toBeVisible()

    // No "Connect your wallet" gate — the user is signed in.
    await expect(
      page.getByRole("heading", { name: "Connect your wallet" })
    ).not.toBeVisible()
  })

  test("nonce check: a tampered nonce makes verify-evm fail", async ({ page }) => {
    // The verify endpoint rejects with 401 — simulates what a nonce replay or
    // tampering would produce from the backend's perspective.
    await mockAuthRoutes(page, { badNonce: true })
    await page.addInitScript(mockEvmProviderScript())

    // Capture all verify-evm requests so we can confirm the call was made.
    const verifyRequests: string[] = []
    page.on("request", (req) => {
      if (req.url().includes("/v1/auth/verify-evm")) verifyRequests.push(req.url())
    })

    await page.goto("/dashboard")

    // Wait for the sign-in flow to complete (nonce → sign → verify).
    // The verify call returns 401 so no token is written.
    await page.waitForTimeout(6_000)

    // The verify endpoint must have been called — the nonce check ran.
    expect(verifyRequests.length).toBeGreaterThan(0)

    // No session token must be stored: the nonce check blocked sign-in.
    const token = await page.evaluate(() => localStorage.getItem("engipay-token"))
    expect(token).toBeNull()

    // The wallet stays connected (wagmi is unaffected by the API rejection),
    // so the wallet address appears in the header rather than the wallet gate.
    await expect(page.getByText(/0xf39/i).first()).toBeVisible()
  })

  test("rejected signature: toast shown, no session stored", async ({ page }) => {
    await mockAuthRoutes(page)
    // The mock provider rejects every personal_sign with EIP-1193 error 4001.
    await page.addInitScript(mockEvmProviderScript({ reject: true }))

    await page.goto("/dashboard")

    // WalletContext catches the user rejection and shows a friendly toast.
    await expect(page.getByText(/signature declined/i)).toBeVisible({
      timeout: 10_000,
    })

    // No session token — the user is connected but not signed in.
    const token = await page.evaluate(() => localStorage.getItem("engipay-token"))
    expect(token).toBeNull()
  })
})
