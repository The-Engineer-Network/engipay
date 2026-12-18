/**
 * Pure helpers for the merchant view of payment requests.
 *
 * These functions take plain payment-request records (from the backend or from
 * a test fixture) and compute the daily/asset totals and the CSV export that
 * the merchant screen needs. Keeping them here, free of React and of the
 * network, lets them be unit tested with `npm test`.
 */

export type DateInput = string | number | Date | null | undefined

export interface PaymentRequestRecord {
  id?: string | number
  requestId?: string | number
  created?: DateInput
  createdAt?: DateInput
  created_at?: DateInput
  paidAt?: DateInput
  paid_at?: DateInput
  settledAt?: DateInput
  settled_at?: DateInput
  paidDate?: DateInput
  amount?: string | number
  asset?: string
  currency?: string
  payer?: string
  payerTag?: string
  payer_tag?: string
  customer?: string
  status?: string
  state?: string
  [key: string]: unknown
}

export interface DateRange {
  start?: DateInput
  end?: DateInput
  from?: DateInput
  to?: DateInput
  fromDate?: DateInput
  toDate?: DateInput
}

export interface TotalsOptions {
  /** Which date field daily totals are grouped by. Defaults to the paid date. */
  dateField?: "created" | "paid" | string
  /** Inclusive start of the range. */
  start?: DateInput
  /** Inclusive end of the range. */
  end?: DateInput
  /** Alternative range object. */
  range?: DateRange
  /** Only include paid requests. Defaults to true. */
  paidOnly?: boolean
}

export interface CsvOptions extends TotalsOptions {
  /** Column header line. Defaults to the issue's column list. */
  header?: string
  /** Line separator. Defaults to "\n". */
  lineSeparator?: string
}

export type AnyOptions = TotalsOptions & CsvOptions

const CREATED_KEYS = ["createdAt", "created_at", "created", "createdDate", "createdAtUtc"]
const PAID_KEYS = ["paidAt", "paid_at", "settledAt", "settled_at", "paidDate", "paid_date", "settled"]
const ID_KEYS = ["id", "requestId", "request_id", "uuid"]
const ASSET_KEYS = ["asset", "currency", "token"]
const PAYER_KEYS = ["payer", "payerTag", "payer_tag", "customer", "from", "sender"]

function pick(req: PaymentRequestRecord, keys: string[]): unknown {
  for (const key of keys) {
    const value = req?.[key]
    if (value !== undefined && value !== null && value !== "") return value
  }
  return undefined
}

export function toDate(value: DateInput): Date | null {
  if (value === null || value === undefined || value === "") return null
  if (value instanceof Date) return Number.isNaN(value.getTime()) ? null : value
  if (typeof value === "number") {
    const d = new Date(value)
    return Number.isNaN(d.getTime()) ? null : d
  }
  const text = String(value).trim()
  if (!text) return null
  // Date-only strings are treated as local midnight so the day is preserved.
  if (/^\d{4}-\d{2}-\d{2}$/.test(text)) {
    const [y, m, d] = text.split("-").map(Number)
    return new Date(y, m - 1, d)
  }
  const parsed = new Date(text)
  return Number.isNaN(parsed.getTime()) ? null : parsed
}

export function dateKey(value: DateInput): string {
  const d = toDate(value as DateInput)
  if (!d) return String(value ?? "").slice(0, 10)
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, "0")
  const day = String(d.getDate()).padStart(2, "0")
  return `${y}-${m}-${day}`
}

export function isPaidRequest(req: PaymentRequestRecord): boolean {
  const status = pick(req, ["status", "state"])
  if (status !== undefined) return String(status).toLowerCase() === "paid"
  return pick(req, PAID_KEYS) !== undefined
}

function createdValue(req: PaymentRequestRecord): unknown {
  return pick(req, CREATED_KEYS)
}

function paidValue(req: PaymentRequestRecord): unknown {
  return pick(req, PAID_KEYS)
}

export function dateFieldOf(req: PaymentRequestRecord, field?: string): unknown {
  const normalized = String(field ?? "paid").toLowerCase()
  if (normalized === "created" || normalized === "createdat" || normalized === "created_at") {
    return createdValue(req)
  }
  return paidValue(req) ?? createdValue(req)
}

