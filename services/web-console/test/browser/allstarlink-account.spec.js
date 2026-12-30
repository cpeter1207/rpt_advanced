import { Buffer } from 'node:buffer';
import { readFile } from 'node:fs/promises';
import { expect, test } from './runner.js';
import { allStarLinkFixture } from './allstarlink-fixture.js';

test('AllStarLink identity comes first and only a changed password is written', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457, iax: { local_port: 4569 } }, replacement,
  });
  const password = editor.getByLabel('Password', { exact: true });
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).not.toHaveValue('');
  const primary = editor.locator('details').first();
  await expect(primary.locator('summary')).toHaveText('Account');
  await expect(primary).toHaveAttribute('open', '');
  await expect(editor.locator('details[open]')).toHaveCount(1);
  const editable = primary.locator('input:visible:not([type="hidden"])');
  await expect(editable).toHaveCount(3);
  expect(await editable.evaluateAll(inputs => inputs.map(input => input.labels[0]?.textContent))).toEqual([
    'Node number', 'Callsign', 'Password',
  ]);
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await editor.getByLabel('Callsign', { exact: true }).fill('N0FIX');
  await save.click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', patch: [
    { op: 'replace', path: '/configuration/callsign', value: 'N0FIX' },
  ] });
  await expect(password).toBeEnabled();
  await expect(save).toBeDisabled();
  const registration = editor.locator('summary').filter({ hasText: /^IAX Registration$/ });
  const dialog = registration.locator('..');
  const readback = Promise.withResolvers();
  await page.route('**/protocols/allstarlink/*/', async route => {
    if (route.request().method() === 'GET') await readback.promise;
    await route.fallback();
  });
  try {
    await password.fill(replacement);
    await save.click();
    await expect.poll(() => writes.length).toBe(2);
    expect(writes[1]).toEqual({ method: 'PATCH', patch: [
      { path: '/configuration/credentials/password', matched: true },
    ] });
    await expect(password).not.toHaveValue(replacement);
    await expect(password).toBeDisabled();
    await expect(dialog).not.toHaveAttribute('open', '');
    await registration.press('Enter');
    await expect(dialog).toHaveAttribute('open', '');
  } finally {
    readback.resolve();
  }
  await expect(password).toBeEnabled();
  await expect(dialog).toHaveAttribute('open', '');
  await expect(registration).toBeFocused();
  await expect(dialog.getByLabel('Local port', { exact: true })).toHaveValue('4569');
  await expect(dialog.locator('summary').filter({ hasText: /^Codecs$/ })).toHaveCount(0);
  await dialog.getByLabel('Local port', { exact: true }).fill('4570');
  await registration.press('Space');
  await expect(dialog).not.toHaveAttribute('open', '');
  await expect(registration).toBeFocused();
  await save.click();
  await expect.poll(() => writes.length).toBe(3);
  expect(writes[2]).toEqual({ method: 'PATCH', patch: [
    { op: 'replace', path: '/configuration/iax/local_port', value: 4570 },
  ] });
});

test('adding AllStarLink accepts a password with the new identity', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { editor, writes } = await allStarLinkFixture(page, { replacement });
  await expect(editor.getByLabel('Callsign', { exact: true })).toHaveValue('N0CALL/R');
  await editor.getByLabel('Node number', { exact: true }).fill('123457');
  await editor.getByLabel('Password', { exact: true }).fill(replacement);
  await expect(editor.getByRole('button', { name: 'Reset to Defaults', exact: true })).toBeVisible();
  await expect(editor.getByRole('button', { name: 'Remove resource', exact: true })).toHaveCount(0);
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'POST', configuration: { callsign: 'N0CALL/R', node_number: 123457 },
    passwordMatched: true });
});

test('the AllStarLink directory file is staged and downloads with its original bytes', async ({ page }) => {
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457, directory_file: '/var/lib/rpt/legacy-directory.conf' },
  });
  const open = editor.locator('summary').filter({ hasText: /^Directory$/ });
  const dialog = open.locator('..');
  const download = dialog.getByRole('button', { name: 'Download directory file', exact: true });
  const choose = dialog.getByLabel('Upload directory file', { exact: true });
  await open.click();
  await expect(download).toBeDisabled();
  await expect(dialog.getByLabel('Server file path', { exact: true })).toHaveValue('/var/lib/rpt/legacy-directory.conf');
  await choose.setInputFiles({ name: 'oversized.conf', mimeType: 'text/plain', buffer: Buffer.alloc(524289) });
  await expect(dialog.getByRole('alert')).toContainText('512');
  await choose.setInputFiles({ name: 'bad-encoding.conf', mimeType: 'text/plain', buffer: Buffer.from([255]) });
  await expect(dialog.getByRole('alert')).toContainText('UTF-8');
  await choose.setInputFiles({ name: 'binary.conf', mimeType: 'text/plain', buffer: Buffer.from([91, 0, 93]) });
  await expect(dialog.getByRole('alert')).toContainText('UTF-8');
  await choose.setInputFiles([]);
  await expect(dialog.getByRole('alert')).toContainText('UTF-8');
  await expect(download).toBeDisabled();
  const contents = '[extnodes]\r\n; Montréal\r\n0741=radio@nodes.example.org:4569/0741,192.0.2.8\r\n';
  await choose.setInputFiles({ name: 'extnodes.conf', mimeType: 'text/plain', buffer: Buffer.from(contents) });
  await expect(download).toBeEnabled();
  await expect(dialog.getByText(/Selected.*extnodes.conf/)).toBeVisible();
  await page.clock.install();
  await page.evaluate(() => {
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = url => {
      document.documentElement.dataset.revokedDirectoryUrl = url;
      revoke.call(URL, url);
    };
  });
  const exported = page.waitForEvent('download');
  await download.click();
  const file = await exported;
  expect(file.suggestedFilename()).toBe('allstarlink-directory.conf');
  expect(await readFile(await file.path(), 'utf8')).toBe(contents);
  await page.clock.fastForward(1000);
  await expect(page.locator('html')).toHaveAttribute('data-revoked-directory-url', /^blob:/);
  await open.click();
  expect(writes).toHaveLength(0);
  await editor.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', patch: [
    { op: 'add', path: '/configuration/directory_file_contents', value: contents },
  ] });
});

