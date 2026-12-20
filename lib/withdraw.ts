export type WithdrawNetwork = "stellar" | "base";

export interface WithdrawalAmountCheck {
  valid: boolean;
  amountMinor: number;
  feeMinor: number;
  totalMinor: number;
  error: string | null;
}

export function validateDestinationAddress(address: string, network: WithdrawNetwork): string | null {
  const trimmed = address.trim();
  if (!trimmed) return "Destination address is required.";
  if (network === "stellar") {
    return /^G[A-Z2-7]{55}$/.test(trimmed)
      ? null
      : "Enter a valid Stellar public key (starts with G, 56 characters).";
  }
  return /^0x[0-9a-fA-F]{40}$/.test(trimmed)
    ? null
    : "Enter a valid Base EVM address (0x followed by 40 hex characters).";
}

/**
 * Fee estimates are displayed as estimates only. The backend remains the
 * authority when it validates and places the hold for the withdrawal.
 */
export function estimateWithdrawalFee(network: WithdrawNetwork): string {
  return network === "stellar" ? "0.01" : "0.25";
}

function parseMinorUnits(value: string, decimals: number, maxFractionDigits = decimals): bigint | null {
  const trimmed = value.trim();
  const match = /^(\d+)(?:\.(\d+))?$/.exec(trimmed);
  if (!match) return null;
  const fraction = match[2] ?? "";
  if (fraction.length > maxFractionDigits || fraction.length > decimals) return null;
  const scale = 10n ** BigInt(decimals);
  const whole = BigInt(match[1]);
  const fractional = BigInt((fraction + "0".repeat(decimals)).slice(0, decimals) || "0");
  return whole * scale + fractional;
}

export function formatMinorUnits(value: number | string, decimals: number): string {
  const minor = BigInt(value);
  const scale = 10n ** BigInt(decimals);
  const whole = minor / scale;
  const fraction = (minor % scale).toString().padStart(decimals, "0");
  return decimals === 0 ? whole.toString() : `${whole}.${fraction}`;
}

export function validateWithdrawalAmount(
  rawAmount: string,
  availableBalance: string,
  fee: string,
  assetDecimals: number,
  networkDecimals: number
): WithdrawalAmountCheck {
  const amount = parseMinorUnits(rawAmount, assetDecimals, networkDecimals);
  const available = parseMinorUnits(availableBalance, assetDecimals);
  const feeMinor = parseMinorUnits(fee, assetDecimals, networkDecimals);

  if (amount === null || amount <= 0n) {
    return { valid: false, amountMinor: 0, feeMinor: 0, totalMinor: 0, error: "Enter a valid amount greater than 0 with supported precision." };
  }
  if (available === null || feeMinor === null) {
    return { valid: false, amountMinor: 0, feeMinor: 0, totalMinor: 0, error: "The balance or network fee is invalid." };
  }

  const total = amount + feeMinor;
  if (total > available) {
    return {
      valid: false,
      amountMinor: Number(amount),
      feeMinor: Number(feeMinor),
      totalMinor: Number(total),
      error: `Amount plus fee (${formatMinorUnits(total.toString(), assetDecimals)}) exceeds available balance (${availableBalance}).`,
    };
  }
  if (amount > BigInt(Number.MAX_SAFE_INTEGER) || feeMinor > BigInt(Number.MAX_SAFE_INTEGER) || total > BigInt(Number.MAX_SAFE_INTEGER)) {
    return { valid: false, amountMinor: 0, feeMinor: 0, totalMinor: 0, error: "This amount is too large to submit safely." };
  }

  return {
    valid: true,
    amountMinor: Number(amount),
    feeMinor: Number(feeMinor),
    totalMinor: Number(total),
    error: null,
  };
}

export function getMaxWithdrawalAmount(
  availableBalance: string,
  fee: string,
  assetDecimals: number,
  networkDecimals: number
): string {
  const available = parseMinorUnits(availableBalance, assetDecimals);
  const feeMinor = parseMinorUnits(fee, assetDecimals, networkDecimals);
  if (available === null || feeMinor === null || available <= feeMinor) return "0";
  const networkFactor = 10n ** BigInt(assetDecimals - networkDecimals);
  const max = ((available - feeMinor) / networkFactor) * networkFactor;
  return formatMinorUnits(max.toString(), assetDecimals);
}

export function describeWithdrawalStatus(status: string): { title: string; description: string } {
  switch (status.toLowerCase()) {
    case "cooling_off":
      return {
        title: "Cooling-off period active",
        description: "This withdrawal is in a security cooling-off window. Your funds remain held until the period ends.",
      };
    case "manual_review":
      return {
        title: "Pending manual review",
        description: "This withdrawal requires a manual review before it can be processed. You can track its status from Activity.",
      };
    case "pending_broadcast":
      return {
        title: "Withdrawal submitted",
        description: "Your withdrawal has been accepted and is waiting to be sent to the external wallet.",
      };
    case "completed":
      return {
        title: "Withdrawal completed",
        description: "The withdrawal has completed.",
      };
    default:
      return {
        title: `Withdrawal ${status}`,
        description: "Your withdrawal request has been submitted. Check Activity for the latest status.",
      };
  }
}
