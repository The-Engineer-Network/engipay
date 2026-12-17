import { describe, it } from "node:test"
import assert from "node:assert/strict"
import { flattenKeys, locales, messages } from "./i18n/index.ts"

describe("i18n message parity", () => {
  it("has the same keys in every language", () => {
    const reference = flattenKeys(messages.en).sort()
    for (const locale of locales) {
      const keys = flattenKeys(messages[locale]).sort()
      assert.deepEqual(
        keys,
        reference,
        `locale ${locale} is missing or has extra keys`
      )
    }
  })

  it("has at least one key", () => {
    assert.ok(flattenKeys(messages.en).length > 0)
  })
})
