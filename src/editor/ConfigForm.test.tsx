import { fireEvent, render, screen, within } from '@testing-library/react';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import type { JsonValue, NodeMeta } from '../bindings/index.ts';
import type { NodeConfig } from '../lib/config.ts';
import { MOCK_NODE_TYPES } from '../lib/ipc/mock/nodeTypes.ts';
import { ConfigForm } from './ConfigForm.tsx';
import type { ConfigFormProps } from './ConfigForm.tsx';
import type { Suggestion } from './suggestions.ts';

function metaOf(id: string): NodeMeta {
  const meta = MOCK_NODE_TYPES.find((candidate) => candidate.id === id);
  if (!meta) throw new Error(`no mock node type ${id}`);
  return meta;
}

/** Renders the form the way the editor does: the stored config drives what is shown. */
function renderForm(
  typeId: string,
  initial: NodeConfig = {},
  props: Partial<ConfigFormProps> = {},
): { config: () => NodeConfig; onChange: ReturnType<typeof vi.fn> } {
  let current = initial;
  const onChange = vi.fn();
  function Harness() {
    const [config, setConfig] = useState(initial);
    current = config;
    return (
      <ConfigForm
        meta={metaOf(typeId)}
        config={config}
        onChange={(key: string, value: JsonValue | undefined) => {
          onChange(key, value);
          setConfig((old) => {
            const next = { ...old };
            if (value === undefined) delete next[key];
            else next[key] = value;
            return next;
          });
        }}
        {...props}
      />
    );
  }
  render(<Harness />);
  return { config: () => current, onChange };
}

const type = (element: HTMLElement, value: string): void => {
  fireEvent.change(element, { target: { value } });
};

