import { expect, test } from './runner.js';
import { chooseAccountAction } from './fixture.js';
import { allStarLinkFixture } from './allstarlink-fixture.js';

test('a static AllStarLink node can override codecs or inherit them from the site', async ({ page }) => {
  const original = { host: 'first.example.org', port: 4569, source: '192.0.2.8' };
  const sibling = { host: 'second.example.org', port: 4570, source: '2001:db8::7', codecs: ['slin16'] };
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457, static_nodes: { '0741': original, '0742': sibling } },
    staticNodeCodecs: { type: 'array', minItems: 1, uniqueItems: true, items: { anyOf: [
      { type: 'string', enum: ['opus', 'slin', 'slin16'] },
      { type: 'string', pattern: '^slin@[1-9][0-9]{0,4}$' },
    ] } },
  });
  const open = editor.locator('summary').filter({ hasText: /^Directory$/ });
  const directory = open.locator('..');
  const node = editor.getByRole('group', { name: /Static node.*0741/ });
  const disclosure = node.locator('summary').filter({ hasText: /^Codecs$/ });
  const codecs = disclosure.locator('..');
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await open.press('Enter');
  await expect(codecs).not.toHaveAttribute('open', '');
  await disclosure.press('Enter');
  await expect(codecs.getByText('Uses the site codec order.', { exact: true })).toBeVisible();
  await expect(save).toBeDisabled();

  const picker = codecs.getByRole('combobox', { name: 'Codec to add', exact: true });
  await picker.selectOption({ label: 'Signed linear PCM (custom rate)' });
  const rate = codecs.getByRole('spinbutton', { name: 'Sample rate (Hz)', exact: true });
  const add = codecs.getByRole('button', { name: 'Add codec', exact: true });
  await expect(rate).toHaveAttribute('min', '1');
  await expect(rate).toHaveAttribute('max', '48000');
  for (const invalid of ['0', '48001']) {
    await rate.fill(invalid);
    await expect(add).toBeDisabled();
    await rate.press('Enter');
    await expect(codecs.getByRole('listitem')).toHaveCount(0);
    expect(writes).toHaveLength(0);
  }
  await rate.fill('48000');
  await rate.press('Enter');
  await expect(codecs.getByRole('listitem').first()).toContainText(/Signed linear PCM.*48,000[^\d]*Hz/);
  await expect(codecs.getByRole('button', { name: /Remove.*48,000/ })).toBeDisabled();
  await picker.selectOption({ label: 'Opus' });
  await add.press('Enter');
  const up = codecs.getByRole('button', { name: /^Move .*Opus.* up$/ });
  const down = codecs.getByRole('button', { name: /^Move .*Opus.* down$/ });
  await up.press('Enter');
  await expect(codecs.getByRole('listitem').first()).toContainText('Opus');
  await expect(up).toBeDisabled();
  await expect(down).toBeFocused();
  await down.press('Enter');
  await expect(codecs.getByRole('listitem').last()).toContainText('Opus');
  await expect(down).toBeDisabled();
  await expect(up).toBeFocused();
  for (const [frequency, count] of [['8000', 2], ['16000', 3]]) {
    await picker.selectOption({ label: 'Signed linear PCM (custom rate)' });
    await rate.fill(frequency);
    await rate.press('ArrowLeft');
    await expect(codecs.getByRole('listitem')).toHaveCount(count);
    await rate.press('Enter');
    await expect(codecs.getByRole('listitem')).toHaveCount(count + 1);

    await picker.selectOption({ label: 'Signed linear PCM (custom rate)' });
    await rate.fill(frequency);
    await expect(add).toBeDisabled();
    await rate.press('Enter');
    await expect(codecs.getByRole('listitem')).toHaveCount(count + 1);
  }
  await codecs.getByRole('button', { name: /^Remove .*Opus/ }).press('Enter');
  await expect(picker).toBeFocused();
  await expect(codecs.getByRole('listitem')).toHaveCount(3);
  await expect(editor.getByRole('group', { name: /Static node.*0742/ }).getByLabel('Host')).toHaveValue(sibling.host);
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'PATCH', patch: [
    { op: 'add', path: '/configuration/static_nodes/0741/codecs', value: ['slin@48000', 'slin', 'slin16'] },
  ] }]);

  await expect(editor.getByRole('textbox', { name: 'Callsign', exact: true })).toBeEditable();
  await expect(save).toBeDisabled();
  if (!(await directory.evaluate(section => section.open))) await open.press('Enter');
  if (!(await codecs.evaluate(section => section.open))) await disclosure.press('Enter');
  await codecs.getByRole('button', { name: 'Use site codec order', exact: true }).press('Enter');
  await expect(codecs.getByText('Uses the site codec order.', { exact: true })).toBeVisible();
  await save.press('Enter');
  await expect.poll(() => writes.at(-1)).toEqual({ method: 'PATCH', patch: [
    { op: 'remove', path: '/configuration/static_nodes/0741/codecs' },
  ] });
});

