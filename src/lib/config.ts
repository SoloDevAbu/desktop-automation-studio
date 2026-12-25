import type { ConfigField, JsonValue, NodeMeta } from '../bindings/index.ts';

export type NodeConfig = Record<string, JsonValue>;

/** A value the engine treats as "not filled in". */
export function isMissing(value: JsonValue | undefined): boolean {
  return value === null || value === undefined || value === '';
}

/** The value a field has for the engine: the instance's value, or the field's default. */
export function effectiveValue(field: ConfigField, config: NodeConfig): JsonValue {
  const value = config[field.key];
  return value === null || value === undefined ? field.default : value;
}

/** Whether a field is shown (and can be required), following its `show_when` condition. */
export function isFieldVisible(field: ConfigField, meta: NodeMeta, config: NodeConfig): boolean {
  const condition = field.show_when;
  if (!condition) return true;
  const controller = meta.config.find((other) => other.key === condition.field);
  const actual = controller
    ? effectiveValue(controller, config)
    : (config[condition.field] ?? null);
  const serialized = JSON.stringify(actual);
  return condition.equals.some((expected) => JSON.stringify(expected) === serialized);
}

export function hasTemplate(value: JsonValue | undefined): boolean {
  return typeof value === 'string' && value.includes('{{');
}

/** Keys of the visible required fields that have no value. */
export function missingRequiredFields(meta: NodeMeta, config: NodeConfig): string[] {
  return meta.config
    .filter(
      (field) =>
        field.required &&
        isFieldVisible(field, meta, config) &&
        isMissing(effectiveValue(field, config)),
    )
    .map((field) => field.key);
}
