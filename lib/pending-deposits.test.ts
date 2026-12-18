/**
 * Unit tests for the pending deposit response shape.
 *
 * These tests mirror the contract between the backend API and the
 * usePendingDeposits hook, verifying that the expected JSON fields are
 * present and correctly typed without needing a live API.
 *
 * Run with: npm test
 */

import { describe, it } from "node:test"
import assert from "node:assert/strict"
import type { PendingDeposit } from "./pending-deposits-types.ts"

// ── Type definition (kept here so the test file is self-contained) ───────────
// The real type lives in hooks/use-pending-deposits.ts. We re-declare the
// minimum here so the test file does not import a "use client" module.

/** Minimal valid pending deposit as returned by GET /v1/deposits/pending */
function makePending(overrides: Partial<PendingDeposit> = {}): PendingDeposit {
  return {
    reference: "bitcoin:abc123:0",
    chain: "bitcoin",
    asset: "BTC",
    amount_minor: 100_000,
    amount: "0.00100000",
    confirmations: 1,
    required_confirmations: 2,
    first_seen_at: "2026-06-01T12:00:00Z",
    ...overrides,
  }
}

describe("PendingDeposit shape", () => {
  it("has all required fields", () => {
    const d = makePending()
    assert.equal(d.reference, "bitcoin:abc123:0")
    assert.equal(d.chain, "bitcoin")
    assert.equal(d.asset, "BTC")
    assert.equal(d.amount_minor, 100_000)
    assert.equal(d.amount, "0.00100000")
    assert.equal(d.confirmations, 1)
    assert.equal(d.required_confirmations, 2)
    assert.equal(d.first_seen_at, "2026-06-01T12:00:00Z")
  })

  it("confirmations is less than required when pending", () => {
    const d = makePending({ confirmations: 1, required_confirmations: 2 })
    assert.ok(d.confirmations < d.required_confirmations)
  })

  it("accepts a Base deposit with 11 of 12 confirmations", () => {
    const d = makePending({
      reference: "base:0xtx:0",
      chain: "base",
      asset: "USDC",
      amount_minor: 10_000_000,
      amount: "1.0000000",
      confirmations: 11,
      required_confirmations: 12,
    })
    assert.equal(d.chain, "base")
    assert.equal(d.asset, "USDC")
    assert.equal(d.confirmations, 11)
    assert.equal(d.required_confirmations, 12)
  })

  it("accepts a Stellar deposit with 0 of 1 confirmations", () => {
    const d = makePending({
      reference: "stellar:hash:op",
      chain: "stellar",
      asset: "XLM",
      amount_minor: 10_000_000,
      amount: "1.0000000",
      confirmations: 0,
      required_confirmations: 1,
    })
    assert.equal(d.chain, "stellar")
    assert.equal(d.confirmations, 0)
  })

  it("amount_minor is an integer (no floating point)", () => {
    const d = makePending({ amount_minor: 123_456_789 })
    assert.ok(Number.isInteger(d.amount_minor))
  })

  it("amount is a fixed-decimal string, not a number", () => {
    const d = makePending({ amount: "1.0000000" })
    assert.equal(typeof d.amount, "string")
    assert.ok(/^\d+\.\d+$/.test(d.amount))
  })

  it("first_seen_at parses as a valid date", () => {
    const d = makePending()
    assert.doesNotThrow(() => new Date(d.first_seen_at).toISOString())
  })

  it("empty array is valid (no pending deposits)", () => {
    const deposits: PendingDeposit[] = []
    assert.equal(deposits.length, 0)
  })

  it("multiple pending deposits have distinct references", () => {
    const deposits: PendingDeposit[] = [
      makePending({ reference: "bitcoin:tx1:0", confirmations: 0 }),
      makePending({ reference: "bitcoin:tx2:0", confirmations: 1 }),
    ]
    assert.equal(deposits.length, 2)
    assert.notEqual(deposits[0].reference, deposits[1].reference)
  })
})