test('removing a saved AllStarLink directory file preserves its separate server path', async ({ page }) => {
  const serverPath = '/var/lib/rpt/legacy-directory.conf';
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457, directory_file: serverPath,
      directory_file_contents: '[extnodes]\n; managed directory\n' },
  });
  const open = editor.locator('summary').filter({ hasText: /^Directory$/ });
  const directory = open.locator('..');
  const download = directory.getByRole('button', { name: 'Download directory file', exact: true });
  await open.press('Enter');
  await expect(download).toBeEnabled();
  await directory.getByRole('button', { name: 'Remove uploaded file', exact: true }).press('Enter');
  await expect(download).toBeDisabled();
  await expect(directory.getByLabel('Server file path', { exact: true })).toHaveValue(serverPath);
  expect(writes).toHaveLength(0);
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'PATCH', patch: [
    { op: 'remove', path: '/configuration/directory_file_contents' },
  ] }]);
});

test('an AllStarLink directory schema without a length limit still caps uploads', async ({ page }) => {
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457 },
    directoryFileSchema: { type: 'string', pattern: '^[^\\u0000]*$' },
  });
  await editor.locator('summary').filter({ hasText: /^Directory$/ }).press('Enter');
  const upload = editor.getByLabel('Upload directory file', { exact: true });
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await upload.setInputFiles({ name: 'oversized.conf', mimeType: 'text/plain', buffer: Buffer.alloc(524289, 0x61) });
  await expect(editor.getByRole('alert')).toContainText('512');
  await expect(save).toBeDisabled();
  expect(writes).toEqual([]);

  const contents = '[extnodes]\n; portable directory\n';
  await upload.setInputFiles({ name: 'extnodes.conf', mimeType: 'text/plain', buffer: Buffer.from(contents) });
  await expect(editor.getByRole('alert')).toHaveCount(0);
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'PATCH', patch: [
    { op: 'add', path: '/configuration/directory_file_contents', value: contents },
  ] }]);
});

for (const obsoleteReadFails of [false, true]) test('a slow AllStarLink directory upload cannot replace a newer file when the old read '
  + (obsoleteReadFails ? 'fails' : 'succeeds'), async ({ page }) => {
  await page.addInitScript(obsoleteReadFails => {
    const read = File.prototype.arrayBuffer;
    File.prototype.arrayBuffer = function () {
      if (this.name !== 'slow.conf') return read.call(this);
      const { promise, resolve, reject } = Promise.withResolvers();
      window.releaseSlowDirectoryFixture = async () => {
        if (obsoleteReadFails) reject(new DOMException('Fixture file is unreadable', 'NotReadableError'));
        else resolve(await read.call(this));
      };
      return promise;
    };
  }, obsoleteReadFails);
  const { editor, writes } = await allStarLinkFixture(page, {
    configuration: { callsign: 'N0CALL', node_number: 123457 },
  });
  await editor.locator('summary').filter({ hasText: /^Directory$/ }).press('Enter');
  const choose = editor.getByLabel('Upload directory file', { exact: true });
  await choose.setInputFiles({ name: 'slow.conf', mimeType: 'text/plain', buffer: Buffer.from('stale file') });
  await page.waitForFunction(() => typeof window.releaseSlowDirectoryFixture === 'function');
  const contents = '[extnodes]\n; current file\n';
  await choose.setInputFiles({ name: 'current.conf', mimeType: 'text/plain', buffer: Buffer.from(contents) });
  await expect(editor.getByText(/Selected.*current.conf/)).toBeVisible();
  await page.evaluate(async () => {
    await window.releaseSlowDirectoryFixture();
    await new Promise(resolve => requestAnimationFrame(resolve));
  });
  await expect(editor.getByText(/Selected.*current.conf/)).toBeVisible();
  await expect(editor.getByRole('alert')).toHaveCount(0);
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', patch: [
    { op: 'add', path: '/configuration/directory_file_contents', value: contents },
  ] });
});
