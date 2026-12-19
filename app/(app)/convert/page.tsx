"use client"

import { useEffect, useState } from "react"
import { PageHeader } from "@/components/app/PageHeader"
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
import { ArrowDown } from "lucide-react"
import { DISPLAY_ASSETS } from "@/lib/assets"
import { decimalsForAsset, isPositiveAmount } from "@/lib/amountInput"
import {
  executeConversion,
  getConvertOrders,
  getConvertQuote,
  type ConvertOrder,
  type ConvertQuote,
} from "@/lib/api-client"
import {
  canRequestQuote,
  isQuoteExpired,
  msUntilExpiry,
  scheduleQuote,
} from "@/lib/convertQuote"
import { ReceiptCard } from "@/components/payments/ReceiptCard"

const PAGE_SIZE = 10

function formatDate(value: string | undefined): string {
  if (!value) return "—"
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return date.toLocaleString()
}

export default function ConvertPage() {
  const [from, setFrom] = useState(DISPLAY_ASSETS[0]?.symbol ?? "ETH")
  const [to, setTo] = useState(DISPLAY_ASSETS[1]?.symbol ?? "USDC")
  const [amount, setAmount] = useState("")
  const [quote, setQuote] = useState<ConvertQuote | null>(null)
  const [quoteError, setQuoteError] = useState<string | null>(null)
  const [quoteLoading, setQuoteLoading] = useState(false)
  const [refreshKey, setRefreshKey] = useState(0)
  const [now, setNow] = useState(() => Date.now())
  const [converting, setConverting] = useState(false)
  const [convertError, setConvertError] = useState<string | null>(null)
  const [convertSuccess, setConvertSuccess] = useState<string | null>(null)

  const [orders, setOrders] = useState<ConvertOrder[]>([])
  const [ordersLoading, setOrdersLoading] = useState(true)
  const [ordersError, setOrdersError] = useState<string | null>(null)
  const [page, setPage] = useState(0)
  const [hasNextPage, setHasNextPage] = useState(false)
  const [ordersRefreshKey, setOrdersRefreshKey] = useState(0)
  const [selectedOrder, setSelectedOrder] = useState<ConvertOrder | null>(null)
  const [shareMessage, setShareMessage] = useState<string | null>(null)
=======

  const amountValid = amount === "" || isPositiveAmount(amount)
  const sameAsset = from === to
  const canQuote = canRequestQuote({ from, to, amount }, amountValid)

  const quoteExpired = isQuoteExpired(quote, now)
  const quoteLive = quote !== null && !quoteExpired

  useEffect(() => {
    const controller = scheduleQuote(
      { from, to, amount },
      amountValid,
      getConvertQuote,
      (state) => {
        setQuote(state.quote)
        setQuoteError(state.error)
        setQuoteLoading(state.loading)
      },
    )
    return () => controller.cancel()
  }, [from, to, amount, amountValid, refreshKey])

  useEffect(() => {
    let cancelled = false
    setOrdersLoading(true)
    setOrdersError(null)
    getConvertOrders({ limit: PAGE_SIZE, offset: page * PAGE_SIZE })
      .then((result) => {
        if (cancelled) return
        const list = Array.isArray(result) ? result : (result?.orders ?? [])
        setOrders(list)
        setHasNextPage(
          Array.isArray(result)
            ? list.length === PAGE_SIZE
            : Boolean(result?.hasMore ?? list.length === PAGE_SIZE),
        )
      })
      .catch((err: unknown) => {
        if (cancelled) return
        setOrders([])
        setHasNextPage(false)
        setOrdersError(
          err instanceof Error ? err.message : "Could not load conversion history.",
        )
      })
      .finally(() => {
        if (!cancelled) setOrdersLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [page, ordersRefreshKey])

  useEffect(() => {
    if (!quote) return
    const remaining = msUntilExpiry(quote, Date.now())
    if (remaining === null) return
    if (remaining <= 0) {
      setNow(Date.now())
      return
    }
    const timer = setTimeout(() => setNow(Date.now()), remaining + 50)
    return () => clearTimeout(timer)
  }, [quote])

  const flip = () => {
    setFrom(to)
    setTo(from)
  }

  const refreshQuote = () => {
    setConvertError(null)
    setConvertSuccess(null)
    setRefreshKey((key) => key + 1)
  }

  const handleConvert = async () => {
    if (!quote || !quoteLive || converting) return
    setConverting(true)
    setConvertError(null)
    setConvertSuccess(null)
    try {
      const idempotencyKey =
        typeof crypto !== "undefined" && "randomUUID" in crypto
          ? crypto.randomUUID()
          : `${Date.now()}-${Math.random().toString(36).slice(2)}`
      const result = await executeConversion({
        from,
        to,
        amount,
        idempotencyKey,
      })
      setConvertSuccess(
        result?.amountOut
          ? `Converted ${amount} ${from} to ${result.amountOut} ${to}.`
          : `Converted ${amount} ${from} to ${to}.`,
      )
      setQuote(null)
      setRefreshKey((key) => key + 1)
      setPage(0)
      setOrdersRefreshKey((key) => key + 1)
    } catch (err: unknown) {
      setConvertError(err instanceof Error ? err.message : "Could not complete the conversion.")
    } finally {
      setConverting(false)
    }
  }

  return (
    <div className="mx-auto max-w-lg">
      <PageHeader
        title="Convert"
        description="Change one token into another, for example USDC into ETH."
      />

      <Card>
        <CardContent className="space-y-4 p-6">
          <div className="space-y-2">
            <Label htmlFor="convert-amount">You pay</Label>
            <div className="flex gap-2">
              <AmountInput
                id="convert-amount"
                placeholder="0.00"
                value={amount}
                onValueChange={setAmount}
                decimals={decimalsForAsset(from)}
                aria-invalid={!amountValid}
                className="h-auto border-0 bg-transparent px-0 py-1 text-3xl font-semibold tabular-nums tracking-tight focus-visible:ring-0 flex-1"
              />
              <Select value={from} onValueChange={setFrom}>
                <SelectTrigger id="convert-from" aria-label="Asset to pay with" className="w-32 shrink-0">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {DISPLAY_ASSETS.map((asset) => (
                    <SelectItem key={asset.symbol} value={asset.symbol}>
                      {asset.symbol}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            {!amountValid && (
              <p className="text-xs text-destructive">Enter an amount greater than zero.</p>
            )}
          </div>

          <div className="flex justify-center">
            <Button
              type="button"
              variant="outline"
              size="icon"
              onClick={flip}
              aria-label="Swap the two assets"
            >
              <ArrowDown className="h-4 w-4" aria-hidden="true" />
            </Button>
          </div>

          <div className="space-y-2">
            <Label htmlFor="convert-receive">You receive</Label>
            <div className="flex gap-2">
              <Input
                id="convert-receive"
                value={quote?.amountOut ?? ""}
                readOnly
                aria-readonly="true"
                placeholder="0.00"
                className="h-auto border-0 bg-transparent px-0 py-1 text-3xl font-semibold tabular-nums tracking-tight text-muted-foreground focus-visible:ring-0 flex-1"
              />
              <Select value={to} onValueChange={setTo}>
                <SelectTrigger id="convert-to" aria-label="Asset to receive" className="w-32 shrink-0">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {DISPLAY_ASSETS.map((asset) => (
                    <SelectItem key={asset.symbol} value={asset.symbol}>
                      {asset.symbol}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            {sameAsset && (
              <p className="text-xs text-destructive">Pick two different assets.</p>
            )}
          </div>

          <dl className="space-y-2 rounded-md border border-border p-4 text-sm">
            <div className="flex justify-between gap-4">
              <dt className="text-muted-foreground">Rate</dt>
              <dd className="text-muted-foreground">{quote?.rate ?? "—"}</dd>
            </div>
            <div className="flex justify-between gap-4">
              <dt className="text-muted-foreground">Fee</dt>
              <dd className="text-muted-foreground">{quote?.fee ?? "—"}</dd>
            </div>
            <div className="flex justify-between gap-4 border-t border-border pt-2 font-medium">
              <dt>You receive</dt>
              <dd>{quote?.amountOut ?? "—"}</dd>
            </div>
            <div className="flex justify-between gap-4">
              <dt className="text-muted-foreground">Expires</dt>
              <dd className="text-muted-foreground">
                {quote ? (quoteExpired ? "Expired" : quote.expiresAt) : "—"}
              </dd>
            </div>
          </dl>

          {quoteLoading && (
            <p className="text-xs text-muted-foreground">Fetching quote…</p>
          )}
          {quoteError && (
            <p className="text-xs text-destructive">{quoteError}</p>
          )}
          {quoteExpired && (
            <p className="text-xs text-destructive">This quote has expired. Refresh to get a new one.</p>
          )}

          <div className="flex gap-2">
            <Button
              type="button"
              variant="outline"
              onClick={refreshQuote}
              disabled={!canQuote || quoteLoading}
            >
              Refresh quote
            </Button>
            <Button
              type="button"
              onClick={handleConvert}
              disabled={!quoteLive || converting}
              className="flex-1"
            >
              {converting ? "Converting…" : "Convert"}
            </Button>
          </div>

          {convertError && (
            <p className="text-xs text-destructive">{convertError}</p>
          )}
          {convertSuccess && (
            <p className="text-xs text-emerald-600">{convertSuccess}</p>
          )}
        </CardContent>
      </Card>

      <Card className="mt-6">
        <CardContent className="space-y-4 p-6">
          <div className="flex items-center justify-between gap-2">
            <h2 className="text-base font-semibold">History</h2>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => setOrdersRefreshKey((key) => key + 1)}
              disabled={ordersLoading}
            >
              Refresh
            </Button>
          </div>

          {ordersLoading && (
            <p className="text-xs text-muted-foreground">Loading conversions…</p>
          )}
          {ordersError && (
            <p className="text-xs text-destructive">{ordersError}</p>
          )}

          {!ordersLoading && !ordersError && orders.length === 0 && (
            <p className="text-sm text-muted-foreground">
              No conversions yet. Your past conversions will appear here.
            </p>
          )}

          {!ordersLoading && orders.length > 0 && (
            <ul className="divide-y divide-border">
              {orders.map((order) => (
                <li key={order.id}>
                  <button
                    type="button"
                    onClick={() => {
                      setSelectedOrder(order)
                      setShareMessage(null)
                    }}
                    className="flex w-full flex-col gap-1 py-3 text-left hover:bg-muted/50"
                  >
                    <span className="flex items-center justify-between gap-2 text-sm font-medium">
                      <span>
                        {order.amountIn} {order.from} → {order.amountOut} {order.to}
                      </span>
                      <span className="text-xs text-muted-foreground">{order.status}</span>
                    </span>
                    <span className="flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground">
                      <span>Rate: {order.rate ?? "—"}</span>
                      <span>Fee: {order.fee ?? "—"}</span>
                      <span>{formatDate(order.createdAt)}</span>
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}

          <div className="flex items-center justify-between gap-2">
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => setPage((p) => Math.max(0, p - 1))}
              disabled={page === 0 || ordersLoading}
            >
              Previous
            </Button>
            <span className="text-xs text-muted-foreground">Page {page + 1}</span>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => setPage((p) => p + 1)}
              disabled={!hasNextPage || ordersLoading}
            >
              Next
            </Button>
          </div>
        </CardContent>
      </Card>

      {selectedOrder && (
        <div
          role="dialog"
          aria-label="Conversion details"
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
        >
          <div className="w-full max-w-md space-y-4 rounded-lg bg-background p-6 shadow-lg">
            <div className="flex items-center justify-between gap-2">
              <h2 className="text-base font-semibold">Conversion details</h2>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={() => setSelectedOrder(null)}
              >
                Close
              </Button>
            </div>

            <ReceiptCard
              receipt={
                selectedOrder.receipt ?? {
                  id: selectedOrder.id,
                  from: selectedOrder.from,
                  to: selectedOrder.to,
                  amountIn: selectedOrder.amountIn,
                  amountOut: selectedOrder.amountOut,
                  rate: selectedOrder.rate,
                  fee: selectedOrder.fee,
                  status: selectedOrder.status,
                  createdAt: selectedOrder.createdAt,
                }
              }
            />

            <Button
              type="button"
              variant="outline"
              className="w-full"
              onClick={async () => {
                const shareText = `Converted ${selectedOrder.amountIn} ${selectedOrder.from} to ${selectedOrder.amountOut} ${selectedOrder.to} (${selectedOrder.status})`
                try {
                  if (typeof navigator !== "undefined" && navigator.share) {
                    await navigator.share({
                      title: "Conversion receipt",
                      text: shareText,
                    })
                    setShareMessage("Receipt shared.")
                  } else if (
                    typeof navigator !== "undefined" &&
                    navigator.clipboard
                  ) {
                    await navigator.clipboard.writeText(shareText)
                    setShareMessage("Receipt copied to clipboard.")
                  } else {
                    setShareMessage(shareText)
                  }
                } catch {
                  setShareMessage("Could not share the receipt.")
                }
              }}
            >
              Share receipt
            </Button>
            {shareMessage && (
              <p className="text-xs text-muted-foreground">{shareMessage}</p>
            )}
          </div>
        </div>
      )}
    </div>
  )
}
