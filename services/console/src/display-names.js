const uuid = /[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/i;

/** Internal identifiers can also occur inside wire labels such as link:<UUID>:egress. */
export function containsUuid(value) {
  return typeof value === 'string' && uuid.test(value);
}

export function isUuid(value) {
  return typeof value === 'string' && value.length === 36 && containsUuid(value);
}

/** Choose an operator label from public identity fields, never a UUID label. */
export function publicName(...values) {
  for (const value of values) {
    if (typeof value === 'string' && value.trim() && !containsUuid(value)) return value;
    if (Number.isSafeInteger(value)) return String(value);
  }
}

export function entityName(record, logicalKey) {
  return publicName(record.name, record.callsign, record.node, record.node_number, record.key, logicalKey);
}
