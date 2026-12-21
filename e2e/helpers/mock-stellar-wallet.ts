import type { Page } from "@playwright/test"

/**
 * Install a Freighter extension stub that restores a connected Stellar
 * account on load. freighter-api talks to the extension over window.postMessage,
 * so answering its requests is enough to exercise the signed-in UI without a
 * real wallet or keys.
 */
export async function mockConnectedStellarWallet(page: Page, address: string) {
  await page.addInitScript((mockAddress) => {
    // freighter-api's isConnected() trusts window.freighter when present.
    ;(window as unknown as { freighter: boolean }).freighter = true

    // The app restores a previous connection from these flags. Onboarding is
    // unrelated to the flow under test and its full-screen overlay intercepts
    // clicks, so mark it completed too.
    localStorage.setItem("engipay-stellar-connected", "true")
    localStorage.setItem("engipay-onboarding-completed", "true")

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
          response = { publicKey: mockAddress }
          break
        case "REQUEST_NETWORK_DETAILS":
          // Must match the app's configured Stellar network so the connection
          // is not rejected as a mismatch.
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
          // The library matches responses with this (misspelled) correlation id.
          messagedId: data.messageId,
          ...response,
        },
        window.location.origin
      )
    })
  }, address)
}
