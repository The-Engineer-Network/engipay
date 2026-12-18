"use client"

import { useState } from "react"
import Link from "next/link"
import { X, Check, ChevronRight, Wallet, Upload, ShieldCheck, CreditCard } from "lucide-react"
import { cn } from "@/lib/utils"

export interface ChecklistState {
  hasConnectedWallet: boolean
  hasDeposit: boolean
  hasKycTier: "none" | "tier1" | "tier2" | "tier3"
  hasPayoutAccount: boolean
}

interface GettingStartedChecklistProps {
  state: ChecklistState
  onDismiss?: () => void
}

interface ChecklistStep {
  id: string
  title: string
  description: string
  href: string
  icon: typeof Wallet
  isComplete: (state: ChecklistState) => boolean
}

const CHECKLIST_STEPS: ChecklistStep[] = [
  {
    id: "wallet",
    title: "Connect your wallet",
    description: "Connect Freighter or MetaMask to get started",
    href: "/dashboard",
    icon: Wallet,
    isComplete: (state) => state.hasConnectedWallet,
  },
  {
    id: "deposit",
    title: "Make your first deposit",
    description: "Fund your account to start sending payments",
    href: "/fund",
    icon: Upload,
    isComplete: (state) => state.hasDeposit,
  },
  {
    id: "kyc",
    title: "Verify your identity",
    description: "Complete KYC to unlock higher limits",
    href: "/settings",
    icon: ShieldCheck,
    isComplete: (state) => state.hasKycTier !== "none",
  },
  {
    id: "payout",
    title: "Add a payout account",
    description: "Link your bank account for Naira withdrawals",
    href: "/settings",
    icon: CreditCard,
    isComplete: (state) => state.hasPayoutAccount,
  },
]

export function GettingStartedChecklist({ state, onDismiss }: GettingStartedChecklistProps) {
  const [isDismissed, setIsDismissed] = useState(false)

  const completedSteps = CHECKLIST_STEPS.filter((step) => step.isComplete(state))
  const progress = (completedSteps.length / CHECKLIST_STEPS.length) * 100
  const isComplete = completedSteps.length === CHECKLIST_STEPS.length

  const handleDismiss = () => {
    setIsDismissed(true)
    onDismiss?.()
    // Persist dismissal to localStorage
    if (typeof window !== "undefined") {
      localStorage.setItem("engipay-checklist-dismissed", "true")
    }
  }

  // Don't show if dismissed or complete
  if (isDismissed || isComplete) {
    return null
  }

  return (
    <section
      aria-labelledby="getting-started-heading"
      className="glass-panel relative overflow-hidden border-2 border-primary/20 p-6"
    >
      {/* Dismiss button */}
      <button
        type="button"
        onClick={handleDismiss}
        className="absolute right-4 top-4 rounded-full p-1.5 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
        aria-label="Dismiss checklist"
      >
        <X className="h-4 w-4" />
      </button>

      {/* Header */}
      <div className="mb-6 pr-10">
        <h2
          id="getting-started-heading"
          className="text-lg font-semibold tracking-tight"
        >
          Getting started with EngiPay
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          Complete these steps to unlock the full platform
        </p>
      </div>

      {/* Progress bar */}
      <div className="mb-6">
        <div className="mb-2 flex items-center justify-between text-xs">
          <span className="font-medium">
            {completedSteps.length} of {CHECKLIST_STEPS.length} complete
          </span>
          <span className="text-muted-foreground">{Math.round(progress)}%</span>
        </div>
        <div className="h-2 overflow-hidden rounded-full bg-muted">
          <div
            className="h-full bg-primary transition-all duration-500"
            style={{ width: `${progress}%` }}
            role="progressbar"
            aria-valuenow={progress}
            aria-valuemin={0}
            aria-valuemax={100}
          />
        </div>
      </div>

      {/* Checklist steps */}
      <ul className="space-y-3">
        {CHECKLIST_STEPS.map((step) => {
          const StepIcon = step.icon
          const isComplete = step.isComplete(state)

          return (
            <li key={step.id}>
              <Link
                href={step.href}
                className={cn(
                  "group flex items-start gap-4 rounded-lg border p-4 transition-all",
                  isComplete
                    ? "border-transparent bg-success/10 text-success"
                    : "border-border bg-card hover:border-primary/50 hover:bg-card/80"
                )}
              >
                {/* Icon or checkmark */}
                <span
                  className={cn(
                    "flex h-10 w-10 shrink-0 items-center justify-center rounded-full",
                    isComplete
                      ? "bg-success/20"
                      : "bg-muted text-muted-foreground group-hover:bg-primary/15 group-hover:text-primary"
                  )}
                >
                  {isComplete ? (
                    <Check className="h-5 w-5" aria-hidden="true" />
                  ) : (
                    <StepIcon className="h-5 w-5" aria-hidden="true" />
                  )}
                </span>

                {/* Content */}
                <div className="flex-1 space-y-1">
                  <div className="flex items-center gap-2">
                    <span
                      className={cn(
                        "text-sm font-semibold",
                        isComplete ? "line-through" : ""
                      )}
                    >
                      {step.title}
                    </span>
                    {isComplete && (
                      <span className="rounded-full bg-success/20 px-2 py-0.5 text-[10px] font-medium uppercase tracking-wide text-success">
                        Done
                      </span>
                    )}
                  </div>
                  <p
                    className={cn(
                      "text-xs",
                      isComplete ? "text-success/80" : "text-muted-foreground"
                    )}
                  >
                    {step.description}
                  </p>
                </div>

                {/* Arrow */}
                {!isComplete && (
                  <ChevronRight
                    className="h-4 w-4 shrink-0 text-muted-foreground transition-transform group-hover:translate-x-0.5 group-hover:text-primary"
                    aria-hidden="true"
                  />
                )}
              </Link>
            </li>
          )
        })}
      </ul>
    </section>
  )
}
