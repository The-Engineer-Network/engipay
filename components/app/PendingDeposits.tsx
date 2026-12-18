"use client"

import { Clock } from "lucide-react"
import { cn } from "@/lib/utils"
import type { PendingDeposit } from "@/lib/pending-deposits-types"

const CHAIN_LABEL: Record<string, string> = {
  bitcoin: "Bitcoin",
  base: "Base",
  stellar: "Stellar",
}

const ASSET_ICON: Record<string, string> = {
  BTC: "₿",
  USDC: "💵",
  ETH: "🔷",
  XLM: "✨",
}

interface ConfirmationBarProps {
  confirmations: number
  required: number
}

function ConfirmationBar({ confirmations, required }: ConfirmationBarProps) {
  const pct = required > 0 ? Math.min((confirmations / required) * 100, 100) : 0
  return (
    <div className="mt-1.5 flex items-center gap-2">
      <div
        role="progressbar"
        aria-valuenow={confirmations}
        aria-valuemin={0}
        aria-valuemax={required}
        aria-label={`${confirmations} of ${required} confirmations`}
        className="h-1.5 flex-1 overflow-hidden rounded-full bg-muted"
      >
        <div
          className="h-full rounded-full bg-warning transition-all duration-500"
          style={{ width: `${pct}%` }}
        />
      </div>
      <span className="shrink-0 text-[10px] tabular-nums text-muted-foreground">
        {confirmations}/{required}
      </span>
    </div>
  )
}

interface PendingDepositItemProps {
  deposit: PendingDeposit
  compact?: boolean
}

function PendingDepositItem({ deposit, compact }: PendingDepositItemProps) {
  const chainLabel = CHAIN_LABEL[deposit.chain] ?? deposit.chain
  const icon = ASSET_ICON[deposit.asset] ?? "🪙"

  return (
    <li className="glass-panel flex items-start gap-3 p-3">
      {/* Icon */}
      <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-warning/15 text-sm">
        <Clock className="h-4 w-4 text-warning" aria-hidden="true" />
      </span>

      {/* Body */}
      <div className="min-w-0 flex-1">
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-sm font-medium">
            {icon} {chainLabel} deposit
          </span>
          <span className="shrink-0 font-semibold tabular-nums text-sm">
            +{deposit.amount} {deposit.asset}
          </span>
        </div>

        <ConfirmationBar
          confirmations={deposit.confirmations}
          required={deposit.required_confirmations}
        />

        {!compact && (
          <p className="mt-1 text-[11px] text-muted-foreground">
            Waiting for confirmations — will credit automatically
          </p>
        )}
      </div>
    </li>
  )
}

interface PendingDepositsProps {
  deposits: PendingDeposit[]
  /** When true, skips the section heading and renders a tighter list */
  compact?: boolean
  className?: string
}

/**
 * Renders a list of inbound deposits waiting for on-chain confirmations.
 * Returns null when the list is empty so it takes no space when unused.
 */
export function PendingDeposits({ deposits, compact, className }: PendingDepositsProps) {
  if (deposits.length === 0) return null

  return (
    <section
      aria-label="Pending deposits"
      className={cn("space-y-2", className)}
    >
      {!compact && (
        <h2 className="text-sm font-semibold tracking-tight text-muted-foreground uppercase">
          Awaiting confirmations
        </h2>
      )}
      <ul className="space-y-2">
        {deposits.map((d) => (
          <PendingDepositItem key={d.reference} deposit={d} compact={compact} />
        ))}
      </ul>
    </section>
  )
}
