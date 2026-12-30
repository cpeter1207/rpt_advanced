import { expect, test } from './runner.js';
import { protocolAccountFixture } from './allstarlink-fixture.js';

test('the PhonePatch account stages provider edits and writes only a changed password', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { editor, writes } = await protocolAccountFixture(page, 'phone-patch', {
    configuration: { provider: { protocol: 'sip', server: 'sip.example.invalid', port: 5060, username: 'test-operator' } },
    replacement,
  });
  await expect(editor.locator('details[open] > summary')).toHaveText(['Account']);
  await expect(editor.locator('details:not([open]) > summary')).toHaveText([
    'Connection', 'Routing', 'Access Rules', 'Voice Activity', 'Timing', 'Jitter Buffer',
  ]);
  const password = editor.getByLabel('Password', { exact: true });
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).not.toHaveValue('');
  const server = editor.getByRole('textbox', { name: 'Server', exact: true });
  await expect(server).toHaveValue('sip.example.invalid');
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await server.fill('discarded.example.invalid');
  await editor.getByRole('button', { name: /^Discard/ }).click();
  await expect(server).toHaveValue('sip.example.invalid');
  await expect(password).not.toHaveValue('');
  await expect(save).toBeDisabled();
  const timing = editor.locator('summary').filter({ hasText: /^Timing$/ });
  await timing.press('Enter');
  await editor.getByLabel('Target latency (ms)', { exact: true }).fill('360');
  await timing.press('Enter');
  expect(writes).toHaveLength(0);
  await save.click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', patch: [
    { op: 'add', path: '/configuration/timing', value: { target_latency_ms: 360 } },
  ] });
  await expect(save).toBeDisabled();
  await password.fill(replacement);
  await save.click();
  await expect.poll(() => writes.length).toBe(2);
  expect(writes[1]).toEqual({ method: 'PATCH', patch: [
    { path: '/configuration/credentials/password', matched: true },
  ] });
  await expect(password).not.toHaveValue(replacement);
});

test('creating a PhonePatch account uses Save and the advertised provider fields', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { editor, writes } = await protocolAccountFixture(page, 'phone-patch', { replacement });
  await expect(editor.locator('details[open] > summary')).toHaveText(['Account']);
  const server = editor.getByLabel('Server', { exact: true });
  await server.fill('discarded.example.invalid');
  await editor.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await expect(server).toHaveValue('');
  expect(writes).toHaveLength(0);
  await server.fill('sip.example.invalid');
  await editor.getByLabel('Username', { exact: true }).fill('test-operator');
  await editor.getByLabel('Password', { exact: true }).fill(replacement);
  await editor.locator('summary').filter({ hasText: /^Connection$/ }).click();
  await expect(editor.getByLabel('Protocol', { exact: true }).locator('option:checked')).toHaveText(/^sip$/i);
  await editor.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toMatchObject({ method: 'POST', configuration: {
    provider: { server: 'sip.example.invalid', username: 'test-operator', protocol: 'sip', port: 5060 },
    timing: { target_latency_ms: 250, maximum_latency_ms: 500 }, isolate_peers: true, playout_destination: 'local_and_links',
    vad: { enabled: true, mode: 'continuous' }, jitter: { timing: { minimum_ms: 20, initial_ms: 40, maximum_ms: 100 } },
  }, passwordMatched: true });
});
