import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { buildPosReceipt, classifyPosStatus } from "./pos-receipt.ts";

describe("POS receipt & status classification", () => {
  it("classifies paid, partial, and expired states", () => {
    assert.equal(
      classifyPosStatus({
        status: "paid",
        amountPaid: "25.00",
        amountRemaining: "0",
        expiresAt: "2026-12-18T12:00:00Z",
      }),
      "paid"
    );
    assert.equal(
      classifyPosStatus({
        status: "pending",
        amountPaid: "10.00",
        amountRemaining: "15.00",
        expiresAt: "2026-12-18T12:00:00Z",
        nowMs: Date.parse("2026-12-18T11:00:00Z"),
      }),
      "partial"
    );
    assert.equal(
      classifyPosStatus({
        status: "pending",
        amountPaid: "0",
        amountRemaining: "25.00",
        expiresAt: "2026-12-18T12:00:00Z",
        nowMs: Date.parse("2026-12-18T12:05:00Z"),
      }),
      "expired"
    );
  });

  it("builds printable receipt for paid and partial, non-printable for expired", () => {
    const paid = buildPosReceipt({
      requestId: "req-1",
      requestedAmount: "25.00",
      amountPaid: "25.00",
      amountRemaining: "0",
      asset: "USDC",
      status: "paid",
      expiresAt: "2026-12-18T12:00:00Z",
      settledAt: "2026-12-18T11:55:00Z",
    });
    assert.equal(paid.printable, true);
    assert.equal(paid.headline, "Payment confirmed");

    const expired = buildPosReceipt(
      {
        requestId: "req-2",
        requestedAmount: "25.00",
        amountPaid: "0",
        amountRemaining: "25.00",
        asset: "USDC",
        status: "expired",
        expiresAt: "2026-12-18T12:00:00Z",
      },
      Date.parse("2026-12-18T12:05:00Z")
    );
    assert.equal(expired.printable, false);
    assert.equal(expired.headline, "Payment request expired");
  });
});
