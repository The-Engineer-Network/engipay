"use client";

import Link from "next/link";
import { useEffect, useMemo, useState } from "react";
import {
  getWithdrawalAssets,
  getWithdrawalBalances,
  createWithdrawal,
  type WithdrawalResponse,
} from "@/lib/withdraw-api";
import {
  describeWithdrawalStatus,
  estimateWithdrawalFee,
  formatMinorUnits,
  getMaxWithdrawalAmount,
  validateDestinationAddress,
  validateWithdrawalAmount,
  type WithdrawNetwork,
} from "@/lib/withdraw";

const SUPPORTED_ASSETS = ["USDC", "XLM"] as const;

function newIdempotencyKey(): string {
  return typeof crypto !== "undefined" && "randomUUID" in crypto
    ? crypto.randomUUID()
    : `withdrawal-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export default function WithdrawPage() {
  const [assets, setAssets] = useState<Awaited<ReturnType<typeof getWithdrawalAssets>>>([]);
  const [balances, setBalances] = useState<Awaited<ReturnType<typeof getWithdrawalBalances>>>([]);
  const [asset, setAsset] = useState<(typeof SUPPORTED_ASSETS)[number]>("USDC");
  const [network, setNetwork] = useState<WithdrawNetwork>("stellar");
  const [amount, setAmount] = useState("");
  const [destination, setDestination] = useState("");
  const [step, setStep] = useState<"form" | "confirm" | "done">("form");
  const [submitting, setSubmitting] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<WithdrawalResponse | null>(null);
  const [idempotencyKey, setIdempotencyKey] = useState(newIdempotencyKey);

  useEffect(() => {
    let active = true;
    Promise.all([getWithdrawalAssets(), getWithdrawalBalances()])
      .then(([assetList, balanceList]) => {
        if (!active) return;
        setAssets(assetList.filter((item) => SUPPORTED_ASSETS.includes(item.symbol as (typeof SUPPORTED_ASSETS)[number])));
        setBalances(balanceList);
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (!active) return;
        setError(err instanceof Error ? err.message : "Could not load your balances.");
        setLoading(false);
      });
    return () => {
      active = false;
    };
  }, []);

  const selectedAsset = assets.find((item) => item.symbol === asset);
  const selectedNetwork = selectedAsset?.networks.find((item) => item.chain === network);
  const availableBalance = balances.find((item) => item.asset === asset)?.available ?? "0";
  const fee = estimateWithdrawalFee(network);
  const amountCheck = useMemo(() => {
    if (!selectedAsset || !selectedNetwork) {
      return { valid: false, amountMinor: 0, feeMinor: 0, totalMinor: 0, error: "Choose a supported asset and network." };
    }
    return validateWithdrawalAmount(
      amount,
      availableBalance,
      fee,
      selectedAsset.decimals,
      selectedNetwork.decimals
    );
  }, [amount, availableBalance, fee, selectedAsset, selectedNetwork]);
  const addressError = validateDestinationAddress(destination, network);

  function resetRequestKey() {
    setIdempotencyKey(newIdempotencyKey());
  }

  function handleAssetChange(nextAsset: (typeof SUPPORTED_ASSETS)[number]) {
    setAsset(nextAsset);
    const next = assets.find((item) => item.symbol === nextAsset);
    const nextNetwork = next?.networks.find((item) => item.chain === "stellar") ?? next?.networks[0];
    if (nextNetwork) setNetwork(nextNetwork.chain as WithdrawNetwork);
    setAmount("");
    resetRequestKey();
  }

  function handleMax() {
    if (!selectedAsset || !selectedNetwork) return;
    setAmount(
      getMaxWithdrawalAmount(
        availableBalance,
        fee,
        selectedAsset.decimals,
        selectedNetwork.decimals
      )
    );
    resetRequestKey();
  }

  function handleReview(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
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
    if (!amountCheck.valid) return;
    setSubmitting(true);
    setError(null);
    try {
      const response = await createWithdrawal(
        {
          amount: amountCheck.amountMinor,
          estimated_network_fee: amountCheck.feeMinor,
          destination: destination.trim(),
          asset,
          chain: network,
        },
        idempotencyKey
      );
      setResult(response);
      setStep("done");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Withdrawal failed.");
    } finally {
      setSubmitting(false);
    }
  }

  if (loading) {
    return <main className="mx-auto max-w-lg p-6" aria-live="polite">Loading your balances…</main>;
  }

  if (step === "done" && result && selectedAsset) {
    const info = describeWithdrawalStatus(result.status);
    return (
      <main className="mx-auto max-w-lg space-y-4 p-6">
        <h1 className="text-2xl font-semibold">{info.title}</h1>
        <p className="text-sm text-muted-foreground">{info.description}</p>
        <div className="space-y-1 rounded-lg border p-4 text-sm">
          <div>Withdrawal ID: {result.id}</div>
          <div>Amount: {formatMinorUnits(result.amount, selectedAsset.decimals)} {asset}</div>
          <div>Estimated fee: {formatMinorUnits(result.estimated_network_fee, selectedAsset.decimals)} {asset}</div>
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
      {error && <p role="alert" className="text-sm text-red-600">{error}</p>}
      {step === "form" ? (
        <form onSubmit={handleReview} className="space-y-4">
          <div className="grid grid-cols-2 gap-3">
            <label className="block text-sm">
              Asset
              <select
                value={asset}
                onChange={(event) => handleAssetChange(event.target.value as (typeof SUPPORTED_ASSETS)[number])}
                className="mt-1 w-full rounded border px-3 py-2"
              >
                {SUPPORTED_ASSETS.filter((symbol) => assets.some((item) => item.symbol === symbol)).map((symbol) => (
                  <option key={symbol} value={symbol}>{symbol}</option>
                ))}
              </select>
            </label>
            <label className="block text-sm">
              Network
              <select
                value={network}
                onChange={(event) => {
                  setNetwork(event.target.value as WithdrawNetwork);
                  setAmount("");
                  resetRequestKey();
                }}
                className="mt-1 w-full rounded border px-3 py-2"
              >
                {selectedAsset?.networks.map((item) => (
                  <option key={item.chain} value={item.chain}>{item.chain}</option>
                ))}
              </select>
            </label>
          </div>

          <div className="space-y-1">
            <div className="flex items-center justify-between text-sm">
              <label htmlFor="withdraw-amount">Amount ({asset})</label>
              <button type="button" onClick={handleMax} className="underline">
                Max ({availableBalance} {asset})
              </button>
            </div>
            <input
              id="withdraw-amount"
              type="text"
              inputMode="decimal"
              value={amount}
              onChange={(event) => {
                setAmount(event.target.value);
                resetRequestKey();
              }}
              className="w-full rounded border px-3 py-2"
              placeholder="0.00"
              aria-describedby="withdraw-balance"
            />
            <p id="withdraw-balance" className="text-xs text-muted-foreground">
              Available balance: {availableBalance} {asset}
            </p>
          </div>

          <label className="block text-sm">
            Destination address
            <input
              type="text"
              value={destination}
              onChange={(event) => {
                setDestination(event.target.value);
                resetRequestKey();
              }}
              className="mt-1 w-full rounded border px-3 py-2 font-mono text-xs"
              placeholder={network === "stellar" ? "G..." : "0x..."}
              autoComplete="off"
            />
          </label>

          <div className="space-y-1 rounded border p-3 text-sm">
            <div>Estimated network fee: {fee} {asset}</div>
            <div>
              Total debit: {amountCheck.valid && selectedAsset
                ? formatMinorUnits(amountCheck.totalMinor, selectedAsset.decimals)
                : "—"} {asset}
            </div>
            {amountCheck.error && amount.length > 0 && (
              <p className="text-xs text-red-600">{amountCheck.error}</p>
            )}
          </div>

          <button
            type="submit"
            className="w-full rounded bg-primary px-4 py-2 text-sm font-medium text-primary-foreground"
          >
            Review withdrawal
          </button>
        </form>
      ) : (
        <div className="space-y-4">
          <div className="space-y-1 rounded border p-4 text-sm">
            <div>Asset: {asset} ({network})</div>
            <div>Amount: {selectedAsset ? formatMinorUnits(amountCheck.amountMinor, selectedAsset.decimals) : amount} {asset}</div>
            <div>Estimated fee: {fee} {asset}</div>
            <div>Total: {selectedAsset ? formatMinorUnits(amountCheck.totalMinor, selectedAsset.decimals) : "—"} {asset}</div>
            <div className="break-all">Destination: {destination.trim()}</div>
          </div>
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
              className="flex-1 rounded bg-primary px-4 py-2 text-sm font-medium text-primary-foreground disabled:opacity-50"
            >
              {submitting ? "Submitting…" : "Confirm withdrawal"}
            </button>
          </div>
        </div>
      )}
    </main>
  );
}
