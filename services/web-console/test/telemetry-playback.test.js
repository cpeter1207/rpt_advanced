import assert from 'node:assert/strict';
import test from 'node:test';
import { currentPlayback } from '../src/status/telemetry-playback.js';

const portId = 'test-port';
const playing = (sample_position, fields = {}) => ({
  category: 'message', audience: 'local', phase: 'playing', sample_position, ...fields,
});
const status = (telemetry) => ({
  phase: 'live',
  latestCut: { status: { ports: {
    [portId]: { telemetry },
    other: { telemetry: { elsewhere: playing('9999') } },
  } } },
});

test('selects only the most recent public audio playing on the selected port', () => {
  const active = playing('10', { display_text: 'Connected to 51018' });
  const activity = status({
    first: playing('9'),
    active,
    older: playing('8'),
    unstamped: playing(undefined),
    queued: playing('20', { phase: 'queued' }),
    private: playing('30', { audience: 'originating_peer' }),
    unrecognized: playing('40', { audience: 'private' }),
    finished: playing('50', { phase: 'finished' }),
  });

  assert.deepEqual(currentPlayback(activity, portId), active);
  assert.equal(currentPlayback(activity), undefined);
  assert.equal(currentPlayback(activity, 'missing'), undefined);
  assert.equal(currentPlayback({ ...activity, phase: 'stale' }, portId), undefined);
  assert.equal(currentPlayback({ ...activity, pausedAt: 0 }, portId), undefined);
  assert.equal(currentPlayback(status({}), portId), undefined);
});

test('shows a playing message without a sample position when there is no timed playback', () => {
  const active = playing(undefined, { display_text: 'Controller ready' });
  assert.equal(currentPlayback(status({ active }), portId), active);
});
