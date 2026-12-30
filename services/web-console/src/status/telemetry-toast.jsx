import React from 'react';
import { ControlIcon } from '../icons.jsx';
import { currentPlayback } from './telemetry-playback.js';
import './telemetry-toast.css';

const categories = {
  id: 'telemetry-toast-station-id',
  courtesy: 'telemetry-toast-courtesy-tone',
  announcement: 'telemetry-toast-announcement',
  tail: 'telemetry-toast-tail-message',
  timeout: 'telemetry-toast-timeout',
  parrot: 'telemetry-toast-parrot',
};

export function TelemetryToast({ activity, portId, t }) {
  const playback = currentPlayback(activity, portId);
  if (!playback) return null;
  const category = Object.hasOwn(categories, playback.category) && categories[playback.category];
  const display = typeof playback.display_text === 'string' && playback.display_text.trim();
  return <aside className="telemetry-toast" aria-label={t('telemetry-toast-region')} aria-live="off">
    <ControlIcon name="transmit" />
    <bdi>{display || t(category || 'telemetry-toast-message')}</bdi>
  </aside>;
}
