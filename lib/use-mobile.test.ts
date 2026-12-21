import { register } from "node:module"
import { afterEach, before, describe, it } from "node:test"
import assert from "node:assert/strict"
import { installHookEnv } from "./test-hook-env.ts"

register("./test-engipay-hook-hooks.mjs", import.meta.url)

type UseIsMobile = typeof import("../hooks/use-mobile.ts").useIsMobile
type RenderHook = typeof import("./test-hook-react.ts").renderHook

let useIsMobile: UseIsMobile
let renderHook: RenderHook
let env: ReturnType<typeof installHookEnv> | undefined

before(async () => {
  ;({ useIsMobile } = await import("../hooks/use-mobile.ts"))
  ;({ renderHook } = await import("./test-hook-react.ts"))
})

afterEach(() => {
  env?.restore()
  env = undefined
})

describe("useIsMobile", () => {
  it("tracks the viewport breakpoint and removes its listener on unmount", () => {
    env = installHookEnv(null, () => {
      throw new Error("fetch must not be called")
    })
    let changeListener: (() => void) | undefined
    let removed = false
    const mediaQuery = {
      addEventListener: (_type: string, listener: () => void) => {
        changeListener = listener
      },
      removeEventListener: (_type: string, listener: () => void) => {
        removed = listener === changeListener
      },
    }

    Object.assign(window, {
      innerWidth: 1024,
      matchMedia: () => mediaQuery,
    })
    const view = renderHook(() => useIsMobile())

    assert.equal(view.current, false)
    Object.assign(window, { innerWidth: 767 })
    changeListener?.()
    assert.equal(view.current, true)

    view.unmount()
    assert.equal(removed, true)
  })
})
