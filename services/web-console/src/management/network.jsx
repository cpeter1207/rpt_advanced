import { useRef, useState } from 'react';
import { SettingsModal } from '../configuration/modal.jsx';
import { ActionPopup } from '../configuration/action-menu.jsx';
import { ControlIcon } from '../icons.jsx';
import { message, useDocument } from './service.js';
import './network.css';

function Priority({ t, initial }) {
  return <label>{t('management-net-priority')}
    <input name="priority" type="number" min="-999" max="999" required defaultValue={initial}
      aria-describedby="network-order" />
  </label>;
}

function Profile({ t, row }) {
  const [manual, change] = useState(row.method === 'manual');
  return <>
    <fieldset>
      <legend>{t('management-net-ipv4')}</legend>
      <label>{t('management-net-method')}
        <select name="method" value={manual ? 'manual' : 'auto'} onChange={event => change(event.target.value === 'manual')}>
          <option value="auto">{t('management-net-auto')}</option>
          <option value="manual">{t('management-net-static')}</option>
        </select>
      </label>
      {manual && <>
        <label>{t('management-net-address')}
          <input name="address" type="text" dir="ltr" required defaultValue={row.address}
            aria-describedby="network-example" />
        </label>
        <p id="network-example">{t('management-net-example')}</p>
        <label>{t('management-net-gateway')}
          <input name="gateway" type="text" dir="ltr" required defaultValue={row.gateway} />
        </label>
      </>}
      <label>{t('management-net-dns')}
        <input name="dns" type="text" dir="ltr" defaultValue={row.dns.replaceAll(',', ' ')} aria-describedby="network-dns" />
      </label>
      <p id="network-dns">{t('management-net-servers')}</p>
    </fieldset>
    <label><input name="autojoin" type="checkbox" defaultChecked={row.autojoin} />{t('management-net-automatic')}</label>
    <Priority t={t} initial={row.priority} />
  </>;
}

function securityMode(value) {
  if (['', '--'].includes(value)) return 'open';
  if (/802\.1x|enterprise/i.test(value)) return null;
  if (/WPA[12]?\b/.test(value)) return 'wpa-psk';
  return value === 'WPA3' ? 'sae' : null;
}

function configuration(action, row, form) {
  const fields = new FormData(form);
  const priority = Number(fields.get('priority'));
  switch (action) {
    case 'configure':
      return { action, id: row.id, method: fields.get('method'), address: fields.get('address') || '',
        gateway: fields.get('gateway') || '', dns: fields.get('dns'), autojoin: fields.has('autojoin'), priority };
    case 'join':
      return { action, device: row.device, ssid: row.ssid, security: securityMode(row.security),
        password: fields.get('password') || '', priority };
    case 'connect':
      return { action, id: row.id, device: fields.get('device') };
    default:
      return { action, id: row.id };
  }
}

function NetworkDialog({ t, selection, close, apply, devices, busy, error }) {
  const { row, action, title } = selection;
  return <SettingsModal {...{ title, t }} onClose={close} showClose={false}>
    <form className="network-editor" onSubmit={event => {
      event.preventDefault();
      void apply(configuration(action, row, event.currentTarget));
    }}>
      <fieldset disabled={busy}>
        <legend><bdi>{row.ssid || row.label}</bdi></legend>
        {action === 'configure' && <Profile {...{ row, t }} />}
        {action === 'connect' && <label>{t('management-net-device')}
          <select name="device" required>
            {devices.map(device => <option key={device.name}>{device.name}</option>)}
          </select>
        </label>}
        {action === 'join' && <>
          {securityMode(row.security) !== 'open' && <label>{t('management-net-password')}
            <input name="password" type="password" autoComplete="new-password" required maxLength={64} />
          </label>}
          <Priority t={t} initial={0} />
        </>}
        {['join', 'configure'].includes(action) && <p id="network-order">{t('management-net-order')}</p>}
        <p>{t(action === 'forget' ? 'management-net-remove' : 'management-net-interruption')}</p>
        <button type="button" onClick={close}>{t('config-cancel')}</button>
        <button type="submit"><ControlIcon name="save" />{title}</button>
      </fieldset>
      {error && <p role="alert">{t(error)}</p>}
      {busy && <p role="status">{t('management-net-working')}</p>}
    </form>
  </SettingsModal>;
}

function Inventory({ title, columns, children, t }) {
  return <div className="inventory-scroll network-table" tabIndex={0} role="region" aria-label={title}>
    <table>
      <thead><tr>
        {columns.map(key => <th key={key} scope="col">{t('management-net-' + key)}</th>)}
        <th scope="col">{t('management-actions')}</th>
      </tr></thead>
      <tbody>{children}</tbody>
    </table>
  </div>;
}

