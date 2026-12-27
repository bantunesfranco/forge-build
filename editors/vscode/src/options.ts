// How an option is edited and described.
import type { ProjectOption } from './metadata';
import { choice, type Choice } from './selection';

/** An option's value as a row or a picker shows it. */
export function valueText(value: string): string {
  return value === '' ? '""' : value;
}

/** What to pick from; `undefined` for a value that is typed. */
export function optionChoices(option: ProjectOption): Choice<string>[] | undefined {
  const values =
    option.type === 'bool' ? ['true', 'false'] : option.type === 'enum' ? option.values : undefined;
  return values?.map((value) => choice(valueText(value), value, value === option.value));
}

/** What is wrong with a typed value, as far as that can be told without forge. */
export function checkInput(type: ProjectOption['type'], text: string): string | undefined {
  return type === 'int' && !/^[+-]?\d+$/.test(text) ? 'Enter a whole number' : undefined;
}

const SOURCE: Record<ProjectOption['source'], string> = {
  default: "The manifest's default",
  cache: 'Saved in build/options.toml',
  // Forge has saved it there too.
  cli: 'Saved in build/options.toml',
};

export function optionTooltip({ type, values, source, doc }: ProjectOption): string {
  const kind = type === 'enum' ? `enum: ${values.join(', ')}` : type;
  return [doc?.trimEnd(), kind, SOURCE[source]].filter(Boolean).join('\n');
}
