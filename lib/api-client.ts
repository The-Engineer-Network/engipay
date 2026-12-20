/**
 * Typed EngiPay API client.
 *
 * All functions are typed against the live v1 routes.  The raw transport
 * helpers (apiRequest, apiPublicRequest, ApiRequestError) live in api.ts;
 * this file adds the per-endpoint signatures so callers never have to
 * hard-code paths or cast response shapes.
 */

export {
  ApiRequestError,
  ApiRequestError as ApiError,
  ACCOUNT_FROZEN_ERROR_CODE,
  ACCOUNT_FROZEN_EVENT,
  readSessionToken,
  writeSessionToken,
  clearSessionToken,
} from "./api.ts"
import {
  ApiRequestError,
  ACCOUNT_FROZEN_ERROR_CODE,
  apiRequest,
  apiPublicRequest,
  clearSessionToken,
} from "./api.ts"
import type { EngiPayTransaction, TransactionPage } from "./engipay-pagination.ts"

/** Returns true only for the API's account-frozen error. */
export function isAccountFrozenError(error: unknown): error is ApiRequestError {
  return error instanceof ApiRequestError && error.code === ACCOUNT_FROZEN_ERROR_CODE
}

/** Returns true only for an API response body containing account_frozen. */
export function isAccountFrozenResponse(body: unknown): boolean {
  if (!body || typeof body !== "object") return false
  const error = (body as { error?: unknown }).error
  return (
    !!error &&
    typeof error === "object" &&
    (error as { code?: unknown }).code === ACCOUNT_FROZEN_ERROR_CODE
  )
}

// ── Shared types ──────────────────────────────────────────────────────────────

export interface NetworkInfo {
  chain: string
  decimals: number
}

export interface AssetInfo {
  symbol: string
  name: string
  decimals: number
  networks: NetworkInfo[]
}

export interface MeResponse {
  tag: string | null
  tier: number
  daily_limit: string
}

export interface NonceResponse {
  nonce: string
}

export interface SessionResponse {
  token: string
  user_id: string
}

export interface StellarChallengeResponse {
  transaction: string
  network_passphrase: string
}

/** One deposit address, as GET /v1/deposit-address returns it. */
export interface DepositAddress {
  chain: string
  address: string
  /** Scannable URI following the chain's open standard. */
  qr_uri: string
}

export interface Balance {
  asset: string
  bucket: "available" | "held"
  amount: string
}

export interface WithdrawalRequest {
  user_id: string
  amount: number
  estimated_network_fee: number
  destination: string
}

export interface WithdrawalResponse {
  id: string
  user_id: string
  amount: number
  estimated_network_fee: number
  status: string
}

export interface TransferRequest {
  from_user_id: string
  to_tag: string
  asset: string
  amount: number
  note?: string
}

export interface TransactionEntry {
  id: string
  kind: string
  reference: string
  created_at: string
}

export interface CreatePaymentRequestInput {
  asset: string
  amount: string
  note?: string
  expiry_minutes?: number
  allow_partial?: boolean
  min_amount?: string
  max_amount?: string
}

export interface CreatePaymentRequestResponse {
  id: string
  uri: string
  expires_at: string
}

export interface PaymentEntry {
  id: string
  amount: string
  asset: string
  chain: string
  tx_hash?: string
  payer_address?: string
  note?: string
  created_at: string
}

export interface PaymentRequestDetail {
  id: string
  recipient_tag?: string
  requested_amount: string
  asset: string
  status: string
  expires_at: string
  settled_at?: string
  allow_partial: boolean
  min_amount?: string
  max_amount?: string
  amount_paid: string
  amount_remaining: string
  payments: PaymentEntry[]
}

export interface PaymentRequestSummary {
  id: string
  requested_amount: string
  asset: string
  status: string
  expires_at: string
  settled_at?: string
  allow_partial: boolean
  amount_paid: string
  amount_remaining: string
  created_at: string
}

// ── Balances & transactions (#671) ────────────────────────────────────────────

export interface BalancesResponse {
  balances: Balance[]
}