export default function Network(props) {
  const { t, api, entry, revision, onDenied, busy, query, refresh } = props;
  const { document, error } = useDocument(props, 'network', revision);
  const [selection, select] = useState(null);
  const [pending, setPending] = useState(false);
  const [failure, report] = useState('');
  const [networks, setNetworks] = useState(null);
  const [notice, setNotice] = useState('');
  const heading = useRef(null);
  function show(choice) {
    report('');
    select(choice);
  }
  async function act(changes) {
    setPending(true);
    setNotice('');
    report('');
    try {
      if (changes) {
        await api.write(entry, document.url, 'PUT', { etag: document.etag, body: { configuration: changes } });
        show(null);
        setNotice('management-net-applied');
        refresh();
      } else {
        const response = await api.get(document.url + '?scan=true');
        setNetworks(response.body.networks);
      }
    } catch (reason) {
      if (reason.status === 403) onDenied();
      else report([409, 412, 422].includes(reason.status) ? message(reason) : 'management-net-failed');
    } finally {
      setPending(false);
    }
  }
  const needle = query.trim().toLocaleLowerCase();
  const matches = name => name.toLocaleLowerCase().includes(needle);
  function menu(row, actions) {
    return <ActionPopup title={t('config-account-actions-for', { name: row.label || row.ssid })} t={t}
      items={actions.map(([action, icon, disabled]) => {
        const title = t('management-net-' + action);
        return { key: action, icon, label: title, dialog: true, disabled: busy || pending || disabled,
          activate: () => show({ row, title, action }) };
      })} />;
  }
  return <section className="console-panel">
    <h2 ref={heading} tabIndex={-1}><ControlIcon name="connections" />{t('management-network')}</h2>
    {!selection && failure && <p role="alert">{t(failure)}</p>}
    {notice && <p role="status">{t(notice)}</p>}
    {error ? <p role="alert">{t(message(error))}</p> : !document ? <p role="status">{t('management-loading')}</p> : <>
      <ul className="network-adapters">
        {document.body.devices.map(device => <li key={device.name}>
          <ControlIcon name={device.type === 'wifi' ? 'radio' : 'equipment'} />
          <strong><bdi>{device.name}</bdi></strong>
          <bdi>{device.state}</bdi><bdi>{device.connection}</bdi>
        </li>)}
      </ul>
      <h3>{t('management-net-saved')}</h3>
      <p>{t('management-net-order')}</p>
      <Inventory title={t('management-net-saved')} columns={['name','device','ipv4','priority']} t={t}>
        {document.body.profiles.filter(row => matches(row.label + ' ' + row.device)).map(row =>
          <tr key={row.id}>
            <th scope="row"><bdi>{row.label}</bdi></th>
            <td><bdi>{row.device || t('management-net-offline')}</bdi></td>
            <td>{row.method === 'auto' ? t('management-net-auto') : <bdi>{row.address}</bdi>}</td>
            <td>{row.autojoin ? row.priority : t('management-net-manual')}</td>
            <td>{menu(row, [
              ['configure', 'edit', !['manual','auto'].includes(row.method)],
              ['connect', 'connect', !!row.device],
              ...(row.type === 'wifi' ? [['forget', 'remove', !!row.device]] : []),
            ])}</td>
          </tr>)}
      </Inventory>
      {document.body.devices.some(device => device.type === 'wifi') && <>
        <h3>{t('management-net-wifi')}</h3>
        <button type="button" disabled={pending || busy} onClick={() => act(null)}>
          <ControlIcon name="search" />{t('management-net-scan')}</button>
        {pending && !selection && <p role="status">{t('management-net-scanning')}</p>}
        {networks && (networks.length ?
          <Inventory title={t('management-net-wifi')} columns={['name','device','security','signal']} t={t}>
            {networks.filter(row => matches(row.ssid)).map(row => <tr key={JSON.stringify([row.device, row.ssid, row.security])}>
              <th scope="row"><bdi>{row.ssid}</bdi></th>
              <td><bdi>{row.device}</bdi></td>
              <td><bdi>{row.security || t('management-net-open')}</bdi></td>
              <td>{row.signal}%</td>
              <td>{menu(row, [['join', 'connect', !securityMode(row.security)]])}</td>
            </tr>)}
          </Inventory> : <p role="status">{t('management-net-none')}</p>)}
      </>}
      {selection && <NetworkDialog {...{ selection, t, busy: pending, error: failure }}
        close={() => show(null)} apply={act} devices={document.body.devices.filter(device => device.type === selection.row.type)} />}
    </>}
  </section>;
}