test('Directory edits and clears static nodes while preserving exact node numbers and independent source addresses', async ({ page }) => {
  const original = { host: 'first.example.org', port: 4569, source: '192.0.2.8' };
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457, static_nodes: { '0741': original } },
  });
  const open = editor.locator('summary').filter({ hasText: /^Directory$/ });
  const directory = open.locator('..');
  const nodes = directory.getByRole('group', { name: 'Static nodes', exact: true });
  const add = nodes.getByRole('button', { name: 'Add static node' });
  const save = editor.getByRole('button', { name: 'Save', exact: true });

  await open.click();
  const first = nodes.getByRole('group', { name: /Static node.*0741/ });
  await expect(first.getByLabel('Host', { exact: true })).toHaveValue(original.host);
  await first.getByLabel('Host', { exact: true }).fill('renamed.example.org');
  await add.click();
  const number = nodes.getByRole('textbox', { name: 'Node number', exact: true }).last();
  await expect(number).toBeFocused();
  await number.fill('0741');
  expect(await number.evaluate(input => input.validity.customError)).toBe(true);
  await number.fill('741');
  const second = nodes.getByRole('group', { name: /Static node[^0-9]*741[^0-9]*$/ });
  await second.getByLabel('Host', { exact: true }).fill('second.example.org');
  await second.getByLabel('Port', { exact: true }).fill('65536');
  await second.getByLabel('Source IP address').fill('source.example.org');
  await open.click();
  await save.click();
  await expect(directory).toHaveAttribute('open', '');
  await editor.getByRole('alert').getByRole('button', { name: 'Port', exact: true }).click();
  await expect(second.getByLabel('Port', { exact: true })).toBeFocused();
  await second.getByLabel('Port', { exact: true }).fill('4570');
  await open.click();
  await save.click();
  await editor.getByRole('alert').getByRole('button', { name: 'Source IP address', exact: true }).click();
  await expect(second.getByLabel('Source IP address')).toBeFocused();
  await second.getByLabel('Source IP address').fill('2001:db8::7');
  await open.click();
  await expect(open).toBeFocused();
  expect(writes).toHaveLength(0);
  await editor.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', patch: [
    { op: 'replace', path: '/configuration/static_nodes/0741/host', value: 'renamed.example.org' },
    { op: 'add', path: '/configuration/static_nodes/741', value: { host: 'second.example.org', port: 4570, source: '2001:db8::7' } },
  ] });

  // Reopen the saved account and remove both rows. The empty table masks an inherited table.
  if (!(await editor.isVisible())) await chooseAccountAction(page, 'AllStarLink', 'Edit');
  await open.click();
  await first.getByRole('button', { name: /Remove/ }).click();
  await expect(second.getByLabel('Node number', { exact: true })).toBeFocused();
  await second.getByRole('button', { name: /Remove/ }).click();
  await expect(add).toBeFocused();
  await open.click();
  await editor.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes.length).toBe(2);
  expect(writes[1]).toEqual({ method: 'PATCH', patch: [
    { op: 'remove', path: '/configuration/static_nodes/0741' },
    { op: 'remove', path: '/configuration/static_nodes/741' },
  ] });
});

test('removing an unfinished static node leaves the inherited table untouched', async ({ page }) => {
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457 },
  });
  const directory = editor.locator('summary').filter({ hasText: /^Directory$/ });
  await directory.press('Enter');
  const add = editor.getByRole('button', { name: 'Add static node', exact: true });
  await add.press('Enter');
  const row = editor.getByRole('group', { name: 'New static node', exact: true });
  await expect(row.getByLabel('Node number', { exact: true })).toBeFocused();
  await row.getByRole('button', { name: /Remove.*New static node/ }).press('Enter');
  await expect(row).toHaveCount(0);
  await expect(add).toBeFocused();
  await expect(editor.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(writes).toHaveLength(0);
});

test('repairing a static node with no saved source preserves its port and new host', async ({ page }) => {
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { node_number: 123457, callsign: 'N0CALL',
      static_nodes: { '0052': { host: 'old.example.org', port: 4569 } } },
  });
  await editor.locator('summary').filter({ hasText: /^Directory$/ }).press('Enter');
  const node = editor.getByRole('group', { name: /Static node.*0052/ });
  const host = node.getByLabel('Host', { exact: true });
  const source = node.getByLabel('Source IP address', { exact: true });
  await expect(source).toHaveValue('');
  await host.fill('local.example.org');
  expect(writes).toHaveLength(0);
  await source.fill('192.0.2.52');
  await expect(host).toHaveValue('local.example.org');
  await expect(node.getByLabel('Port', { exact: true })).toHaveValue('4569');
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'PATCH', patch: [
    { op: 'replace', path: '/configuration/static_nodes/0052/host', value: 'local.example.org' },
    { op: 'add', path: '/configuration/static_nodes/0052/source', value: '192.0.2.52' },
  ] }]);
});

test('removing the only inherited static node writes an explicit empty table', async ({ page }) => {
  const { editor, writes } = await allStarLinkFixture(page, { configuration: { node_number: 123457, callsign: 'N0CALL' },
    inheritedStaticNodes: { '0052': { host: 'node.example.org', port: 4569, source: '198.51.100.20' } } });
  const open = editor.locator('summary').filter({ hasText: /^Directory$/ });
  const directory = open.locator('..');
  await open.click();
  await directory.getByRole('button', { name: /Remove.*0052/ }).click();
  await open.click();
  await editor.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', patch: [
    { op: 'add', path: '/configuration/static_nodes', value: {} },
  ] });
});