export interface TransactionsResponse {
  transactions: TransactionEntry[]
  next_cursor?: string | null
}

/** GET /v1/balances — the signed-in user's balances. */
export async function getBalances(): Promise<BalancesResponse> {
  const result = await apiRequest<BalancesResponse>("/v1/balances")
  return result ?? { balances: [] }
}

/** GET /v1/transactions — paginated transaction history with an optional cursor. */
export async function getTransactions(
  cursor?: string | null
): Promise<TransactionsResponse> {
  const query = cursor ? `?cursor=${encodeURIComponent(cursor)}` : ""
  const result = await apiRequest<TransactionsResponse>(`/v1/transactions${query}`)
  return result ?? { transactions: [], next_cursor: null }
}

// ── EngiPay balances & transaction pages (#801, #806) ────────────────────────

/** One asset balance as the balances hook consumes it: decimal strings only. */
export interface EngiPayAssetBalance {
  asset: string
  available: string
  held: string
}

/** Filters accepted by apiClient.getTransactions; mapped to query params. */
export interface EngiPayTransactionFilters {
  kind?: string
  startDate?: string
  endDate?: string
}

/** One row of GET /v1/transactions, as the backend serializes it. */
interface ApiTransaction {
  id: string
  kind: string
  asset: string
  amount: string
  direction: string
  timestamp: string
  counterparty?: {
    tag?: string | null
    chain?: string | null
    address?: string | null
    tx_hash?: string | null
    description?: string | null
  } | null
}

/** The paginated body of GET /v1/transactions. */
interface ApiTransactionsPage {
  transactions: ApiTransaction[]
  cursor?: string | null
  has_more?: boolean
}

/** One row of GET /v1/balances, as the backend serializes it. */
interface ApiBalance {
  asset: string
  available: string
  held: string
}

/** Maps a backend transaction onto the shape the transaction hook renders. */
function toEngiPayTransaction(transaction: ApiTransaction): EngiPayTransaction {
  const counterparty = transaction.counterparty
  return {
    id: transaction.id,
    type: transaction.kind,
    direction: transaction.direction === "outflow" ? "debit" : "credit",
    amount: transaction.amount,
    asset: transaction.asset,
    created_at: transaction.timestamp,
    status: "completed",
    ...(counterparty?.tx_hash ? { tx_hash: counterparty.tx_hash } : {}),
    ...(counterparty?.description ? { description: counterparty.description } : {}),
    ...(counterparty?.tag ? { counterparty: counterparty.tag } : {}),
  }
}

/**
 * GET /v1/balances — the signed-in user's balances, wrapped in the
 * `{ balances }` envelope the balances hook expects.
 */
export async function getEngiPayBalances(
  token: string
): Promise<{ balances: EngiPayAssetBalance[] }> {
  if (!token) throw new Error("A session token is required")
  const result = await apiRequest<ApiBalance[]>("/v1/balances")
  return {
    balances: (result ?? []).map((balance) => ({
      asset: balance.asset,
      available: balance.available,
      held: balance.held,
    })),
  }
}

/** The API surface the transaction hook consumes. */
export const apiClient = {
  /**
   * GET /v1/transactions — one cursor-paginated page, mapped onto the
   * hook's `TransactionPage` shape.
   */
  async getTransactions(
    options: {
      limit: number
      cursor?: string | null
      filters?: EngiPayTransactionFilters
    },
    token: string
  ): Promise<TransactionPage> {
    if (!token) throw new Error("A session token is required")

    const query = new URLSearchParams({ limit: String(options.limit) })
    if (options.cursor) query.set("cursor", options.cursor)
    if (options.filters?.kind) query.set("kind", options.filters.kind)
    if (options.filters?.startDate) query.set("from_date", options.filters.startDate)
    if (options.filters?.endDate) query.set("to_date", options.filters.endDate)

    const page = await apiRequest<ApiTransactionsPage>(`/v1/transactions?${query.toString()}`)
    if (!page) return { items: [], next_cursor: null }
    return {
      items: (page.transactions ?? []).map(toEngiPayTransaction),
      next_cursor: page.cursor ?? null,
    }
  },
}

