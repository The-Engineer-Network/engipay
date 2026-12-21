/**
 * Tests for the tracked token list. Decimals decide how many base units a
 * transfer sends and the address decides which contract moves them, so both
 * are pinned per network. Changing either is a deliberate, reviewed change.
 *
 * Run with: npm test
 */
import { after, describe, it } from "node:test"
import assert from "node:assert/strict"

const USDC_BASE = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"
const USDC_BASE_SEPOLIA = "0x036CbD53842c5426634e7929541eC2318f3dCF7e"
const EURC_BASE = "0x60a3E35Cc302bFA44Cb288Bc5a4F316Fdb1adb42"
const EURC_BASE_SEPOLIA = "0x808456652fdb597867f38412077A9182bf77359F"

type TokensModule = typeof import("./tokens.ts")

const originalChainEnv = process.env.NEXT_PUBLIC_CHAIN_ENV
const originalEurcEnv = process.env.NEXT_PUBLIC_EURC_ENABLED

/**
 * CHAIN_ID and EURC_ENABLED are read once when the module loads, so each
 * combination gets its own fresh copy of the module rather than sharing cache.
 */
async function tokensFor(
  chainEnv: string | undefined,
  eurcEnabled?: string | undefined
): Promise<TokensModule> {
  if (chainEnv === undefined) delete process.env.NEXT_PUBLIC_CHAIN_ENV
  else process.env.NEXT_PUBLIC_CHAIN_ENV = chainEnv
  if (eurcEnabled === undefined) delete process.env.NEXT_PUBLIC_EURC_ENABLED
  else process.env.NEXT_PUBLIC_EURC_ENABLED = eurcEnabled
  return (await import(
    `./tokens.ts?chainEnv=${chainEnv ?? "unset"}&eurc=${eurcEnabled ?? "unset"}`
  )) as TokensModule
}

/** The list should hold exactly one USDC entry, and return it. */
function usdcOf(module: TokensModule) {
  assert.equal(module.TRACKED_TOKENS.length, 1, "expected exactly one tracked token")
  const [token] = module.TRACKED_TOKENS
  assert.equal(token.symbol, "USDC")
  return token
}

after(() => {
  if (originalChainEnv === undefined) delete process.env.NEXT_PUBLIC_CHAIN_ENV
  else process.env.NEXT_PUBLIC_CHAIN_ENV = originalChainEnv
  if (originalEurcEnv === undefined) delete process.env.NEXT_PUBLIC_EURC_ENABLED
  else process.env.NEXT_PUBLIC_EURC_ENABLED = originalEurcEnv
})

describe("TRACKED_TOKENS per network", () => {
  it("defaults to Base Sepolia USDC with six decimals", async () => {
    const token = usdcOf(await tokensFor(undefined))
    assert.equal(token.address, USDC_BASE_SEPOLIA)
    assert.equal(token.decimals, 6)
    assert.match(token.address, /^0x[0-9a-fA-F]{40}$/)
  })

  it("uses the Base USDC contract on mainnet with six decimals", async () => {
    const token = usdcOf(await tokensFor("mainnet"))
    assert.equal(token.address, USDC_BASE)
    assert.equal(token.decimals, 6)
    assert.match(token.address, /^0x[0-9a-fA-F]{40}$/)
  })

  it("treats an explicit testnet value as testnet", async () => {
    const token = usdcOf(await tokensFor("testnet"))
    assert.equal(token.address, USDC_BASE_SEPOLIA)
    assert.equal(token.decimals, 6)
  })

  it("does not switch networks on an unrecognised value", async () => {
    // Only "mainnet" moves real money; anything else must stay on testnet.
    const token = usdcOf(await tokensFor("staging"))
    assert.equal(token.address, USDC_BASE_SEPOLIA)
  })

  it("points at different contracts on the two networks", async () => {
    const mainnet = usdcOf(await tokensFor("mainnet"))
    const testnet = usdcOf(await tokensFor("testnet"))
    assert.notEqual(mainnet.address.toLowerCase(), testnet.address.toLowerCase())
    for (const token of [mainnet, testnet]) {
      assert.equal(token.decimals, 6)
      assert.equal(token.symbol, "USDC")
      assert.equal(token.name, "USD Coin")
    }
  })

  it("keeps the checksum casing so a mistyped address cannot pass as valid", async () => {
    for (const chainEnv of [undefined, "mainnet"]) {
      const token = usdcOf(await tokensFor(chainEnv))
      assert.notEqual(token.address, token.address.toLowerCase())
      assert.notEqual(token.address, token.address.toUpperCase())
    }
  })

  it("includes EURC with six decimals only when NEXT_PUBLIC_EURC_ENABLED is true", async () => {
    const disabled = await tokensFor("mainnet", "false")
    assert.equal(disabled.TRACKED_TOKENS.some((t) => t.symbol === "EURC"), false)

    const mainnet = (await tokensFor("mainnet", "true")).TRACKED_TOKENS.find(
      (t) => t.symbol === "EURC"
    )
    assert.ok(mainnet, "EURC must be present on Base mainnet when enabled")
    assert.equal(mainnet.address, EURC_BASE)
    assert.equal(mainnet.decimals, 6)

    const testnet = (await tokensFor("testnet", "true")).TRACKED_TOKENS.find(
      (t) => t.symbol === "EURC"
    )
    assert.ok(testnet, "EURC must be present on Base Sepolia when enabled")
    assert.equal(testnet.address, EURC_BASE_SEPOLIA)
    assert.equal(testnet.decimals, 6)
    assert.notEqual(mainnet.address.toLowerCase(), testnet.address.toLowerCase())
  })
})
