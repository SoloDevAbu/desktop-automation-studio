//! Node metadata: the schema a node type declares about itself.
//!
//! The UI renders the palette and the config form purely from [`NodeMeta`], so adding a node never
//! needs a frontend change. The executor uses the same schema to validate workflows and to apply
//! defaults and type coercion to config values.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::model::{DEFAULT_INPUT_PORT, DEFAULT_OUTPUT_PORT};

/// Everything the editor and the executor need to know about a node type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct NodeMeta {
    /// Globally unique, stable id: `<namespace>.<name>`, e.g. `files.move`. Stored in workflows.
    pub id: String,
    /// Human readable name shown in the palette.
    pub name: String,
    pub category: NodeCategory,
    /// One sentence shown in the palette and at the top of the config panel.
    pub description: String,
    /// Icon hint for the UI (a lucide icon name). Empty means "use the category icon".
    pub icon: String,
    pub behavior: NodeBehavior,
    pub inputs: Vec<PortMeta>,
    pub outputs: Vec<PortMeta>,
    pub config: Vec<ConfigField>,
    /// Documentation of the output value, used for expression autocompletion. Not enforced.
    pub output_fields: Vec<OutputField>,
}

/// Palette group of a node type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NodeCategory {
    Trigger,
    Logic,
    Files,
    Archive,
    Media,
    App,
    Network,
    Script,
    Data,
    Utility,
}

/// How the executor treats a node type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NodeBehavior {
    /// Runs once when reached.
    Action,
    /// Entry point. Has no inputs; runs only when it is the trigger that started the execution
    /// (or on a manual run), and outputs the trigger payload.
    Trigger,
    /// For-each construct. Must declare the output ports `item` and `done` and return an array;
    /// the executor runs everything reachable from `item` once per element, then continues from
    /// `done`.
    Loop,
}

/// Name of the loop port that feeds the loop body.
pub const LOOP_ITEM_PORT: &str = "item";
/// Name of the loop port that continues after the last iteration.
pub const LOOP_DONE_PORT: &str = "done";

/// An input or output port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PortMeta {
    /// Port id used by edges.
    pub id: String,
    /// Label shown next to the handle. Empty for the single default port.
    pub label: String,
}

/// One field of a node's config form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ConfigField {
    /// Key inside the node instance's `config` object.
    pub key: String,
    pub label: String,
    /// Help text shown under the field.
    pub description: String,
    #[serde(flatten)]
    pub field_type: FieldType,
    pub required: bool,
    /// Value used when the instance has no value for this key. `null` means "no default".
    pub default: Value,
    pub placeholder: String,
    /// When set, the field is only shown (and only required) while another field has one of the
    /// given values.
    pub show_when: Option<ShowWhen>,
}

/// The kind of editor and value a config field has.
///
/// Every kind except `expression` accepts `{{ ... }}` templates in string values; the executor
/// resolves them before the node runs and coerces the result to the declared kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldType {
    /// A string. `multiline` asks for a textarea.
    Text {
        multiline: bool,
    },
    /// A number, optionally bounded. `integer` rejects fractions.
    Number {
        min: Option<f64>,
        max: Option<f64>,
        integer: bool,
    },
    Boolean,
    /// One of a fixed set of string values.
    Select {
        options: Vec<SelectOption>,
    },
    /// A raw expression (with or without `{{ }}`), handed to the node unevaluated so it can be
    /// evaluated per item, e.g. the condition of `logic.filter`.
    Expression,
    /// Any JSON value.
    Json,
    /// A filesystem path; the UI offers a picker. `for_writing` marks a path the node writes
    /// to, so the picker lets the user name something that does not exist yet.
    Path {
        mode: PathMode,
        #[serde(default)]
        for_writing: bool,
    },
    /// A list of strings.
    List,
    /// A string-to-string map, e.g. HTTP headers or environment variables.
    KeyValue,
    /// Source code in the given language (`shell`, `powershell`, `python`, ...).
    Code {
        language: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PathMode {
    File,
    Directory,
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

/// Conditional visibility of a config field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ShowWhen {
    /// Key of the controlling field.
    pub field: String,
    /// The field is shown when the controlling field equals any of these values.
    pub equals: Vec<Value>,
}

/// Documentation for one property of a node's output value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct OutputField {
    /// Path below `output`, e.g. `path` or `files[].size`.
    pub name: String,
    /// Informal type name: `string`, `number`, `boolean`, `array`, `object`, `any`.
    pub kind: String,
    pub description: String,
}

