import { useState } from 'react';
import { ControlIcon } from '../icons.jsx';
import { message, useDocument } from './service.js';

function ClockForm({ status, t, submit, busy }) {
  const [automatic, setAutomatic] = useState(status.ntp);
  function save(event) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    void submit({
      action: 'configure_clock',
      timezone: values.get('timezone'),
      ntp: automatic,
      pool: values.get('pool').trim(),
      local_time: values.get('local_time') || null,
    });
  }
  return <>
    <p><time dateTime={status.now}>{status.now.replace('T', ' ')}</time> · <bdi>{status.timezone}</bdi></p>
    <form onSubmit={save}>
      <fieldset disabled={busy}>
        <legend>{t('management-clock-zone')}</legend>
        <label>{t('management-clock-zone-name')}
          <select name="timezone" defaultValue={status.timezone}>
            {status.zones.map(zone => <option key={zone} value={zone}>{zone}</option>)}
          </select>
        </label>
        <label>
          <input type="checkbox" checked={automatic} onChange={event => setAutomatic(event.target.checked)} />
          {t('management-clock-sync')}
        </label>
        {!automatic && <label>{t('management-clock-local')}
          <input type="datetime-local" name="local_time" step="1" aria-describedby="clock-local-hint" />
        </label>}
        {!automatic && <p id="clock-local-hint">{t('management-clock-keep')}</p>}
      </fieldset>
      <label>{t('management-clock-pool')}
        <input type="text" name="pool" dir="ltr" defaultValue={status.pool} maxLength={1024}
          disabled={busy} autoCapitalize="none" spellCheck={false} aria-describedby="clock-pool-hint" />
      </label>
      <p id="clock-pool-hint">{t('management-clock-servers')}</p>
      <button type="submit" disabled={busy}><ControlIcon name="save" />{t('management-clock-save')}</button>
    </form>
  </>;
}

export default function Clock(props) {
  const { t, revision } = props;
  const { document, error } = useDocument(props, 'clock', revision);
  return <section className="console-panel">
    <h2><ControlIcon name="automation" />{t('management-clock')}</h2>
    {error ? <p role="alert">{t(message(error))}</p> : document
      ? <ClockForm {...props} status={document.body.status} />
      : <p role="status">{t('management-clock-loading')}</p>}
  </section>;
}
