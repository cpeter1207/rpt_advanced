import worklet from './voice-capture-worklet.js?url';
import { rawMicrophoneAudio } from '../webrtc/devices.js';

export const recordingSeconds = 45;

export async function startVoiceCapture(onFull, { sampleRate = 8000, unprocessed = false } = {}) {
  const devices = navigator.mediaDevices;
  if (!devices?.getUserMedia) throw new Error('capture_unavailable');
  const audio = { channelCount: 1, ...(unprocessed && rawMicrophoneAudio) };
  const stream = await devices.getUserMedia({ audio });
  let context;
  let active = true;
  let count = 0;
  try {
    context = sampleRate === 8000 ? new AudioContext() : new AudioContext({ sampleRate });
    await context.audioWorklet.addModule(worklet);
    const source = context.createMediaStreamSource(stream);
    const capture = new AudioWorkletNode(context, 'voice-capture', { numberOfOutputs: 0 });
    const samples = new Int16Array(sampleRate * recordingSeconds);
    const step = context.sampleRate / sampleRate;
    let phase = 0;
    let sum = 0;
    let total = 0;
    const stop = () => {
      if (!active) return;
      active = false;
      capture.port.onmessage = null;
      source.disconnect();
      capture.disconnect();
      stream.getTracks().forEach(track => track.stop());
      void context.close();
      if (!count) return;
      const bytes = new Uint8Array(count * 2);
      const view = new DataView(bytes.buffer);
      for (let index = 0; index < count; index++) view.setInt16(index * 2, samples[index], true);
      let text = '';
      for (let start = 0; start < bytes.length; start += 16384) {
        text += String.fromCharCode(...bytes.subarray(start, start + 16384));
      }
      return { pcm: btoa(text), sampleRate };
    };
    capture.port.onmessage = event => {
      if (!active) return;
      for (const value of event.data) {
        sum += value;
        total++;
        phase++;
        if (phase < step) continue;
        samples[count++] = Math.max(-32768, Math.min(32767, Math.round(sum / total * 32768)));
        phase -= step;
        sum = 0;
        total = 0;
        if (count === samples.length) {
          onFull(stop());
          break;
        }
      }
    };
    source.connect(capture);
    await context.resume();
    return stop;
  } catch (error) {
    stream.getTracks().forEach(track => track.stop());
    if (context) void context.close();
    throw error;
  }
}
