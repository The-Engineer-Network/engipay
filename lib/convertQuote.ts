import type { ConvertQuote, ConvertQuoteRequest } from "./api-client.ts"
import { DEFAULT_DECIMALS, isPositiveAmount } from "./amountInput.ts"

/**
 * Ledger decimal precision per custodial asset, matching `engipay_core::Asset::decimals`.
 * USDC uses 7 decimals in the ledger (Stellar precision) even though Base uses 6.
 */
export const LEDGER_DECIMALS: Record<string, number> = {
  ETH: 18,
  USDC: 7,
  BTC: 8,
  XLM: 7,
}

export function ledgerDecimalsForAsset(symbol: string): number {
  return LEDGER_DECIMALS[symbol.toUpperCase()] ?? DEFAULT_DECIMALS
}

/** Converts a positive decimal string (e.g. "1.5") into an integer string in ledger minor units. */
export function toLedgerMinorUnits(amount: string, asset: string): string | null {
  const text = amount.trim()
  if (!/^\d*\.?\d*$/.test(text) || !/\d/.test(text)) return null
  const [whole, fraction = ""] = text.split(".")
  const decimals = ledgerDecimalsForAsset(asset)
  if (fraction.length > decimals) return null
  const units = BigInt((whole || "0") + fraction.padEnd(decimals, "0"))
  if (units <= 0n) return null
  return units.toString()
}

/** Formats an integer minor-unit string from the API into a human-readable decimal string. */
export function fromLedgerMinorUnits(minorAmount: string, asset: string): string {
  const trimmed = minorAmount.trim()
  if (!/^-?\d+$/.test(trimmed)) return minorAmount
  const decimals = ledgerDecimalsForAsset(asset)
  if (decimals <= 0) return trimmed

  const negative = trimmed.startsWith("-")
  const digits = negative ? trimmed.slice(1) : trimmed
  const padded = digits.padStart(decimals + 1, "0")
  const splitAt = padded.length - decimals
  const whole = padded.slice(0, splitAt)
  const fraction = padded.slice(splitAt).replace(/0+$/, "")
  const sign = negative ? "-" : ""
  return fraction ? `${sign}${whole}.${fraction}` : `${sign}${whole}`
}

/**
 * Formats a backend conversion rate ("to_minor/from_minor") into whole-unit
 * display form, e.g. "1 USDC = 10 XLM". Falls back to the raw string if
 * the rate is not a rational "num/den".
 */
export function formatConversionRate(
  rate: string,
  fromAsset: string,
  toAsset: string,
): string {
  const match = rate.trim().match(/^(\d+)\/(\d+)$/)
  if (!match) return rate

  let num = BigInt(match[1])
  let den = BigInt(match[2])
  if (num <= 0n || den <= 0n) return rate

  const fromDec = ledgerDecimalsForAsset(fromAsset)
  const toDec = ledgerDecimalsForAsset(toAsset)
  const diff = fromDec - toDec
  if (diff > 0) {
    num *= 10n ** BigInt(diff)
  } else if (diff < 0) {
    den *= 10n ** BigInt(-diff)
  }

  const whole = num / den
  const rem = num % den
  if (rem === 0n) {
    return `1 ${fromAsset} = ${whole.toString()} ${toAsset}`
  }

  // Keep enough fractional digits so small cross rates (e.g. XLM -> BTC) never round to 0.
  let precision = 8
  let scaledFrac = (rem * 10n ** BigInt(precision)) / den
  while (whole === 0n && scaledFrac === 0n && precision < 18) {
    precision += 4
    scaledFrac = (rem * 10n ** BigInt(precision)) / den
  }

  const fracStr = scaledFrac.toString().padStart(precision, "0").replace(/0+$/, "")
  if (!fracStr) {
    return `1 ${fromAsset} = ${whole.toString()} ${toAsset}`
  }
  return `1 ${fromAsset} = ${whole.toString()}.${fracStr} ${toAsset}`
}

export interface QuoteInput {
  from: string
  to: string
  amount: string
}

export interface QuoteState {
  quote: ConvertQuote | null
  error: string | null
  loading: boolean
}

export function canRequestQuote(input: QuoteInput, amountValid: boolean): boolean {
  return (
    Boolean(input.from) &&
    Boolean(input.to) &&
    input.from !== input.to &&
    input.amount !== "" &&
    amountValid &&
    isPositiveAmount(input.amount) &&
    toLedgerMinorUnits(input.amount, input.from) !== null
  )
}

export function isQuoteExpired(quote: ConvertQuote | null, nowMs: number): boolean {
  if (!quote) return false
  const expiresAtMs = Date.parse(quote.expires_at)
  if (Number.isNaN(expiresAtMs)) return true
  return expiresAtMs <= nowMs
}

export function msUntilExpiry(quote: ConvertQuote | null, nowMs: number): number | null {
  if (!quote) return null
  const expiresAtMs = Date.parse(quote.expires_at)
  if (Number.isNaN(expiresAtMs)) return null
  return expiresAtMs - nowMs
}

export function scheduleQuote(
  input: QuoteInput,
  amountValid: boolean,
  fetchQuote: (req: ConvertQuoteRequest) => Promise<ConvertQuote>,
  onState: (state: QuoteState) => void,
  delayMs = 400,
): { cancel: () => void } {
  const minorAmount = toLedgerMinorUnits(input.amount, input.from)
  if (!canRequestQuote(input, amountValid) || minorAmount === null) {
    onState({ quote: null, error: null, loading: false })
    return { cancel: () => {} }
  }

  let cancelled = false
  onState({ quote: null, error: null, loading: true })

  const timer = setTimeout(() => {
    fetchQuote({
      from_asset: input.from,
      to_asset: input.to,
      amount: minorAmount,
    })
      .then((quote) => {
        if (!cancelled) {
          onState({ quote, error: null, loading: false })
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          onState({
            quote: null,
            error: err instanceof Error ? err.message : "Could not fetch a quote.",
            loading: false,
          })
        }
      })
  }, delayMs)

  return {
    cancel: () => {
      cancelled = true
      clearTimeout(timer)
    },
  }
}
