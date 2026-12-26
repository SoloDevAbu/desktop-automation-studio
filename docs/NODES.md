# Writing a node

A node type is a Rust struct that implements `das_core::Node`: it declares a schema (`NodeMeta`)
and an `execute` function. Once it is registered, the palette, the config form, validation,
history and expressions all work for it — there is no frontend code to write.

The built-in nodes in [`crates/core/src/builtin.rs`](../crates/core/src/builtin.rs) are short,
complete examples of everything below.

## A complete node

```rust
use das_core::{
    ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta, NodeOutput, PathMode,
    async_trait,
};
use serde::Deserialize;
use serde_json::json;

/// `files.copy`: copies a file.
pub struct CopyFile;

#[derive(Deserialize)]
struct Config {
    source: String,
    destination: String,
    overwrite: bool,
}

#[async_trait]
impl Node for CopyFile {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("files.copy", "Copy file", NodeCategory::Files)
            .description("Copies a file to another location.")
            .icon("copy")
            .field(
                ConfigField::path("source", "Source", PathMode::File)
                    .required()
                    .default("{{ input.path }}"),
            )
            .field(ConfigField::path("destination", "Destination", PathMode::Any).required())
            .field(ConfigField::boolean("overwrite", "Overwrite existing file").default(false))
            .output_field("path", "string", "Path of the copy.")
            .output_field("size", "number", "Bytes copied.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let config: Config = ctx.config_as()?;
        if !config.overwrite && std::path::Path::new(&config.destination).exists() {
            return Err(NodeError::new(format!("{} already exists", config.destination)));
        }
        let (source, destination) = (config.source, config.destination.clone());
        let size = ctx
            .until_cancelled(tokio::task::spawn_blocking(move || std::fs::copy(source, destination)))
            .await?
            .map_err(|err| NodeError::new(err.to_string()))??;
        ctx.info(format!("copied {size} bytes"));
        Ok(NodeOutput::new(json!({ "path": config.destination, "size": size })))
    }
}
```

Register it from your crate's `register` function, which the shell calls at startup
([`src-tauri/src/state.rs`](../src-tauri/src/state.rs), `build_registry`):

```rust
pub fn register(registry: &mut das_core::NodeRegistry) {
    registry.register(CopyFile);
    // ... one line per node
}
```

`register` panics on a duplicate id or inconsistent metadata, so mistakes surface at startup and
in any test that builds the registry.

## Metadata

`NodeMeta::new(id, name, category)` starts an action node with one input port `in` and one output
port `out`. Builder methods refine it.

