import http from 'k6/http';
import { check } from 'k6';
import { BASE_URL, USER_A, USER_B, TOKEN_A, TOKEN_B, thresholds } from './lib.js';

export const options = {
  thresholds,
  scenarios: {
    transfers: {
      executor: 'ramping-vus',
      startVUs: 1,
      stages: [
        { duration: '15s', target: 5 },
        { duration: '45s', target: 10 },
        { duration: '15s', target: 0 },
      ],
      gracefulRampDown: '10s',
    },
  },
};

export default function () {
  const iteration = __ITER;
  const vu = __VU;
  const goingAtoB = (vu + iteration) % 2 === 0;
  const token = goingAtoB ? TOKEN_A : TOKEN_B;
  const recipient = goingAtoB ? USER_B : USER_A;

  const payload = JSON.stringify({
    recipient,
    asset: 'USDC',
    amount: '0.0000001',
    reference: `k6-${Date.now()}-${vu}-${iteration}`,
  });

  const response = http.post(`${BASE_URL}/v1/transfers`, payload, {
    headers: {
      Authorization: `Bearer ${token}`,
      'Content-Type': 'application/json',
    },
  });

  check(response, {
    'transfer status is 201': (r) => r.status === 201,
  });
}
