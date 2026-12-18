export type WithdrawNetwork = "stellar" | "base";

export function validateDestinationAddress(
  address: string,
  network: WithdrawNetwork
): string | null {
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

export function estimateWithdrawalFee(network: WithdrawNetwork): number {
  return network === "stellar" ? 0.01 : 0.25;
}

export function validateWithdrawalAmount(
  rawAmount: string,
  maxBalance: number,
  fee: number
): { valid: boolean; amount: number; total: number; error: string | null } {
  const amount = Number(rawAmount);
  if (!Number.isFinite(amount) || amount <= 0) {
    return { valid: false, amount: 0, total: 0, error: "Enter an amount greater than 0." };
  }
  const total = Number((amount + fee).toFixed(6));
  if (total > maxBalance) {
    return {
      valid: false,
      amount,
      total,
      error: `Amount plus fee (${total}) exceeds available balance (${maxBalance}).`,
    };
  }
  return { valid: true, amount, total, error: null };
}

export function describeWithdrawalStatus(status: string): {
  title: string;
  description: string;
} {
  const normalized = status.toLowerCase();
  if (normalized === "cooling_off") {
    return {
      title: "Cooling-off period active",
      description:
        "This withdrawal is in a security cooling-off window before funds are released.",
    };
  }
  if (normalized === "manual_review") {
    return {
      title: "Pending manual review",
      description:
        "Our compliance team is reviewing this withdrawal. You can track progress on the status page.",
    };
  }
  if (normalized === "completed") {
    return {
      title: "Withdrawal completed",
      description: "Funds have been sent to your destination wallet.",
    };
  }
  return {
    title: `Withdrawal ${status}`,
    description: "Your withdrawal request has been submitted and is being processed.",
  };
}
