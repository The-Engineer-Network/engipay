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

// ── Receipt verification (#805) ──────────────────────────────────────────────

/**
 * A signed receipt blob as produced by `services/receipts.rs`.
 * `payload` is the canonical JSON string that was signed; `signature` is the
 * base64 signature over that payload; `key_id` identifies the signing key.
 */
export interface ReceiptBlob {
  key_id: string
  payload: string
  signature: string
}

/** Result of verifying a receipt blob against the API's signing keys. */
export interface ReceiptVerificationResult {
  valid: boolean
  key_id?: string
  reason?: string
}

/**
 * POST /v1/receipts/verify — verify a signed receipt blob.
 * Returns the verification result; throws only on transport/API errors.
 */
export async function verifyReceipt(
  blob: ReceiptBlob
): Promise<ReceiptVerificationResult> {
  const result = await apiPublicRequest<ReceiptVerificationResult>(
    "/v1/receipts/verify",
    {
      method: "POST",
      body: JSON.stringify(blob),
    }
  )
  if (!result) throw new Error("API did not return a verification result.")
  return result
}

// ── Account deletion & data export (#804) ────────────────────────────────────

/** Status of an account deletion request. */
export type DeletionRequestStatus =
  | "pending"
  | "scheduled"
  | "completed"
  | "cancelled"

export interface DeletionRequest {
  id: string
  status: DeletionRequestStatus
  /** ISO-8601 timestamp when the deletion is scheduled to run. */
  scheduled_for?: string | null
  created_at?: string
  updated_at?: string
}

/**
 * POST /v1/deletion-request — request deletion of the signed-in account.
 * If a deletion request already exists the API returns the existing one.
 */
export async function requestAccountDeletion(): Promise<DeletionRequest> {
  const result = await apiRequest<DeletionRequest>("/v1/deletion-request", {
    method: "POST",
  })
  if (!result) throw new Error("API did not return a deletion request.")
  return result
}

/** GET /v1/deletion-request — fetch the current deletion request, if any. */
export async function getDeletionRequest(): Promise<DeletionRequest | null> {
  return apiRequest<DeletionRequest | null>("/v1/deletion-request")
}

/** A downloadable data export returned by GET /v1/export. */
export interface ExportDataFile {
  blob: Bl
