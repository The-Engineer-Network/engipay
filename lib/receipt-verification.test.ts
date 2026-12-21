import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import test from "node:test"
import {
  canonicalReceiptJson,
  verifySignedReceipt,
  type ReceiptPayload,
  type SignedReceiptVector,
} from "./receipt-verification.ts"

interface SharedTestVectors {
  key_id: string
  signing_key_seed_base64: string
  public_key_base64: string
  vectors: Array<{
    name: string
    receipt: ReceiptPayload
    canonical_json: string
    signature_base64: string
  }>
}

const vectors = JSON.parse(
  readFileSync(new URL("../docs/test-vectors/receipt-signing.json", import.meta.url), "utf8")
) as SharedTestVectors

for (const vector of vectors.vectors) {
  test(`verifies shared receipt vector: ${vector.name}`, async () => {
    assert.equal(canonicalReceiptJson(vector.receipt), vector.canonical_json)
    const signed: SignedReceiptVector = {
      receipt: vector.receipt,
      signature: vector.signature_base64,
    }

    assert.equal(await verifySignedReceipt(signed, vectors.public_key_base64), true)

    const tampered: SignedReceiptVector = {
      ...signed,
      receipt: { ...signed.receipt, amount_minor: `${signed.receipt.amount_minor}0` },
    }
    assert.equal(await verifySignedReceipt(tampered, vectors.public_key_base64), false)
  })
}

test("rejects malformed public keys and signatures", async () => {
  const vector = vectors.vectors[0]
  assert.equal(
    await verifySignedReceipt(
      { receipt: vector.receipt, signature: vector.signature_base64 },
      "not-base64"
    ),
    false
  )
  assert.equal(
    await verifySignedReceipt({ receipt: vector.receipt, signature: "not-base64" }, vectors.public_key_base64),
    false
  )
})