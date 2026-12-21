import http from 'k6/http';
import { check } from 'k6';
import { BASE_URL, TOKEN_A, params, thresholds } from './lib.js';

export const options = {
  thresholds,
  scenarios: {
    balances: {
      executor: 'ramping-vus',
      startVUs: 1,
      stages: [
        { duration: '15s', target: 10 },
        { duration: '45s', target: 20 },
        { duration: '15s', target: 0 },
      ],
      gracefulRampDown: '10s',
    },
  },
};

export default function () {
  const response = http.get(`${BASE_URL}/v1/balances`, params(TOKEN_A));
  check(response, {
    'balances status is 200': (r) => r.status === 200,
  });
}