impl NodeMeta {
    /// Metadata for an action node with one default input and one default output.
    pub fn new(id: &str, name: &str, category: NodeCategory) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            category,
            description: String::new(),
            icon: String::new(),
            behavior: NodeBehavior::Action,
            inputs: vec![PortMeta::new(DEFAULT_INPUT_PORT, "")],
            outputs: vec![PortMeta::new(DEFAULT_OUTPUT_PORT, "")],
            config: Vec::new(),
            output_fields: Vec::new(),
        }
    }

    /// Metadata for a trigger node: category `trigger`, no inputs, one default output.
    pub fn trigger(id: &str, name: &str) -> Self {
        let mut meta = Self::new(id, name, NodeCategory::Trigger);
        meta.behavior = NodeBehavior::Trigger;
        meta.inputs.clear();
        meta
    }

    pub fn description(mut self, text: &str) -> Self {
        self.description = text.to_owned();
        self
    }

    pub fn icon(mut self, icon: &str) -> Self {
        self.icon = icon.to_owned();
        self
    }

    pub fn behavior(mut self, behavior: NodeBehavior) -> Self {
        self.behavior = behavior;
        self
    }

    /// Replaces the input ports.
    pub fn inputs(mut self, ports: Vec<PortMeta>) -> Self {
        self.inputs = ports;
        self
    }

    /// Replaces the output ports.
    pub fn outputs(mut self, ports: Vec<PortMeta>) -> Self {
        self.outputs = ports;
        self
    }

    /// Appends a config field.
    pub fn field(mut self, field: ConfigField) -> Self {
        self.config.push(field);
        self
    }

    /// Documents one property of the output value.
    pub fn output_field(mut self, name: &str, kind: &str, description: &str) -> Self {
        self.output_fields.push(OutputField {
            name: name.to_owned(),
            kind: kind.to_owned(),
            description: description.to_owned(),
        });
        self
    }

    pub fn has_input(&self, port: &str) -> bool {
        self.inputs.iter().any(|p| p.id == port)
    }

    pub fn has_output(&self, port: &str) -> bool {
        self.outputs.iter().any(|p| p.id == port)
    }
}

impl PortMeta {
    pub fn new(id: &str, label: &str) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
        }
    }
}

impl ConfigField {
    fn of(key: &str, label: &str, field_type: FieldType) -> Self {
        Self {
            key: key.to_owned(),
            label: label.to_owned(),
            description: String::new(),
            field_type,
            required: false,
            default: Value::Null,
            placeholder: String::new(),
            show_when: None,
        }
    }

