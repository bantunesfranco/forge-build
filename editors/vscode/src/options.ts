// How an option is edited and described.
import type { ProjectOption } from './metadata';
import { choice, type Choice } from './selection';

/** An option's value as a row or a picker shows it. */
export function valueText(value: string): string {
  return value === '' ? '""' : value;
}

/**
 * What to pick from; `undefined` for a value that is typed. A bool has a
 * checkbox instead.
 */
export function optionChoices(option: ProjectOption): Choice<string>[] | undefined {
  return option.type === 'enum'
    ? option.values.map((value) => choice(valueText(value), value, value === option.value))
    : undefined;
}

/** What is wrong with a typed value, as far as that can be told without forge. */
export function checkInput(type: ProjectOption['type'], text: string): string | undefined {
  return type === 'int' && !/^[+-]?\d+$/.test(text) ? 'Enter a whole number' : undefined;
}

/** Whether an option has the manifest's default, if that has one here. */
export function optionState({ value, default: given }: ProjectOption): string {
  if (given === null) {
    return 'no default';
  }
  return value === given ? 'default' : 'changed';
}

/** Where the value is from. */
function origin({ value, default: given, source }: ProjectOption): string {
  if (given === null) {
    // Then it was given with `--opt`, which saves it.
    return 'Saved in build/options.toml; the manifest has no default here';
  }
  // `cache` and `cli`: forge has saved it.
  const saved = 'saved in build/options.toml';
  if (value !== given) {
    return `Changed from the default ${valueText(given)}, ${saved}`;
  }
  return source === 'default' ? "The manifest's default" : `The manifest's default, ${saved}`;
}

export function optionTooltip(option: ProjectOption): string {
  const { type, values, doc } = option;
  const kind = type === 'enum' ? `enum: ${values.join(', ')}` : type;
  return [doc?.trimEnd(), kind, origin(option)].filter(Boolean).join('\n');
}
