import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  describeWithdrawalStatus,
  estimateWithdrawalFee,
  validateDestinationAddress,
  validateWithdrawalAmount,
} from "./withdraw.ts";

describe("withdraw helpers", () => {
  it("validates Stellar and Base destination addresses", () => {
    assert.equal(
      validateDestinationAddress(
        "GDGVM37DFUHLLACU3QJO4BIW5OTY3E367DXYLYO45AFB5IVIQJXQ665B",
        "stellar"
      ),
      null
    );
    assert.ok(validateDestinationAddress("bad-address", "stellar"));
    assert.equal(
      validateDestinationAddress("0x1111111111111111111111111111111111111111", "base"),
      null
    );
    assert.ok(validateDestinationAddress("0x123", "base"));
  });

  it("validates amount + fee against available balance", () => {
    const fee = estimateWithdrawalFee("stellar");
    const ok = validateWithdrawalAmount("10", 100, fee);
    assert.equal(ok.valid, true);
    assert.equal(ok.total, 10.01);

    const tooHigh = validateWithdrawalAmount("100", 100, fee);
    assert.equal(tooHigh.valid, false);
  });

  it("describes cooling_off, manual_review, and completed states", () => {
    assert.match(describeWithdrawalStatus("cooling_off").title, /Cooling-off/i);
    assert.match(describeWithdrawalStatus("manual_review").title, /manual review/i);
    assert.match(describeWithdrawalStatus("completed").title, /completed/i);
  });
});
