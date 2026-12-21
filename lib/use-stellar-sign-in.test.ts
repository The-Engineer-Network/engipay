/** Tests for the Stellar SEP-10 wallet sign-in hook's async flow. */
import { register } from "node:module"
import { after, afterEach, before, beforeEach, describe, it } from "node:test"
import assert from "node:assert/strict"
import React from "react"
import { renderToStaticMarkup } from "react-dom/server"

// The hook uses the app's "@/" import alias; install the test-only resolver
// before dynamically importing it below.
register("./test-alias-hooks.mjs", import.meta.url)

const ADDRESS = "GABCD123456789012345678901234567890123456789012345678901234"
const NETWORK_PASSPHRASE = "Test SDF Network ; September 2015"
const CHALLENGE_XDR = "AAAAAgAAAAAChallengeXdr=="
const SIGNED_XDR = "AAAAAgAAAAASignedXdr=="
const SESSION_TOKEN_KEY = "engipay-token"

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  })
}

function createStorageMock() {
  const store = new Map<string, string>()
  return {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value)
    },
    removeItem: (key: string) => {
      store.delete(key)
    },
  }
}

type UseStellarSignIn = typeof import("../hooks/use-stellar-sign-in.ts").useStellarSignIn
type SignIn = ReturnType<UseStellarSignIn>["signIn"]

let useStellarSignIn: UseStellarSignIn
const originalFetch = globalThis.fetch
const originalApiUrl = process.env.NEXT_PUBLIC_API_URL
const originalWindowDescriptor = Object.getOwnPropertyDescriptor(globalThis, "window")
let storage = createStorageMock()

before(async () => {
  process.env.NEXT_PUBLIC_API_URL = "http://test.local"
  ;({ useStellarSignIn } = await import("../hooks/use-stellar-sign-in.ts"))
})

beforeEach(() => {
  storage = createStorageMock()
  Object.defineProperty(globalThis, "window", {
    value: { localStorage: storage },
    configurable: true,
    writable: true,
  })
})

afterEach(() => {
  globalThis.fetch = originalFetch
  if (originalWindowDescriptor) {
    Object.defineProperty(globalThis, "window", originalWindowDescriptor)
  } else {
    delete (globalThis as { window?: unknown }).window
  }
})

after(() => {
  if (originalApiUrl === undefined) delete process.env.NEXT_PUBLIC_API_URL
  else process.env.NEXT_PUBLIC_API_URL = originalApiUrl
})

/** Render the hook once and return its signIn callback for the test. */
function getSignIn(): SignIn {
  let signIn: SignIn | undefined

  function Harness() {
    signIn = useStellarSignIn().signIn
    return React.createElement("span")
  }

  renderToStaticMarkup(React.createElement(Harness))
  assert.ok(signIn)
  return signIn
}

describe("useStellarSignIn", () => {
  it("requests a SEP-10 challenge, signs the transaction XDR, verifies it, and stores the session", async () => {
    const requests: Request[] = []
    globalThis.fetch = async (input, init) => {
      requests.push(new Request(input, init))
      return requests.length === 1
        ? jsonResponse({
            transaction: CHALLENGE_XDR,
            network_passphrase: NETWORK_PASSPHRASE,
          })
        : jsonResponse({ token: "session-token", user_id: "user-123" })
    }

    let receivedXdr = ""
    let receivedPassphrase = ""
    const signTransaction = async (transaction: string, networkPassphrase: string) => {
      receivedXdr = transaction
      receivedPassphrase = networkPassphrase
      return SIGNED_XDR
    }

    const session = await getSignIn()(ADDRESS, signTransaction)

    assert.deepEqual(session, { token: "session-token", user_id: "user-123" })
    assert.equal(receivedXdr, CHALLENGE_XDR)
    assert.equal(receivedPassphrase, NETWORK_PASSPHRASE)
    assert.equal(storage.getItem(SESSION_TOKEN_KEY), "session-token")
    assert.equal(requests.length, 2)
    assert.equal(
      requests[0].url,
      `http://test.local/v1/auth/stellar/challenge?account=${encodeURIComponent(ADDRESS)}`
    )
    assert.equal(requests[0].method, "GET")
    assert.equal(requests[1].url, "http://test.local/v1/auth/stellar/verify")
    assert.equal(requests[1].method, "POST")
    assert.deepEqual(await requests[1].json(), {
      account: ADDRESS,
      transaction: SIGNED_XDR,
    })
  })

  it("stops after a rejected wallet signature without verifying or storing a session", async () => {
    let requestCount = 0
    globalThis.fetch = async () => {
      requestCount += 1
      return jsonResponse({
        transaction: CHALLENGE_XDR,
        network_passphrase: NETWORK_PASSPHRASE,
      })
    }

    const signTransaction = async () => {
      throw new Error("User rejected the request")
    }

    await assert.rejects(
      getSignIn()(ADDRESS, signTransaction),
      /User rejected the request/
    )
    assert.equal(requestCount, 1)
    assert.equal(storage.getItem(SESSION_TOKEN_KEY), null)
  })

  it("propagates an API error when the signature is rejected", async () => {
    globalThis.fetch = async (input, init) => {
      const request = new Request(input, init)
      if (request.url.includes("/v1/auth/stellar/challenge")) {
        return jsonResponse({
          transaction: CHALLENGE_XDR,
          network_passphrase: NETWORK_PASSPHRASE,
        })
      }
      return jsonResponse(
        { error: { code: "unauthorized", message: "client signature is missing or invalid" } },
        401
      )
    }

    await assert.rejects(
      getSignIn()(ADDRESS, async () => SIGNED_XDR),
      (error: unknown) => {
        assert.equal(error instanceof Error, true)
        assert.equal((error as { status: number }).status, 401)
        assert.equal((error as { code: string }).code, "unauthorized")
        assert.equal((error as Error).message, "client signature is missing or invalid")
        return true
      }
    )
    assert.equal(storage.getItem(SESSION_TOKEN_KEY), null)
  })

  it("propagates an API error when the challenge has expired", async () => {
    globalThis.fetch = async (input, init) => {
      const request = new Request(input, init)
      if (request.url.includes("/v1/auth/stellar/challenge")) {
        return jsonResponse({
          transaction: CHALLENGE_XDR,
          network_passphrase: NETWORK_PASSPHRASE,
        })
      }
      return jsonResponse(
        {
          error: {
            code: "unauthorized",
            message: "challenge transaction is invalid or expired",
          },
        },
        401
      )
    }

    await assert.rejects(
      getSignIn()(ADDRESS, async () => SIGNED_XDR),
      (error: unknown) => {
        assert.equal(error instanceof Error, true)
        assert.equal((error as { status: number }).status, 401)
        assert.equal((error as { code: string }).code, "unauthorized")
        assert.equal((error as Error).message, "challenge transaction is invalid or expired")
        return true
      }
    )
    assert.equal(storage.getItem(SESSION_TOKEN_KEY), null)
  })
})
