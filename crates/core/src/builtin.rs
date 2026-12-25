//! The built-in nodes: the manual trigger, the logic nodes and a log node.
//!
//! They double as reference implementations of the [`Node`] contract.

use std::time::Duration;

use serde_json::{Value, json};

use crate::event::LogLevel;
use crate::expr;
use crate::meta::{
    ConfigField, LOOP_DONE_PORT, LOOP_ITEM_PORT, NodeBehavior, NodeCategory, NodeMeta, PortMeta,
};
use crate::node::{Node, NodeContext, NodeError, NodeOutput};
use crate::registry::NodeRegistry;

/// Registers every built-in node.
pub fn register(registry: &mut NodeRegistry) {
    registry.register(ManualTrigger);
    registry.register(If);
    registry.register(Filter);
    registry.register(Loop);
    registry.register(Delay);
    registry.register(SetVariable);
    registry.register(Log);
}

/// `trigger.manual`: entry point for runs started by the user.
pub struct ManualTrigger;

#[async_trait::async_trait]
impl Node for ManualTrigger {
    fn meta(&self) -> NodeMeta {
        NodeMeta::trigger("trigger.manual", "Manual trigger")
            .description("Starts the workflow when you press Run.")
            .icon("play")
            .field(
                ConfigField::json("payload", "Test data")
                    .description("Used as the trigger data when the run supplies none."),
            )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let payload = match ctx.trigger() {
            Value::Null => ctx.get("payload").clone(),
            payload => payload.clone(),
        };
        Ok(NodeOutput::new(payload))
    }
}

/// `logic.if`: routes its input to the `true` or the `false` port.
pub struct If;

#[async_trait::async_trait]
impl Node for If {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("logic.if", "If / else", NodeCategory::Logic)
            .description("Continues on one of two branches depending on a condition.")
            .icon("split")
            .outputs(vec![
                PortMeta::new("true", "True"),
                PortMeta::new("false", "False"),
            ])
            .field(
                ConfigField::expression("condition", "Condition")
                    .required()
                    .placeholder("input.size > 1024")
                    .description("The true branch runs when this is truthy."),
            )
            .output_field("", "any", "The input, passed through unchanged.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let passed = ctx.eval_condition(ctx.str("condition")?, &[])?;
        Ok(NodeOutput::on(
            if passed { "true" } else { "false" },
            ctx.input().clone(),
        ))
    }
}

/// `logic.filter`: keeps the list items that match a condition; for a single value it acts as a
/// gate.
pub struct Filter;

#[async_trait::async_trait]
impl Node for Filter {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("logic.filter", "Filter", NodeCategory::Logic)
            .description(
                "Keeps the items of a list that match a condition. A single value passes through \
                 only if it matches.",
            )
            .icon("filter")
            .field(
                ConfigField::json("items", "Items")
                    .default("{{ input }}")
                    .description("The list (or single value) to filter."),
            )
            .field(
                ConfigField::expression("condition", "Condition")
                    .required()
                    .placeholder("item.size > 1024")
                    .description("Evaluated per item, with `item` and `index` available."),
            )
            .output_field(
                "",
                "array",
                "The matching items (or the value itself for a single value).",
            )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let condition = ctx.str("condition")?;
        match ctx.get("items") {
            Value::Array(items) => {
                let mut kept = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    ctx.check_cancelled()?;
                    let index = Value::from(index);
                    if ctx.eval_condition(condition, &[("item", item), ("index", &index)])? {
                        kept.push(item.clone());
                    }
                }
                Ok(NodeOutput::new(kept))
            }
            value => {
                let index = Value::from(0);
                if ctx.eval_condition(condition, &[("item", value), ("index", &index)])? {
                    Ok(NodeOutput::new(value.clone()))
                } else {
                    Ok(NodeOutput::stop(Value::Null))
                }
            }
        }
    }
}

/// `logic.loop`: runs its body once per list item.
pub struct Loop;