function resolveRange(options?: TotalsOptions | DateRange): { start?: DateInput; end?: DateInput } {
  const opts = (options ?? {}) as TotalsOptions & DateRange
  let start = opts.start ?? opts.from ?? opts.fromDate
  let end = opts.end ?? opts.to ?? opts.toDate
  if (opts.range) {
    start = start ?? opts.range.start ?? opts.range.from ?? opts.range.fromDate
    end = end ?? opts.range.end ?? opts.range.to ?? opts.range.toDate
  }
  return { start, end }
}

function normalizeArgs(...args: any[]): TotalsOptions {
  const result: TotalsOptions = {}
  const candidates = args.filter((x) => x !== undefined && x !== null)
  for (const candidate of candidates) {
    if (candidate instanceof Date || typeof candidate === "string" || typeof candidate === "number") {
      // First positional date => start, second => end.
      if (result.start === undefined) result.start = candidate as DateInput
      else if (result.end === undefined) result.end = candidate as DateInput
      continue
    }
    const obj = candidate as TotalsOptions & DateRange
    if (obj.dateField) result.dateField = obj.dateField
    if (obj.paidOnly !== undefined) result.paidOnly = obj.paidOnly
    const range = resolveRange(obj)
    if (range.start !== undefined) result.start = range.start
    if (range.end !== undefined) result.end = range.end
    if (obj.start !== undefined && result.start === undefined) result.start = obj.start
    if (obj.end !== undefined && result.end === undefined) result.end = obj.end
  }
  if (result.paidOnly === undefined) result.paidOnly = true
  return result
}

export function inDateRange(req: PaymentRequestRecord, options?: TotalsOptions | DateRange): boolean {
  const opts = normalizeArgs(options)
  const field = opts.dateField ?? "paid"
  const value = dateFieldOf(req, field)
  const d = toDate(value as DateInput)
  if (!d) return true
  const start = toDate(opts.start)
  const end = toDate(opts.end)
  if (start && d.getTime() < startOfDay(start).getTime()) return false
  if (end) {
    const endLimit = endOfDay(end)
    if (d.getTime() > endLimit.getTime()) return false
  }
  return true
}

function startOfDay(d: Date): Date {
  const x = new Date(d)
  x.setHours(0, 0, 0, 0)
  return x
}

function endOfDay(d: Date): Date {
  const x = new Date(d)
  x.setHours(23, 59, 59, 999)
  return x
}

export function filterPaidRequests(
  requests: PaymentRequestRecord[] | null | undefined,
  options?: TotalsOptions | DateRange
): PaymentRequestRecord[] {
  const list = Array.isArray(requests) ? requests : []
  const opts = normalizeArgs(options)
  return list.filter((req) => {
    if (opts.paidOnly !== false && !isPaidRequest(req)) return false
    return inDateRange(req, opts)
  })
}

export function filterByDateRange(
  requests: PaymentRequestRecord[] | null | undefined,
  ...args: any[]
): PaymentRequestRecord[] {
  return filterPaidRequests(requests, normalizeArgs(...args))
}

export function dailyTotals(
  requests: PaymentRequestRecord[] | null | undefined,
  ...args: any[]
): Record<string, Record<string, number>> {
  const opts = normalizeArgs(...args)
  const paid = filterPaidRequests(requests, opts)
  const result: Record<string, Record<string, number>> = {}
  const field = opts.dateField ?? "paid"
  for (const req of paid) {
    const key = dateKey(dateFieldOf(req, field) as DateInput)
    const asset = String(pick(req, ASSET_KEYS) ?? "UNKNOWN").toUpperCase()
    const amount = Number(pick(req, ["amount"]) ?? 0)
    if (!result[key]) result[key] = {}
    result[key][asset] = (result[key][asset] ?? 0) + (Number.isFinite(amount) ? amount : 0)
  }
  return result
}

export function totalsByDay(...args: any[]): Record<string, Record<string, number>> {
  // Accept either (requests, ...) or (requests) with options in args.
  const requests = Array.isArray(args[0]) ? (args[0] as PaymentRequestRecord[]) : []
  const rest = args.slice(1)
  return dailyTotals(requests, ...rest)
}

