use serde_json::{Map, Value};

use crate::pycompat;
use crate::tools::ToolExecutionOutput;

#[derive(Default)]
pub struct Document {
    fields: Map<String, Value>,
}

impl Document {
    #[must_use]
    pub fn new() -> Self {
        Self { fields: Map::new() }
    }

    #[must_use]
    pub fn field(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        self.fields.insert(name.to_owned(), value.into());
        self
    }

    #[must_use]
    pub fn typed(&self) -> Value {
        Value::Object(self.fields.clone())
    }

    #[must_use]
    pub fn model_text(&self) -> String {
        self.fields
            .iter()
            .map(|(name, value)| format!("{name}: {}", pycompat::str_json(value)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[must_use]
    pub fn into_output(self, display: Value) -> ToolExecutionOutput {
        ToolExecutionOutput::new(self.model_text())
            .displayed_as(display)
            .typed(Value::Object(self.fields))
    }
}

impl From<Document> for Value {
    fn from(document: Document) -> Self {
        Self::Object(document.fields)
    }
}

#[cfg(test)]
mod document_tests;
