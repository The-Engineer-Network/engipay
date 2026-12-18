/**
 * Shared type for a pending (unconfirmed) inbound deposit.
 *
 * Matches the shape returned by GET /v1/deposits/pending.
 * Imported by both hooks/use-pending-deposits.ts and the test file so neither
 * has to redeclare it.
 */
export interface PendingDeposit {
  /** Stable identifier matching the eventual ledger reference,
   *  e.g. "bitcoin:<txid>:<vout>" */
  reference: string
  /** "stellar" | "base" | "bitcoin" */
  chain: string
  /** "XLM" | "USDC" | "BTC" | "ETH" */
  asset: string
  /** Raw integer in the asset's smallest unit */
  amount_minor: number
  /** Fixed-decimal string, e.g. "0.00100000" */
  amount: string
  /** Confirmations seen on the last watcher poll */
  confirmations: number
  /** Confirmations required by this chain before crediting */
  required_confirmations: number
  /** ISO-8601 timestamp of first observation */
  first_seen_at: string
}
