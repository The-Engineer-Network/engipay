/** Tests for the Stellar wallet sign-in hook's async flow. */
import { register } from "node:module"
import { after, afterEach, before, describe, it } from "node:test"
import assert from "node:assert/strict"
import {
  deferred,
  installHookEnv,
  jsonResponse,
  waitFor,
} from "./test-hook-env.ts"

register("./test-engipay-hook-hooks.mjs", import.meta.url)

const ADDRESS = "GABCD123456789012345678901234567890123456789012345678901234"

type UseStellarSignIn =
  typeof import("../hooks/use-stellar-sign-in.ts").useStellarSignIn
type RenderHook = typeof import("./test-hook-react.ts").renderHook

let useStellarSignIn: UseStellarSignIn
let renderHook: RenderHook
let env: ReturnType<typeof installHookEnv> | undefined

const originalApiUrl = process.env.NEXT_PUBLIC_API_URL

before(async () => {
  process.env.NEXT_PUBLIC_API_URL = "http://test.local"
  ;({ useStellarSignIn } = await import("../hooks/use-stellar-sign-in.ts"))
  ;({ renderHook } = await import("./test-hook-react.ts"))
})

afterEach(() => {
  env?.restore()
  env = undefined
})

after(() => {
  if (originalApiUrl === undefined) delete process.env.NEXT_PUBLIC_API_URL
  else process.env.NEXT_PUBLIC_API_URL = originalApiUrl
})

describe("useStellarSignIn", () => {
  it("sets loading while signing and stores the returned session", async () => {
    const challenge = deferred<Response>()
    env = installHookEnv(null, (call) =>
      call.url.includes("/v1/auth/stellar/challenge")
        ? challenge.promise
        : jsonResponse({ token: "session-token", user_id: "user-123" })
    )

    const view = renderHook(() => useStellarSignIn())
    const signed: Array<{ transaction: string; networkPassphrase: string }> = []
    const signInPromise = view.current.signIn(ADDRESS, async (transaction, networkPassphrase) => {
      signed.push({ transaction, networkPassphrase })
      return "signed-xdr"
    })

    assert.equal(view.current.isSigning, true)
    await waitFor(() => env?.calls.length === 1)
    challenge.resolve(
      jsonResponse({
        transaction: "challenge-xdr",
        network_passphrase: "Test SDF Network ; September 2015",
      })
    )

    const session = await signInPromise

    assert.deepEqual(session, { token: "session-token", user_id: "user-123" })
    assert.deepEqual(signed, [
      {
        transaction: "challenge-xdr",
        networkPassphrase: "Test SDF Network ; September 2015",
      },
    ])
    assert.equal(env.calls.length, 2)
    assert.deepEqual(await new Request(env.calls[1].url, env.calls[1].init).json(), {
      account: ADDRESS,
      transaction: "signed-xdr",
    })
    assert.equal(localStorage.getItem("engipay-token"), "session-token")
    assert.equal(view.current.isSigning, false)
    view.unmount()
  })

  it("clears loading and surfaces an API error", async () => {
    env = installHookEnv(null, () =>
      jsonResponse(
        { error: { code: "unavailable", message: "Challenge unavailable" } },
        503
      )
    )

    const view = renderHook(() => useStellarSignIn())
    await assert.rejects(
      view.current.signIn(ADDRESS, async () => "signed-xdr"),
      /Challenge unavailable/
    )

    assert.equal(view.current.isSigning, false)
    view.unmount()
  })

  it("does not update signing state after unmounting during a request", async () => {
    const challenge = deferred<Response>()
    env = installHookEnv(null, (call) =>
      call.url.includes("/v1/auth/stellar/challenge")
        ? challenge.promise
        : jsonResponse({ token: "session-token", user_id: "user-123" })
    )

    const view = renderHook(() => useStellarSignIn())
    const signInPromise = view.current.signIn(ADDRESS, async () => "signed-xdr")
    await waitFor(() => env?.calls.length === 1)
    assert.equal(view.current.isSigning, true)

    view.unmount()
    challenge.resolve(
      jsonResponse({
        transaction: "challenge-xdr",
        network_passphrase: "Test SDF Network ; September 2015",
      })
    )
    await signInPromise

    assert.equal(view.current.isSigning, true)
  })

  it("stops after a rejected wallet signature without verifying or storing a session", async () => {
    env = installHookEnv(null, () =>
      jsonResponse({
        transaction: "challenge-xdr",
        network_passphrase: "Test SDF Network ; September 2015",
      })
    )

    const view = renderHook(() => useStellarSignIn())
    await assert.rejects(
      view.current.signIn(ADDRESS, async () => {
        throw new Error("User rejected the request")
      }),
      /User rejected the request/
    )

    assert.equal(env.calls.length, 1)
    assert.equal(localStorage.getItem("engipay-token"), null)
    view.unmount()
  })

  for (const message of [
    "client signature is missing or invalid",
    "challenge transaction is invalid or expired",
  ]) {
    it(`propagates a 401 from verify: ${message}`, async () => {
      env = installHookEnv(null, (call) =>
        call.url.includes("/v1/auth/stellar/challenge")
          ? jsonResponse({
              transaction: "challenge-xdr",
              network_passphrase: "Test SDF Network ; September 2015",
            })
          : jsonResponse({ error: { code: "unauthorized", message } }, 401)
      )

      const view = renderHook(() => useStellarSignIn())
      await assert.rejects(
        view.current.signIn(ADDRESS, async () => "signed-xdr"),
        (error: unknown) => {
          assert.equal(error instanceof Error, true)
          assert.equal((error as { status: number }).status, 401)
          assert.equal((error as { code: string }).code, "unauthorized")
          assert.equal((error as Error).message, message)
          return true
        }
      )
      assert.equal(localStorage.getItem("engipay-token"), null)
      view.unmount()
    })
  }
})
