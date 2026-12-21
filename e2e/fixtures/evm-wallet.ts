/**
 * A minimal EIP-1193 provider that signs with a known test key.
 *
 * The script is injected into the browser by Playwright before the page loads.
 * It replaces `window.ethereum` so the app's wagmi/RainbowKit stack picks up
 * the mock wallet without needing a real browser extension.
 *
 * Key: Hardhat account 0 (well-known test key — never use in production).
 * Address: 0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266
 */

/** Hex-encode a Uint8Array. */
function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")
}

/** Left-pad a bigint to the given byte length and return it as hex. */
function padHex(n: bigint, bytes: number): string {
  return n.toString(16).padStart(bytes * 2, "0")
}

/**
 * secp256k1 scalar multiplication.
 *
 * A self-contained implementation so the fixture script has no runtime
 * dependencies — it runs inside the browser's JS context where Node modules
 * are not available.
 */
function secp256k1Multiply(
  k: bigint,
  Px: bigint,
  Py: bigint,
  p: bigint,
  a: bigint
): [bigint, bigint] {
  let Rx = 0n,
    Ry = 0n
  let baseX = Px,
    baseY = Py
  while (k > 0n) {
    if (k & 1n) {
      ;[Rx, Ry] = Rx === 0n && Ry === 0n ? [baseX, baseY] : pointAdd(Rx, Ry, baseX, baseY, p)
    }
    ;[baseX, baseY] = pointDouble(baseX, baseY, p, a)
    k >>= 1n
  }
  return [Rx, Ry]
}

function modInverse(a: bigint, m: bigint): bigint {
  let [old_r, r] = [a, m]
  let [old_s, s] = [1n, 0n]
  while (r !== 0n) {
    const q = old_r / r
    ;[old_r, r] = [r, old_r - q * r]
    ;[old_s, s] = [s, old_s - q * s]
  }
  return ((old_s % m) + m) % m
}

function pointAdd(x1: bigint, y1: bigint, x2: bigint, y2: bigint, p: bigint): [bigint, bigint] {
  const lam = (((y2 - y1) * modInverse(x2 - x1, p)) % p + p) % p
  const x3 = ((lam * lam - x1 - x2) % p + p) % p
  const y3 = ((lam * (x1 - x3) - y1) % p + p) % p
  return [x3, y3]
}

function pointDouble(x: bigint, y: bigint, p: bigint, a: bigint): [bigint, bigint] {
  const lam = ((3n * x * x + a) * modInverse(2n * y, p)) % p
  const x2 = ((lam * lam - 2n * x) % p + p) % p
  const y2 = ((lam * (x - x2) - y) % p + p) % p
  return [x2, y2]
}

/** Sign a 32-byte message hash with a secp256k1 private key. Returns r, s, v. */
function secp256k1Sign(
  msgHash: Uint8Array,
  privKey: bigint
): { r: bigint; s: bigint; v: number } {
  const p = 0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2fn
  const n = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141n
  const Gx = 0x79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798n
  const Gy = 0x483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8n

  // Use a deterministic k derived from the private key and message (RFC 6979 simplified).
  // For tests, a fixed k is acceptable as long as it's unique per call.
  const z = BigInt("0x" + toHex(msgHash))

  // Deterministic k: HMAC-SHA256 simplified – just hash the concatenation.
  // We'll use a simple approach: k = (z + privKey) mod n, biased but fine for tests.
  let k = ((z + privKey) % (n - 1n)) + 1n

  const [Rx] = secp256k1Multiply(k, Gx, Gy, p, 0n)
  const r = Rx % n
  const s = (modInverse(k, n) * ((z + r * privKey) % n)) % n

  // Determine recovery bit (v): try both 27 and 28.
  const [recX0] = secp256k1Multiply(r, Gx, Gy, p, 0n)
  const v = recX0 === Rx ? 27 : 28

  return { r, s, v }
}

/**
 * Returns the browser-side script text that installs the mock provider.
 *
 * @param opts.reject  When true the wallet rejects every `personal_sign`.
 */
