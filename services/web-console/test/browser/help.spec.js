import { expect, test } from './runner.js';
import { installFixture, openNavigationPage } from './fixture.js';

test('Help navigates the installed manual by heading and searches chapter text', async ({ page }) => {
  await installFixture(page);
  const book = '<nav aria-label="Manual"><h2>Operator guide</h2><a href="index.html">Contents</a>' +
    '<h2>Reference</h2><a href="install.html">Installation</a></nav>';
  const pages = {
    '': book + '<main><h1>Manual</h1><h2 id="start">Start here</h2><a href="install.html">Station setup</a><footer></footer></main>',
    'install.html': '<main><h1>Install</h1><h2 id="keys">Keys</h2><p><b>Local</b> certificates<br></p>' +
      '<a href="#keys">Key details</a><a href="index.html#start">Starting point</a><footer></footer></main>',
  };
  await page.route('**/help/**', route => route.fulfill({
    contentType: 'text/html', body: pages[new URL(route.request().url()).pathname.slice('/help/'.length)],
  }));
  await page.goto('/');
  await openNavigationPage(page, 'Help');
  const article = page.getByRole('article');
  await expect(article.getByRole('heading', { level: 2, name: 'Manual' })).toBeVisible();
  const nav = page.locator('.manual-navigation');
  await nav.getByText('Reference', { exact: true }).click();
  await expect(nav.getByRole('heading', { level: 3, name: 'Installation' })).toBeHidden();
  await nav.getByText('Reference', { exact: true }).click();
  await article.getByRole('button', { name: 'Station setup' }).click();
  await article.getByRole('button', { name: 'Key details' }).press('Enter');
  await expect(article.getByRole('heading', { name: 'Keys' })).toBeFocused();
  await article.getByRole('button', { name: 'Starting point' }).click();
  const search = page.getByRole('searchbox');
  await search.fill('unmatched');
  await expect(nav.getByText('No matching chapters.')).toBeVisible();
  await search.fill('CERTIFICATES');
  await expect(nav.getByText('Contents')).toHaveCount(0);
  await nav.getByRole('button', { name: 'Installation' }).click();
  await nav.getByRole('button', { name: 'Keys' }).click();
  await expect(article.getByRole('heading', { name: 'Keys' })).toBeFocused();
  const back = page.getByRole('button', { name: 'Back', exact: true });
  await back.click();
  await expect(search).toHaveValue('');
  await back.click();
  await expect(article).toHaveCount(0);
});

test('Help reports a missing or invalid manual without blocking Back', async ({ page }) => {
  await installFixture(page);
  for (const status of [404, 200]) {
    await page.route('**/help/', route => route.fulfill({ status, body: '', contentType: 'text/html' }));
    await page.goto('/?view=help');
    await expect(page.getByText(/Could not load the operator manual.*rpt-advanced-doc/)).toBeVisible();
    await page.getByRole('button', { name: 'Back', exact: true }).click();
    await expect(page.getByRole('banner')).toBeVisible();
  }
});
