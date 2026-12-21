import { b64encode } from 'k6/encoding';
import { hmac } from 'k6/crypto';

export const BASE_URL = __ENV.BASE_URL || 'http://127.0.0.1:8080';
export const JWT_SECRET = __ENV.JWT_SECRET || 'loadtest-only-secret-change-me';
export const USER_A = __ENV.LOADTEST_USER_A || '11111111-1111-4111-8111-111111111111';
export const USER_B = __ENV.LOADTEST_USER_B || '22222222-2222-4222-8222-222222222222';

function base64url(value) {
  return b64encode(value, 'rawurl');
}

export function tokenFor(userId, wallet) {
  const now = Math.floor(Date.now() / 1000);
  const header = base64url(JSON.stringify({ alg: 'HS256', typ: 'JWT' }));
  const payload = base64url(JSON.stringify({
    sub: userId,
    wallet,
    iat: now,
    exp: now + 86400,
  }));
  const signingInput = `${header}.${payload}`;
  const signature = hmac('sha256', JWT_SECRET, signingInput, 'base64url');
  return `${signingInput}.${signature}`;
}

export const TOKEN_A = tokenFor(USER_A, '0x1111111111111111111111111111111111111111');
export const TOKEN_B = tokenFor(USER_B, '0x2222222222222222222222222222222222222222');

export function params(token) {
  return {
    headers: {
      Authorization: `Bearer ${token}`,
      'Content-Type': 'application/json',
    },
    tags: { name: 'authenticated' },
  };
}

export const thresholds = {
  http_req_failed: ['rate<0.01'],
  http_req_duration: ['p(95)<500'],
};
