import { test, expect, Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

/**
 * Accessibility checks for every route in `app/(app)` and the marketing pages.
 *
 * Fails on any "serious" or "critical" axe-core violation. Moderate and minor
 * violations are reported in the test output but do not fail the run.
 */

const APP_ROUTES: Array<{ name: string; path: string }> = [
  { name: 'dashboard', path: '/dashboard' },
  { name: 'activity', path: '/activity' },
  { name: 'buy', path: '/buy' },
  { name: 'sell', path: '/sell' },
  { name: 'settings', path: '/settings' },
  { name: 'pos', path: '/pos' },
  { name: 'scan', path: '/scan' },
];

const MARKETING_ROUTES: Array<{ name: string; path: string }> = [
  { name: 'home', path: '/' },
  { name: 'features', path: '/features' },
  { name: 'technology', path: '/technology' },
  { name: 'help', path: '/help' },
  { name: 'privacy', path: '/privacy' },
  { name: 'about', path: '/about' },
  { name: 'faq', path: '/faq' },
];

const BLOCKING_IMPACTS = new Set(['serious', 'critical']);

async function runAxe(page: Page, routeName: string) {
  const results = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'best-practice'])
    .analyze();

  const blocking = results.violations.filter((violation) =>
    BLOCKING_IMPACTS.has(violation.impact ?? ''),
  );

  const nonBlocking = results.violations.filter(
    (violation) => !BLOCKING_IMPACTS.has(violation.impact ?? ''),
  );

  if (nonBlocking.length > 0) {
    console.warn(
      `[a11y] ${routeName}: ${nonBlocking.length} non-blocking violation(s): ` +
        nonBlocking.map((v) => `${v.id} (${v.impact})`).join(', '),
    );
  }

  const summary = blocking
    .map((violation) => {
      const targets = violation.nodes
        .map((node) => `    - ${node.target.join(' ')}`)
        .join('\n');
      return `  ${violation.id} [${violation.impact}]: ${violation.help}\n${targets}`;
    })
    .join('\n');

  expect(
    blocking,
    blocking.length > 0
      ? `[a11y] ${routeName} has ${blocking.length} serious/critical violation(s):\n${summary}`
      : undefined,
  ).toEqual([]);
}

test.describe('Accessibility — marketing pages', () => {
  for (const route of MARKETING_ROUTES) {
    test(`${route.name} (${route.path}) has no serious or critical violations`, async ({
      page,
    }) => {
      await page.goto(route.path, { waitUntil: 'networkidle' });
      await runAxe(page, route.name);
    });
  }
});

test.describe('Accessibility — app routes', () => {
  for (const route of APP_ROUTES) {
    test(`${route.name} (${route.path}) has no serious or critical violations`, async ({
      page,
    }) => {
      await page.goto(route.path, { waitUntil: 'networkidle' });
      await runAxe(page, route.name);
    });
  }
});