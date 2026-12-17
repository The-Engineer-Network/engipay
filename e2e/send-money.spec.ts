import { expect, test } from "@playwright/test"

/**
 * E2E: send money to another EngiPay user
 *
 * Tests internal transfers between EngiPay users by tag. These transfers move
 * real balances in the double-entry ledger and must work end-to-end.
 *
 * Coverage:
 * - Send from one user to another by tag
 * - Both balances update correctly
 * - Both activity feeds show the transaction
 * - Insufficient balance is rejected
 * - Unknown recipient is rejected
 */

test.describe("Send money to another EngiPay user", () => {
  /**
   * Seed two users with balances.
   * TODO: This requires a seeding API or database fixture. For now, this test
   * documents the expected flow. Implementation will add the actual seeding
   * mechanism when the backend ledger API is complete.
   */
  test.skip("send USDC from one user to another by tag", async ({ page }) => {
    // Seed user alice with 100 USDC and bob with 50 USDC
    const alice = { tag: "@alice", balance: 100_00 } // 100.00 USDC in minor units
    const bob = { tag: "@bob", balance: 50_00 } // 50.00 USDC

    // Connect as alice
    await page.goto("/dashboard")
    // TODO: Mock wallet connection for alice
    
    // Navigate to send page
    await page.goto("/send")
    
    // Enter recipient tag
    await page.getByLabel("Recipient").fill(bob.tag)
    
    // Enter amount (25 USDC)
    await page.getByLabel("Amount").fill("25")
    
    // Select asset (USDC)
    await page.getByRole("combobox", { name: "Asset" }).selectOption("USDC")
    
    // Submit transfer
    await page.getByRole("button", { name: "Send" }).click()
    
    // Wait for confirmation
    await expect(page.getByText("Transfer successful")).toBeVisible()
    
    // Check alice's balance (should be 75 USDC)
    await page.goto("/dashboard")
    await expect(page.getByTestId("balance-usdc")).toHaveText("75.00")
    
    // Check alice's activity feed shows the outgoing transfer
    await expect(page.getByTestId("activity-feed")).toContainText(`Sent 25.00 USDC to ${bob.tag}`)
    
    // Switch to bob's account
    // TODO: Mock wallet connection for bob
    
    // Check bob's balance (should be 75 USDC)
    await expect(page.getByTestId("balance-usdc")).toHaveText("75.00")
    
    // Check bob's activity feed shows the incoming transfer
    await expect(page.getByTestId("activity-feed")).toContainText(`Received 25.00 USDC from ${alice.tag}`)
  })

  test.skip("reject transfer with insufficient balance", async ({ page }) => {
    const alice = { tag: "@alice", balance: 10_00 } // 10.00 USDC
    const bob = { tag: "@bob", balance: 50_00 }

    // Connect as alice
    await page.goto("/dashboard")
    // TODO: Mock wallet connection
    
    await page.goto("/send")
    
    // Try to send more than balance
    await page.getByLabel("Recipient").fill(bob.tag)
    await page.getByLabel("Amount").fill("25")
    await page.getByRole("combobox", { name: "Asset" }).selectOption("USDC")
    await page.getByRole("button", { name: "Send" }).click()
    
    // Should show error
    await expect(page.getByText(/insufficient.*balance/i)).toBeVisible()
    
    // Balance should be unchanged
    await page.goto("/dashboard")
    await expect(page.getByTestId("balance-usdc")).toHaveText("10.00")
  })

  test.skip("reject transfer to unknown recipient", async ({ page }) => {
    const alice = { tag: "@alice", balance: 100_00 }
    const unknownTag = "@nonexistent"

    // Connect as alice
    await page.goto("/dashboard")
    // TODO: Mock wallet connection
    
    await page.goto("/send")
    
    // Try to send to unknown tag
    await page.getByLabel("Recipient").fill(unknownTag)
    await page.getByLabel("Amount").fill("25")
    await page.getByRole("combobox", { name: "Asset" }).selectOption("USDC")
    await page.getByRole("button", { name: "Send" }).click()
    
    // Should show error
    await expect(page.getByText(/recipient.*not found/i)).toBeVisible()
    
    // Balance should be unchanged
    await page.goto("/dashboard")
    await expect(page.getByTestId("balance-usdc")).toHaveText("100.00")
  })
})
