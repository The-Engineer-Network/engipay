"use client";

import type { PosReceiptView } from "@/lib/pos-receipt";

export function PosReceipt({ receipt }: { receipt: PosReceiptView }) {
  return (
    <section
      aria-label="Printable POS receipt"
      className="rounded-lg border p-4 text-sm space-y-2 print:border-0"
    >
      <div className="flex items-center justify-between">
        <h2 className="text-base font-semibold">{receipt.headline}</h2>
        <span className="text-xs uppercase tracking-wide">{receipt.status}</span>
      </div>
      <div className="space-y-1">
        <div>Receipt ID: {receipt.requestId}</div>
        <div>
          Paid: {receipt.amountPaid} {receipt.asset} / {receipt.requestedAmount} {receipt.asset}
        </div>
        <div>
          Remaining: {receipt.amountRemaining} {receipt.asset}
        </div>
        <div>Timestamp: {receipt.timestamp}</div>
      </div>
      {receipt.printable && (
        <button
          type="button"
          onClick={() => window.print()}
          className="rounded border px-3 py-1.5 text-xs font-medium print:hidden"
        >
          Print receipt
        </button>
      )}
    </section>
  );
}
