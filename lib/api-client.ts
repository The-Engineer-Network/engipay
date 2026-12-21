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

// ── Authenticated endpoints ───────────────────────────────────────────────────

/** GET /v1/me — the signed-in user's tag, tier and daily limit. */
export async function getMe(): Promise<MeResponse> {
  const result = await apiRequest<MeResponse>("/v1/me")
  if (!result) throw new Error("API did not return account info.")
  return result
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

// ── Receive & Send (#672) ─────────────────────────────────────────────────────

export interface DepositAddressesResponse {
  addresses: DepositAddress[]
}

/** GET /v1/deposit-addresses — the signed-in user's deposit addresses. */
export async function getDepositAddresses(): Promise<DepositAddressesResponse> {
  const result = await apiRequest<DepositAddressesResponse>("/v1/deposit-addresses")
  return result ?? { addresses: [] }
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
  bank_name: string
  account_name: string
  /** Masked account number, e.g. "****1234". */
  masked_number: string
  created_at?: string
}

export interface AddBankAccountInput {
  bank_name: string
  account_name: string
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

// ── Convert (#676, #801) ──────────────────────────────────────────────────────

/** Request body for POST /v1/convert/quote (`routes/convert.rs`). */
export interface ConvertQuoteRequest {
  from_asset: string
  to_asset: string
  /** Amount of `from_asset` in its smallest unit, as a decimal integer string. */
  amount: string
}

/** Priced conversion quote returned by POST /v1/convert/quote (`routes/convert.rs`). */
export interface ConvertQuote {
  id: string
  from_asset: string
  to_asset: string
  /** Amount in (source), smallest unit, decimal string. */
  amount_in: string
  /** Amount out (target), smallest unit, decimal string. */
  amount_out: string
  /** Fee deducted from `amount_in`, in source-asset smallest units. */
  fee: string
  /** Rate as "numerator/denominator" (to_minor per from_minor). */
  rate: string
  /** Price source identifiers used to calculate this quote. */
  price_sources: string[]
  /** RFC 3339 instant after which this quote can no longer be executed. */
  expires_at: string
}

/** Request body for POST /v1/convert/execute (`routes/convert.rs`). */
export interface ExecuteConversionRequest {
  quote_id: string
}

/** Result returned by POST /v1/convert/execute (`routes/convert.rs`). */
export interface ExecuteConversionResponse {
  conversion_id: string
  status: string
  /** Amount credited to the user in `to_asset` smallest units, decimal string. */
  amount_out: string
  to_asset: string
}

/**
 * Derives a deterministic Idempotency-Key header from the quote id so
 * double clicks or retries cannot convert the same quote twice.
 */
export function convertIdempotencyKey(quoteId: string): string {
  return `convert:${quoteId}`
}

/** POST /v1/convert/quote — fetch a live conversion quote. */
export async function getConvertQuote(
  req: ConvertQuoteRequest
): Promise<ConvertQuote> {
  const result = await apiRequest<ConvertQuote>("/v1/convert/quote", {
    method: "POST",
    body: JSON.stringify(req),
  })
  if (!result) throw new Error("API did not return a conversion quote.")
  return result
}

/** POST /v1/convert/execute — execute a quoted conversion atomically. */
export async function executeConversion(
  req: ExecuteConversionRequest
): Promise<ExecuteConversionResponse> {
  const quoteId = req.quote_id.trim()
  if (!quoteId) {
    throw new ApiRequestError(400, "bad_request", "A quote id is required.")
  }
  const result = await apiRequest<ExecuteConversionResponse>("/v1/convert/execute", {
    method: "POST",
    headers: {
      "Idempotency-Key": convertIdempotencyKey(quoteId),
    },
    body: JSON.stringify({ quote_id: quoteId }),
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

// ── KYC / identity verification (#857) ────────────────────────────────────────

export interface KycSessionResponse {
  provider_ref: string
  redirect_url: string
  /** Alias for redirect_url, used by older callers. */
  url: string
  tier: number
  outcome: string
}

export interface LatestKycSession {
  provider_ref: string
  outcome: string
  tier: number
  tier_before: number
  created_at: string
}

export interface KycStatus {
  status: "unverified" | "pending" | "verified" | "rejected"
  tier?: number
  outcome?: string
  provider_ref?: string
  created_at?: string
}

/** POST /v1/kyc/session — start a KYC session and return the provider flow URL. */
export async function startKycSession(): Promise<KycSessionResponse> {
  const result = await apiRequest<{
    provider_ref: string
    redirect_url: string
    tier: number
    outcome: string
  }>("/v1/kyc/session", { method: "POST" })
  if (!result) throw new Error("API did not return a KYC session.")
  return {
    provider_ref: result.provider_ref,
    redirect_url: result.redirect_url,
    url: result.redirect_url,
    tier: result.tier,
    outcome: result.outcome,
  }
}

/** GET /v1/kyc/session — the caller's latest KYC session. */
export async function getKycSession(): Promise<LatestKycSession> {
  const result = await apiRequest<LatestKycSession>("/v1/kyc/session")
  if (!result) throw new Error("API did not return a KYC session.")
  return result
}

/** Back-compat alias used by older screens. */
export async function getKycStatus(): Promise<KycStatus> {
  try {
    const session = await getKycSession()
    const status =
      session.outcome === "verified"
        ? "verified"
        : session.outcome === "pending"
          ? "pending"
          : session.outcome === "failed"
            ? "rejected"
            : "unverified"
    return {
      status,
      tier: session.tier,
      outcome: session.outcome,
      provider_ref: session.provider_ref,
      created_at: session.created_at,
    }
  } catch (error) {
    if (error instanceof ApiRequestError && error.status === 404) {
      return { status: "unverified" }
    }
    throw error
  }
}

/** Alias names for compatibility. */
export const createKycSession = startKycSession
export const fetchKycSession = getKycSession
export const fetchKycStatus = getKycStatus
export type KycSession = LatestKycSession