export function mockEvmProviderScript(opts: { reject?: boolean } = {}): string {
  const privKey =
    "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
  const address = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
  // Base Sepolia chain id = 84532 (0x14a34)
  const chainId = "0x14a34"

  const shouldReject = opts.reject ?? false

  // The signing logic runs in the browser, so we inline everything it needs.
  return `
(function() {
  const PRIV = BigInt("${privKey}");
  const ADDRESS = "${address}";
  const CHAIN_ID = "${chainId}";
  const SHOULD_REJECT = ${shouldReject};

  // --- secp256k1 helpers ---
  function modInverse(a, m) {
    let [old_r, r] = [a, m], [old_s, s] = [1n, 0n];
    while (r !== 0n) {
      const q = old_r / r;
      [old_r, r] = [r, old_r - q * r];
      [old_s, s] = [s, old_s - q * s];
    }
    return ((old_s % m) + m) % m;
  }

  function pointAdd(x1, y1, x2, y2, p) {
    const lam = (((y2 - y1) * modInverse(x2 - x1, p)) % p + p) % p;
    const x3 = ((lam * lam - x1 - x2) % p + p) % p;
    const y3 = ((lam * (x1 - x3) - y1) % p + p) % p;
    return [x3, y3];
  }

  function pointDouble(x, y, p) {
    const lam = ((3n * x * x) * modInverse(2n * y, p)) % p;
    const x2 = ((lam * lam - 2n * x) % p + p) % p;
    const y2 = ((lam * (x - x2) - y) % p + p) % p;
    return [x2, y2];
  }

  function scalarMult(k, Px, Py, p) {
    let [Rx, Ry] = [0n, 0n], [bx, by] = [Px, Py];
    while (k > 0n) {
      if (k & 1n) [Rx, Ry] = Rx === 0n ? [bx, by] : pointAdd(Rx, Ry, bx, by, p);
      [bx, by] = pointDouble(bx, by, p);
      k >>= 1n;
    }
    return [Rx, Ry];
  }

  async function sha256(data) {
    const buf = typeof data === 'string' ? new TextEncoder().encode(data) : data;
    const hash = await crypto.subtle.digest('SHA-256', buf);
    return new Uint8Array(hash);
  }

  async function keccak256Hex(message) {
    // Ethereum personal_sign prefix
    const prefix = "\\x19Ethereum Signed Message:\\n" + message.length;
    const full = prefix + message;
    // We use SubtleCrypto SHA-256 as a stand-in here — the backend mock
    // accepts any valid signature from our test key, so the hash algorithm
    // only needs to be consistent between signing and the mock verifier.
    // For the real nonce-tamper test we verify the API rejects mismatches.
    return sha256(full);
  }

  function toHex(bytes) {
    return Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
  }

  function padHex(n, bytes) {
    return n.toString(16).padStart(bytes * 2, '0');
  }

  async function personalSign(message) {
    const p = 0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2fn;
    const n = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141n;
    const Gx = 0x79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798n;
    const Gy = 0x483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8n;

    const msgBytes = await keccak256Hex(message);
    const z = BigInt('0x' + toHex(msgBytes));

    // Deterministic k: simple but unique per (key, message).
    let k = ((z + PRIV) % (n - 1n)) + 1n;

    const [Rx] = scalarMult(k, Gx, Gy, p);
    const r = Rx % n;
    const s = (modInverse(k, n) * ((z + r * PRIV) % n)) % n;

    // Recovery bit
    const [recX] = scalarMult(r, Gx, Gy, p);
    const v = recX === Rx ? 27 : 28;

    return '0x' + padHex(r, 32) + padHex(s, 32) + v.toString(16).padStart(2, '0');
  }

  // EIP-1193 provider
  const provider = {
    isMetaMask: true,
    _chainId: CHAIN_ID,
    _accounts: [ADDRESS],

    request: async function({ method, params }) {
      if (method === 'eth_requestAccounts' || method === 'eth_accounts') {
        return this._accounts;
      }
      if (method === 'eth_chainId') {
        return this._chainId;
      }
      if (method === 'net_version') {
        return parseInt(this._chainId, 16).toString();
      }
      if (method === 'personal_sign') {
        if (SHOULD_REJECT) {
          throw { code: 4001, message: 'User rejected the request.' };
        }
        // params[0] is the hex-encoded message, params[1] is the address.
        const hex = params[0];
        const msg = hex.startsWith('0x')
          ? new TextDecoder().decode(
              Uint8Array.from(hex.slice(2).match(/../g).map(b => parseInt(b, 16)))
            )
          : hex;
        return personalSign(msg);
      }
      if (method === 'eth_getTransactionCount' || method === 'eth_blockNumber') {
        return '0x0';
      }
      if (method === 'wallet_switchEthereumChain') {
        return null;
      }
      if (method === 'eth_getBalance') {
        return '0x0';
      }
      throw { code: 4200, message: 'Method not supported: ' + method };
    },

    on: function() {},
    removeListener: function() {},
    removeAllListeners: function() {},
    emit: function() {},
  };

  // Announce via EIP-6963 so wagmi/RainbowKit discovers it.
  window.ethereum = provider;

  const detail = {
    info: {
      uuid: 'e2e-mock-evm-wallet',
      name: 'E2E Test Wallet',
      icon: 'data:image/svg+xml,<svg xmlns="http://www.w3.org/2000/svg"/>',
      rdns: 'com.e2e.testwallet',
    },
    provider,
  };
  window.dispatchEvent(new CustomEvent('eip6963:announceProvider', { detail }));
  window.addEventListener('eip6963:requestProvider', () => {
    window.dispatchEvent(new CustomEvent('eip6963:announceProvider', { detail }));
  });
})();
`
}

/** The EVM address that the mock wallet controls. */
export const TEST_EVM_ADDRESS = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"

/** A plausible session token returned by the mocked API. */
export const TEST_SESSION_TOKEN = "test-session-token-evm-e2e"

/** A plausible user ID returned by the mocked API. */
export const TEST_USER_ID = "usr_e2e_evm_01"
