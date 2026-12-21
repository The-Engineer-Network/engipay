import { register } from "node:module"
import { before, describe, it } from "node:test"
import assert from "node:assert/strict"

register("./test-engipay-hook-hooks.mjs", import.meta.url)

type UseToast = typeof import("../hooks/use-toast.ts").useToast
type Toast = typeof import("../hooks/use-toast.ts").toast
type RenderHook = typeof import("./test-hook-react.ts").renderHook

let useToast: UseToast
let toast: Toast
let renderHook: RenderHook

before(async () => {
  ;({ useToast, toast } = await import("../hooks/use-toast.ts"))
  ;({ renderHook } = await import("./test-hook-react.ts"))
})

describe("useToast", () => {
  it("subscribes to toast additions and exposes the dismiss action", () => {
    const view = renderHook(() => useToast())
    assert.deepEqual(view.current.toasts, [])

    const created = toast({ title: "Payment sent" })

    assert.equal(view.current.toasts.length, 1)
    assert.equal(view.current.toasts[0].id, created.id)
    assert.equal(view.current.toasts[0].title, "Payment sent")
    assert.equal(view.current.toasts[0].open, true)
    assert.equal(typeof view.current.dismiss, "function")
    view.unmount()
  })
})
