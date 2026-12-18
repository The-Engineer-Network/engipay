import { useMemo, useEffect, useState } from "react"
import { useWallet } from "@/contexts/WalletContext"
import { useEngiPayBalances } from "@/hooks/use-engipay-balances"
import type { ChecklistState } from "@/components/dashboard/GettingStartedChecklist"

/**
 * Hook to compute the getting-started checklist state based on real account data.
 *
 * @returns ChecklistState driven by wallet connection, balance, KYC tier, and payout account
 */
export function useChecklistState(): ChecklistState {
  const { address } = useWallet()
  const { balances } = useEngiPayBalances()
  const [isDismissed, setIsDismissed] = useState(false)

  // Check if checklist was previously dismissed
  useEffect(() => {
    if (typeof window !== "undefined") {
      const dismissed = localStorage.getItem("engipay-checklist-dismissed")
      setIsDismissed(dismissed === "true")
    }
  }, [])

  const state = useMemo<ChecklistState>(() => {
    // User has connected wallet if address is present
    const hasConnectedWallet = Boolean(address)

    // User has made a deposit if any balance > 0
    const hasDeposit = balances.some((b) => {
      const available = parseFloat(b.available || "0")
      const held = parseFloat(b.held || "0")
      return available + held > 0
    })

    // TODO: Fetch KYC tier from backend API when available
    // For now, default to "none"
    const hasKycTier: ChecklistState["hasKycTier"] = "none"

    // TODO: Fetch payout account status from backend API when available
    // For now, default to false
    const hasPayoutAccount = false

    return {
      hasConnectedWallet,
      hasDeposit,
      hasKycTier,
      hasPayoutAccount,
    }
  }, [address, balances])

  return state
}

/**
 * Returns whether the checklist should be shown.
 * Checklist is hidden if complete or permanently dismissed.
 */
export function useShouldShowChecklist(state: ChecklistState): boolean {
  const [isDismissed, setIsDismissed] = useState(false)

  useEffect(() => {
    if (typeof window !== "undefined") {
      const dismissed = localStorage.getItem("engipay-checklist-dismissed")
      setIsDismissed(dismissed === "true")
    }
  }, [])

  const isComplete =
    state.hasConnectedWallet &&
    state.hasDeposit &&
    state.hasKycTier !== "none" &&
    state.hasPayoutAccount

  return !isDismissed && !isComplete
}
