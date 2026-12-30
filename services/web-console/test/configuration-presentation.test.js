import assert from 'node:assert/strict';
import test from 'node:test';
import { publicSettingPreview, publicSettingText } from '../src/configuration/presentation.js';

const resource = 'be09725c-7817-4c84-9521-6a70bd882612';
const reference = 'Controller reference';

test('visible settings texts preserve public labels and omit embedded resource IDs', () => {
  assert.equal(publicSettingText('N0CALL Link', reference), 'N0CALL Link');
  assert.equal(publicSettingText(506315, reference), 506315);
  assert.equal(publicSettingText('/configuration/ports/' + resource + '/', reference), reference);
});

test('setting previews hide ID-valued entries and keys while preserving the submitted data', () => {
  const actual = { gain: -2.5, enabled: false, targets: [resource, 'N0CALL'], [resource]: 'Backup' };
  const preview = publicSettingPreview(actual, reference, 2);
  assert.ok(!preview.includes(resource));
  assert.deepEqual(JSON.parse(preview), {
    gain: -2.5, enabled: false, targets: [reference, 'N0CALL'], [reference + ' 4']: 'Backup',
  });
  assert.equal(actual.targets[0], resource);
  assert.equal(actual[resource], 'Backup');
});
