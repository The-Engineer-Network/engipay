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
  clearSessionToken,
} from "./api.ts"
import {
  ApiRequestError,
  ACCOUNT_FROZEN_ERROR_CODE,
  apiRequest,
  apiPublicRequest,
  clearSessionToken,
  readSessionToken as readRawSessionToken,
  writeSessionToken as writeRawSessionToken,
} from "./api.ts"

/** The signed-in session token, or null when missing or malformed. */
export function readSessionToken(): string | null {
  const token = readRawSessionToken()
  if (typeof token !== "string" || token.length === 0 || /\s/.test(token)) {
    return null
  }
  return token
}

/** Keeps the session token after a successful sign-in, or clears it if blank/malformed. */
export function writeSessionToken(token: string): void {
  if (typeof token !== "string" || token.length === 0 || /\s/.test(token)) {
    clearSessionToken()
    return
  }
  writeRawSessionToken(token)
}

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

export interface StellarVerifyRequest {
  transaction: string
  account: string
}

// ── Stellar SEP-10 auth (#799) ────────────────────────────────────────────────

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

export interface DepositAddress {
  address: string
  asset: string
  chain: string
  memo?: string
}

export interface Balance {
  asset: string
  bucket: "available" | "held"
  amount: string
}

// ── Withdrawals (#800) ───────────────────────────────────────────────────────

/** Terminal statuses — once reached the status page stops polling. */
export const WITHDRAWAL_FINAL_STATUSES = [
  "completed",
  "failed",
] as const

export type WithdrawalFinalStatus = (typeof WITHDRAWAL_FINAL_STATUSES)[number]

/** Every withdrawal status the EngiPay API and chain worker can return. */
export type WithdrawalStatus =
  | "pending_broadcast"
  | "cooling_off"
  | "broadcasting"
  | "broadcast_accepted"
  | "confirmed"
  | "pending_manual_review"
  | WithdrawalFinalStatus

export interface CreateWithdrawalRequest {
  amount: number
  estimated_network_fee: number
  destination: string
  /** Asset to withdraw, e.g. `USDC`, `XLM`, `ETH`, `BTC`. */
  asset: string
  /** Chain the withdrawal is sent on, e.g. `stellar`, `base`, `bitcoin`. */
  chain: string
}

export type WithdrawalRequest = CreateWithdrawalRequest

export interface WithdrawalReceiptPayload {
  receipt_id: string
  receipt_type: string
  ledger_transaction_id: string
  amount_minor: string
  asset: string
  timestamp: string
  key_id: string
  metadata?: Record<string, string>
}

export interface SignedWithdrawalReceipt {
  receipt: WithdrawalReceiptPayload
  signature: string
}

export interface WithdrawalResponse {
  id: string
  user_id: string
  amount: number
  estimated_network_fee: number
  status: WithdrawalStatus
  receipt: SignedWithdrawalReceipt
}

export interface Withdrawal {
  id: string
  /** Amount in the asset's smallest unit (e.g. stroops, wei, satoshis). */
  amount: number
  estimated_network_fee: number
  /** Destination on-chain address. */
  destination: string
  status: WithdrawalStatus
  /**
   * ISO-8601 timestamp until which funds are held for new-address cooling-off.
   * Present only when status is "cooling_off".
   */
  cooling_off_until?: string | null
  /** On-chain transaction hash, available once accepted by the network. */
  tx_hash?: string | null
}

function generateIdempotencyKey(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return globalThis.crypto.randomUUID()
  }
  return `${Date.now()}-${Math.random().toString(36).slice(2)}`
}

/**
 * POST /v1/withdrawals — request an on-chain withdrawal.
 * Sends an `Idempotency-Key` header so retries do not create duplicate withdrawals.
 */
export async function createWithdrawal(
  request: CreateWithdrawalRequest,
  idempotencyKey?: string
): Promise<WithdrawalResponse> {
  const key = idempotencyKey?.trim() || generateIdempotencyKey()
  const result = await apiRequest<WithdrawalResponse>("/v1/withdrawals", {
    method: "POST",
    headers: {
      "Idempotency-Key": key,
    },
    body: JSON.stringify(request),
  })
  if (!result) throw new Error("API did not return a withdrawal.")
  return result
}

