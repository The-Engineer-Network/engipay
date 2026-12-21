'use client';

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

export type SellAsset = {
  symbol: string;
  name: string;
  balance?: string;
};

export type SellPayoutAccount = {
  id: string;
  type: 'bank' | 'mobile_money';
  label: string;
  details?: string;
  provider?: string;
};

export type SellQuote = {
  id: string;
  assetSymbol: string;
  amount: string;
  currency: string;
  rate: string;
  grossAmount: string;
  fee: string;
  netAmount: string;
  expiresAt: string;
};

export type SellOrderStatus =
  | 'pending'
  | 'processing'
  | 'completed'
  | 'failed';

export type SellOrder = {
  id: string;
  status: SellOrderStatus;
  quoteId?: string;
  amount?: string;
  assetSymbol?: string;
  currency?: string;
  netAmount?: string;
  payoutAccountId?: string;
  failureReason?: string;
};

export type SellFlowProps = {
  assets: SellAsset[];
  payoutAccounts: SellPayoutAccount[];
  currency: string;
  fetchQuote: (params: {
    assetSymbol: string;
    amount: string;
    currency: string;
  }) => Promise<SellQuote>;
  createOrder: (params: {
    quoteId: string;
    payoutAccountId: string;
  }) => Promise<SellOrder>;
  fetchOrder: (orderId: string) => Promise<SellOrder>;
  pollIntervalMs?: number;
  now?: () => number;
  onCompleted?: (order: SellOrder) => void;
  onFailed?: (order: SellOrder) => void;
};

type Step = 'form' | 'confirm' | 'status';

const DEFAULT_POLL_INTERVAL_MS = 3000;

function formatCurrency(amount: string | number, currency: string): string {
  const numeric = typeof amount === 'number' ? amount : Number(amount);
  if (!Number.isFinite(numeric)) {
    return `${amount} ${currency}`;
  }
  try {
    return new Intl.NumberFormat(undefined, {
      style: 'currency',
      currency,
      maximumFractionDigits: 2,
    }).format(numeric);
  } catch {
    return `${numeric.toFixed(2)} ${currency}`;
  }
}

