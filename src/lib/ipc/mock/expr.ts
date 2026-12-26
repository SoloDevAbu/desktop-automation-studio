import type { JsonValue } from '../../../bindings/index.ts';

/**
 * A small subset of the engine's expression language (`crates/core/src/expr.rs`), enough for the
 * mock backend to branch, filter and render templates believably: property and index access,
 * arithmetic, comparison, `&& || !` (and `and or not`), `??`, `?:` and a few helper functions.
 */
export type Scope = Record<string, JsonValue | undefined>;

type Token =
  | { kind: 'num'; value: number }
  | { kind: 'str'; value: string }
  | { kind: 'name'; value: string }
  | { kind: 'op'; value: string };

const OPERATORS = ['??', '&&', '||', '==', '!=', '<=', '>=', ...'<>+-*/%!()[].,?:'];

function tokenize(source: string): Token[] {
  const tokens: Token[] = [];
  let i = 0;
  while (i < source.length) {
    const char = source[i]!;
    if (/\s/.test(char)) {
      i += 1;
    } else if (/[0-9]/.test(char)) {
      const match = /^[0-9]+(\.[0-9]+)?/.exec(source.slice(i))!;
      tokens.push({ kind: 'num', value: Number(match[0]) });
      i += match[0].length;
    } else if (/[A-Za-z_]/.test(char)) {
      const match = /^[A-Za-z_][A-Za-z0-9_]*/.exec(source.slice(i))!;
      tokens.push({ kind: 'name', value: match[0] });
      i += match[0].length;
    } else if (char === '"' || char === "'") {
      let end = i + 1;
      let value = '';
      while (end < source.length && source[end] !== char) {
        if (source[end] === '\\') end += 1;
        value += source[end] ?? '';
        end += 1;
      }
      if (end >= source.length) throw new Error('unterminated string');
      tokens.push({ kind: 'str', value });
      i = end + 1;
    } else {
      const op = OPERATORS.find((candidate) => source.startsWith(candidate, i));
      if (!op) throw new Error(`unexpected character \`${char}\``);
      tokens.push({ kind: 'op', value: op });
      i += op.length;
    }
  }
  return tokens;
}

function truthy(value: JsonValue | undefined): boolean {
  if (Array.isArray(value)) return value.length > 0;
  return Boolean(value);
}

/** How the engine prints a value inside a string template. */
export function display(value: JsonValue | undefined): string {
  if (value === null || value === undefined) return '';
  return typeof value === 'string' ? value : JSON.stringify(value);
}

function length(value: JsonValue | undefined): number {
  if (typeof value === 'string' || Array.isArray(value)) return value.length;
  return value && typeof value === 'object' ? Object.keys(value).length : 0;
}

const FUNCTIONS: Record<string, (args: JsonValue[]) => JsonValue> = {
  upper: ([value]) => display(value).toUpperCase(),
  lower: ([value]) => display(value).toLowerCase(),
  trim: ([value]) => display(value).trim(),
  // The engine calls it `len`; `length` is kept for workflows saved by earlier mocks.
  len: ([value]) => length(value),
  length: ([value]) => length(value),
  string: ([value]) => display(value),
  round: ([value]) => Math.round(Number(value)),
  number: ([value]) => Number(value),
};

const BINARY: { ops: string[]; apply: (op: string, a: JsonValue, b: JsonValue) => JsonValue }[] = [
  {
    ops: ['==', '!='],
    apply: (op, a, b) => (JSON.stringify(a) === JSON.stringify(b)) === (op === '=='),
  },
  {
    ops: ['<', '<=', '>', '>='],
    apply: (op, a, b) => {
      const [x, y] = [a as number, b as number];
      return op === '<' ? x < y : op === '<=' ? x <= y : op === '>' ? x > y : x >= y;
    },
  },
  {
    ops: ['+', '-'],
    apply: (op, a, b) => {
      if (op === '-') return Number(a) - Number(b);
      if (Array.isArray(a) && Array.isArray(b)) return [...a, ...b];
      if (typeof a === 'number' && typeof b === 'number') return a + b;
      return display(a) + display(b);
    },
  },
  {
    ops: ['*', '/', '%'],
    apply: (op, a, b) => {
      const [x, y] = [Number(a), Number(b)];
      return op === '*' ? x * y : op === '/' ? x / y : x % y;
    },
  },
];

class Parser {
  private position = 0;
  private readonly tokens: Token[];
  private readonly scope: Scope;

  constructor(tokens: Token[], scope: Scope) {
    this.tokens = tokens;
    this.scope = scope;
  }

  run(): JsonValue {
    const value = this.ternary();
    if (this.position < this.tokens.length) throw new Error('unexpected input after expression');
    return value;
  }

  private peek(...values: string[]): string | null {
    const token = this.tokens[this.position];
    if (!token || token.kind === 'num' || token.kind === 'str') return null;
    return values.includes(token.value) ? token.value : null;
  }