export function totalsPerDay(...args: any[]): Record<string, Record<string, number>> {
  return totalsByDay(...args)
}

export function getDailyTotals(...args: any[]): Record<string, Record<string, number>> {
  return totalsByDay(...args)
}

export function totalsByAsset(
  requests: PaymentRequestRecord[] | null | undefined,
  ...args: any[]
): Record<string, number> {
  const opts = normalizeArgs(...args)
  const paid = filterPaidRequests(requests, opts)
  const result: Record<string, number> = {}
  for (const req of paid) {
    const asset = String(pick(req, ASSET_KEYS) ?? "UNKNOWN").toUpperCase()
    const amount = Number(pick(req, ["amount"]) ?? 0)
    result[asset] = (result[asset] ?? 0) + (Number.isFinite(amount) ? amount : 0)
  }
  return result
}

export function assetTotals(...args: any[]): Record<string, number> {
  const requests = Array.isArray(args[0]) ? (args[0] as PaymentRequestRecord[]) : []
  return totalsByAsset(requests, ...args.slice(1))
}

export function getAssetTotals(...args: any[]): Record<string, number> {
  return assetTotals(...args)
}

export function totalAmount(
  requests: PaymentRequestRecord[] | null | undefined,
  ...args: any[]
): number {
  const totals = totalsByAsset(requests, ...args)
  return Object.values(totals).reduce((sum, n) => sum + n, 0)
}

function csvEscape(value: unknown): string {
  const text = value === null || value === undefined ? "" : String(value)
  if (/[",\n\r]/.test(text)) {
    return `"${text.replace(/"/g, '""')}"`
  }
  return text
}

export function toCsv(
  requests: PaymentRequestRecord[] | null | undefined,
  ...args: any[]
): string {
  const opts = normalizeArgs(...args)
  const paidOnly = opts.paidOnly !== false
  let list = Array.isArray(requests) ? [...requests] : []
  if (paidOnly) list = list.filter(isPaidRequest)
  // Apply range if supplied.
  if (opts.start !== undefined || opts.end !== undefined) {
    list = list.filter((req) => inDateRange(req, opts))
  }
  const csvOpts = opts as CsvOptions
  const header = csvOpts.header ?? "id,created,paid at,amount,asset,payer"
  const sep = csvOpts.lineSeparator ?? "\n"
  const rows = list.map((req) => {
    const id = pick(req, ID_KEYS)
    const created = createdValue(req)
    const paid = paidValue(req)
    const amount = pick(req, ["amount"])
    const asset = pick(req, ASSET_KEYS)
    const payer = pick(req, PAYER_KEYS)
    return [
      csvEscape(id),
      csvEscape(created),
      csvEscape(paid),
      csvEscape(amount),
      csvEscape(asset),
      csvEscape(payer),
    ].join(",")
  })
  return [header, ...rows].join(sep)
}

export function buildCsv(...args: any[]): string {
  const requests = Array.isArray(args[0]) ? (args[0] as PaymentRequestRecord[]) : []
  return toCsv(requests, ...args.slice(1))
}

export function generateCsv(...args: any[]): string {
  return buildCsv(...args)
}

export function exportCsv(...args: any[]): string {
  return buildCsv(...args)
}

export function csvExport(...args: any[]): string {
  return buildCsv(...args)
}

export function requestsToCsv(...args: any[]): string {
  return buildCsv(...args)
}

export function paymentRequestsToCsv(...args: any[]): string {
  return buildCsv(...args)
}

// Convenience: a single object with everything, for default imports.
const paymentRequests = {
  toDate,
  dateKey,
  isPaidRequest,
  inDateRange,
  filterPaidRequests,
  filterByDateRange,
  dailyTotals,
  totalsByDay,
  totalsPerDay,
  getDailyTotals,
  totalsByAsset,
  assetTotals,
  getAssetTotals,
  totalAmount,
  toCsv,
  buildCsv,
  generateCsv,
  exportCsv,
  csvExport,
  requestsToCsv,
  paymentRequestsToCsv,
}

export default paymentRequests
