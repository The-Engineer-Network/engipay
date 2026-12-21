export type PosPaymentStatus = "pending" | "partial" | "paid" | "expired";

export interface PosReceiptInput {
  requestId: string;
  requestedAmount: string;
  amountPaid: string;
  amountRemaining: string;
  asset: string;
  status: string;
  expiresAt: string;
  settledAt?: string;
}

export interface PosReceiptView {
  requestId: string;
  status: PosPaymentStatus;
  headline: string;
  requestedAmount: string;
  amountPaid: string;
  amountRemaining: string;
  asset: string;
  timestamp: string;
  printable: boolean;
}

export function classifyPosStatus(detail: {
  status: string;
  amountPaid: string;
  amountRemaining: string;
  expiresAt: string;
  nowMs?: number;
}): PosPaymentStatus {
  const normalized = detail.status.toLowerCase();
  if (normalized === "paid" || normalized === "settled" || Number(detail.amountRemaining) <= 0) {
    return "paid";
  }
  const now = detail.nowMs ?? Date.now();
  const expiresMs = Date.parse(detail.expiresAt);
  if (normalized === "expired" || (Number.isFinite(expiresMs) && now >= expiresMs)) {
    return "expired";
  }
  if (Number(detail.amountPaid) > 0) {
    return "partial";
  }
  return "pending";
}

export function buildPosReceipt(input: PosReceiptInput, nowMs?: number): PosReceiptView {
  const status = classifyPosStatus({
    status: input.status,
    amountPaid: input.amountPaid,
    amountRemaining: input.amountRemaining,
    expiresAt: input.expiresAt,
    nowMs,
  });

  const headline =
    status === "paid"
      ? "Payment confirmed"
      : status === "partial"
        ? "Partial payment received"
        : status === "expired"
          ? "Payment request expired"
          : "Awaiting payment";

  return {
    requestId: input.requestId,
    status,
    headline,
    requestedAmount: input.requestedAmount,
    amountPaid: input.amountPaid,
    amountRemaining: input.amountRemaining,
    asset: input.asset,
    timestamp: input.settledAt ?? input.expiresAt,
    printable: status === "paid" || status === "partial",
  };
}
