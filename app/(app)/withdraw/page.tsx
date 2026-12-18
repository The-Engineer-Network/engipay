"use client";

import Link from "next/link";
import { useState } from "react";
import { createWithdrawal, type WithdrawalResponse } from "@/lib/api-client";
import {
  describeWithdrawalStatus,
  estimateWithdrawalFee,
  validateDestinationAddress,
  validateWithdrawalAmount,
  type WithdrawNetwork,
} from "@/lib/withdraw";

const DEFAULT_AVAILABLE_BALANCE = 250;

export default function WithdrawPage() {
  const [asset, setAsset] = useState<"USDC" | "XLM">("USDC");
  const [network, setNetwork] = useState<WithdrawNetwork>("stellar");
  const [amount, setAmount] = useState("");
  const [destination, setDestination] = useState("");
  const [step, setStep] = useState<"form" | "confirm" | "done">("form");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<WithdrawalResponse | null>(null);
  const [idempotencyKey] = useState(() =>
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID()
      : `wd-${Date.now()}`
  );

  const fee = estimateWithdrawalFee(network);
  const amountCheck = validateWithdrawalAmount(amount, DEFAULT_AVAILABLE_BALANCE, fee);
  const addressError = validateDestinationAddress(destination, network);

  function handleMax() {
    const max = Math.max(0, Number((DEFAULT_AVAILABLE_BALANCE - fee).toFixed(6)));
    setAmount(String(max));
  }

  function handleReview(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    if (!amountCheck.valid) {
      setError(amountCheck.error);
      return;
    }
    if (addressError) {
      setError(addressError);
      return;
    }
    setStep("confirm");
  }

  async function handleConfirm() {
    setSubmitting(true);
    setError(null);
    try {
      const res = await createWithdrawal(
        {
          user_id: "me",
          amount: amountCheck.amount,
          estimated_network_fee: fee,
          destination: destination.trim(),
        },
        idempotencyKey
      );
      setResult(res);
      setStep("done");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Withdrawal failed.");
    } finally {
      setSubmitting(false);
    }
  }

  if (step === "done" && result) {
    const info = describeWithdrawalStatus(result.status);
    return (
      <main className="mx-auto max-w-lg space-y-4 p-6">
        <h1 className="text-2xl font-semibold">{info.title}</h1>
        <p className="text-sm text-muted-foreground">{info.description}</p>
        <div className="rounded-lg border p-4 text-sm space-y-1">
          <div>Withdrawal ID: {result.id}</div>
          <div>Amount: {result.amount} {asset}</div>
          <div>Estimated fee: {result.estimated_network_fee} {asset}</div>
          <div>Status: {result.status}</div>
        </div>
        <Link
          href={`/activity?withdrawal=${encodeURIComponent(result.id)}`}
          className="inline-block text-sm font-medium underline"
        >
          View withdrawal status
        </Link>
      </main>
    );
  }

  return (
    <main className="mx-auto max-w-lg space-y-6 p-6">
      <h1 className="text-2xl font-semibold">Withdraw to external wallet</h1>
      {step === "form" ? (
        <form onSubmit={handleReview} className="space-y-4">
          <div className="grid grid-cols-2 gap-3">
            <label className="block text-sm">
              Asset
              <select
                value={asset}
                onChange={(e) => setAsset(e.target.value as "USDC" | "XLM")}
                className="mt-1 w-full rounded border px-3 py-2"
              >
                <option value="USDC">USDC</option>
                <option value="XLM">XLM</option>
              </select>
            </label>
            <label className="block text-sm">
              Network
              <select
                value={network}
                onChange={(e) => setNetwork(e.target.value as WithdrawNetwork)}
                className="mt-1 w-full rounded border px-3 py-2"
              >
                <option value="stellar">Stellar</option>
                <option value="base">Base</option>
              </select>
            </label>
          </div>

          <div className="space-y-1">
            <div className="flex items-center justify-between text-sm">
              <label htmlFor="withdraw-amount">Amount ({asset})</label>
              <button type="button" onClick={handleMax} className="underline">
                Max ({DEFAULT_AVAILABLE_BALANCE} {asset})
              </button>
            </div>
            <input
              id="withdraw-amount"
              type="number"
              step="any"
              value={amount}
              onChange={(e) => setAmount(e.target.value)}
              className="w-full rounded border px-3 py-2"
              placeholder="0.00"
            />
          </div>

          <label className="block text-sm">
            Destination address
            <input
              type="text"
              value={destination}
              onChange={(e) => setDestination(e.target.value)}
              className="mt-1 w-full rounded border px-3 py-2 font-mono text-xs"
              placeholder={network === "stellar" ? "G..." : "0x..."}
            />
          </label>

          <div className="rounded border p-3 text-sm space-y-1">
            <div>Estimated fee: {fee} {asset}</div>
            <div>Total debit: {amountCheck.valid ? amountCheck.total : "—"} {asset}</div>
          </div>

          {error && <p className="text-sm text-red-600">{error}</p>}

          <button
            type="submit"
            className="w-full rounded bg-primary px-4 py-2 text-sm font-medium text-primary-foreground"
          >
            Review withdrawal
          </button>
        </form>
      ) : (
        <div className="space-y-4">
          <div className="rounded border p-4 text-sm space-y-1">
            <div>Asset: {asset} ({network})</div>
            <div>Amount: {amountCheck.amount} {asset}</div>
            <div>Fee: {fee} {asset}</div>
            <div>Total: {amountCheck.total} {asset}</div>
            <div className="break-all">Destination: {destination.trim()}</div>
          </div>
          {error && <p className="text-sm text-red-600">{error}</p>}
          <div className="flex gap-3">
            <button
              type="button"
              onClick={() => setStep("form")}
              className="flex-1 rounded border px-4 py-2 text-sm"
            >
              Back
            </button>
            <button
              type="button"
              disabled={submitting}
              onClick={() => void handleConfirm()}
              className="flex-1 rounded bg-primary px-4 py-2 text-sm font-medium text-primary-foreground"
            >
              {submitting ? "Submitting..." : "Confirm withdrawal"}
            </button>
          </div>
        </div>
      )}
    </main>
  );
}
