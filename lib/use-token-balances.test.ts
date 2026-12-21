import { register } from "node:module"
import { before, describe, it } from "node:test"
import assert from "node:assert/strict"
import {
  configureReadContracts,
  getReadContractsOptions,
} from "./test-hook-wagmi.ts"

register("./test-engipay-hook-hooks.mjs", import.meta.url)

type UseTokenBalances = typeof import("../hooks/use-token-balances.ts").useTokenBalances
type RenderHook = typeof import("./test-hook-react.ts").renderHook

let useTokenBalances: UseTokenBalances
let renderHook: RenderHook

before(async () => {
  ;({ useTokenBalances } = await import("../hooks/use-token-balances.ts"))
  ;({ renderHook } = await import("./test-hook-react.ts"))
})

describe("useTokenBalances", () => {
  it("enables token reads for a connected address and maps successful results", () => {
    configureReadContracts({
      data: [{ status: "success", result: 123456n }],
      isLoading: false,
      refetch: async () => undefined,
    })

    const address = "0x1234567890123456789012345678901234567890"
    const view = renderHook(() => useTokenBalances(address))

    assert.equal(view.current.isLoading, false)
    assert.equal(Object.keys(view.current.balances).length, 1)
    assert.equal(Object.values(view.current.balances)[0], 123456n)
    assert.equal(getReadContractsOptions()?.query.enabled, true)
    assert.deepEqual(
      (getReadContractsOptions()?.contracts[0] as { args: readonly string[] }).args,
      [address]
    )
    view.unmount()
  })

  it("keeps loading until reads complete and skips failed contract results", () => {
    configureReadContracts({
      data: undefined,
      isLoading: true,
      refetch: async () => undefined,
    })
    const view = renderHook(() => useTokenBalances(undefined))

    assert.equal(view.current.isLoading, true)
    assert.deepEqual(view.current.balances, {})
    assert.equal(getReadContractsOptions()?.query.enabled, false)

    configureReadContracts({
      data: [{ status: "failure" }],
      isLoading: false,
      refetch: async () => undefined,
    })
    view.rerender()

    assert.equal(view.current.isLoading, false)
    assert.deepEqual(view.current.balances, {})
    view.unmount()
  })
})
