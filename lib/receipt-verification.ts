/** Receipt fields covered by the Rust `ReceiptSigner` canonical encoding. */
export interface ReceiptPayload {
  receipt_id: string
  receipt_type: "transfer" | "withdrawal" | "order"
  ledger_transaction_id: string
  amount_minor: string
  asset: string
  timestamp: string
  key_id: string
  metadata?: Record<string, string>
}

export interface SignedReceiptVector {
  receipt: ReceiptPayload
  signature: string
}

/**
 * Encode receipt fields exactly as `services/receipts.rs` does before signing.
 * Metadata is represented as sorted `[key, value]` pairs by the Rust signer.
 */
export function canonicalReceiptJson(receipt: ReceiptPayload): string {
  const metadata = Object.entries(receipt.metadata ?? {}).sort(([left], [right]) =>
    compareUnicodeScalars(left, right)
  )

  return JSON.stringify({
    receipt_id: receipt.receipt_id,
    receipt_type: receipt.receipt_type,
    ledger_transaction_id: receipt.ledger_transaction_id,
    amount_minor: receipt.amount_minor,
    asset: receipt.asset,
    timestamp: receipt.timestamp,
    key_id: receipt.key_id,
    metadata,
  })
}

/** Verify a Rust-signed receipt using its Ed25519 public key (standard base64). */
export async function verifySignedReceipt(
  signed: SignedReceiptVector,
  publicKeyBase64: string
): Promise<boolean> {
  try {
    const publicKey = await crypto.subtle.importKey(
      "raw",
      decodeBase64(publicKeyBase64),
      { name: "Ed25519" },
      false,
      ["verify"]
    )
    return await crypto.subtle.verify(
      { name: "Ed25519" },
      publicKey,
      decodeBase64(signed.signature),
      new TextEncoder().encode(canonicalReceiptJson(signed.receipt))
    )
  } catch {
    return false
  }
}

function decodeBase64(value: string): ArrayBuffer {
  const binary = atob(value)
  const buffer = new ArrayBuffer(binary.length)
  const bytes = new Uint8Array(buffer)
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index)
  }
  return buffer
}

// Rust String ordering compares Unicode scalar values; JS's default string
// ordering compares UTF-16 code units, which differs for some supplementary
// characters.
function compareUnicodeScalars(left: string, right: string): number {
  const leftPoints = Array.from(left, (character) => character.codePointAt(0)!)
  const rightPoints = Array.from(right, (character) => character.codePointAt(0)!)
  const length = Math.min(leftPoints.length, rightPoints.length)

  for (let index = 0; index < length; index += 1) {
    if (leftPoints[index] !== rightPoints[index]) {
      return leftPoints[index] - rightPoints[index]
    }
  }

  return leftPoints.length - rightPoints.length
}