function formatRemaining(ms: number): string {
  const totalSeconds = Math.max(0, Math.ceil(ms / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}:${seconds.toString().padStart(2, '0')}`;
}

function payoutAccountTypeLabel(account: SellPayoutAccount): string {
  if (account.type === 'mobile_money') {
    return account.provider ? `Mobile money (${account.provider})` : 'Mobile money';
  }
  return 'Bank account';
}

export default function SellFlow({
  assets,
  payoutAccounts,
  currency,
  fetchQuote,
  createOrder,
  fetchOrder,
  pollIntervalMs = DEFAULT_POLL_INTERVAL_MS,
  now = () => Date.now(),
  onCompleted,
  onFailed,
}: SellFlowProps) {
  const [step, setStep] = useState<Step>('form');
  const [assetSymbol, setAssetSymbol] = useState<string>(assets[0]?.symbol ?? '');
  const [amount, setAmount] = useState<string>('');
  const [quote, setQuote] = useState<SellQuote | null>(null);
  const [quoteLoading, setQuoteLoading] = useState(false);
  const [quoteError, setQuoteError] = useState<string | null>(null);
  const [selectedAccountId, setSelectedAccountId] = useState<string>(
    payoutAccounts[0]?.id ?? '',
  );
  const [order, setOrder] = useState<SellOrder | null>(null);
  const [orderError, setOrderError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [nowMs, setNowMs] = useState<number>(() => now());

  const quoteRequestId = useRef(0);
  const pollTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const completedNotified = useRef(false);
  const failedNotified = useRef(false);

  const selectedAsset = useMemo(
    () => assets.find((a) => a.symbol === assetSymbol),
    [assets, assetSymbol],
  );

  const selectedAccount = useMemo(
    () => payoutAccounts.find((a) => a.id === selectedAccountId),
    [payoutAccounts, selectedAccountId],
  );

  const quoteExpiresAtMs = useMemo(() => {
    if (!quote) return null;
    const parsed = Date.parse(quote.expiresAt);
    return Number.isFinite(parsed) ? parsed : null;
  }, [quote]);

  const quoteRemainingMs =
    quoteExpiresAtMs !== null ? quoteExpiresAtMs - nowMs : null;

  const isQuoteExpired =
    quoteRemainingMs !== null ? quoteRemainingMs <= 0 : false;

  // Tick the clock while a quote is displayed so the countdown updates.
  useEffect(() => {
    if (!quote || quoteExpiresAtMs === null) return;
    if (quoteRemainingMs !== null && quoteRemainingMs <= 0) return;
    const interval = setInterval(() => {
      setNowMs(now());
    }, 1000);
    return () => clearInterval(interval);
  }, [quote, quoteExpiresAtMs, quoteRemainingMs, now]);

  // Keep selection valid when payout accounts change.
  useEffect(() => {
    if (
      payoutAccounts.length > 0 &&
      !payoutAccounts.some((a) => a.id === selectedAccountId)
    ) {
      setSelectedAccountId(payoutAccounts[0].id);
    }
  }, [payoutAccounts, selectedAccountId]);

  // Keep asset selection valid when assets change.
  useEffect(() => {
    if (assets.length > 0 && !assets.some((a) => a.symbol === assetSymbol)) {
      setAssetSymbol(assets[0].symbol);
    }
  }, [assets, assetSymbol]);

  const requestQuote = useCallback(async () => {
    const trimmed = amount.trim();
    if (!assetSymbol || !trimmed) {
      setQuoteError('Enter an amount to get a quote.');
      return;
    }
    const numeric = Number(trimmed);
    if (!Number.isFinite(numeric) || numeric <= 0) {
      setQuoteError('Enter a valid amount greater than zero.');
      return;
    }

    const requestId = ++quoteRequestId.current;
    setQuoteLoading(true);
    setQuoteError(null);
    try {
      const result = await fetchQuote({
        assetSymbol,
        amount: trimmed,
        currency,
      });
      if (requestId !== quoteRequestId.current) return;
      setQuote(result);
      setNowMs(now());
    } catch (err) {
      if (requestId !== quoteRequestId.current) return;
      setQuote(null);
      setQuoteError(
        err instanceof Error ? err.message : 'Unable to fetch a quote.',
      );
    } finally {
      if (requestId === quoteRequestId.current) {
        setQuoteLoading(false);
      }
    }
  }, [amount, assetSymbol, currency, fetchQuote, now]);

  const handleRefreshQuote = useCallback(() => {
    void requestQuote();
  }, [requestQuote]);

  const handleContinueToConfirm = useCallback(() => {
    if (!quote) return;
    if (isQuoteExpired) {
      setQuoteError('This quote has expired. Refresh the quote to continue.');
      return;
    }
    setStep('confirm');
  }, [quote, isQuoteExpired]);

  const handleBackToForm = useCallback(() => {
    setStep('form');
    setOrderError(null);
  }, []);

  const handleConfirmOrder = useCallback(async () => {
    if (!quote || !selectedAccount) return;
    if (isQuoteExpired) {
      setQuoteError('This quote has expired. Refresh the quote to continue.');
      setStep('form');
      return;
    }

    setSubmitting(true);
    setOrderError(null);
    try {
      const created = await createOrder({
        quoteId: quote.id,
        payoutAccountId: selectedAccount.id,
      });
      completedNotified.current = false;
      failedNotified.current = false;
      setOrder(created);
      setStep('status');
    } catch (err) {
      setOrderError(
        err instanceof Error ? err.message : 'Unable to place the order.',
      );
    } finally {
      setSubmitting(false);
    }
  }, [quote, selectedAccount, isQuoteExpired, createOrder]);

  // Poll order status until it reaches a terminal state.
  useEffect(() => {
    if (step !== 'status' || !order) return;
    if (order.status === 'completed' || order.status === 'failed') return;

    let cancelled = false;

    const poll = async () => {
      try {
        const latest = await fetchOrder(order.id);
        if (cancelled) return;
        setOrder(latest);
        if (latest.status === 'completed' || latest.status === 'failed') {
          return;
        }
      } catch {
        // Keep polling on transient errors.
      }
      if (!cancelled) {
        pollTimer.current = setTimeout(poll, pollIntervalMs);
      }
    };

    pollTimer.current = setTimeout(poll, pollIntervalMs);

    return () => {
      cancelled = true;
      if (pollTimer.current) {
        clearTimeout(pollTimer.current);
        pollTimer.current = null;
      }
    };
  }, [step, order, fetchOrder, pollIntervalMs]);

  // Notify on terminal states.
  useEffect(() => {
    if (!order) return;
    if (order.status === 'completed' && !completedNotified.current) {
      completedNotified.current = true;
      onCompleted?.(order);
    }
    if (order.status === 'failed' && !failedNotified.current) {
      failedNotified.current = true;
      onFailed?.(order);
    }
  }, [order, onCompleted, onFailed]);

  const handleStartOver = useCallback(() => {
    setStep('form');
    setOrder(null);
    setOrderError(null);
    setQuote(null);
    setQuoteError(null);
    setAmount('');
    completedNotified.current = false;
    failedNotified.current = false;
  }, []);

  if (step === 'status' && order) {
    return (
      <div className="sell-flow" data-testid="sell-flow-status">
        <h2>Sell order</h2>
        <p data-testid="sell-order-status">
          Status:{' '}
          <strong data-testid="sell-order-status-value">{order.status}</strong>
        </p>
        {order.status === 'pending' || order.status === 'processing' ? (
          <p data-testid="sell-order-progress">
            Your order is being processed. This may take a few moments.
          </p>
        ) : null}
        {order.status === 'completed' ? (
          <p data-testid="sell-order-completed">
            Your payout has been sent
            {order.netAmount && order.currency
              ? ` (${formatCurrency(order.netAmount, order.currency)})`
              : ''}
            .
          </p>
        ) : null}
        {order.status === 'failed' ? (
          <p data-testid="sell-order-failed">
            The order failed
            {order.failureReason ? `: ${order.failureReason}` : '.'}
          </p>
        ) : null}
        {order.status === 'completed' || order.status === 'failed' ? (
          <button type="button" onClick={handleStartOver}>
            Sell again
          </button>
        ) : null}
      </div>
    );
  }

  if (step === 'confirm' && quote) {
    return (
      <div className="sell-flow" data-testid="sell-flow-confirm">
        <h2>Confirm sale</h2>
        <dl>
          <dt>Asset</dt>
          <dd>{quote.assetSymbol}</dd>
          <dt>Amount</dt>
          <dd>{quote.amount}</dd>
          <dt>Rate</dt>
          <dd>
            {quote.rate} {quote.currency}
          </dd>
          <dt>Gross</dt>
          <dd data-testid="sell-quote-gross">
            {formatCurrency(quote.grossAmount, quote.currency)}
          </dd>
          <dt>Fee</dt>
          <dd data-testid="sell-quote-fee">
            {formatCurrency(quote.fee, quote.currency)}
          </dd>
          <dt>You receive</dt>
          <dd data-testid="sell-quote-net">
            {formatCurrency(quote.netAmount, quote.currency)}
          </dd>
        </dl>

        {quoteRemainingMs !== null ? (
          <p data-testid="sell-quote-expiry">
            {isQuoteExpired
              ? 'Quote expired'
              : `Quote expires in ${formatRemaining(quoteRemainingMs)}`}
          </p>
        ) : null}

        <div>
          <h3>Payout account</h3>
          {payoutAccounts.length === 0 ? (
            <p data-testid="sell-no-payout-accounts">
              No payout accounts saved. Add one to continue.
            </p>
          ) : (
            <ul>
              {payoutAccounts.map((account) => (
                <li key={account.id}>
                  <label>
                    <input
                      type="radio"
                      name="payout-account"
                      value={account.id}
                      checked={selectedAccountId === account.id}
                      onChange={() => setSelectedAccountId(account.id)}
                    />
                    <span>{account.label}</span>
                    <span> — {payoutAccountTypeLabel(account)}</span>
                    {account.details ? <span> ({account.details})</span> : null}
                  </label>
                </li>
              ))}
            </ul>
          )}
        </div>

        {orderError ? (
          <p role="alert" data-testid="sell-order-error">
            {orderError}
          </p>
        ) : null}

        <div>
          <button type="button" onClick={handleBackToForm} disabled={submitting}>
            Back
          </button>
          {isQuoteExpired ? (
            <button type="button" onClick={handleRefreshQuote}>
              Refresh quote
            </button>
          ) : (
            <button
              type="button"
              onClick={handleConfirmOrder}
              disabled={submitting || !selectedAccount}
            >
              {submitting ? 'Confirming…' : 'Confirm sale'}
            </button>
          )}
        </div>
      </div>
    );
  }

  return (
    <div className="sell-flow" data-testid="sell-flow-form">
      <h2>Sell crypto</h2>

      <div>
        <label htmlFor="sell-asset">Asset</label>
        <select
          id="sell-asset"
          value={assetSymbol}
          onChange={(e) => {
            setAssetSymbol(e.target.value);
            setQuote(null);
            setQuoteError(null);
          }}
        >
          {assets.map((asset) => (
            <option key={asset.symbol} value={asset.symbol}>
              {asset.name} ({asset.symbol})
              {asset.balance ? ` — ${asset.balance}` : ''}
            </option>
          ))}
        </select>
      </div>

      <div>
        <label htmlFor="sell-amount">Amount</label>
        <input
          id="sell-amount"
          type="text"
          inputMode="decimal"
          value={amount}
          onChange={(e) => {
            setAmount(e.target.value);
            setQuote(null);
            setQuoteError(null);
          }}
          placeholder={`Amount in ${selectedAsset?.symbol ?? 'asset'}`}
        />
      </div>

      <button
        type="button"
        onClick={() => void requestQuote()}
        disabled={quoteLoading}
      >
        {quoteLoading ? 'Fetching quote…' : 'Get quote'}
      </button>

      {quoteError ? (
        <p role="alert" data-testid="sell-quote-error">
          {quoteError}
        </p>
      ) : null}

      {quote ? (
        <div data-testid="sell-quote">
          <dl>
            <dt>Rate</dt>
            <dd>
              {quote.rate} {quote.currency}
            </dd>
            <dt>Gross</dt>
            <dd data-testid="sell-quote-gross">
              {formatCurrency(quote.grossAmount, quote.currency)}
            </dd>
            <dt>Fee</dt>
            <dd data-testid="sell-quote-fee">
              {formatCurrency(quote.fee, quote.currency)}
            </dd>
            <dt>You receive</dt>
            <dd data-testid="sell-quote-net">
              {formatCurrency(quote.netAmount, quote.currency)}
            </dd>
          </dl>

          {quoteRemainingMs !== null ? (
            <p data-testid="sell-quote-expiry">
              {isQuoteExpired
                ? 'Quote expired'
                : `Quote expires in ${formatRemaining(quoteRemainingMs)}`}
            </p>
          ) : null}

          {isQuoteExpired ? (
            <button type="button" onClick={handleRefreshQuote}>
              Refresh quote
            </button>
          ) : (
            <button type="button" onClick={handleContinueToConfirm}>
              Continue
            </button>
          )}
        </div>
      ) : null}
    </div>
  );
}