import { useId } from 'react';
import { publicName } from '../display-names.js';
import { ActionMenu } from './action-menu.jsx';

const deviceFields = {
  parallel: ['base_address'],
  serial: ['baud', 'data_bits', 'parity', 'stop_half_bits'],
  gpiod: [],
  sound_chip_gpio: ['wiring_profile', 'clip_led_pin'],
};

export function deviceIdentity({ type, device }) {
  return type + ':' + device;
}

function isDevice(value) {
  return value && Object.hasOwn(deviceFields, value.type) && typeof value.device === 'string' && value.device;
}

export function discoveredDevices(collection) {
  const devices = collection?.body?.discovered;
  return Array.isArray(devices) ? devices.filter(isDevice).map(device => ({
    ...device, pins: Array.isArray(device.pins) ? device.pins.filter(line => typeof line?.pin === 'string'
      && Array.isArray(line.directions)) : [],
  })) : [];
}

export function deviceRows(collection, configured) {
  const rows = new Map(discoveredDevices(collection).map(device => [
    deviceIdentity(device), { ...device, available: device.available !== false },
  ]));
  for (const resource of configured) {
    const configuration = resource.body.configuration;
    if (!isDevice(configuration)) continue;
    const key = deviceIdentity(configuration);
    const discovered = rows.get(key);
    rows.set(key, { ...configuration, ...discovered, available: discovered?.available === true, resource });
  }
  return [...rows.values()];
}

export const deviceSettingsField = type => path => path[0] === 'configuration'
  && (path.length === 1 || deviceFields[type]?.includes(path[1]));

export function deviceDefaults({ type, device }, draft) {
  const settings = Object.fromEntries(Object.entries(draft.configuration ?? {})
    .filter(([key]) => deviceFields[type].includes(key)));
  return { key: deviceIdentity({ type, device }), configuration: { type, device, ...settings } };
}

const deviceName = device => publicName(device.name, device.device);

export function DeviceTable({ title, rows, canCreate, methods, open, t }) {
  const sorted = [...rows].sort((left, right) => (deviceName(left) ?? '').localeCompare(deviceName(right) ?? ''));
  return <table className="status-table config-collection-table">
    <caption className="status-table-caption">{title}</caption>
    <thead><tr>
      <th scope="col" aria-sort="ascending">{t('config-equipment-device')}</th>
      <th scope="col">{t('config-equipment-device-type')}</th>
      <th scope="col">{t('config-equipment-availability')}</th>
      <th scope="col">{t('config-account-actions')}</th>
    </tr></thead>
    <tbody>{sorted.map(device => {
      const name = deviceName(device) ?? t('config-equipment-device');
      const supported = methods.get(device.resource?.url);
      const editable = device.resource ? supported?.has('PATCH') || supported?.has('PUT') : canCreate;
      return <tr key={deviceIdentity(device)}>
        <th scope="row">{name}</th>
        <td>{t('config-equipment-device-' + device.type.replaceAll('_', '-'))}</td>
        <td>{t(device.available ? 'config-equipment-available' : 'config-equipment-unavailable')}</td>
        <td><ActionMenu name={name} title={t('config-account-actions-for', { name })} t={t} items={[{
          key: 'configure', label: t('config-equipment-configure'), dialog: true, disabled: !editable, activate: () => open(device),
        }]} /></td>
      </tr>;
    })}</tbody>
  </table>;
}

export function PortAccessChoices({ name, ports, allow, value, update, t, readOnly }) {
  const selected = Array.isArray(value) ? value : [];
  const known = new Set(ports.map(port => port.key));
  const missing = selected.filter(key => !known.has(key));
  return <fieldset>
    <legend>{name}</legend>
    {allow && <p>{t('config-equipment-allow-help')}</p>}
    {ports.map(({ key, title }) => <label key={key}>
      <input type="checkbox" checked={selected.includes(key)} disabled={readOnly}
        onChange={event => update(event.target.checked ? [...selected, key] : selected.filter(port => port !== key))} />
      {title}
    </label>)}
    {missing.length > 0 && <button type="button" disabled={readOnly}
      onClick={() => update(selected.filter(key => known.has(key)))}>{t('config-equipment-remove-missing-ports')}</button>}
    {!ports.length && <p>{t('config-equipment-no-ports')}</p>}
  </fieldset>;
}

export function EquipmentSourceFields({ name, source = {}, devices, direction, t, readOnly, update }) {
  const id = useId();
  const compatible = devices.filter(device => device.available !== false
    && device.pins?.some(line => line.directions?.includes(direction)));
  const selected = compatible.find(entry => entry.type === source.type && entry.device === source.device);
  const identity = selected ? deviceIdentity(selected) : '';
  const pins = selected?.pins.filter(line => line.directions.includes(direction)) ?? [];
  const currentPin = String(source.pin ?? source.line ?? '');
  const hasCurrentPin = pins.some(line => String(line.pin) === currentPin);
  return <fieldset>
    <legend>{name}</legend>
    <div>
      <label htmlFor={id + '-device'}>{t('config-equipment-device')}</label>
      <select id={id + '-device'} disabled={readOnly} value={identity || (source.type ? 'current' : '')}
        onChange={event => {
          const device = compatible.find(entry => deviceIdentity(entry) === event.target.value);
          if (device) update({ type: device.type, device: device.device });
          else if (event.target.value === '') update(undefined, true);
        }}>
        <option value="">{t('config-choose')}</option>
        {!identity && source.type && <option value="current">{publicName(source.device)
          ?? t('config-equipment-existing-source')}</option>}
        {compatible.map(device => <option key={deviceIdentity(device)} value={deviceIdentity(device)}>
          {deviceName(device)}
        </option>)}
      </select>
    </div>
    {selected && <div>
      <label htmlFor={id + '-pin'}>{t('config-equipment-pin')}</label>
      <select id={id + '-pin'} disabled={readOnly} required value={currentPin} onChange={event => update({
        type: selected.type, device: selected.device, pin: String(event.target.value),
      })}>
        <option value="">{t('config-choose')}</option>
        {currentPin && !hasCurrentPin && <option value={currentPin}>{currentPin}</option>}
        {pins.map(line => <option key={line.pin} value={line.pin}>{publicName(line.label, line.pin)}</option>)}
      </select>
    </div>}
  </fieldset>;
}