  private take(...values: string[]): string | null {
    const value = this.peek(...values);
    if (value !== null) this.position += 1;
    return value;
  }

  private expect(value: string): void {
    if (this.take(value) === null) throw new Error(`expected \`${value}\``);
  }

  private ternary(): JsonValue {
    const condition = this.fallback();
    if (!this.take('?')) return condition;
    const yes = this.ternary();
    this.expect(':');
    const no = this.ternary();
    return truthy(condition) ? yes : no;
  }

  private fallback(): JsonValue {
    let left = this.or();
    while (this.take('??')) {
      const right = this.or();
      left = left ?? right;
    }
    return left;
  }

  private or(): JsonValue {
    let left = this.and();
    while (this.take('||', 'or')) {
      const right = this.and();
      left = truthy(left) || truthy(right);
    }
    return left;
  }

  private and(): JsonValue {
    let left = this.binary(0);
    while (this.take('&&', 'and')) {
      const right = this.binary(0);
      left = truthy(left) && truthy(right);
    }
    return left;
  }

  private binary(level: number): JsonValue {
    const rule = BINARY[level];
    if (!rule) return this.unary();
    let left = this.binary(level + 1);
    for (let op = this.take(...rule.ops); op; op = this.take(...rule.ops)) {
      left = rule.apply(op, left, this.binary(level + 1));
    }
    return left;
  }

  private unary(): JsonValue {
    if (this.take('!', 'not')) return !truthy(this.unary());
    if (this.take('-')) return -Number(this.unary());
    return this.postfix();
  }

  private postfix(): JsonValue {
    let value = this.primary();
    for (;;) {
      if (this.take('.')) {
        const token = this.tokens[this.position];
        if (token?.kind !== 'name') throw new Error('expected a property name');
        this.position += 1;
        value = member(value, token.value);
      } else if (this.take('[')) {
        const key = this.ternary();
        this.expect(']');
        value = member(value, key);
      } else {
        return value;
      }
    }
  }

  private primary(): JsonValue {
    const token = this.tokens[this.position];
    if (!token) throw new Error('unexpected end of expression');
    this.position += 1;
    if (token.kind === 'num' || token.kind === 'str') return token.value;
    if (token.kind === 'op') {
      if (token.value !== '(') throw new Error(`unexpected \`${token.value}\``);
      const value = this.ternary();
      this.expect(')');
      return value;
    }
    if (token.value === 'true') return true;
    if (token.value === 'false') return false;
    if (token.value === 'null') return null;
    if (this.take('(')) {
      const args: JsonValue[] = [];
      while (!this.take(')')) {
        args.push(this.ternary());
        if (!this.peek(')')) this.expect(',');
      }
      const fn = FUNCTIONS[token.value];
      if (!fn) throw new Error(`unknown function \`${token.value}\``);
      return fn(args);
    }
    return this.scope[token.value] ?? null;
  }
}

function member(value: JsonValue, key: JsonValue): JsonValue {
  if (Array.isArray(value) && typeof key === 'number') {
    return value[key < 0 ? value.length + key : key] ?? null;
  }
  if (value && typeof value === 'object' && !Array.isArray(value) && typeof key === 'string') {
    return value[key] ?? null;
  }
  return null;
}

/** Strips the optional `{{ }}` around a bare expression. */
function unwrap(source: string): string {
  const match = /^\s*\{\{(.*)\}\}\s*$/s.exec(source);
  return match ? match[1]! : source;
}

/** Evaluates an expression. Throws an `Error` with a readable message when it does not parse. */
export function evaluate(source: string, scope: Scope): JsonValue {
  return new Parser(tokenize(unwrap(source)), scope).run();
}

/** Checks that an expression parses, returning the problem if it does not. */
export function syntaxError(source: string): string | null {
  try {
    evaluate(source, {});
    return null;
  } catch (error) {
    return error instanceof Error ? error.message : 'invalid expression';
  }
}

const PLACEHOLDER = /\{\{(.*?)\}\}/gs;

/** Renders `{{ }}` placeholders. A string that is exactly one placeholder keeps the value's type. */
export function render(template: string, scope: Scope): JsonValue {
  const whole = /^\s*\{\{((?:(?!\}\}).)*)\}\}\s*$/s.exec(template);
  if (whole) return evaluate(whole[1]!, scope);
  return template.replace(PLACEHOLDER, (_all, source: string) => display(evaluate(source, scope)));
}

/** Renders every string inside a JSON value. */
export function renderDeep(value: JsonValue, scope: Scope): JsonValue {
  if (typeof value === 'string') return render(value, scope);
  if (Array.isArray(value)) return value.map((item) => renderDeep(item, scope));
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [key, renderDeep(item ?? null, scope)]),
    );
  }
  return value;
}
