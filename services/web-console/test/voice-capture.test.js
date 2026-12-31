import assert from 'node:assert/strict';
import { register } from 'node:module';
import test from 'node:test';

// Resolve Vite's worklet asset import in the unit runner without starting a browser.
register('data:text/javascript,' + encodeURIComponent(`
  export function load(url, context, nextLoad) {
    if (url.endsWith('/voice-capture-worklet.js?url')) {
      return { format: 'module', source: 'export default "/voice-capture-worklet.js";', shortCircuit: true };
    }
    return nextLoad(url, context);
  }
`), import.meta.url);
const { recordingSeconds, startVoiceCapture } = await import('../src/account/voice-capture.js');

function replaceGlobal(t, name, value) {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { configurable: true, value });
  t.after(() => {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete globalThis[name];
  });
}

function recordingFixture(t, { rate = 48000, failAt } = {}) {
  const stopTrack = t.mock.fn();
  const stream = { getTracks: () => [{ stop: stopTrack }] };
  const getUserMedia = t.mock.fn(async () => stream);
  const source = { connect: t.mock.fn(), disconnect: t.mock.fn() };
  const port = { onmessage: null };
  const capture = { port, disconnect: t.mock.fn() };
  const failure = new Error('Recording initialization failed');
  const addModule = t.mock.fn(async () => {
    if (failAt === 'worklet') throw failure;
  });
  const close = t.mock.fn();
  const context = {
    sampleRate: rate, audioWorklet: { addModule }, close,
    createMediaStreamSource: t.mock.fn(() => source), resume: t.mock.fn(),
  };
  const openContext = t.mock.fn(function () {
    if (failAt === 'context') throw failure;
    return context;
  });
  replaceGlobal(t, 'navigator', { mediaDevices: { getUserMedia } });
  replaceGlobal(t, 'AudioContext', openContext);
  replaceGlobal(t, 'AudioWorkletNode', function () { return capture; });
  return { capture, close, failure, getUserMedia, openContext, port, source, stopTrack };
}

test('recording handles an unavailable microphone API', async t => {
  replaceGlobal(t, 'navigator', {});
  await assert.rejects(startVoiceCapture(t.mock.fn()), { message: 'capture_unavailable' });
});

test('recording releases the microphone after audio graph initialization fails', async t => {
  for (const failAt of ['context', 'worklet']) {
    await t.test(failAt, async child => {
      const fixture = recordingFixture(child, { failAt });
      await assert.rejects(startVoiceCapture(child.mock.fn()), error => error === fixture.failure);
      assert.equal(fixture.stopTrack.mock.callCount(), 1);
      assert.equal(fixture.close.mock.callCount(), failAt === 'worklet' ? 1 : 0);
    });
  }
});

test('stopping an empty recording discards queued worklet messages', async t => {
  const { capture, close, port, source, stopTrack } = recordingFixture(t);
  const onFull = t.mock.fn();
  const stop = await startVoiceCapture(onFull);
  const queued = port.onmessage;
  assert.equal(stop(), undefined);
  queued({ data: new Float32Array(6).fill(1) });
  assert.equal(stop(), undefined);
  assert.equal(port.onmessage, null);
  assert.equal(source.disconnect.mock.callCount(), 1);
  assert.equal(capture.disconnect.mock.callCount(), 1);
  assert.equal(stopTrack.mock.callCount(), 1);
  assert.equal(close.mock.callCount(), 1);
  assert.equal(onFull.mock.callCount(), 0);
});

test('a full recording reports capped little-endian PCM once and stops capture', async t => {
  const rate = 48000;
  const { getUserMedia, openContext, port, stopTrack } = recordingFixture(t, { rate });
  const onFull = t.mock.fn();
  const stop = await startVoiceCapture(onFull, { sampleRate: rate, unprocessed: true });
  assert.deepEqual(openContext.mock.calls[0].arguments, [{ sampleRate: rate }]);
  assert.deepEqual(getUserMedia.mock.calls[0].arguments, [{
    audio: {
      channelCount: 1, autoGainControl: false, echoCancellation: false, noiseSuppression: false, voiceIsolation: false,
    },
  }]);
  const samples = new Float32Array(rate * recordingSeconds + 1);
  samples.set([1.5, -1.5, 0.5]);
  port.onmessage({ data: samples.subarray(0, samples.length - 2) });
  assert.equal(onFull.mock.callCount(), 0);
  port.onmessage({ data: samples.subarray(samples.length - 2) });
  assert.equal(onFull.mock.callCount(), 1);
  const [{ pcm, sampleRate }] = onFull.mock.calls[0].arguments;
  assert.equal(sampleRate, rate);
  const audio = Buffer.from(pcm, 'base64');
  assert.equal(audio.length, rate * recordingSeconds * 2);
  assert.deepEqual([audio.readInt16LE(0), audio.readInt16LE(2), audio.readInt16LE(4)], [32767, -32768, 16384]);
  assert.equal(stopTrack.mock.callCount(), 1);
  assert.equal(stop(), undefined);
});

test('the worklet forwards only nonempty first-channel audio', async t => {
  const postMessage = t.mock.fn();
  const registerProcessor = t.mock.fn();
  replaceGlobal(t, 'AudioWorkletProcessor', class {
    port = { postMessage };
  });
  replaceGlobal(t, 'registerProcessor', registerProcessor);
  await import('../src/account/voice-capture-worklet.js');
  assert.equal(registerProcessor.mock.callCount(), 1);
  const [name, Processor] = registerProcessor.mock.calls[0].arguments;
  assert.equal(name, 'voice-capture');
  const processor = new Processor();
  assert.equal(processor.process([]), true);
  assert.equal(processor.process([[new Float32Array(0)]]), true);
  assert.equal(postMessage.mock.callCount(), 0);
  const audio = new Float32Array([0.25, -0.25]);
  assert.equal(processor.process([[audio, new Float32Array([1])]]), true);
  assert.equal(postMessage.mock.callCount(), 1);
  assert.deepEqual(postMessage.mock.calls[0].arguments, [audio]);
});
