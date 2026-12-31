import { allStarLinkFixture } from './allstarlink-fixture.js';
import { accountMenu } from './fixture.js';
import { expect, test } from './runner.js';

test('account actions follow keyboard focus and leave unavailable commands inactive', async ({ page }) => {
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457 },
  });
  await expect(editor).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(editor).toHaveCount(0);

  const actions = accountMenu(page.getByRole('main'), 'AllStarLink');
  const menu = page.getByRole('menu', { name: /AllStarLink/i });
  const first = menu.getByRole('menuitem', { name: 'Connections', exact: true });
  const last = menu.getByRole('menuitem', { name: 'Connect Permanent Link', exact: true });
  await actions.press('ArrowUp');
  await expect(last).toBeFocused();
  await expect(last).toBeDisabled();
  await page.keyboard.press('Enter');
  await expect(last).toBeFocused();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(writes).toHaveLength(0);

  await page.keyboard.press('ArrowDown');
  await expect(first).toBeFocused();
  await page.keyboard.press('ArrowUp');
  await expect(last).toBeFocused();
  await page.keyboard.press('Home');
  await expect(first).toBeFocused();
  await page.keyboard.press('End');
  await expect(last).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(menu).toHaveCount(0);

  await actions.click();
  await expect(first).toBeFocused();
  await actions.click();
  await expect(menu).toHaveCount(0);
  await actions.press('ArrowDown');
  await expect(first).toBeFocused();
  await page.getByRole('heading', { name: /Accounts$/, level: 1 }).click();
  await expect(menu).toHaveCount(0);
});
