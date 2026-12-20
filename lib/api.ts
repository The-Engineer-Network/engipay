/** Base URL of the EngiPay API, from NEXT_PUBLIC_API_URL. Empty when unset. */
export const API_BASE_URL = (process.env.NEXT_PUBLIC_API_URL ?? "").replace(/\/$/, "")

/** localStorage key the signed-in session token is kept under. */
export const SESSION_TOKEN_KEY = "engipay-token"

/** Stable API error code returned when an account cannot move funds. */
export const ACCOUNT_FROZEN_ERROR_CODE = "account_frozen"

/** Browser event emitted when the API reports that the current account is frozen. */
export const ACCOUNT_FROZEN_EVENT = "engipay:account-frozen"

/** Browser event emitted when an expired session is cleared and the user must sign in again. */
export const SESSION_EXPIRED_EVENT = "engipay:session-expired"

/** Message shown to the user when an expired session is cleared. */
export const SESSION_EXPIRED_MESSAGE = "Your session expired. Sign in again."

/** A failed API call. `code` is the stable error code the API returns. */
export class ApiRequestError extends Error {
  readonly status: number
  readonly code: string

  constructor(status: number, code: string, message: string) {
    super(message)
    this.name = "ApiRequestError"
    this.status = status
    this.code = code
  }
}

/** The signed-in session token, or null when nobody is signed in. */
export function readSessionToken(): string | null {
  if (typeof window === "undefined") return null
  try {
    return window.localStorage.getItem(SESSION_TOKEN_KEY)
  } catch {
    return null
  }
}

/** Keeps the session token after a successful sign-in. */
export function writeSessionToken(token: string): void {
  try {
    window.localStorage.setItem(SESSION_TOKEN_KEY, token)
  } catch {
    // Storage is unavailable (private mode, blocked). The user stays signed out.
  }
}

/** Forgets the session token. */
export function clearSessionToken(): void {
  try {
    window.localStorage.removeItem(SESSION_TOKEN_KEY)
  } catch {
    // Nothing to clear if storage is unavailable.
  }
}

async function send<T>(path: string, init: RequestInit, token: string | null): Promise<T | undefined> {
  if (!API_BASE_URL) {
    throw new ApiRequestError(503, "api_not_configured", "The EngiPay API is not configured for this build.")
  }

  const headers = new Headers(init.headers)
  if (token) headers.set("Authorization", `Bearer ${token}`)
  if (init.body !== undefined && !(typeof FormData !== "undefined" && init.body instanceof FormData)) {
    headers.set("Content-Type", "application/json")
  }

  const response = await fetch(`${API_BASE_URL}${path}`, { ...init, headers })
  if (response.ok) {
    if (response.status === 204) return undefined
    return (await response.json()) as T
  }

  // An expired or revoked session: forget it, so the screen asks to sign in again.
  if (response.status === 401 && token) {
    clearSessionToken()
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent(SESSION_EXPIRED_EVENT))
    }
    throw new ApiRequestError(401, "session_expired", SESSION_EXPIRED_MESSAGE)
  }

  let code = "request_failed"
  let message = `The request failed (${response.status}).`
  try {
    const body = (await response.json()) as { error?: { code?: string; message?: string } }
    if (body.error?.code) code = body.error.code
    if (body.error?.message) message = body.error.message
  } catch {
    // The body was not JSON; keep the generic message.
  }
  const error = new ApiRequestError(response.status, code, message)
  if (error.code === ACCOUNT_FROZEN_ERROR_CODE && typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(ACCOUNT_FROZEN_EVENT))
  }
  throw error
}

/**
 * Calls the EngiPay API as the signed-in user. Throws an ApiRequestError with
 * the API's own message, so screens can show it as it is. Returns undefined
 * for 204 No Content.
 */
export async function apiRequest<T>(path: string, init: RequestInit = {}): Promise<T | undefined> {
  const token = readSessionToken()
  if (!token) {
    throw new ApiRequestError(401, "unauthorized", "Sign in to continue.")
  }
  return send<T>(path, init, token)
}

/** Calls an endpoint that needs no session, such as the sign-in steps. */
export async function apiPublicRequest<T>(path: string, init: RequestInit = {}): Promise<T | undefined> {
  return send<T>(path, init, null)
}

// ── KYC & session (#684, #934) ────────────────────────────────────────────────

/** The KYC states the Account card can render. */
export type KycStatusValue = "unverified" | "pending" | "verified" | "rejected"

/** The signed-in user's KYC state, as GET /v1/kyc/session reports it. */
export interface KycStatus {
  status: KycStatusValue
  tier: number
}

/** Maps the API's `outcome` string onto the status the UI renders. */
function kycStatusFromOutcome(outcome: string): KycStatusValue {
  if (outcome === "verified") return "verified"
  if (outcome === "pending") return "pending"
  if (outcome === "failed") return "rejected"
  return "unverified"
}

/**
 * GET /v1/kyc/session — the latest identity-verification session.
 * The API answers 404 until a session exists, which means "unverified".
 */
export async function getKycStatus(): Promise<KycStatus> {
  try {
    const session = await apiRequest<{ outcome: string; tier: number }>("/v1/kyc/session")
    if (!session) return { status: "unverified", tier: 0 }
    return { status: kycStatusFromOutcome(session.outcome), tier: session.tier }
  } catch (error) {
    if (error instanceof ApiRequestError && error.status === 404) {
      return { status: "unverified", tier: 0 }
    }
    throw error
  }
}

/**
 * POST /v1/kyc/session — start identity verification.
 * Returns the hosted verification URL the browser should navigate to.
 */
export async function startKycSession(): Promise<{ url: string }> {
  const session = await apiRequest<{ redirect_url: string }>("/v1/kyc/session", {
    method: "POST",
  })
  if (!session) throw new Error("API did not start a verification session.")
  return { url: session.redirect_url }
}

/** POST /v1/auth/logout — revoke the current session. */
export async function logout(): Promise<void> {
  await apiRequest<void>("/v1/auth/logout", { method: "POST" })
}
