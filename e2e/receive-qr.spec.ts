import { expect, test } from "@playwright/test"
import { mockConnectedStellarWallet } from "./helpers/mock-stellar-wallet"

/**
 * SEP-7 receive QR end-to-end test.
 *
 * Mocks a connected Stellar (Freighter) wallet and verifies that the Receive
 * page renders a QR code whose web+stellar:pay URI carries the connected
 * address and the requested amount. The "Copy link" control copies that exact
 * URI, so reading the clipboard asserts what the QR encodes without needing a
 * real wallet or camera.
 */

/** A known-valid Stellar public key (G…) used as the connected account. */
const MOCK_ADDRESS = "GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5"
const TEST_AMOUNT = "50.00"

test("receive renders a SEP-7 code with the connected Stellar address and amount", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  await mockConnectedStellarWallet(page, MOCK_ADDRESS)

  await page.goto("/receive")

  // With a Stellar wallet connected and no EVM wallet, the Receive page
  // defaults to the Stellar network.
  const stellarTab = page.getByRole("tab", { name: /Stellar/i })
  await expect(stellarTab).toHaveAttribute("aria-selected", "true")

  // Enter an amount so the URI includes it.
  await page.getByLabel("Amount (optional)").fill(TEST_AMOUNT)

  // The QR code is rendered from the same payment URI we assert below.
  const qrCode = page.getByAltText("Receive QR code")
  await expect(qrCode).toBeVisible()

  // "Copy link" copies the exact URI encoded in the QR code.
  await page.getByRole("button", { name: /Copy link/i }).click()

  const uri = await page.evaluate(() => navigator.clipboard.readText())

  expect(uri, "payment URI scheme").toMatch(/^web\+stellar:pay\?/)
  expect(uri, "destination in QR URI").toContain(`destination=${MOCK_ADDRESS}`)
  expect(uri, "amount in QR URI").toContain(`amount=${TEST_AMOUNT}`)
})