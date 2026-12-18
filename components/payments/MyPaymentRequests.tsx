"use client"

import { useMemo, useState } from "react"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { PendingServiceNote } from "@/components/app/PendingServiceNote"
import { Download } from "lucide-react"
import {
  dailyTotals,
  totalsByAsset,
  filterPaidRequests,
  toCsv,
  type PaymentRequestRecord,
} from "@/lib/payment-requests"

interface MyPaymentRequestsProps {
  requests?: PaymentRequestRecord[]
}

const DEFAULT_REQUESTS: PaymentRequestRecord[] = []

export function MyPaymentRequests({ requests = DEFAULT_REQUESTS }: MyPaymentRequestsProps) {
  const [start, setStart] = useState("")
  const [end, setEnd] = useState("")

  const paidInRange = useMemo(
    () => filterPaidRequests(requests, { start, end, paidOnly: true }),
    [requests, start, end]
  )

  const byDay = useMemo(() => dailyTotals(paidInRange), [paidInRange])
  const byAsset = useMemo(() => totalsByAsset(paidInRange), [paidInRange])

  const handleExport = () => {
    const csv = toCsv(paidInRange)
    const blob = new Blob([csv], { type: "text/csv;charset=utf-8;" })
    const url = URL.createObjectURL(blob)
    const link = document.createElement("a")
    link.href = url
    link.download = `payment-requests-${start || "all"}-${end || "all"}.csv`
    document.body.appendChild(link)
    link.click()
    document.body.removeChild(link)
    URL.revokeObjectURL(url)
  }

  const days = Object.keys(byDay).sort()

  return (
    <div className="mx-auto max-w-3xl space-y-6">
      <div className="flex flex-col gap-4 sm:flex-row sm:items-end">
        <div className="space-y-2">
          <Label htmlFor="range-start">From</Label>
          <Input
            id="range-start"
            type="date"
            value={start}
            onChange={(e) => setStart(e.target.value)}
          />
        </div>
        <div className="space-y-2">
          <Label htmlFor="range-end">To</Label>
          <Input
            id="range-end"
            type="date"
            value={end}
            onChange={(e) => setEnd(e.target.value)}
          />
        </div>
        <Button
          type="button"
          onClick={handleExport}
          disabled={paidInRange.length === 0}
          className="sm:ml-auto"
        >
          <Download className="mr-2 h-4 w-4" aria-hidden="true" />
          Export CSV
        </Button>
      </div>

      <Card>
        <CardHeader>
          <CardTitle>Totals by day</CardTitle>
        </CardHeader>
        <CardContent>
          {days.length === 0 ? (
            <p className="text-sm text-muted-foreground">No paid requests in this range.</p>
          ) : (
            <div className="space-y-3">
              {days.map((day) => (
                <div key={day} className="flex flex-wrap items-center gap-3">
                  <span className="font-medium">{day}</span>
                  {Object.entries(byDay[day]).map(([asset, amount]) => (
                    <span key={asset} className="text-sm text-muted-foreground">
                      {asset}: {amount}
                    </span>
                  ))}
                </div>
              ))}
            </div>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Totals by asset</CardTitle>
        </CardHeader>
        <CardContent>
          {Object.keys(byAsset).length === 0 ? (
            <p className="text-sm text-muted-foreground">No paid requests in this range.</p>
          ) : (
            <div className="flex flex-wrap gap-3">
              {Object.entries(byAsset).map(([asset, amount]) => (
                <span key={asset} className="text-sm">
                  {asset}: {amount}
                </span>
              ))}
            </div>
          )}
        </CardContent>
      </Card>

      <PendingServiceNote>
        The list of payment requests is loaded from the backend. Until the list
        endpoint exists, this view stays empty rather than showing made-up
        entries.
      </PendingServiceNote>
    </div>
  )
}

export default MyPaymentRequests
import { useCallback, useEffect, useState } from "react"
import Link from "next/link"
import { Button } from "@/components/ui/button"
import { Card, CardContent } from "@/components/ui/card"
import { cancelPaymentRequest, listPaymentRequests, type PaymentRequestSummary } from "@/lib/api-client"
import { formatRequestAmount, resolveRequestView } from "@/lib/payment-request-view"

const LABELS: Record<string, string> = {
  open: "Open",
  partially_paid: "Partially paid",
  paid: "Paid",
  expired: "Expired",
  cancelled: "Cancelled",
}

export function MyPaymentRequests() {
  const [items, setItems] = useState<PaymentRequestSummary[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  const load = useCallback(async () => {
    try {
      setItems(await listPaymentRequests())
      setError(null)
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Could not load your payment requests.")
    }
  }, [])

  async function handleCancel(id: string) {
    if (!window.confirm("Cancel this payment request? It can no longer be paid.")) return
    try {
      await cancelPaymentRequest(id)
      await load()
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "Could not cancel the request.")
    }
  }

  useEffect(() => {
    void load()
  }, [load])

  return (
    <section className="mt-6" aria-labelledby="my-payment-requests">
      <h2 id="my-payment-requests" className="mb-2 text-sm font-semibold">
        Your payment requests
      </h2>
      <Card>
        <CardContent className="divide-y divide-border p-0">
          {error && (
            <p role="alert" className="p-4 text-sm text-destructive">
              {error}
            </p>
          )}
          {!error && items === null && (
            <p className="p-4 text-sm text-muted-foreground">Loading…</p>
          )}
          {items?.length === 0 && (
            <p className="p-4 text-sm text-muted-foreground">No payment requests yet.</p>
          )}
          {items?.map((r) => {
            const view = resolveRequestView(r.status, r.expires_at)
            return (
              <div key={r.id} className="flex items-center justify-between gap-3 p-4 text-sm">
                <div className="min-w-0">
                  <Link href={`/pay/${r.id}`} className="font-medium hover:underline">
                    {formatRequestAmount(r.requested_amount, r.asset)} {r.asset}
                  </Link>
                  <p className="text-xs text-muted-foreground">
                    Paid {formatRequestAmount(r.amount_paid, r.asset)} {r.asset}
                  </p>
                </div>
                <div className="flex shrink-0 items-center gap-2">
                  <span className="rounded-full bg-primary/10 px-2.5 py-0.5 text-xs font-semibold">
                    {LABELS[view]}
                  </span>
                  {view === "open" && r.status === "pending" && (
                    <Button variant="outline" size="sm" onClick={() => void handleCancel(r.id)}>
                      Cancel
                    </Button>
                  )}
                </div>
              </div>
            )
          })}
        </CardContent>
      </Card>
    </section>
  )
}
