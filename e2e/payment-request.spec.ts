import { expect, test } from "@playwright/test"

/**
 * E2E: create a payment request and pay it
 *
 * Tests the merchant flow for payment requests end-to-end. Merchants create
 * payment requests, customers pay them, and merchants see the payment reflected.
 *
 * Coverage:
 * - Merchant creates a payment request
 * - Customer opens the pay page and pays it
 * - Merchant sees the request marked as paid
 * - Partial payment is handled correctly
 * - Expired requests cannot be paid
 */

test.describe("Payment requests (merchant flow)", () => {
  /**
   * Full payment request flow: create, pay, verify.
   * TODO: Requires backend API for payment requests and seeding mechanism.
   * Tests are skipped until the merchant flow is implemented.
   */
  test.skip("create a payment request and pay it in full", async ({ browser }) => {
    // Create two contexts: one for merchant, one for customer
    const merchantContext = await browser.newContext()
    const customerContext = await browser.newContext()
    
    const merchantPage = await merchantContext.newPage()
    const customerPage = await customerContext.newPage()
    
    try {
      // Seed merchant and customer with balances
      const merchant = { tag: "@merchant", balance: 0 }
      const customer = { tag: "@customer", balance: 100_00 } // 100.00 USDC
      
      // ── Merchant creates a payment request ─────────────────────────
      await merchantPage.goto("/dashboard")
      // TODO: Mock wallet connection for merchant
      
      // Navigate to create payment request
      await merchantPage.goto("/request")
      
      // Fill in request details
      await merchantPage.getByLabel("Amount").fill("50")
      await merchantPage.getByRole("combobox", { name: "Asset" }).selectOption("USDC")
      await merchantPage.getByLabel("Description").fill("Invoice #001")
      
      // Create request
      await merchantPage.getByRole("button", { name: "Create request" }).click()
      
      // Wait for request to be created and get the payment URL
      await expect(merchantPage.getByText("Request created")).toBeVisible()
      const paymentLink = await merchantPage.getByTestId("payment-link").textContent()
      expect(paymentLink).toMatch(/\/pay\/[a-zA-Z0-9]+/)
      
      // ── Customer pays the request ──────────────────────────────────
      await customerPage.goto(paymentLink!)
      // TODO: Mock wallet connection for customer
      
      // Verify request details are displayed
      await expect(customerPage.getByTestId("request-amount")).toHaveText("50.00")
      await expect(customerPage.getByTestId("request-asset")).toHaveText("USDC")
      await expect(customerPage.getByTestId("request-description")).toHaveText("Invoice #001")
      
      // Pay the request
      await customerPage.getByRole("button", { name: "Pay" }).click()
      
      // Wait for payment confirmation
      await expect(customerPage.getByText("Payment successful")).toBeVisible()
      
      // Check customer's balance (should be 50 USDC)
      await customerPage.goto("/dashboard")
      await expect(customerPage.getByTestId("balance-usdc")).toHaveText("50.00")
      
      // ── Merchant sees the payment ──────────────────────────────────
      await merchantPage.goto("/requests")
      
      // Request should be marked as paid
      await expect(merchantPage.getByTestId(`request-status-${paymentLink}`)).toHaveText("Paid")
      
      // Merchant's balance should increase
      await merchantPage.goto("/dashboard")
      await expect(merchantPage.getByTestId("balance-usdc")).toHaveText("50.00")
      
      // Activity feed shows incoming payment
      await expect(merchantPage.getByTestId("activity-feed"))
        .toContainText(`Received 50.00 USDC for Invoice #001`)
    } finally {
      await merchantContext.close()
      await customerContext.close()
    }
  })

  test.skip("handle partial payment correctly", async ({ browser }) => {
    const merchantContext = await browser.newContext()
    const customerContext = await browser.newContext()
    
    const merchantPage = await merchantContext.newPage()
    const customerPage = await customerContext.newPage()
    
    try {
      const merchant = { tag: "@merchant", balance: 0 }
      const customer = { tag: "@customer", balance: 100_00 }
      
      // ── Create request for 50 USDC ─────────────────────────────────
      await merchantPage.goto("/request")
      await merchantPage.getByLabel("Amount").fill("50")
      await merchantPage.getByRole("combobox", { name: "Asset" }).selectOption("USDC")
      
      // Allow partial payments
      await merchantPage.getByLabel("Allow partial payments").check()
      
      await merchantPage.getByRole("button", { name: "Create request" }).click()
      const paymentLink = await merchantPage.getByTestId("payment-link").textContent()
      
      // ── Customer pays only 30 USDC ─────────────────────────────────
      await customerPage.goto(paymentLink!)
      
      // Override amount to pay partially
      await customerPage.getByLabel("Amount to pay").fill("30")
      await customerPage.getByRole("button", { name: "Pay" }).click()
      
      await expect(customerPage.getByText("Payment successful")).toBeVisible()
      
      // ── Merchant sees partial payment ──────────────────────────────
      await merchantPage.goto("/requests")
      
      // Request should show partial payment status
      await expect(merchantPage.getByTestId(`request-status-${paymentLink}`))
        .toHaveText("Partially paid: 30.00 / 50.00")
      
      // Merchant's balance should show 30 USDC
      await merchantPage.goto("/dashboard")
      await expect(merchantPage.getByTestId("balance-usdc")).toHaveText("30.00")
    } finally {
      await merchantContext.close()
      await customerContext.close()
    }
  })

  test.skip("reject payment for expired request", async ({ browser }) => {
    const merchantContext = await browser.newContext()
    const customerContext = await browser.newContext()
    
    const merchantPage = await merchantContext.newPage()
    const customerPage = await customerContext.newPage()
    
    try {
      const merchant = { tag: "@merchant", balance: 0 }
      const customer = { tag: "@customer", balance: 100_00 }
      
      // ── Create request with short expiry ───────────────────────────
      await merchantPage.goto("/request")
      await merchantPage.getByLabel("Amount").fill("50")
      await merchantPage.getByRole("combobox", { name: "Asset" }).selectOption("USDC")
      
      // Set expiry to 1 second (for testing purposes)
      await merchantPage.getByLabel("Expires in").fill("1")
      await merchantPage.getByRole("combobox", { name: "Time unit" }).selectOption("seconds")
      
      await merchantPage.getByRole("button", { name: "Create request" }).click()
      const paymentLink = await merchantPage.getByTestId("payment-link").textContent()
      
      // ── Wait for request to expire ─────────────────────────────────
      await customerPage.waitForTimeout(2000) // Wait 2 seconds
      
      // ── Customer tries to pay expired request ──────────────────────
      await customerPage.goto(paymentLink!)
      
      // Should show expired message
      await expect(customerPage.getByText(/request.*expired/i)).toBeVisible()
      
      // Pay button should be disabled or hidden
      const payButton = customerPage.getByRole("button", { name: "Pay" })
      await expect(payButton).toBeDisabled()
      
      // ── Verify no balance changes ──────────────────────────────────
      await customerPage.goto("/dashboard")
      await expect(customerPage.getByTestId("balance-usdc")).toHaveText("100.00")
      
      await merchantPage.goto("/dashboard")
      await expect(merchantPage.getByTestId("balance-usdc")).toHaveText("0.00")
    } finally {
      await merchantContext.close()
      await customerContext.close()
    }
  })
})
