/**
 * Unit tests for Naira on/off ramp via SEP-24 anchor (#514).
 */
import { describe, it } from "node:test"
import assert from "node:assert/strict"

import {
  isValidNuban,
  isValidBankCode,
  getBankByCode,
  getSep24StatusLabel,
  isSep24Terminal,
  isSep24Success,
  SUPPORTED_NIGERIAN_BANKS,
  isSep24Continuable,
  getAnchorTransactionResumeUrl,
  getAnchorTransactionStatusLabel,
  getAnchorTransactionDirectionLabel,
  formatAnchorTransactionAmount,
  type AnchorTransaction,
} from "./naira-ramp.ts"

describe("Naira Anchor Ramp - Bank Validation", () => {
  it("validates 10-digit NUBAN numbers", () => {
    assert.ok(isValidNuban("0123456789"))
    assert.ok(isValidNuban("2081234567"))
  })

  it("rejects non-10-digit or non-numeric account numbers", () => {
    assert.equal(isValidNuban("12345"), false)
    assert.equal(isValidNuban("12345678901"), false)
    assert.equal(isValidNuban("012345678a"), false)
    assert.equal(isValidNuban(""), false)
  })

  it("validates known Nigerian bank codes", () => {
    assert.ok(isValidBankCode("044")) // Access
    assert.ok(isValidBankCode("058")) // GTBank
    assert.ok(isValidBankCode("057")) // Zenith
    assert.ok(isValidBankCode("090267")) // Kuda
    assert.equal(isValidBankCode("999999"), false)
    assert.equal(isValidBankCode(""), false)
  })

  it("has a non-empty supported banks list", () => {
    assert.ok(SUPPORTED_NIGERIAN_BANKS.length >= 8)
  })

  it("looks a bank up by its code", () => {
    assert.equal(getBankByCode("058")?.name, "Guaranty Trust Bank (GTBank)")
    assert.equal(getBankByCode("999999"), undefined)
    assert.equal(getBankByCode(""), undefined)
  })
})

describe("Naira Anchor Ramp - SEP-24 Status Mapping", () => {
  it("correctly flags terminal and success states", () => {
    const completed = getSep24StatusLabel("completed")
    assert.equal(completed.isTerminal, true)
    assert.equal(completed.isSuccess, true)

    const error = getSep24StatusLabel("error")
    assert.equal(error.isTerminal, true)
    assert.equal(error.isSuccess, false)

    const expired = getSep24StatusLabel("expired")
    assert.equal(expired.isTerminal, true)
    assert.equal(expired.isSuccess, false)

    const pending = getSep24StatusLabel("pending_external")
    assert.equal(pending.isTerminal, false)
    assert.equal(pending.isSuccess, false)
  })

  it("reports terminal states the same way the label does", () => {
    assert.equal(isSep24Terminal("completed"), true)
    assert.equal(isSep24Terminal("expired"), true)
    assert.equal(isSep24Terminal("error"), true)
    assert.equal(isSep24Terminal("pending_anchor"), false)
    assert.equal(isSep24Terminal("incomplete"), false)
  })

  it("reports success only for a settled transaction", () => {
    assert.equal(isSep24Success("completed"), true)
    assert.equal(isSep24Success("expired"), false)
    assert.equal(isSep24Success("error"), false)
    assert.equal(isSep24Success("pending_anchor"), false)
  })
})

const ALL_STATUSES = [
  "incomplete",
  "pending_user_transfer_start",
  "pending_anchor",
  "pending_stellar",
  "pending_external",
  "pending_user",
  "completed",
  "expired",
  "error",
] as const

function makeTransaction(overrides: Partial<AnchorTransaction> = {}): AnchorTransaction {
  return {
    id: "tx-1",
    kind: "withdrawal",
    status: "pending_anchor",
    amount: "5000",
    asset: "NGN",
    startedAt: "2024-01-01T00:00:00Z",
    updatedAt: "2024-01-01T00:00:00Z",
    ...overrides,
  }
}

describe("Naira Anchor Ramp - Anchor Transaction History Helpers", () => {
  it("provides a non-empty label for every SEP-24 status", () => {
    for (const status of ALL_STATUSES) {
      const label = getAnchorTransactionStatusLabel(status)
      assert.equal(typeof label, "string")
      assert.ok(label.length > 0, `expected a label for status ${status}`)
    }
  })

  it("marks only non-terminal statuses as continuable", () => {
    const continuable = ALL_STATUSES.filter((status) => isSep24Continuable(status))
    assert.deepEqual(continuable, [
      "incomplete",
      "pending_user_transfer_start",
      "pending_anchor",
      "pending_stellar",
      "pending_external",
      "pending_user",
    ])
  })

  it("marks terminal statuses as not continuable", () => {
    assert.equal(isSep24Continuable("completed"), false)
    assert.equal(isSep24Continuable("expired"), false)
    assert.equal(isSep24Continuable("error"), false)
  })

  it("builds a resume link for a pending withdrawal", () => {
    const tx = makeTransaction({ kind: "withdrawal", status: "pending_user_transfer_start" })
    assert.equal(isSep24Continuable(tx.status), true)
    const url = getAnchorTransactionResumeUrl(tx)
    assert.ok(url, "expected a resume url for a pending withdrawal")
    assert.ok(url!.includes(tx.id), "expected resume url to reference the transaction id")
  })

  it("returns no resume link for terminal transactions", () => {
    for (const status of ["completed", "expired", "error"] as const) {
      const tx = makeTransaction({ status })
      assert.equal(getAnchorTransactionResumeUrl(tx), null)
    }
  })

  it("labels deposit and withdrawal directions", () => {
    assert.notEqual(
      getAnchorTransactionDirectionLabel("deposit"),
      getAnchorTransactionDirectionLabel("withdrawal"),
    )
    assert.ok(getAnchorTransactionDirectionLabel("deposit").length > 0)
    assert.ok(getAnchorTransactionDirectionLabel("withdrawal").length > 0)
  })

  it("formats transaction amounts with the asset", () => {
    const tx = makeTransaction({ amount: "5000", asset: "NGN" })
    const formatted = formatAnchorTransactionAmount(tx)
    assert.ok(formatted.includes("5,000") || formatted.includes("5000"))
    assert.ok(formatted.includes("NGN"))
  })
})