/** GET /v1/withdrawals/:id — fetch a single withdrawal. */
export async function getWithdrawal(id: string): Promise<Withdrawal> {
  const result = await apiRequest<Withdrawal>(
    `/v1/withdrawals/${encodeURIComponent(id)}`
  )
  if (!result) throw new Error("API did not return a withdrawal.")
  return result
}

// ── Batch payments (#803) ────────────────────────────────────────────────────

/** Lifecycle status of a batch payment job. */
export type BatchPaymentStatus =
  | "pending"
  | "uploaded"
  | "validated"
  | "approved"
  | "processing"
  | "completed"
  | "failed"
  | "cancelled"

/** Per-row outcome returned by the batch payments API. */
export interface RowResult {
  row_number: number
  recipient: string
  amount: string
  asset?: string
  status: "pending" | "success" | "failed" | "skipped"
  tx_hash?: string | null
  error?: string | null
}

/** Summary returned when a batch CSV is uploaded. */
export interface BatchPaymentUploadResponse {
  batch_id: string
  status: BatchPaymentStatus
  total_rows: number
  valid_rows: number
  invalid_rows: number
}

/** Status payload for a batch payment job. */
export interface BatchPaymentStatusResponse {
  batch_id: string
  status: BatchPaymentStatus
  total_rows: number
  processed_rows: number
  success_rows: number
  failed_rows: number
  created_at?: string
  updated_at?: string
}

/** Paginated row results for a batch payment job. */
export interface BatchPaymentRowsResponse {
  batch_id: string
  rows: RowResult[]
  page: number
  page_size: number
  total: number
  has_more: boolean
}

/**
 * POST /v1/batch-payments — upload a CSV file of batch payments.
 * Uses multipart/form-data so the CSV is streamed as a file part.
 */
export async function uploadBatchPayment(
  file: File | Blob,
  filename?: string
): Promise<BatchPaymentUploadResponse> {
  const form = new FormData()
  const name =
    filename ?? (typeof File !== "undefined" && file instanceof File ? file.name : "batch.csv")
  form.append("file", file, name)
  const result = await apiRequest<BatchPaymentUploadResponse>("/v1/batch-payments", {
    method: "POST",
    body: form,
  })
  if (!result) throw new Error("API did not return a batch payment upload result.")
  return result
}

/** GET /v1/batch-payments/:id — fetch the status of a batch payment job. */
export async function getBatchPaymentStatus(
  batchId: string
): Promise<BatchPaymentStatusResponse> {
  const result = await apiRequest<BatchPaymentStatusResponse>(
    `/v1/batch-payments/${encodeURIComponent(batchId)}`
  )
  if (!result) throw new Error("API did not return a batch payment status.")
  return result
}

/** GET /v1/batch-payments/:id/rows — fetch paginated row results. */
export async function getBatchPaymentRows(
  batchId: string,
  page = 1,
  pageSize = 50
): Promise<BatchPaymentRowsResponse> {
  const params = new URLSearchParams({
    page: String(page),
    page_size: String(pageSize),
  })
  const result = await apiRequest<BatchPaymentRowsResponse>(
    `/v1/batch-payments/${encodeURIComponent(batchId)}/rows?${params.toString()}`
  )
  if (!result) throw new Error("API did not return batch payment rows.")
  return result
}

/** POST /v1/batch-payments/:id/approve — approve a validated batch for execution. */
export async function approveBatchPayment(
  batchId: string
): Promise<BatchPaymentStatusResponse> {
  const result = await apiRequest<BatchPaymentStatusResponse>(
    `/v1/batch-payments/${encodeURIComponent(batchId)}/approve`,
    { method: "POST" }
  )
  if (!result) throw new Error("API did not return an approved batch payment.")
  return result
}

/** POST /v1/batch-payments/:id/execute — execute an approved batch payment. */
export async function executeBatchPayment(
  batchId: string
): Promise<BatchPaymentStatusResponse> {
  const result = await apiRequest<BatchPaymentStatusResponse>(
    `/v1/batch-payments/${encodeURIComponent(batchId)}/execute`,
    { method: "POST" }
  )
  if (!result) throw new Error("API did not return an executed batch payment.")
  return result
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
}
