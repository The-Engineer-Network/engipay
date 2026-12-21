import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  describeWithdrawalStatus,
  estimateWithdrawalFee,
  formatMinorUnits,
  getMaxWithdrawalAmount,
  validateDestinationAddress,
  validateWithdrawalAmount,
} from "./withdraw.ts";

describe("withdraw validation", () => {
  it("validates Stellar and Base destination addresses", () => {
    assert.equal(
      validateDestinationAddress("GDGVM37DFUHLLACU3QJO4BIW5OTY3E367DXYLYO45AFB5IVIQJXQ665B", "stellar"),
      null
    );
    assert.ok(validateDestinationAddress("bad-address", "stellar"));
    assert.equal(validateDestinationAddress("0x1111111111111111111111111111111111111111", "base"), null);
    assert.ok(validateDestinationAddress("0x123", "base"));
  });

  it("uses the selected network fee estimate", () => {
    assert.equal(estimateWithdrawalFee("stellar"), "0.01");
    assert.equal(estimateWithdrawalFee("base"), "0.25");
  });

  it("converts decimal amounts to exact minor units without floating point", () => {
    const check = validateWithdrawalAmount("1.25", "10.0000000", "0.01", 7, 7);
    assert.deepEqual(
      { valid: check.valid, amount: check.amountMinor, fee: check.feeMinor, total: check.totalMinor },
      { valid: true, amount: 12_500_000, fee: 100_000, total: 12_600_000 }
    );
    assert.equal(formatMinorUnits(12_600_000, 7), "1.2600000");
  });

  it("rejects an amount whose principal plus fee exceeds the live balance", () => {
    const check = validateWithdrawalAmount("10", "10.0000000", "0.01", 7, 7);
    assert.equal(check.valid, false);
    assert.match(check.error ?? "", /exceeds available balance/);
  });

  it("rejects precision that the selected network cannot represent", () => {
    const check = validateWithdrawalAmount("1.0000001", "10.0000000", "0.25", 7, 6);
    assert.equal(check.valid, false);
  });

  it("calculates Max from the live balance less the fee", () => {
    assert.equal(getMaxWithdrawalAmount("10.0000000", "0.25", 7, 6), "9.7500000");
  });

  it("explains each successful API status", () => {
    assert.match(describeWithdrawalStatus("pending_broadcast").title, /submitted/i);
    assert.match(describeWithdrawalStatus("cooling_off").description, /cooling-off/i);
    assert.match(describeWithdrawalStatus("manual_review").description, /manual review/i);
    assert.match(describeWithdrawalStatus("completed").title, /completed/i);
  });
});