describe('ConfigForm', () => {
  it('renders one control per field, by field type', () => {
    renderForm('network.http_request');
    expect(screen.getByRole('combobox', { name: 'Method' })).toHaveValue('GET');
    expect(screen.getByRole('textbox', { name: /^URL/ })).toHaveAttribute(
      'placeholder',
      'https://example.com/hook',
    );
    expect(screen.getByRole('group', { name: 'Headers' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: /Timeout/ })).toHaveAttribute('placeholder', '30');
  });

  it('marks required fields and shows help text', () => {
    renderForm('logic.if');
    const condition = screen.getByRole('textbox', { name: /^Condition/ });
    expect(screen.getByText('*')).toHaveAttribute('title', 'Required');
    expect(condition).toHaveAccessibleDescription('The true branch runs when this is truthy.');
  });

  it('says so when a node type has no settings', () => {
    render(
      <ConfigForm meta={{ ...metaOf('util.log'), config: [] }} config={{}} onChange={vi.fn()} />,
    );
    expect(screen.getByText('This step has no settings.')).toBeInTheDocument();
  });

  it('stores text and removes the key when the field is cleared', () => {
    const { config } = renderForm('logic.set_variable');
    const name = screen.getByRole('textbox', { name: /^Name/ });
    type(name, 'counter');
    expect(config()).toEqual({ name: 'counter' });
    type(name, '');
    expect(config()).toEqual({});
  });

  it('shows a default as the placeholder, not as a stored value', () => {
    const { config } = renderForm('files.copy');
    const source = screen.getByRole('textbox', { name: /^Source/ });
    expect(source).toHaveValue('');
    expect(source).toHaveAttribute('placeholder', '{{ input.path }}');
    expect(screen.getByRole('textbox', { name: /^Destination/ })).toHaveAttribute(
      'placeholder',
      'Path to a file',
    );
    expect(config()).toEqual({});
  });

  it('only shows a conditional field while its condition holds', () => {
    const { config } = renderForm('network.http_request');
    expect(screen.queryByRole('textbox', { name: /^Body/ })).not.toBeInTheDocument();

    fireEvent.change(screen.getByRole('combobox', { name: 'Method' }), {
      target: { value: 'POST' },
    });
    expect(config()).toEqual({ method: 'POST' });
    expect(screen.getByRole('textbox', { name: /^Body/ })).toBeInTheDocument();

    fireEvent.change(screen.getByRole('combobox', { name: 'Method' }), {
      target: { value: 'GET' },
    });
    expect(screen.queryByRole('textbox', { name: /^Body/ })).not.toBeInTheDocument();
  });

  it('stores numbers as numbers and keeps templates as text', () => {
    const { config } = renderForm('logic.delay');
    const duration = screen.getByRole('textbox', { name: /^Duration/ });
    type(duration, '2.5');
    expect(config()).toEqual({ duration: 2.5 });
    type(duration, '{{ input.seconds }}');
    expect(config()).toEqual({ duration: '{{ input.seconds }}' });
    expect(duration).not.toBeInvalid();

    type(duration, 'soon');
    expect(duration).toBeInvalid();
    expect(duration).toHaveAccessibleDescription('Enter a number or a {{ }} value.');
    type(duration, '-1');
    expect(duration).toHaveAccessibleDescription('Must be at least 0.');
  });

  it('enforces whole numbers where the schema asks for them', () => {
    renderForm('network.http_request', { timeout: 1.5 });
    expect(screen.getByRole('textbox', { name: /Timeout/ })).toHaveAccessibleDescription(
      'Enter a whole number.',
    );
  });

  it('flips booleans, starting from the default', () => {
    const { config } = renderForm('files.copy');
    const overwrite = screen.getByRole('switch', { name: 'Overwrite existing file' });
    expect(overwrite).not.toBeChecked();
    fireEvent.click(overwrite);
    expect(config()).toEqual({ overwrite: true });
    expect(overwrite).toBeChecked();
  });

  it('parses JSON fields and keeps anything else as text', () => {
    const { config } = renderForm('logic.set_variable');
    const value = screen.getByRole('textbox', { name: 'Value' });
    type(value, '{"a": [1, 2]}');
    expect(config()).toEqual({ value: { a: [1, 2] } });
    type(value, '42');
    expect(config()).toEqual({ value: 42 });
    type(value, '{{ vars.counter + 1 }}');
    expect(config()).toEqual({ value: '{{ vars.counter + 1 }}' });
    // While typing, the text is left alone even though the stored value was normalised.
    type(value, '"quoted"');
    expect(config()).toEqual({ value: 'quoted' });
    expect(value).toHaveValue('"quoted"');
    fireEvent.blur(value);
    expect(value).toHaveValue('quoted');
  });

  it('shows stored JSON values as formatted text', () => {
    renderForm('trigger.manual', { payload: { size: 1 } });
    expect(screen.getByRole('textbox', { name: 'Test data' })).toHaveValue('{\n  "size": 1\n}');
  });

  it('edits lists', () => {
    const { config } = renderForm('script.shell');
    const list = within(screen.getByRole('group', { name: 'Arguments' }));
    fireEvent.click(list.getByRole('button', { name: 'Add item' }));
    type(list.getByRole('textbox', { name: 'Arguments 1' }), 'status');
    fireEvent.click(list.getByRole('button', { name: 'Add item' }));
    type(list.getByRole('textbox', { name: 'Arguments 2' }), '--short');
    expect(config()).toEqual({ args: ['status', '--short'] });

    fireEvent.click(list.getByRole('button', { name: 'Remove Arguments 1' }));
    expect(config()).toEqual({ args: ['--short'] });
    fireEvent.click(list.getByRole('button', { name: 'Remove Arguments 1' }));
    expect(config()).toEqual({});
  });

  it('edits key-value pairs, keeping a half-typed row on screen', () => {
    const { config } = renderForm('network.http_request');
    const pairs = within(screen.getByRole('group', { name: 'Headers' }));
    fireEvent.click(pairs.getByRole('button', { name: 'Add pair' }));
    expect(config()).toEqual({});
    type(pairs.getByRole('textbox', { name: 'Headers value 1' }), 'application/json');
    expect(pairs.getByRole('textbox', { name: 'Headers value 1' })).toHaveValue('application/json');
    type(pairs.getByRole('textbox', { name: 'Headers name 1' }), 'Accept');
    expect(config()).toEqual({ headers: { Accept: 'application/json' } });

    fireEvent.click(pairs.getByRole('button', { name: 'Remove Headers 1' }));
    expect(config()).toEqual({});
  });

  it('shows validation problems on the field they belong to', () => {
    renderForm('logic.set_variable', {}, { issues: { name: 'Name is required' } });
    const name = screen.getByRole('textbox', { name: /^Name/ });
    expect(name).toBeInvalid();
    expect(name).toHaveAccessibleDescription('Name is required');
    expect(screen.getByRole('textbox', { name: 'Value' })).not.toBeInvalid();
  });

  describe('inserting values from earlier steps', () => {
    const suggestions: Suggestion[] = [
      { group: 'This step', label: 'Input', expression: 'input', detail: '' },
      { group: 'Copy file', label: 'path', expression: 'nodes.copy.output.path', detail: 'Path' },
    ];

    it('offers no menu when there is nothing to insert', () => {
      renderForm('util.log');
      expect(screen.queryByRole('button', { name: /Insert a value/ })).not.toBeInTheDocument();
    });

    it('inserts a template at the caret of a text field', () => {
      const { config } = renderForm('util.log', { message: 'Copied to !' }, { suggestions });
      const message = screen.getByRole<HTMLTextAreaElement>('textbox', { name: 'Message' });
      message.setSelectionRange(10, 10);

      fireEvent.click(screen.getByRole('button', { name: 'Insert a value into Message' }));
      const menu = screen.getByRole('menu', { name: 'Values for Message' });
      expect(within(menu).getByRole('group', { name: 'Copy file' })).toBeInTheDocument();
      fireEvent.click(within(menu).getByRole('menuitem', { name: /path/ }));

      expect(config()).toEqual({ message: 'Copied to {{ nodes.copy.output.path }}!' });
      expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    });

    it('inserts a bare expression into an expression field', () => {
      const { config } = renderForm('logic.if', {}, { suggestions });
      fireEvent.click(screen.getByRole('button', { name: 'Insert a value into Condition' }));
      fireEvent.click(screen.getByRole('menuitem', { name: /Input/ }));
      expect(config()).toEqual({ condition: 'input' });
    });

    it('closes the menu with Escape', () => {
      renderForm('logic.if', {}, { suggestions });
      fireEvent.click(screen.getByRole('button', { name: 'Insert a value into Condition' }));
      fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' });
      expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    });
  });
});
