import { register } from "node:module"
import { before, describe, it } from "node:test"
import assert from "node:assert/strict"
import type { PosInvoice } from "./pos.ts"

register("./test-engipay-hook-hooks.mjs", import.meta.url)

type UsePosPaymentListener =
  typeof import("../hooks/use-pos-payment-listener.ts").usePosPaymentListener
type RenderHook = typeof import("./test-hook-react.ts").renderHook

let usePosPaymentListener: UsePosPaymentListener
let renderHook: RenderHook

before(async () => {
  ;({ usePosPaymentListener } = await import(
    "../hooks/use-pos-payment-listener.ts"
  ))
  ;({ renderHook } = await import("./test-hook-react.ts"))
})

describe("usePosPaymentListener", () => {
  it("applies a simulated payment to the invoice with exact decimal amounts", () => {
    const invoice: PosInvoice = {
      id: "invoice-1",
      amount: "3.25",
      asset: "BTC",
      chain: "bitcoin",
      recipientAddress: "bc1qrecipient",
      allowPartial: true,
      createdAt: 1,
      expiresAt: Date.now() + 60_000,
      status: "open",
      amountPaid: "0",
      amountRemaining: "3.25",
      payments: [],
      uri: "",
    }
    let updatedInvoice = invoice
    const view = renderHook(() =>
      usePosPaymentListener({
        invoice,
        onUpdateInvoice: (update) => {
          updatedInvoice = update(updatedInvoice)
        },
      })
    )

    view.current.triggerSimulatedPayment("1.125")

    assert.equal(updatedInvoice.amountPaid, "1.125")
    assert.equal(updatedInvoice.amountRemaining, "2.125")
    assert.equal(updatedInvoice.status, "partially_paid")
    assert.equal(updatedInvoice.payments.length, 1)
    assert.equal(updatedInvoice.payments[0].amount, "1.125")
    assert.equal(updatedInvoice.payments[0].chain, "bitcoin")
    view.unmount()
  })
})
