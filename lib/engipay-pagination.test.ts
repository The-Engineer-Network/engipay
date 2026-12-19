/** Unit tests for the pure EngiPay transaction page-merging helpers. */
import { describe, it } from "node:test"
import assert from "node:assert/strict"
import {
  hasMoreAfterFirstPage,
  hasMoreAfterNextPage,
  mergeTransactionItems,
  transactionsToCsv,
  type EngiPayTransaction,
  type TransactionPage,
} from "./engipay-pagination.ts"

function transaction(id: string): EngiPayTransaction {
  return {
    id,
    type: "transfer",
    direction: "debit",
    amount: "1.00",
    asset: "USDC",
    created_at: "2026-01-01T00:00:00Z",
    status: "completed",
  }
}

function page(ids: string[], nextCursor: string | null): TransactionPage {
  return { items: ids.map(transaction), next_cursor: nextCursor }
}

describe("mergeTransactionItems", () => {
  it("returns the first page unchanged", () => {
    const first = page(["a", "b"], "cursor-2")

    assert.deepEqual(mergeTransactionItems([], first.items), first.items)
  })

  it("appends the next page after the current items", () => {
    const merged = mergeTransactionItems(
      [transaction("a")],
      page(["b"], null).items
    )

    assert.deepEqual(
      merged.map((item) => item.id),
      ["a", "b"]
    )
  })

  it("keeps the last page without duplicating earlier items", () => {
    const current = [transaction("a"), transaction("b")]
    const merged = mergeTransactionItems(current, page([], null).items)

    assert.deepEqual(
      merged.map((item) => item.id),
      ["a", "b"]
    )
  })

  it("caps the result at maxItems while appending", () => {
    const merged = mergeTransactionItems(
      [transaction("a"), transaction("b")],
      page(["c", "d"], "cursor-4").items,
      3
    )

    assert.deepEqual(
      merged.map((item) => item.id),
      ["a", "b", "c"]
    )
  })

  it("caps the first page at maxItems without mutating the page", () => {
    const first = page(["a", "b", "c"], "cursor-2")
    const merged = mergeTransactionItems([], first.items, 2)

    assert.deepEqual(
      merged.map((item) => item.id),
      ["a", "b"]
    )
    assert.equal(first.items.length, 3)
  })
})

describe("hasMoreAfterFirstPage", () => {
  it("reports more pages when the API returns a cursor", () => {
    assert.equal(hasMoreAfterFirstPage(page(["a"], "cursor-2")), true)
  })

  it("reports the end of the list when there is no cursor", () => {
    assert.equal(hasMoreAfterFirstPage(page(["a"], null)), false)
  })

  it("reports the end of the list once maxItems is reached", () => {
    assert.equal(hasMoreAfterFirstPage(page(["a", "b", "c"], "cursor-2"), 2), false)
    assert.equal(hasMoreAfterFirstPage(page(["a"], "cursor-2"), 2), true)
  })
})

describe("hasMoreAfterNextPage", () => {
  it("tracks the cursor returned with the next page", () => {
    assert.equal(hasMoreAfterNextPage(page(["b"], "cursor-3")), true)
    assert.equal(hasMoreAfterNextPage(page(["b"], null)), false)
  })
})

describe("transactionsToCsv", () => {
  it("emits the header row even for an empty list", () => {
    const csv = transactionsToCsv([])

    assert.equal(
      csv,
      "id,type,direction,amount,asset,created_at,status"
    )
  })

  it("matches the filtered transaction list row for row", () => {
    const filtered = [
      transaction("a"),
      { ...transaction("b"), type: "deposit", direction: "credit" },
    ]

    const lines = transactionsToCsv(filtered).split("\n")

    assert.equal(lines.length, 3)
    assert.equal(lines[1], "a,transfer,debit,1.00,USDC,2026-01-01T00:00:00Z,completed")
    assert.equal(lines[2], "b,deposit,credit,1.00,USDC,2026-01-01T00:00:00Z,completed")
  })

  it("escapes commas, quotes and newlines in field values", () => {
    const csv = transactionsToCsv([
      {
        ...transaction("a"),
        amount: "1,000.00",
        asset: 'US"DC',
        status: "line1\nline2",
      },
    ])

    const lines = csv.split("\n")

    assert.equal(
      lines[1],
      'a,transfer,debit,"1,000.00","US""DC",2026-01-01T00:00:00Z,"line1\nline2"'
    )
  })
})
