import { register } from "node:module"
import { after, afterEach, before, describe, it } from "node:test"
import assert from "node:assert/strict"
import {
  configureSignMessageAsync,
} from "./test-hook-wagmi.ts"
import {
  deferred,
  installHookEnv,
  jsonResponse,
  waitFor,
} from "./test-hook-env.ts"

register("./test-engipay-hook-hooks.mjs", import.meta.url)

type UseEvmSignIn = typeof import("../hooks/use-evm-sign-in.ts").useEvmSignIn
type RenderHook = typeof import("./test-hook-react.ts").renderHook

let useEvmSignIn: UseEvmSignIn
let renderHook: RenderHook
let env: ReturnType<typeof installHookEnv> | undefined

const originalApiUrl = process.env.NEXT_PUBLIC_API_URL

before(async () => {
  process.env.NEXT_PUBLIC_API_URL = "http://test.local"
  ;({ useEvmSignIn } = await import("../hooks/use-evm-sign-in.ts"))
  ;({ renderHook } = await import("./test-hook-react.ts"))
})

afterEach(() => {
  env?.restore()
  env = undefined
  configureSignMessageAsync(async () => "signed-message")
})

after(() => {
  if (originalApiUrl === undefined) delete process.env.NEXT_PUBLIC_API_URL
  else process.env.NEXT_PUBLIC_API_URL = originalApiUrl
})

describe("useEvmSignIn", () => {
  it("stays loading through both API requests and stores the session", async () => {
    const nonce = deferred<Response>()
    const signedMessages: string[] = []
    configureSignMessageAsync(async ({ message }) => {
      signedMessages.push(message)
      return "signature-123"
    })
    env = installHookEnv(null, (call) =>
      call.url.endsWith("/v1/auth/nonce")
        ? nonce.promise
        : jsonResponse({ token: "session-token", user_id: "user-123" })
    )

    const view = renderHook(() => useEvmSignIn())
    const signInPromise = view.current.signIn(
      "0x1234567890123456789012345678901234567890"
    )
    assert.equal(view.current.isSigning, true)
    await waitFor(() => env?.calls.length === 1)

    nonce.resolve(jsonResponse({ nonce: "nonce-123" }))
    const session = await signInPromise

    assert.deepEqual(session, { token: "session-token", user_id: "user-123" })
    assert.equal(signedMessages.length, 1)
    assert.match(signedMessages[0], /Nonce: nonce-123/)
    assert.equal(env.calls.length, 2)
    assert.equal(env.calls[0].url, "http://test.local/v1/auth/nonce")
    assert.equal(env.calls[1].url, "http://test.local/v1/auth/verify-evm")
    assert.equal(localStorage.getItem("engipay-token"), "session-token")
    assert.equal(view.current.isSigning, false)
    view.unmount()
  })

  it("clears loading and surfaces an API error", async () => {
    env = installHookEnv(null, () =>
      jsonResponse(
        { error: { code: "unavailable", message: "Nonce unavailable" } },
        503
      )
    )

    const view = renderHook(() => useEvmSignIn())
    await assert.rejects(
      view.current.signIn("0x1234567890123456789012345678901234567890"),
      /Nonce unavailable/
    )

    assert.equal(view.current.isSigning, false)
    view.unmount()
  })

  it("does not update signing state after unmounting during a request", async () => {
    const nonce = deferred<Response>()
    env = installHookEnv(null, (call) =>
      call.url.endsWith("/v1/auth/nonce")
        ? nonce.promise
        : jsonResponse({ token: "session-token", user_id: "user-123" })
    )

    const view = renderHook(() => useEvmSignIn())
    const signInPromise = view.current.signIn(
      "0x1234567890123456789012345678901234567890"
    )
    await waitFor(() => env?.calls.length === 1)
    assert.equal(view.current.isSigning, true)

    view.unmount()
    nonce.resolve(jsonResponse({ nonce: "nonce-123" }))
    await signInPromise

    assert.equal(view.current.isSigning, true)
  })
})
