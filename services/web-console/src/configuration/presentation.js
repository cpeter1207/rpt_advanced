import { containsUuid } from '../display-names.js';
import { isObject } from './authoring.js';

/** Keep opaque controller references out of text while preserving the underlying value. */
export function publicSettingText(value, reference) {
  return containsUuid(value) ? reference : value;
}

export function publicSettingPreview(value, reference, indent) {
  return JSON.stringify(value, (_, item) => {
    if (!isObject(item)) return publicSettingText(item, reference);
    return Object.fromEntries(Object.entries(item).map(([key, field], index) =>
      [publicSettingText(key, reference + ' ' + (index + 1)), field]));
  }, indent);
}

/** Localize a model's display name without changing its configured identifier. */
export function rigModelLabel(model, labels, t) {
  const symbolic = model.replace(/^RIG_MODEL_/, '');
  const id = 'rig-model-' + symbolic.toLowerCase().replaceAll('_', '-');
  const translated = t(id);
  return translated !== id ? translated : publicSettingText(labels?.[model] ?? symbolic, t('config-controller-reference'));
}
