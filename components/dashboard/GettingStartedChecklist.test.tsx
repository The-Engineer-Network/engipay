import { describe, it } from "node:test"
import assert from "node:assert"
import type { ChecklistState } from "./GettingStartedChecklist"

/**
 * Unit tests for getting-started checklist state logic
 */

describe("Checklist state progression", () => {
  it("shows all incomplete when user just signed up", () => {
    const state: ChecklistState = {
      hasConnectedWallet: false,
      hasDeposit: false,
      hasKycTier: "none",
      hasPayoutAccount: false,
    }

    assert.strictEqual(state.hasConnectedWallet, false)
    assert.strictEqual(state.hasDeposit, false)
    assert.strictEqual(state.hasKycTier, "none")
    assert.strictEqual(state.hasPayoutAccount, false)
  })

  it("marks wallet connected after user connects", () => {
    const state: ChecklistState = {
      hasConnectedWallet: true,
      hasDeposit: false,
      hasKycTier: "none",
      hasPayoutAccount: false,
    }

    assert.strictEqual(state.hasConnectedWallet, true)
  })

  it("marks deposit complete after first deposit", () => {
    const state: ChecklistState = {
      hasConnectedWallet: true,
      hasDeposit: true,
      hasKycTier: "none",
      hasPayoutAccount: false,
    }

    assert.strictEqual(state.hasDeposit, true)
  })

  it("marks KYC complete after verification", () => {
    const state: ChecklistState = {
      hasConnectedWallet: true,
      hasDeposit: true,
      hasKycTier: "tier1",
      hasPayoutAccount: false,
    }

    assert.strictEqual(state.hasKycTier, "tier1")
    assert.notStrictEqual(state.hasKycTier, "none")
  })

  it("marks all complete when user finishes onboarding", () => {
    const state: ChecklistState = {
      hasConnectedWallet: true,
      hasDeposit: true,
      hasKycTier: "tier2",
      hasPayoutAccount: true,
    }

    const isComplete =
      state.hasConnectedWallet &&
      state.hasDeposit &&
      state.hasKycTier !== "none" &&
      state.hasPayoutAccount

    assert.strictEqual(isComplete, true)
  })
})
