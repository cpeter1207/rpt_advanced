const sampleRate = 48000;

function frequency(text) {
  text = text.trim();
  if (text.toLowerCase() === 'silence') return 0;
  const digits = text.replace(/\s*hz$/i, '').trim();
  if (digits.length > 64 || !/^(?:\d+(?:\.\d*)?|\.\d+)$/.test(digits)) return NaN;
  return Math.fround(Number(digits));
}

function parseSegments(sequence, levelDb) {
  const parts = sequence.split(',');
  if (parts.length > 256 || !Number.isInteger(levelDb) || levelDb < -60 || levelDb > 0) return null;
  const segments = [];
  let milliseconds = 0;
  for (const part of parts) {
    const fields = part.split('/').map(field => field.trim());
    if (fields.length < 2 || fields.length > 3) return null;
    const frequenciesAndLevel = fields[0].split('@');
    if (frequenciesAndLevel.length > 2 || frequenciesAndLevel.length === 2 && fields.length === 3) return null;
    const frequencies = frequenciesAndLevel[0].split('+').map(frequency);
    if (frequencies.length > 2 || frequencies.some(hz => !(hz < sampleRate / 2)) ||
        frequencies.length === 2 && frequencies.includes(0)) return null;
    const durationText = fields[1].replace(/\s*ms$/i, '');
    const duration = Number(durationText);
    if (!/^\d+$/.test(durationText) || duration < 1 || duration > 60000) return null;
    const explicitLevel = frequenciesAndLevel[1] ?? fields[2];
    let level = levelDb;
    if (explicitLevel !== undefined) {
      const levelText = explicitLevel.trim().replace(/\s*db(?:fs)?$/i, '');
      level = Number(levelText);
      if (!/^[+-]?\d+$/.test(levelText) || level < -60 || level > 0) return null;
    }
    milliseconds += duration;
    if (milliseconds > 120000) return null;
    const [first, second = 0] = frequencies;
    segments.push({ first, second, samples: duration * 48, amplitude: 10 ** (level / 20) / frequencies.length });
  }
  return { samples: milliseconds * 48, segments };
}

/** Render the controller's tone-sequence grammar into a mono PCM WAV for local playback. */
export function renderCourtesyTone(sequence, levelDb = -24) {
  const parsed = parseSegments(sequence, levelDb);
  if (!parsed) return null;
  const bytes = new Uint8Array(44 + parsed.samples * 2);
  const wav = new DataView(bytes.buffer);
  const encoder = new TextEncoder();
  bytes.set(encoder.encode('RIFF'), 0);
  bytes.set(encoder.encode('WAVEfmt '), 8);
  bytes.set(encoder.encode('data'), 36);
  wav.setUint32(4, bytes.length - 8, true);
  wav.setUint32(16, 16, true);
  wav.setUint16(20, 1, true);
  wav.setUint16(22, 1, true);
  wav.setUint32(24, sampleRate, true);
  wav.setUint32(28, sampleRate * 2, true);
  wav.setUint16(32, 2, true);
  wav.setUint16(34, 16, true);
  wav.setUint32(40, bytes.length - 44, true);

  let offset = 44;
  let firstPhase = 0;
  let secondPhase = 0;
  for (const { first, second, samples, amplitude } of parsed.segments) {
    if (first === 0) {
      offset += samples * 2;
      continue;
    }
    const firstStep = first / sampleRate;
    const secondStep = second / sampleRate;
    for (let sample = 0; sample < samples; sample += 1) {
      let sum = Math.sin(2 * Math.PI * firstPhase);
      firstPhase = (firstPhase + firstStep) % 1;
      if (second) {
        sum += Math.sin(2 * Math.PI * secondPhase);
        secondPhase = (secondPhase + secondStep) % 1;
      }
      wav.setInt16(offset, Math.round(32767 * amplitude * sum), true);
      offset += 2;
    }
  }
  return bytes.buffer;
}
