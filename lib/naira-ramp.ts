/**
 * Client-side utilities and types for Naira on/off-ramp via Stellar SEP-24 anchor (#514).
 */

export interface NigerianBank {
  name: string
  code: string
}

/**
 * The states a SEP-24 transaction can be in. These are the values of the
 * `anchor_status` enum the api crate stores.
 */
export type Sep24TransactionState =
  | "incomplete"
  | "pending_user_transfer_start"
  | "pending_anchor"
  | "pending_stellar"
  | "pending_external"
  | "pending_user"
  | "completed"
  | "expired"
  | "error"

export const SUPPORTED_NIGERIAN_BANKS: NigerianBank[] = [
  { name: "Access Bank", code: "044" },
  { name: "Guaranty Trust Bank (GTBank)", code: "058" },
  { name: "Zenith Bank", code: "057" },
  { name: "First Bank of Nigeria", code: "011" },
  { name: "United Bank for Africa (UBA)", code: "033" },
  { name: "Kuda Bank", code: "090267" },
  { name: "OPay", code: "090405" },
  { name: "PalmPay", code: "090552" },
  { name: "Stanbic IBTC Bank", code: "221" },
  { name: "Sterling Bank", code: "232" },
]

/**
 * Validates a Nigerian Bank Account Number (NUBAN).
 * Must be strictly 10 digits.
 */
export function isValidNuban(accountNumber: string): boolean {
  const trimmed = accountNumber.trim()
  return trimmed.length === 10 && /^[0-9]{10}$/.test(trimmed)
}

/**
 * Validates a Nigerian bank code.
 */
export function isValidBankCode(code: string): boolean {
  const trimmed = code.trim()
  return SUPPORTED_NIGERIAN_BANKS.some((b) => b.code === trimmed)
}

/**
 * The bank with this code, or undefined when the code is not one we support.
 */
export function getBankByCode(code: string): NigerianBank | undefined {
  const trimmed = code.trim()
  return SUPPORTED_NIGERIAN_BANKS.find((b) => b.code === trimmed)
}

/**
 * A transaction in a terminal state will not change again, so the caller can
 * stop polling it.
 */
export function isSep24Terminal(status: string): boolean {
  return getSep24StatusLabel(status).isTerminal
}

/**
 * A transaction in a successful state has settled.
 */
export function isSep24Success(status: string): boolean {
  return getSep24StatusLabel(status).isSuccess
}

/**
 * User-friendly status message for each SEP-24 transaction state.
 */
export function getSep24StatusLabel(status: string): { label: string; description: string; isTerminal: boolean; isSuccess: boolean } {
  switch (status.toLowerCase()) {
    case "incomplete":
      return {
        label: "Awaiting Input",
        description: "Please complete the interactive verification in the anchor window.",
        isTerminal: false,
        isSuccess: false,
      }
    case "pending_user_transfer_start":
    case "pending_anchor":
      return {
        label: "Processing by Anchor",
        description: "The anchor is reviewing and processing your transfer.",
        isTerminal: false,
        isSuccess: false,
      }
    case "pending_stellar":
      return {
        label: "Moving on Stellar",
        description: "Stellar network transaction is being broadcast.",
        isTerminal: false,
        isSuccess: false,
      }
    case "pending_external":
      return {
        label: "Bank Transfer in Progress",
        description: "Funds have been dispatched to the destination bank account.",
        isTerminal: false,
        isSuccess: false,
      }
    case "completed":
      return {
        label: "Completed",
        description: "The transaction has successfully finished and funds are settled.",
        isTerminal: true,
        isSuccess: true,
      }
    case "expired":
      return {
        label: "Expired",
        description: "The interactive session timed out before completion.",
        isTerminal: true,
        isSuccess: false,
      }
    case "error":
      return {
        label: "Failed",
        description: "The anchor encountered an error processing this transaction.",
        isTerminal: true,
        isSuccess: false,
      }
    default:
      return {
        label: "In Progress",
        description: "Transaction is being processed.",
        isTerminal: false,
        isSuccess: false,
      }
  }
}

/**
 * A transaction can be continued when it is not in a terminal state, i.e. the
 * user still has an interactive step (or anchor processing) to finish.
 */
export function canContinueSep24Transaction(status: string): boolean {
  return !isSep24Terminal(status)
}

/**
 * Builds the link the user can follow to resume an unfinished anchor flow.
 * Returns null when the transaction can no longer be continued.
 */
export function getSep24ResumeUrl(
  transaction: { id: string; status: string; more_info_url?: string | null },
  direction: "deposit" | "withdrawal",
): string | null {
  if (!canContinueSep24Transaction(transaction.status)) return null
  if (transaction.more_info_url) return transaction.more_info_url
  const base = direction === "deposit" ? "/buy" : "/sell"
  return `${base}?transaction=${encodeURIComponent(transaction.id)}`
}

/**
 * Coarse grouping of SEP-24 states used by the history list to bucket
 * transactions into "pending", "completed" and "failed" sections.
 */
export type Sep24StatusGroup = "pending" | "completed" | "failed"

export function getSep24StatusGroup(status: string): Sep24StatusGroup {
  const normalized = status.toLowerCase()
  if (normalized === "completed") return "completed"
  if (normalized === "expired" || normalized === "error") return "failed"
  return "pending"
}

/**
 * True when at least one transaction in the list is still pending, meaning the
 * history list should keep refreshing statuses.
 */
export function hasPendingSep24Transactions(
  transactions: Array<{ status: string }>,
): boolean {
  return transactions.some((t) => getSep24StatusGroup(t.status) === "pending")
}
