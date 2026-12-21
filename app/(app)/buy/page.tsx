"use client"

import { useEffect, useState } from "react"
import { useMutation, useQuery } from "@tanstack/react-query"
import { PageHeader } from "@/components/app/PageHeader"
import { PendingServiceNote } from "@/components/app/PendingServiceNote"
import { Card, CardContent } from "@/components/ui/card"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { AmountInput } from "@/components/ui/AmountInput"
import { Label } from "@/components/ui/label"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { DISPLAY_ASSETS } from "@/lib/assets"
import { isPositiveAmount } from "@/lib/amountInput"
import { ApiRequestError, apiRequest } from "@/lib/api"
import {
  type BuyOrder,
  type BuyQuote,
  expiryLabel,
  formatRate,
  isQuoteLive,
  secondsLeft,
} from "@/lib/buy"
import { formatFiat } from "@/lib/currency"
import { useUserCountry } from "@/lib/useUserCountry"
import { NairaAnchorRamp } from "@/components/naira/NairaAnchorRamp"
import { Landmark, Zap } from "lucide-react"
import { cn } from "@/lib/utils"

/** Quick amounts, per currency. */
const PRESETS: Record<string, string[]> = {
  NGN: ["5000", "10000", "50000", "100000"],
  GHS: ["50", "100", "500", "1000"],
  KES: ["500", "1000", "5000", "10000"],
}

/** Payment instructions shown for each supported currency. */
const PAYMENT_INSTRUCTIONS: Record<string, string> = {
  NGN: "Pay from your Nigerian bank account or card.",
  GHS: "Pay with Mobile Money or your Ghanaian bank account.",
  KES: "Pay with M-Pesa or your Kenyan bank account.",
}

/** Wait this long after the last keystroke before asking for a quote. */
const DEBOUNCE_MS = 400

interface OrderResponse {
  id: string
  quote_id: string
  status: string
  message: string
}

function useDebounced<T>(value: T, delayMs: number): T {
  const [debounced, setDebounced] = useState(value)
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(value), delayMs)
    return () => clearTimeout(timer)
  }, [value, delayMs])
  return debounced
}

function describeError(error: unknown): string {
  if (error instanceof ApiRequestError) {
    return error.status === 401 ? "Sign in with your wallet in Settings to buy." : error.message
  }
  return "Something went wrong. Try again."
}

