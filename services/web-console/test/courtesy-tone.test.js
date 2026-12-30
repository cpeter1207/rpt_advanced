import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { courtesyTonePresets } from '../src/configuration/courtesy-tone-presets.js';
import { renderCourtesyTone } from '../src/configuration/courtesy-tone.js';

test('courtesy presets use one editable entry per documented tone sequence', () => {
  const byId = new Map(courtesyTonePresets.map(({ id, sequence }) => [id, sequence]));
  assert.equal(byId.size, courtesyTonePresets.length);
  assert.equal(byId.get('bumble-bee'), '330/100, 495/100, 660/100');
  assert.equal(byId.get('yellow-jacket'), '330/50, 500/50, 660/50');
  assert.equal(byId.get('piano-chord'), '660+880/100');
  assert.equal(byId.get('low-high-beep'), '500/100, 665/100');
  assert.equal(byId.get('weak-signal'), '440+480/100');
  const unique = new Set();
  for (const { id, sequence } of courtesyTonePresets) {
    assert.ok(renderCourtesyTone(sequence), sequence);
    const segments = [];
    for (const part of sequence.split(',')) {
      const [frequencies, duration] = part.trim().split('/');
      const hz = frequencies.split('+').map(value => value === 'silence' ? 0 : Number(value)).sort((a, b) => a - b).join('+');
      if (segments.at(-1)?.hz === hz) segments.at(-1).duration += Number(duration);
      else segments.push({ hz, duration: Number(duration) });
    }
    const normalized = JSON.stringify(segments);
    assert.ok(!unique.has(normalized), 'Duplicate courtesy tone: ' + id);
    unique.add(normalized);
  }
});

test('the fallback preview level is the controller schema default', () => {
  const schema = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const defaults = schema.$defs.telemetry.properties;
  const defaultDb = defaults.courtesy_level_db.default;
  assert.equal(defaultDb, -24);
  assert.equal(defaults.timing.properties.courtesy_delay_ms.default, 640);
  assert.equal(defaults.courtesy_tone.properties.sequence.default, courtesyTonePresets.find(preset => preset.id === 'yellow-jacket').sequence);
  const wav = new DataView(renderCourtesyTone('1000/1'));
  assert.equal(wav.getInt16(44 + 12 * 2, true), Math.round(32767 * 10 ** (defaultDb / 20)));
});

test('tone preview renders 48 kHz PCM from the current sequence, with pauses and level overrides', () => {
  const wav = renderCourtesyTone('1000 Hz + 1000 Hz / 2 ms / -6 dBFS, silence / 1 ms, 1000@-12/2, 1000/1', -20);
  const data = new DataView(wav);
  const sample = index => data.getInt16(44 + index * 2, true);
  assert.equal(new TextDecoder().decode(wav.slice(0, 4)), 'RIFF');
  assert.equal(data.getUint32(24, true), 48000);
  assert.equal(data.getUint32(40, true), 6 * 48 * 2);
  assert.equal(wav.byteLength, 44 + 6 * 48 * 2);
  assert.equal(sample(12), Math.round(32767 * 10 ** (-6 / 20)));
  assert.ok(Array.from({ length: 48 }, (_, index) => sample(96 + index)).every(value => value === 0));
  assert.equal(sample(144 + 12), Math.round(32767 * 10 ** (-12 / 20)));
  assert.equal(sample(240 + 12), Math.round(32767 * 10 ** (-20 / 20)));
  assert.equal(renderCourtesyTone('0/1, SiLeNcE/1').byteLength, 44 + 96 * 2);
  assert.ok(renderCourtesyTone('.5hZ/1/+0dB'));
});

test('tone preview rejects malformed, nonfinite or out-of-bounds sequences', () => {
  for (const sequence of ['', '1000', '1000//-20', '1000/0', '1000/-1', '1000/60001', '1000/ms',
    '1000e3/1', '24000/1', '0+1000/1', '1000+silence/1', '1000+1000+1000/1', '1000+/1',
    '1000@-6/1/-5', '1000@-6@0/1', '1000/1/NaN', '1000/1/-61', '1000/1/1', '1000/1,',
    '1.2.3/1', '1000/1/-1.5', '0/60000,0/60000,0/1', Array(257).fill('0/1').join(','),
    '1'.repeat(65) + '/1']) {
    assert.equal(renderCourtesyTone(sequence), null, sequence);
  }
  assert.equal(renderCourtesyTone('1000/1', -61), null);
  assert.ok(renderCourtesyTone(Array(256).fill('0/1').join(',')));
});
