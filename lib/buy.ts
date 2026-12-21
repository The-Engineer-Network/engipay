import { formatFiat, type FiatCurrency } from "./currency"

/** A priced buy, as POST /v1/buy/quotes returns it. Money is integer strings. */
export interface BuyQuote {
  id: string
  asset: string
  /** Currency the user pays in. */
  currency: FiatCurrency
  /** Fiat paid, in the currency's minor unit (kobo, pesewas, cents). */
  naira_kobo: string
  /** Fee taken from the fiat amount, in the currency's minor unit. */
  fee_kobo: string
  /** Asset the user receives, as a fixed-point decimal. */
  receive: string
  receive_decimals: number
  /** Minor units per whole unit of the asset. */
  kobo_per_unit: string
  /** RFC 3339 instant after which the quote is void. */
  expires_at: string
}

/** Formats a minor-unit amount in the given currency: "5000" -> "₦50.00". */
export function formatNaira(kobo: string, currency: FiatCurrency = "NGN"): string {
  return formatFiat(kobo, currency)
}

/** Formats the quote's rate: "₦1,500.00 per USDC". */
export function formatRate(quote: BuyQuote): string {
  return `${formatFiat(quote.kobo_per_unit, quote.currency)} per ${quote.asset}`
}

/** Whole seconds left on a quote at `nowMs`. Zero once it has lapsed. */
export function secondsLeft(expiresAt: string, nowMs: number): number {
  const expiresMs = Date.parse(expiresAt)
  if (Number.isNaN(expiresMs)) return 0
  return Math.max(0, Math.ceil((expiresMs - nowMs) / 1000))
}

/** A quote is live until its expiry instant; after that it cannot become an order. */
export function isQuoteLive(expiresAt: string, nowMs: number): boolean {
  return secondsLeft(expiresAt, nowMs) > 0
}

/** A buy order, as GET /v1/buy/orders/{id} returns it. */
export interface BuyOrder {
  id: string
  quote_id: string
  /** The order's status, exactly as the API reports it. */
  status: string
  /** RFC 3339 instant after which the order's quote price no longer holds. */
  expires_at: string
}

/** How long the order's quote still holds at `nowMs`, in words. */
export function expiryLabel(expiresAt: string, nowMs: number): string {
  const seconds = secondsLeft(expiresAt, nowMs)
  if (seconds === 0) return "Expired"
  if (seconds < 60) return `Expires in ${seconds}s`
  return `Expires in ${Math.ceil(seconds / 60)} min`
}