// ── Receive & Send (#672) ─────────────────────────────────────────────────────

/**
 * GET /v1/deposit-address?chain= — the deposit address for one network,
 * including the scannable URI shown as the QR code.
 */
export async function getDepositAddress(chain: string): Promise<DepositAddress> {
  const result = await apiRequest<DepositAddress>(
    `/v1/deposit-address?chain=${encodeURIComponent(chain)}`
  )
  if (!result) throw new Error("API did not return a deposit address.")
  return result
}

/** POST /v1/transfers — send funds to another EngiPay user by tag. */
export async function createTransfer(
  req: TransferRequest
): Promise<TransactionEntry> {
  const result = await apiRequest<TransactionEntry>("/v1/transfers", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a transfer.")
  return result
}

// ── Batch Payments (#512) ─────────────────────────────────────────────────────

export interface BatchPaymentStatus {
  batch_id: string
  status: "pending" | "awaiting_approval" | "processing" | "completed" | "cancelled"
  total_rows: number
  processed_rows: number
  successful: number
  failed: number
  requires_approval: boolean
  approved_by?: string | null
}

export interface RowResult {
  row_number: number
  destination: string
  asset: string
  amount: string
  status: "pending" | "success" | "failed"
  tx_hash?: string | null
  error?: string | null
}

// ── P2P Money Requests (#510) ─────────────────────────────────────────────────

export interface MoneyRequestRow {
  id: string
  requester_tag: string | null
  recipient_tag: string | null
  asset: string
  amount: string
  note: string | null
  status: "pending" | "accepted" | "declined" | "expired" | "cancelled"
  expires_at: string
  created_at: string
  /** True when the signed-in user created this request. */
  sent_by_me?: boolean
}

export interface CreateMoneyRequestInput {
  recipient_tag: string
  asset: string
  amount: string
  note?: string
  expiry_hours?: number
}

export interface CreateMoneyRequestResponse {
  id: string
  expires_at: string
}

/** POST /v1/money-requests — ask another EngiPay user to pay you. */
export async function createMoneyRequest(
  req: CreateMoneyRequestInput
): Promise<CreateMoneyRequestResponse> {
  const result = await apiRequest<CreateMoneyRequestResponse>("/v1/money-requests", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a money request.")
  return result
}

/** GET /v1/money-requests — inbox + outbox for the signed-in user. */
export async function listMoneyRequests(): Promise<MoneyRequestRow[]> {
  const result = await apiRequest<MoneyRequestRow[]>("/v1/money-requests")
  return result ?? []
}

/** POST /v1/money-requests/:id/accept — accept and pay a money request (once). */
export async function acceptMoneyRequest(
  id: string,
  idempotencyKey: string
): Promise<void> {
  await apiRequest<void>(`/v1/money-requests/${id}/accept`, {
    method: "POST",
    body: JSON.stringify({ idempotency_key: idempotencyKey }),
  })
}

/** POST /v1/money-requests/:id/decline — decline a money request. */
export async function declineMoneyRequest(id: string): Promise<void> {
  await apiRequest<void>(`/v1/money-requests/${id}/decline`, {
    method: "POST",
  })
}

/** POST /v1/money-requests/:id/cancel — requester cancels a pending request. */
export async function cancelMoneyRequest(id: string): Promise<void> {
  await apiRequest<void>(`/v1/money-requests/${id}/cancel`, {
    method: "POST",
  })
}

// ── Bank accounts (#681) ──────────────────────────────────────────────────────

export interface BankAccount {
  id: string
  bank_code: string
  /** Last 4 digits only — the full number is never returned. */
  account_number_last4: string
  /** The name the payout partner confirmed for this account. */
  account_name: string
  verified: boolean
}

export interface AddBankAccountInput {
  bank_code: string
  account_number: string
}

/** GET /v1/bank-accounts — the signed-in user's linked bank accounts. */
export async function listBankAccounts(): Promise<BankAccount[]> {
  const result = await apiRequest<BankAccount[]>("/v1/bank-accounts")
  return result ?? []
}

/** POST /v1/bank-accounts — link a new bank account. */
export async function addBankAccount(
  req: AddBankAccountInput
): Promise<BankAccount> {
  const result = await apiRequest<BankAccount>("/v1/bank-accounts", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a bank account.")
  return result
}

/** DELETE /v1/bank-accounts/:id — unlink a bank account. */
export async function removeBankAccount(id: string): Promise<void> {
  await apiRequest<void>(`/v1/bank-accounts/${encodeURIComponent(id)}`, {
    method: "DELETE",
  })
}

// ── Convert (#676) ────────────────────────────────────────────────────────────

export interface ConvertQuoteRequest {
  from_asset: string
  to_asset: string
  amount: string
}

/** A live conversion quote, as POST /v1/convert/quote returns it. */
export interface ConvertQuote {
  id: string
  from_asset: string
  to_asset: string
  amount_in: string
  amount_out: string
  fee: string
  /** Rate as "numerator/denominator", e.g. "1000/1". */
  rate: string
  price_sources: string[]
  /** RFC 3339 timestamp; a quote is valid for 30 seconds after issue. */
  expires_at: string
}

export interface ExecuteConversionRequest {
  /** The quote returned by getConvertQuote to execute. */
  quote_id: string
  /** Client-generated key so retries never execute the same quote twice. */
  idempotency_key?: string
}

export interface ExecuteConversionResponse {
  conversion_id: string
  status: string
  amount_out: string
  to_asset: string
}

/** POST /v1/convert/quote — fetch a live conversion quote. */
export async function getConvertQuote(req: ConvertQuoteRequest): Promise<ConvertQuote> {
  const result = await apiRequest<ConvertQuote>("/v1/convert/quote", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a conversion quote.")
  return result
}

/** POST /v1/convert/execute — execute a quoted conversion. */
export async function executeConversion(
  req: ExecuteConversionRequest
): Promise<ExecuteConversionResponse> {
  const result = await apiRequest<ExecuteConversionResponse>("/v1/convert/execute", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a conversion.")
  return result
}


// ── Payment Requests (#690, #620, #730) ───────────────────────────────────────

/** GET /v1/payment-requests/:id — public, no auth required. */
export async function getPaymentRequest(id: string): Promise<PaymentRequestDetail> {
  const result = await apiPublicRequest<PaymentRequestDetail>(
    `/v1/payment-requests/${encodeURIComponent(id)}`
  )
  if (!result) throw new Error("API did not return a payment request.")
  return result
}

/** POST /v1/payment-requests — create a new payment request (authenticated). */
export async function createPaymentRequest(
  req: CreatePaymentRequestInput
): Promise<CreatePaymentRequestResponse> {
  const result = await apiRequest<CreatePaymentRequestResponse>("/v1/payment-requests", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a payment request.")
  return result
}

/** GET /v1/payment-requests — list the signed-in user's payment requests. */
export async function listPaymentRequests(): Promise<PaymentRequestSummary[]> {
  const result = await apiRequest<PaymentRequestSummary[]>("/v1/payment-requests")
  return result ?? []
}

export interface PayPaymentRequestInput {
  amount: string
  idempotency_key: string
}

/** POST /v1/payment-requests/:id/pay — pay a request from EngiPay balance. */
export async function payPaymentRequest(
  id: string,
  req: PayPaymentRequestInput
): Promise<void> {
  await apiRequest<void>(`/v1/payment-requests/${encodeURIComponent(id)}/pay`, {
    method: "POST",
    body: JSON.stringify(req),
  })
}

/** POST /v1/payment-requests/:id/cancel — owner cancels a pending request. */
export async function cancelPaymentRequest(
  id: string
): Promise<{ id: string; status: string }> {
  const result = await apiRequest<{ id: string; status: string }>(
    `/v1/payment-requests/${encodeURIComponent(id)}/cancel`,
    { method: "POST" }
  )
  if (!result) throw new Error("API did not confirm the cancellation.")
  return result
}

export interface RecordPaymentRequestInput {
  amount: string
  chain: string
  tx_hash?: string
  payer_address?: string
  note?: string
}

export interface RecordPaymentResponse {
  payment_id: string
  payment_request_id: string
  request_status: string
  amount_paid: string
  amount_remaining: string
}

/** POST /v1/payment-requests/:id/pay — record a payment against an invoice (public). */
export async function recordPaymentRequestPayment(
  id: string,
  payment: RecordPaymentRequestInput
): Promise<RecordPaymentResponse> {
  const result = await apiPublicRequest<RecordPaymentResponse>(
    `/v1/payment-requests/${encodeURIComponent(id)}/pay`,
    {
      method: "POST",
      body: JSON.stringify(payment),
    }
  )
  if (!result) throw new Error("API did not return payment confirmation.")
  return result
}

// ── Stellar SEP-10 sign-in (#799) ─────────────────────────────────────────────

export interface StellarVerifyRequest {
  transaction: string
  account: string
}

/** GET /v1/auth/stellar/challenge — fetch a SEP-10 challenge transaction to sign. */
export async function requestStellarChallenge(
  account: string
): Promise<StellarChallengeResponse> {
  const result = await apiPublicRequest<StellarChallengeResponse>(
    `/v1/auth/stellar/challenge?account=${encodeURIComponent(account)}`
  )
  if (!result) throw new Error("API did not return a Stellar challenge.")
  return result
}

/** POST /v1/auth/stellar/verify — exchange a signed SEP-10 challenge for a session token. */
export async function verifyStellarChallenge(
  req: StellarVerifyRequest
): Promise<SessionResponse> {
  const result = await apiPublicRequest<SessionResponse>("/v1/auth/stellar/verify", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a session.")
  return result
}

// ── Profile (#684) ────────────────────────────────────────────────────────────

/** GET /v1/me — the signed-in user's tag, KYC tier and daily limit. */
export async function getMe(): Promise<MeResponse> {
  const result = await apiRequest<MeResponse>("/v1/me")
  if (!result) throw new Error("API did not return a profile.")
  return result
}

/** PATCH /v1/me — set the signed-in user's tag. */
export async function setTag(tag: string): Promise<void> {
  await apiRequest<void>("/v1/me", {
    method: "PATCH",
    body: JSON.stringify({ tag }),
  })
}

// ── Withdrawal status (#689) ──────────────────────────────────────────────────

/** Terminal statuses — once reached the status page stops polling. */
export const WITHDRAWAL_FINAL_STATUSES = [
  "completed",
  "failed",
  "cancelled",
] as const

export type WithdrawalFinalStatus = (typeof WITHDRAWAL_FINAL_STATUSES)[number]

export type WithdrawalStatus =
  | "pending"
  | "held"
  | "processing"
  | WithdrawalFinalStatus

export interface Withdrawal {
  id: string
  /** Amount in the smallest currency unit (e.g. kobo, satoshi, stroops). */
  amount: number
  estimated_network_fee: number
  status: WithdrawalStatus
  /** Destination address / account. */
  destination: string
  /** On-chain transaction hash, available once broadcast. */
  tx_hash?: string | null
  /**
   * ISO-8601 timestamp until which funds are held for new-address cooling-off.
   * Present only when status is "held".
   */
  cooling_off_until?: string | null
}

/** GET /v1/withdrawals/:id — fetch a single withdrawal. */
export async function getWithdrawal(id: string): Promise<Withdrawal> {
  const result = await apiRequest<Withdrawal>(`/v1/withdrawals/${id}`)
  if (!result) throw new Error("API did not return a withdrawal.")
  return result
}

// ── Batch payments functions (#512) ───────────────────────────────────────────

/**
 * The API serializes BatchStatus as its Rust variant name ("AwaitingApproval"),
 * while the UI compares snake_case values; normalize either spelling.
 */
function normalizeBatchStatus(raw: string): BatchPaymentStatus["status"] {
  const snake = raw.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase()
  switch (snake) {
    case "pending":
    case "awaiting_approval":
    case "processing":
    case "completed":
    case "cancelled":
      return snake
    default:
      // Unknown statuses keep the batch in its non-terminal default state.
      return "pending"
  }
}

function normalizeRowStatus(raw: string): RowResult["status"] {
  const snake = raw.toLowerCase()
  switch (snake) {
    case "success":
    case "failed":
      return snake
    default:
      return "pending"
  }
}

function normalizeBatch(status: BatchPaymentStatus): BatchPaymentStatus {
  return { ...status, status: normalizeBatchStatus(status.status) }
}

/** POST /v1/batch-payments — upload and validate a CSV batch payment file. */
export async function uploadBatchPayment(file: File | Blob): Promise<BatchPaymentStatus> {
  const formData = new FormData()
  formData.append("csv", file)

  const result = await apiRequest<BatchPaymentStatus>("/v1/batch-payments", {
    method: "POST",
    body: formData,
  })
  if (!result) throw new Error("API did not return batch payment status.")
  return normalizeBatch(result)
}

/** GET /v1/batch-payments/:id — query overall status of a batch payment. */
export async function getBatchPaymentStatus(batchId: string): Promise<BatchPaymentStatus> {
  const result = await apiRequest<BatchPaymentStatus>(`/v1/batch-payments/${batchId}`)
  if (!result) throw new Error("API did not return batch payment status.")
  return normalizeBatch(result)
}

/** GET /v1/batch-payments/:id/rows — query individual row results for a batch. */
export async function getBatchPaymentRows(batchId: string): Promise<RowResult[]> {
  const result = await apiRequest<RowResult[]>(`/v1/batch-payments/${batchId}/rows`)
  return (result ?? []).map((row) => ({ ...row, status: normalizeRowStatus(row.status) }))
}

/** POST /v1/batch-payments/:id/approve — approve a batch requiring a second account. */
export async function approveBatchPayment(batchId: string): Promise<void> {
  await apiRequest<void>(`/v1/batch-payments/${batchId}/approve`, {
    method: "POST",
  })
}

/** POST /v1/batch-payments/:id/execute — execute rows idempotently so re-running never pays twice. */
export async function executeBatchPayment(batchId: string): Promise<BatchPaymentStatus> {
  const result = await apiRequest<BatchPaymentStatus>(
    `/v1/batch-payments/${batchId}/execute`,
    { method: "POST" }
  )
  if (!result) throw new Error("API did not return batch payment status.")
  return normalizeBatch(result)
}

/** POST /v1/batch-payments/:id/cancel — cancel a pending batch. */
export async function cancelBatchPayment(batchId: string): Promise<void> {
  await apiRequest<void>(`/v1/batch-payments/${batchId}/cancel`, {
    method: "POST",
  })
}

// ── Naira SEP-24 anchor functions (#514) ──────────────────────────────────────

export interface InteractiveFlowResponse {
  transaction_id: string
  sep24_id: string
  interactive_url: string
  status: string
}

export interface AnchorTransactionStatus {
  transaction_id: string
  sep24_id: string
  direction: "deposit" | "withdrawal"
  status: string
  amount_requested: string
  amount_in?: string | null
  amount_out?: string | null
  amount_fee?: string | null
  stellar_tx_hash?: string | null
  status_message?: string | null
  started_at: string
  completed_at?: string | null
  deposit_transfer_id?: string | null
  withdrawal_id?: string | null
}

export interface StartDepositRequest {
  amount: string
  memo?: string
}

export interface StartWithdrawalRequest {
  amount: string
  bank_account: string
  bank_code: string
  account_name: string
}

/** POST /v1/naira/deposits — initiate a SEP-24 deposit (NGN -> USDC). */
export async function startNairaDeposit(
  req: StartDepositRequest
): Promise<InteractiveFlowResponse> {
  const result = await apiRequest<InteractiveFlowResponse>("/v1/naira/deposits", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return interactive flow response.")
  return result
}

/** GET /v1/naira/deposits/:id — poll the status of a Naira deposit. */
export async function getNairaDepositStatus(
  transactionId: string
): Promise<AnchorTransactionStatus> {
  const result = await apiRequest<AnchorTransactionStatus>(
    `/v1/naira/deposits/${transactionId}`
  )
  if (!result) throw new Error("API did not return anchor deposit status.")
  return result
}

/** POST /v1/naira/withdrawals — initiate a SEP-24 withdrawal (USDC -> NGN to bank). */
export async function startNairaWithdrawal(
  req: StartWithdrawalRequest
): Promise<InteractiveFlowResponse> {
  const result = await apiRequest<InteractiveFlowResponse>("/v1/naira/withdrawals", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return interactive flow response.")
  return result
}

/** GET /v1/naira/withdrawals/:id — poll the status of a Naira withdrawal. */
export async function getNairaWithdrawalStatus(
  transactionId: string
): Promise<AnchorTransactionStatus> {
  const result = await apiRequest<AnchorTransactionStatus>(
    `/v1/naira/withdrawals/${transactionId}`
  )
  if (!result) throw new Error("API did not return anchor withdrawal status.")
  return result
}

// ── Receipt verification (#805) ───────────────────────────────────────────────

/**
 * A signed receipt as the API accepts it.
 * Supports both the route-level shape {key_id, payload, signature} and the
 * service-level shape {receipt: {...}, signature}.
 */
export type ReceiptBlob =
  | { key_id: string; payload: unknown; signature: string }
  | {
      receipt: {
        receipt_id: string
        receipt_type: string
        ledger_transaction_id: string
        amount_minor: string
        asset: string
        timestamp: string
        key_id: string
        metadata?: Record<string, string>
      }
      signature: string
    }

export interface VerifyReceiptResponse {
  valid: boolean
}

/** POST /v1/receipts/verify — check a receipt's signature against the API's key. */
export async function verifyReceipt(receipt: ReceiptBlob): Promise<VerifyReceiptResponse> {
  const result = await apiPublicRequest<VerifyReceiptResponse>("/v1/receipts/verify", {
    method: "POST",
    body: JSON.stringify({ receipt }),
  })
  if (!result) throw new Error("API did not return a verification response.")
  return result
}

// ── Data export & account deletion (#804) ─────────────────────────────────────

/** One balance row of GET /v1/export. */
interface BalanceExport {
  asset: string
  available_minor: number
  available: string
  held_minor: number
  held: string
}

/** One active hold of GET /v1/export. */
interface HoldExport {
  reference: string
  asset: string
  amount_minor: number
  amount: string
  created_at: string
}

/** One transaction of GET /v1/export. */
interface TransactionExport {
  id: string
  asset: string
  amount_minor: number
  amount: string
  created_at: string
  reference: string
}

/** A JSON copy of the signed-in user's account data. */
export interface AccountExport {
  user_id: string
  generated_at: string
  balances: BalanceExport[]
  active_holds?: HoldExport[]
  transactions?: TransactionExport[]
}

/** GET /v1/export — download the signed-in user's account data. */
export async function exportData(): Promise<AccountExport> {
  const result = await apiRequest<AccountExport>(
    "/v1/export?include_transactions=true&include_holds=true"
  )
  if (!result) throw new Error("API did not return an export.")
  return result
}

/** A pending account-deletion request, as the deletion routes return it. */
export interface DeletionRequest {
  request_id: string
  created_at: string
  status: string
}

/** POST /v1/deletion-request — request deletion of the account and its data. */
export async function requestAccountDeletion(): Promise<DeletionRequest> {
  const result = await apiRequest<DeletionRequest>("/v1/deletion-request", {
    method: "POST",
    body: JSON.stringify({ delete_transactions: true }),
  })
  if (!result) throw new Error("API did not create a deletion request.")
  return result
}

/** GET /v1/deletion-request — the latest deletion request, or null when none exists. */
export async function getDeletionRequest(): Promise<DeletionRequest | null> {
  const result = await apiRequest<DeletionRequest>("/v1/deletion-request")
  return result ?? null
}