export default function BuyPage() {
  const { country, currency } = useUserCountry()
  const anchorAvailable = currency === "NGN"
  const [method, setMethod] = useState<"anchor" | "order">("anchor")
  const [amount, setAmount] = useState("")
  const [asset, setAsset] = useState(DISPLAY_ASSETS[1]?.symbol ?? "USDC")
  // Ticks once a second so the expiry countdown and lapse check stay current.
  const [now, setNow] = useState(() => Date.now())

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [])

  // The Naira anchor ramp is only available in Nigeria.
  useEffect(() => {
    if (!anchorAvailable && method === "anchor") setMethod("order")
  }, [anchorAvailable, method])

  const debouncedAmount = useDebounced(amount, DEBOUNCE_MS)
  const amountValid = amount === "" || isPositiveAmount(amount)
  const wantsQuote = debouncedAmount !== "" && isPositiveAmount(debouncedAmount)

  // A quote is a snapshot of the price at one moment. It is only refetched when
  // the amount, asset or currency changes, or when it lapses (below).
  const quote = useQuery({
    queryKey: ["buy-quote", debouncedAmount, asset, currency],
    queryFn: async () =>
      (await apiRequest<BuyQuote>("/v1/buy/quotes", {
        method: "POST",
        body: JSON.stringify({
          naira_amount: debouncedAmount,
          amount: debouncedAmount,
          currency,
          asset,
        }),
      })) as BuyQuote,
    enabled: wantsQuote,
    retry: false,
    staleTime: Number.POSITIVE_INFINITY,
  })

  const quoteData = quote.data
  // The quote, only while it is still live. Undefined once it lapses.
  const liveQuote =
    quoteData !== undefined && isQuoteLive(quoteData.expires_at, now) ? quoteData : undefined
  const lapsed = quoteData !== undefined && liveQuote === undefined
  const { refetch } = quote

  // A lapsed quote is replaced with a fresh one, so the user never sees a stale rate.
  useEffect(() => {
    if (lapsed) void refetch()
  }, [lapsed, refetch])

  const createOrder = useMutation({
    mutationFn: async (quoteId: string) =>
      (await apiRequest<OrderResponse>("/v1/buy/orders", {
        method: "POST",
        body: JSON.stringify({ quote_id: quoteId }),
      })) as OrderResponse,
  })

  // The POST only confirms the order was recorded. The status and expiry shown
  // below are read back from the API, so they never drift from it.
  const orderId = createOrder.data?.id
  const order = useQuery({
    queryKey: ["buy-order", orderId],
    queryFn: async () =>
      (await apiRequest<BuyOrder>(`/v1/buy/orders/${orderId}`)) as BuyOrder,
    enabled: orderId !== undefined,
    retry: false,
  })

  const canContinue = liveQuote !== undefined && !createOrder.isPending

  const handleContinue = () => {
    if (!liveQuote) return
    createOrder.mutate(liveQuote.id)
  }

  const quoteError = quote.error ? describeError(quote.error) : null
  const orderError = createOrder.error ? describeError(createOrder.error) : null
  const orderStatusError = order.error ? describeError(order.error) : null

  return (
    <div className="mx-auto max-w-lg space-y-6">
      <PageHeader
        title={`Buy with ${currency}`}
        description={
          PAYMENT_INSTRUCTIONS[currency] ?? "Pay with your local payment method and receive crypto."
        }
      />

      {/* Method Switcher */}
      <div className="flex items-center justify-center">
        <div className="inline-flex rounded-full border border-border bg-card/60 p-1 shadow-sm backdrop-blur">
          {anchorAvailable && (
            <button
              type="button"
              onClick={() => setMethod("anchor")}
              className={cn(
                "flex items-center gap-2 rounded-full px-4 py-1.5 text-xs font-medium transition-colors",
                method === "anchor"
                  ? "bg-primary text-primary-foreground shadow"
                  : "text-muted-foreground hover:text-foreground"
              )}
            >
              <Landmark className="h-3.5 w-3.5" />
              Stellar Anchor (SEP-24)
            </button>
          )}
          <button
            type="button"
            onClick={() => setMethod("order")}
            className={cn(
              "flex items-center gap-2 rounded-full px-4 py-1.5 text-xs font-medium transition-colors",
              method === "order"
                ? "bg-primary text-primary-foreground shadow"
                : "text-muted-foreground hover:text-foreground"
            )}
          >
            <Zap className="h-3.5 w-3.5" />
            Direct Quote
          </button>
        </div>
      </div>

      {!anchorAvailable && (
        <p className="text-center text-xs text-muted-foreground">
          The Stellar Anchor ramp is only available in Nigeria. Use a direct quote to buy with{" "}
          {currency}.
        </p>
      )}

      {method === "anchor" && anchorAvailable ? (
        <NairaAnchorRamp defaultTab="deposit" />
      ) : (
        <Card>
          <CardContent className="space-y-4 p-6">
            <div className="space-y-2">
              <Label htmlFor="buy-amount">You pay</Label>
              <div className="relative">
                <span className="pointer-events-none absolute left-0 top-1/2 -translate-y-1/2 text-3xl font-semibold text-muted-foreground">
                  {formatFiat(0, currency).replace(/[\d.,\s]/g, "")}
                </span>
                <AmountInput
                  id="buy-amount"
                  placeholder="0"
                  value={amount}
                  onValueChange={(value) => {
                    setAmount(value)
                    createOrder.reset()
                  }}
                  decimals={2}
                  aria-invalid={!amountValid}
                  className="h-auto border-0 bg-transparent py-1 pl-8 text-3xl font-semibold tabular-nums tracking-tight focus-visible:ring-0"
                />
              </div>
              {!amountValid && (
                <p className="text-xs text-destructive">Enter an amount greater than zero.</p>
              )}
              <div className="flex flex-wrap gap-2 pt-1">
                {(PRESETS[currency] ?? PRESETS.NGN).map((preset) => (
                  <Button
                    key={preset}
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => {
                      setAmount(preset)
                      createOrder.reset()
                    }}
                  >
                    {formatFiat(Number(preset), currency)}
                  </Button>
                ))}
              </div>
            </div>

            <div className="space-y-2">
              <Label htmlFor="buy-asset">You receive</Label>
              <Select
                value={asset}
                onValueChange={(value) => {
                  setAsset(value)
                  createOrder.reset()
                }}
              >
                <SelectTrigger id="buy-asset" aria-label="Asset to receive">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {DISPLAY_ASSETS.map((item) => (
                    <SelectItem key={item.symbol} value={item.symbol}>
                      {item.symbol}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>

            <dl className="space-y-2 rounded-md border border-border p-4 text-sm">
              <div className="flex justify-between gap-4">
                <dt className="text-muted-foreground">Rate</dt>
                <dd className="text-muted-foreground">
                  {liveQuote ? formatRate(liveQuote) : "—"}
                </dd>
              </div>
              <div className="flex justify-between gap-4">
                <dt className="text-muted-foreground">Fee</dt>
                <dd className="text-muted-foreground">
                  {liveQuote ? formatFiat(liveQuote.fee_kobo / 100, currency) : "—"}
                </dd>
              </div>
              <div className="flex justify-between gap-4 border-t border-border pt-2 font-medium">
                <dt>You receive</dt>
                <dd>{liveQuote ? `${liveQuote.receive} ${liveQuote.asset}` : "—"}</dd>
              </div>
            </dl>

            {quote.isFetching && !quoteData && wantsQuote && (
              <p className="text-xs text-muted-foreground" aria-live="polite">
                Getting your rate…
              </p>
            )}
            {liveQuote && (
              <p className="text-xs text-muted-foreground" aria-live="polite">
                Rate held for {secondsLeft(liveQuote.expires_at, now)} more seconds.
              </p>
            )}
            {lapsed && (
              <p className="text-xs text-muted-foreground" aria-live="polite">
                This rate has expired. Getting a new one…
              </p>
            )}
            {quoteError && (
              <p role="alert" className="text-xs text-destructive">
                {quoteError}
              </p>
            )}

            <Button
              type="button"
              className="h-12 w-full rounded-full text-base font-semibold"
              disabled={!canContinue}
              onClick={handleContinue}
            >
              {createOrder.isPending ? "Creating order…" : "Continue"}
            </Button>

            {createOrder.data && (
              <div role="status" className="rounded-md border border-border p-4 text-sm">
                <p className="font-medium">Order created</p>
                {order.data ? (
                  <dl className="mt-2 space-y-1">
                    <div className="flex justify-between gap-4">
                      <dt className="text-muted-foreground">Status</dt>
                      <dd className="font-medium">{order.data.status}</dd>
                    </div>
                    <div className="flex justify-between gap-4">
                      <dt className="text-muted-foreground">Expiry</dt>
                      <dd>{expiryLabel(order.data.expires_at, now)}</dd>
                    </div>
                  </dl>
                ) : order.isFetching ? (
                  <p className="mt-1 text-muted-foreground" aria-live="polite">
                    Checking your order…
                  </p>
                ) : null}
                <p className="mt-2 text-muted-foreground">{createOrder.data.message}</p>
              </div>
            )}
            {orderError && (
              <p role="alert" className="text-xs text-destructive">
                {orderError}
              </p>
            )}
            {orderStatusError && (
              <p role="alert" className="text-xs text-destructive">
                {orderStatusError}
              </p>
            )}

            <PendingServiceNote>
              Orders wait for a licensed {currency} partner. Until one is connected, no payment is
              taken and no payment instructions are issued.
            </PendingServiceNote>
          </CardContent>
        </Card>
      )}
    </div>
  )
}