#[async_trait::async_trait]
impl Node for Loop {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("logic.loop", "Loop", NodeCategory::Logic)
            .description(
                "Runs the steps connected to \"Each item\" once per list item, then continues \
                 from \"Done\".",
            )
            .icon("repeat")
            .behavior(NodeBehavior::Loop)
            .outputs(vec![
                PortMeta::new(LOOP_ITEM_PORT, "Each item"),
                PortMeta::new(LOOP_DONE_PORT, "Done"),
            ])
            .field(
                ConfigField::json("items", "Items")
                    .default("{{ input }}")
                    .description("The list to go through. Inside the loop use `item` and `index`."),
            )
            .output_field("count", "number", "How many items were processed.")
            .output_field(
                "results",
                "array",
                "Output of the last step of each iteration.",
            )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        // The executor does the iterating; a loop node only says what to iterate over.
        Ok(NodeOutput::new(ctx.get("items").clone()))
    }
}

/// `logic.delay`: waits, then passes its input through.
pub struct Delay;

#[async_trait::async_trait]
impl Node for Delay {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("logic.delay", "Delay", NodeCategory::Logic)
            .description("Waits before continuing.")
            .icon("timer")
            .field(
                ConfigField::number("duration", "Duration")
                    .required()
                    .default(1)
                    .range(Some(0.0), Some(86_400_000.0)),
            )
            .field(
                ConfigField::select(
                    "unit",
                    "Unit",
                    &[
                        ("milliseconds", "Milliseconds"),
                        ("seconds", "Seconds"),
                        ("minutes", "Minutes"),
                        ("hours", "Hours"),
                    ],
                )
                .default("seconds"),
            )
            .output_field("", "any", "The input, passed through unchanged.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let factor = match ctx.get("unit").as_str() {
            Some("milliseconds") => 0.001,
            Some("minutes") => 60.0,
            Some("hours") => 3600.0,
            _ => 1.0,
        };
        let seconds = (ctx.number("duration")? * factor).clamp(0.0, 7.0 * 86_400.0);
        ctx.sleep(Duration::from_secs_f64(seconds)).await?;
        Ok(NodeOutput::new(ctx.input().clone()))
    }
}

/// `logic.set_variable`: sets a workflow variable.
pub struct SetVariable;

#[async_trait::async_trait]
impl Node for SetVariable {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("logic.set_variable", "Set variable", NodeCategory::Logic)
            .description("Stores a value that later steps read as {{ vars.name }}.")
            .icon("variable")
            .field(
                ConfigField::text("name", "Name")
                    .required()
                    .placeholder("counter"),
            )
            .field(
                ConfigField::json("value", "Value")
                    .placeholder("{{ vars.counter + 1 }}")
                    .description("Any value. A single {{ }} placeholder keeps its type."),
            )
            .output_field("", "any", "The input, passed through unchanged.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let name = ctx.str("name")?.to_owned();
        let value = ctx.get("value").clone();
        ctx.set_var(&name, value);
        Ok(NodeOutput::new(ctx.input().clone()))
    }
}

/// `util.log`: writes a message to the execution log. With an empty message it is a no-op, which
/// makes it a handy placeholder and test node.
pub struct Log;

#[async_trait::async_trait]
impl Node for Log {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("util.log", "Log", NodeCategory::Utility)
            .description("Writes a message to the run log and passes its input through.")
            .icon("scroll-text")
            .field(
                ConfigField::multiline("message", "Message")
                    .placeholder("Processing {{ input.path }}"),
            )
            .field(
                ConfigField::select(
                    "level",
                    "Level",
                    &[
                        ("debug", "Debug"),
                        ("info", "Info"),
                        ("warn", "Warning"),
                        ("error", "Error"),
                    ],
                )
                .default("info"),
            )
            .output_field("", "any", "The input, passed through unchanged.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        if let Some(message) = ctx.get("message").as_str().filter(|m| !m.is_empty()) {
            let level = ctx
                .get("level")
                .as_str()
                .and_then(LogLevel::parse)
                .unwrap_or(LogLevel::Info);
            ctx.log(level, message);
        }
        let input = ctx.input().clone();
        // With nothing connected, output the message so the node is useful on its own.
        Ok(NodeOutput::new(match input {
            Value::Null => json!({ "message": expr::display(ctx.get("message")) }),
            input => input,
        }))
    }
}