    /// A single-line string.
    pub fn text(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::Text { multiline: false })
    }

    /// A multi-line string.
    pub fn multiline(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::Text { multiline: true })
    }

    /// An unbounded number. Use [`ConfigField::range`] and [`ConfigField::integer`] to narrow it.
    pub fn number(key: &str, label: &str) -> Self {
        let field_type = FieldType::Number {
            min: None,
            max: None,
            integer: false,
        };
        Self::of(key, label, field_type)
    }

    pub fn boolean(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::Boolean)
    }

    /// A select over `(value, label)` pairs.
    pub fn select(key: &str, label: &str, options: &[(&str, &str)]) -> Self {
        let options = options
            .iter()
            .map(|(value, label)| SelectOption {
                value: (*value).to_owned(),
                label: (*label).to_owned(),
            })
            .collect();
        Self::of(key, label, FieldType::Select { options })
    }

    /// A raw expression the node evaluates itself (see [`FieldType::Expression`]).
    pub fn expression(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::Expression)
    }

    pub fn json(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::Json)
    }

    pub fn path(key: &str, label: &str, mode: PathMode) -> Self {
        Self::of(
            key,
            label,
            FieldType::Path {
                mode,
                for_writing: false,
            },
        )
    }

    pub fn list(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::List)
    }

    pub fn key_value(key: &str, label: &str) -> Self {
        Self::of(key, label, FieldType::KeyValue)
    }

    pub fn code(key: &str, label: &str, language: &str) -> Self {
        let field_type = FieldType::Code {
            language: language.to_owned(),
        };
        Self::of(key, label, field_type)
    }

    /// Marks a path field as a place the node writes to (an output file, a destination): the
    /// picker then accepts a name that does not exist yet. No effect on other kinds.
    pub fn for_writing(mut self) -> Self {
        if let FieldType::Path { for_writing, .. } = &mut self.field_type {
            *for_writing = true;
        }
        self
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn default(mut self, value: impl Into<Value>) -> Self {
        self.default = value.into();
        self
    }

    pub fn description(mut self, text: &str) -> Self {
        self.description = text.to_owned();
        self
    }

    pub fn placeholder(mut self, text: &str) -> Self {
        self.placeholder = text.to_owned();
        self
    }

    /// Bounds of a number field. No effect on other kinds.
    pub fn range(mut self, lower: Option<f64>, upper: Option<f64>) -> Self {
        if let FieldType::Number { min, max, .. } = &mut self.field_type {
            *min = lower;
            *max = upper;
        }
        self
    }

    /// Restricts a number field to whole numbers. No effect on other kinds.
    pub fn integer(mut self) -> Self {
        if let FieldType::Number { integer, .. } = &mut self.field_type {
            *integer = true;
        }
        self
    }

    /// Shows the field only while `field` equals one of `equals`.
    pub fn show_when(mut self, field: &str, equals: &[Value]) -> Self {
        self.show_when = Some(ShowWhen {
            field: field.to_owned(),
            equals: equals.to_vec(),
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn field_type_is_flattened_into_the_field() {
        let field = ConfigField::number("seconds", "Seconds")
            .range(Some(0.0), None)
            .default(1)
            .required();
        let value = serde_json::to_value(&field).expect("serialises");
        assert_eq!(value["type"], "number");
        assert_eq!(value["min"], 0.0);
        assert_eq!(value["max"], Value::Null);
        assert_eq!(value["required"], true);
        assert_eq!(value["default"], 1);

        let back: ConfigField = serde_json::from_value(value).expect("deserialises");
        assert_eq!(back, field);
    }

    #[test]
    fn a_path_field_can_be_marked_as_a_place_to_write() {
        let source = ConfigField::path("source", "Source", PathMode::File);
        let target = ConfigField::path("destination", "Save as", PathMode::Any).for_writing();
        let value = serde_json::to_value(&source).expect("serialises");
        assert_eq!(value["for_writing"], false);
        let value = serde_json::to_value(&target).expect("serialises");
        assert_eq!(value["mode"], "any");
        assert_eq!(value["for_writing"], true);
        let back: ConfigField = serde_json::from_value(value).expect("deserialises");
        assert_eq!(back, target);

        // Metadata written before the flag existed still reads, as "not for writing".
        let mut old = serde_json::to_value(&source).expect("serialises");
        old.as_object_mut()
            .expect("an object")
            .remove("for_writing");
        let back: ConfigField = serde_json::from_value(old).expect("deserialises");
        assert_eq!(back, source);

        // The flag means nothing on other kinds of field.
        let text = ConfigField::text("name", "Name");
        assert_eq!(text.clone().for_writing(), text);
    }

    #[test]
    fn builders_produce_expected_ports() {
        let action = NodeMeta::new("x.y", "Y", NodeCategory::Utility);
        assert!(action.has_input("in") && action.has_output("out"));

        let trigger = NodeMeta::trigger("trigger.x", "X");
        assert!(trigger.inputs.is_empty());
        assert_eq!(trigger.behavior, NodeBehavior::Trigger);
        assert_eq!(
            serde_json::to_value(trigger.category).expect("serialises"),
            json!("trigger")
        );
    }
}
