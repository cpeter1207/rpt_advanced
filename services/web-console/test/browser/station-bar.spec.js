import { expect, test } from './runner.js';
import { installFixture } from './fixture.js';

test('the station bar keeps the site heading and Messages reachable on a narrow screen', async ({ page }) => {
  await installFixture(page, { resources: {
    '/api/v1/': { _links: {
      'rpt:site': { href: '/api/v1/configuration/site/' },
      'rpt:ports': { href: '/api/v1/configuration/ports/' },
      'rpt:status': { href: '/api/v1/status/' },
      'rpt:voice-messaging': { href: '/api/v1/voice-messaging/' },
    } },
  } });
  await page.setViewportSize({ width: 320, height: 640 });
  await page.goto('/');
  const banner = page.getByRole('banner');
  const station = banner.getByRole('heading', { name: 'River County Radio', level: 1, exact: true });
  await expect(station).toBeVisible();
  await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1);
  await expect(banner.getByRole('button', { name: 'Home', exact: true })).toHaveCount(0);
  const messages = banner.getByRole('button', { name: 'Messages', exact: true });
  await expect(messages).toBeVisible();
  await expect(messages).not.toHaveAttribute('aria-describedby');
  await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
  await expect(messages).toBeInViewport();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);

  await banner.getByRole('button', { name: 'Controller Settings', exact: true }).press('Enter');
  await expect(page.getByRole('heading', { name: 'Application Settings', level: 1 })).toBeFocused();
  await expect(banner).toHaveCount(0);
  await page.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(station).toBeFocused();

  await messages.press('Enter');
  await expect(page.getByRole('heading', { name: 'Messages', level: 1 })).toBeFocused();
  await expect(banner).toHaveCount(0);
  await page.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(station).toBeFocused();
});