| Field | Rules |
|---|---|
| `id` | `<namespace>.<name>`, lowercase letters, digits, `.` and `_`. **Stable forever**: it is stored in workflows. |
| `name`, `description` | Shown in the palette and config panel. One sentence for the description. |
| `category` | `NodeCategory`: `Trigger`, `Logic`, `Files`, `Archive`, `Media`, `App`, `Network`, `Script`, `Data`, `Utility`. |
| `icon` | A [lucide](https://lucide.dev) icon name, or empty for the category icon. |
| `inputs` / `outputs` | Replace the defaults with `.inputs(vec![..])` / `.outputs(vec![PortMeta::new("true", "True"), ..])`. Port ids are stored in edges, so they are stable too. |
| `config` | One `ConfigField` per form field, in display order (see below). |
| `output_fields` | Documentation of the output value for expression autocompletion: `.output_field("path", "string", "...")`. Not enforced. |
| `behavior` | `Action` (default), `Trigger` or `Loop` (see [Special behaviours](#special-behaviours)). |

### Config fields

| Constructor | Value the node receives | UI |
|---|---|---|
| `ConfigField::text(key, label)` | string | single-line input |
| `ConfigField::multiline(key, label)` | string | textarea |
| `ConfigField::number(key, label)` | number; narrow with `.integer()` and `.range(min, max)` | number input |
| `ConfigField::boolean(key, label)` | boolean | switch |
| `ConfigField::select(key, label, &[(value, label)])` | one of the option values | dropdown |
| `ConfigField::path(key, label, PathMode::File \| Directory \| Any)` | string | input with a file or folder picker. Add `.for_writing()` when the node writes to the path (an output file, a destination): the picker then lets the user name a file that does not exist yet instead of only choosing existing ones. |
| `ConfigField::list(key, label)` | array of strings | list editor |
| `ConfigField::key_value(key, label)` | object of string → string | pairs editor |
| `ConfigField::code(key, label, language)` | string | code editor |
| `ConfigField::json(key, label)` | any JSON value | JSON / expression editor |
| `ConfigField::expression(key, label)` | the **unevaluated** expression string | expression editor |

Modifiers: `.required()`, `.default(value)`, `.description(help)`, `.placeholder(text)` and
`.show_when("other_key", &[json!("value")])` (only shown, and only required, while `other_key` has
one of the values).

### How config reaches the node

Before `execute` runs, the executor resolves the instance's config against the metadata:

1. A missing or `null` value is replaced by the field's `default`.
2. Every `{{ ... }}` template in string values (also inside lists and objects) is rendered. A
   string that is exactly one placeholder keeps the value's type: `"{{ input.size }}"` is a number.
3. The result is coerced to the field's kind (`"42"` → `42` for a number field, `"true"` → `true`
   for a boolean, a scalar → string for text). A value that does not fit fails the node with a
   message naming the field.
4. Required fields that are still empty fail the node.

So `execute` can trust the types: `ctx.config_as::<MyConfig>()` deserialises the whole object, and
`ctx.str("key")`, `ctx.number("key")`, `ctx.flag("key")` and `ctx.get("key")` read single values.

`expression` fields are the exception: they are passed through untouched so the node can evaluate
them itself, typically once per item with extra names in scope:

```rust
let keep = ctx.eval_condition(ctx.str("condition")?, &[("item", item), ("index", &index)])?;
```

## The context

| Method | Purpose |
|---|---|
| `config()`, `config_as::<T>()`, `get(key)`, `str(key)`, `number(key)`, `flag(key)` | Resolved config. |
| `input()` | Value arriving on the `in` port (`null` if nothing is connected). |
| `input_on(port)`, `inputs()` | Values on named ports, for nodes with several inputs. |
| `trigger()` | Payload of the trigger that started the execution. |
| `var(name)`, `set_var(name, value)` | Workflow variables (`{{ vars.name }}`). |
| `eval(expr, extra)`, `eval_condition(expr, extra)`, `render(template)` | Expressions in this node's scope. |
| `debug` / `info` / `warn` / `error(message)` | Execution log, shown live and stored in history. |
| `check_cancelled()?`, `is_cancelled()`, `cancel_token()` | Cancellation (see below). |
| `sleep(duration).await?`, `until_cancelled(future).await?` | Cancellation-aware waiting. |
| `node_id()`, `execution_id()`, `workflow_id()` | Identity, e.g. for temp file names. |

## Output

- `NodeOutput::new(value)` — fires every output port. The usual case.
- `NodeOutput::on("true", value)` — fires one port; nodes connected only to other ports are
  skipped. This is how branching nodes work.
- `NodeOutput::stop(value)` — fires nothing; the node succeeds and its branch ends.

The value is what downstream nodes see as `{{ input }}` and what any later node reads as
`{{ nodes.<id>.output }}`. Conventions:

- Return a JSON **object** with named fields (`{ "path": ..., "size": ... }`) and document them
  with `output_field`.
- A node that only has a side effect should pass its input through (`ctx.input().clone()`), so
  chains keep working.
- Do not return large blobs. Return the path of a file instead of its content. Outputs over
  64 KiB are replaced by a truncation marker in history (downstream nodes still get the full
  value, but it costs memory for the rest of the run).

## Errors

Return `Err(NodeError::new("message"))`, or use `?`: `NodeError` converts from `String`, `&str`,
`std::io::Error`, `serde_json::Error` and expression errors. Write messages for the user of the
workflow: what failed and on which input (`cannot read C:\in\a.png: access denied`).

A failure fails the execution, unless the user ticked "continue on error" on the instance. Then
the node is recorded as failed and downstream nodes receive `{ "error": "<message>" }`. Nodes do
not need to do anything for this.

Never panic for an expected failure, and never return `Ok` with an error tucked into the output.

The one exception is a failure the workflow is there to look at, and then only behind a setting
that defaults to failing. `http.request` has two:

| Setting | Default | Turned off |
|---|---|---|
| `fail_on_error` | `true` | An answer with a status outside 2xx is output with `ok: false` instead of failing the step. |
| `fail_on_unreachable` | `true` | No answer at all (unknown host, refused connection, timeout, TLS failure) is output with `ok: false`, `status: 0`, an empty body and the reason in `error`, instead of failing the step. |

The two are independent: an uptime check turns both off and branches on `ok`. `error` is an
empty string whenever the server answered. A cancelled run and a setting that cannot be used
(bad URL, bad header name) still fail the step.

## Cancellation and blocking work

The executor runs on a runtime with **two** worker threads, shared with the UI commands.

- Never block a worker. File and CPU work goes through `tokio::task::spawn_blocking`; processes
  and sockets use async APIs.
- When the user cancels, the executor drops the node's future at its next `await`. Anything that
  must be cleaned up (a child process, a temp file) belongs in a guard that cleans up on `Drop`.
  For a child process that means killing the whole process tree in the guard.
- `spawn_blocking` work cannot be dropped mid-way: loop in small steps and check a cloned
  `ctx.cancel_token()` between them, or accept that the step finishes in the background.
- In long loops call `ctx.check_cancelled()?` once per iteration.
- No polling and no background tasks that outlive `execute`.

## Special behaviours

**Triggers** are nodes with `behavior: Trigger`: no inputs, category `Trigger`. The engine never
waits inside one. Whatever detects the event (a file watcher, the scheduler, a hotkey) lives
outside the graph, reads the trigger nodes of enabled workflows
(`workflow.triggers(|type_id| registry.is_trigger(type_id))` — each node's `config` is that
trigger's configuration) and starts an execution:

```rust
engine.start(workflow, TriggerInfo::fired("trigger.file_watch", &node_id, json!({ "path": path })))?;
```

Only the fired trigger node runs, and it outputs the payload. So a trigger type needs nothing but
metadata, which `TriggerNode` wraps:

```rust
registry.register(TriggerNode::new(
    NodeMeta::trigger("trigger.file_watch", "File watch")
        .field(ConfigField::path("path", "Folder", PathMode::Directory).required())
        .output_field("path", "string", "The file that changed."),
));
```

The trigger types that exist, their settings and payloads are listed in
[TRIGGERS.md](TRIGGERS.md); they live in `crates/triggers`, next to the manager that detects
their events.

On a manual run (`TriggerInfo::manual`) the workflow starts from its `trigger.manual` nodes, or,
if it has none, from every trigger node, with the payload the caller passed.

**Loops** are nodes with `behavior: Loop` and the output ports `item` and `done`. `execute`
returns the list to iterate; the executor runs everything reachable from `item` once per element
(with `item` and `index` in scope), then continues from `done` with
`{ "count": n, "results": [...] }`. `logic.loop` covers the generic case; write a loop node only
for a specialised source of items.

## Testing a node

`das_core::testing::NodeTester` runs one node with hand-picked data, resolving config exactly as a
real run does:

```rust
use das_core::testing::NodeTester;
use serde_json::json;

#[test]
fn copies_a_file() {
    let dir = /* a temp dir with a.txt */;
    let mut tester = NodeTester::new()
        .config(json!({ "destination": dir.join("b.txt") }))
        .input(json!({ "path": dir.join("a.txt") }));   // feeds the `{{ input.path }}` default

    let output = tester.run(&CopyFile).expect("copies");

    assert_eq!(output.data["size"], 5);
    assert_eq!(tester.logs()[0].message, "copied 5 bytes");
}
```

Also available: `.var(name, value)`, `.trigger(payload)`, `.node_output(id, value)`,
`.local("item", value)`, `.input_on(port, value)`, `tester.vars()`, `tester.cancel_token()` and
`run_async` for use inside an existing runtime.

To test a node inside a graph, build a `Workflow` and run it with `Engine::run`, as
[`crates/core/src/executor_tests.rs`](../crates/core/src/executor_tests.rs) does. Add one test that
builds the full registry (`NodeRegistry::with_builtins()` plus your `register`) to catch metadata
mistakes.

## Checklist

- [ ] Id follows `<namespace>.<name>` and will never change; port ids and config keys likewise.
- [ ] Every config field has a label; required fields are marked; defaults are sensible.
- [ ] Output is a documented object and stays small.
- [ ] No blocking calls on the async runtime; external resources are cleaned up on drop.
- [ ] Errors read well to someone who has never seen the code.
- [ ] Unit tests cover success, failure and (for long-running nodes) cancellation.
