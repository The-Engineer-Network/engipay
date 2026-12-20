/**
 * Quote scheduling for the Convert screen (#801).
 *
 * A quote is only useful for a few seconds, so this module owns the three
 * pure questions the UI asks about one (may we fetch, is it expired, how long
 * is left) plus the debounced fetch loop that keeps `quote`, `error` and
 * `loading` in sync. React stays out of it: the page passes a state callback
 * and cancels the loop on unmount.
 */

import type { ConvertQuote, ConvertQuoteRequest } from "./api-client.ts"

/** Debounce applied while the amount is being typed, in milliseconds. */
const QUOTE_DEBOUNCE_MS = 300

/** The quote inputs, as the Convert screen holds them. */
export interface ConvertPair {
  from: string
  to: string
  amount: string
}

/** The three values the Convert screen renders for a quote. */
export interface ConvertQuoteState {
  quote: ConvertQuote | null
  error: string | null
  loading: boolean
}

/** True when a quote may be requested: a real amount and two different assets. */
export function canRequestQuote(pair: ConvertPair, amountValid: boolean): boolean {
  return amountValid && pair.amount !== "" && pair.from !== pair.to
}

/** True only when the quote exists and its expiry timestamp has passed. */
export function isQuoteExpired(quote: ConvertQuote | null, now: number): boolean {
  if (!quote) return false
  const expires = Date.parse(quote.expires_at)
  return Number.isNaN(expires) ? false : expires <= now
}

/** Milliseconds until the quote expires, or null when it cannot be parsed. */
export function msUntilExpiry(quote: ConvertQuote | null, now: number): number | null {
  if (!quote) return null
  const expires = Date.parse(quote.expires_at)
  return Number.isNaN(expires) ? null : expires - now
}

/**
 * Fetch a quote for `pair` after a short debounce and report every state
 * change through `onState`. The returned controller cancels the pending
 * fetch and any late response, so an unmounted or re-entered screen never
 * sees a stale quote.
 */
export function scheduleQuote(
  pair: ConvertPair,
  amountValid: boolean,
  fetchQuote: (req: ConvertQuoteRequest) => Promise<ConvertQuote>,
  onState: (state: ConvertQuoteState) => void
): { cancel: () => void } {
  let cancelled = false
  let timer: ReturnType<typeof setTimeout> | null = null

  const controller = {
    cancel() {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
      timer = null
    },
  }

  if (!canRequestQuote(pair, amountValid)) {
    onState({ quote: null, error: null, loading: false })
    return controller
  }

  onState({ quote: null, error: null, loading: true })
  timer = setTimeout(() => {
    timer = null
    fetchQuote({ from_asset: pair.from, to_asset: pair.to, amount: pair.amount })
      .then((quote) => {
        if (!cancelled) onState({ quote, error: null, loading: false })
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          onState({
            quote: null,
            error: error instanceof Error ? error.message : "Could not fetch a quote.",
            loading: false,
          })
        }
      })
  }, QUOTE_DEBOUNCE_MS)

  return controller
}
