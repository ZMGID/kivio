use std::{io::Write, path::Path};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadedFile {
    pub(crate) name: String,
    pub(crate) data_base64: String,
}

impl UploadedFile {
    pub(crate) fn schema() -> Value {
        json!({"type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":128},"data_base64":{"type":"string","minLength":1,"maxLength":700000}},"additionalProperties":false,"required":["name","data_base64"]})
    }
    pub(crate) fn validate(&self) -> Result<(), String> {
        let name = self.name.as_str();
        if name.is_empty()
            || name.len() > 128
            || name.starts_with('.')
            || name.ends_with(['.', ' '])
            || name
                .chars()
                .any(|c| !c.is_alphanumeric() && !matches!(c, ' ' | '.' | '_' | '-'))
            || matches!(
                name.split('.')
                    .next()
                    .unwrap_or_default()
                    .to_uppercase()
                    .trim_end(),
                "CON"
                    | "PRN"
                    | "AUX"
                    | "NUL"
                    | "COM1"
                    | "COM2"
                    | "COM3"
                    | "COM4"
                    | "COM5"
                    | "COM6"
                    | "COM7"
                    | "COM8"
                    | "COM9"
                    | "LPT1"
                    | "LPT2"
                    | "LPT3"
                    | "LPT4"
                    | "LPT5"
                    | "LPT6"
                    | "LPT7"
                    | "LPT8"
                    | "LPT9"
                    | "COM¹"
                    | "COM²"
                    | "COM³"
                    | "LPT¹"
                    | "LPT²"
                    | "LPT³"
            )
        {
            return Err("Expected a portable file name without path components".into());
        }
        if self.data_base64.is_empty()
            || self.data_base64.len() > 700000
            || STANDARD.decode(&self.data_base64).is_err()
        {
            return Err("Expected base64 file data of up to 700000 encoded bytes".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct DeliveryInputs {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) attachments: Vec<UploadedFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) output_schema: Option<Value>,
}

impl DeliveryInputs {
    pub(crate) fn prompt(&self, text: String) -> String {
        if let Some(schema) = &self.output_schema {
            return format!("{text}\n\nSubmit a value matching this JSON Schema using kivio_submit_output (via Kivio-server tool_call({{\"name\":\"kivio_submit_output\",\"arguments\":{{\"value\":...}}}}) or the on-demand kivio_submit_output tool) when available; if validation rejects it, fix the value and call again. Otherwise return only the matching JSON value in your final reply:\n{schema}");
        }
        text
    }

    pub(super) fn approval_arguments(arguments: &Value) -> Result<Value, String> {
        let inputs: Self = serde_json::from_value(arguments.clone()).map_err(|e| e.to_string())?;
        inputs.validate()?;
        let mut preview = serde_json::Map::new();
        for (key, value) in arguments.as_object().ok_or("Expected tool arguments")? {
            match key.as_str() {
                "attachments" => {
                    let mut files = Vec::new();
                    for file in &inputs.attachments {
                        let bytes = STANDARD
                            .decode(&file.data_base64)
                            .map_err(|e| e.to_string())?
                            .len();
                        files.push(json!({"name":file.name,"bytes":bytes}));
                    }
                    preview.insert(key.clone(), json!(files));
                }
                "output_schema" => {
                    preview.insert(key.clone(),json!({"type": value["type"].as_str().unwrap_or("schema"),"properties": value["properties"].as_object().map_or(0,|p|p.len())}));
                }
                _ => {
                    preview.insert(key.clone(), value.clone());
                }
            }
        }
        Ok(Value::Object(preview))
    }
    pub(crate) fn empty(&self) -> bool {
        self.attachments.is_empty() && self.output_schema.is_none()
    }
    pub(crate) fn bytes(&self) -> usize {
        self.attachments
            .iter()
            .map(|file| file.data_base64.len())
            .sum()
    }
    pub(crate) fn digest(&self) -> Option<String> {
        (!self.empty()).then(|| {
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(self).expect("JSON delivery inputs"))
            )
        })
    }
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.attachments.len() > 4 || self.bytes() > 2 * 1024 * 1024 {
            return Err("A message accepts up to four files and 2 MiB of encoded data".into());
        }
        for file in &self.attachments {
            file.validate()?;
        }
        if let Some(schema) = &self.output_schema {
            if !schema.is_object()
                || schema.to_string().len() > 8192
                || !jsonschema::meta::is_valid(schema)
            {
                return Err("Expected a JSON Schema object of at most 8 KiB".into());
            }
        }
        Ok(())
    }
    pub(crate) fn materialize(&self, directory: &Path) -> Result<Vec<String>, String> {
        self.validate()?;
        let mut paths = Vec::new();
        for (index, file) in self.attachments.iter().enumerate() {
            let dir = directory.join(index.to_string());
            std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
            let path = dir.join(&file.name);
            let mut output = std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
            output
                .write_all(
                    &STANDARD
                        .decode(&file.data_base64)
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
            paths.push(path.to_string_lossy().into_owned());
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_arguments_keep_file_bytes_for_send_and_delegate_but_only_report_sizes_to_approval()
    {
        let files = json!([{"name":"sample.txt","data_base64":"c2VjcmV0"}]);
        let args = json!({"thread_id":"child","text":"Read the document","attachments":files,"output_schema":{"type":"object","properties":{"result":{"const":"private schema value"}}}});
        let send: super::super::Send = super::super::parse(args.clone()).unwrap();
        assert_eq!(send.inputs.attachments[0].data_base64, "c2VjcmV0");
        let delegated = json!({"task":"Read the document","agent":"codex","attachments":files,"output_schema":{"type":"string"}});
        let delegate: super::super::Delegate = super::super::parse(delegated.clone()).unwrap();
        assert_eq!(delegate.inputs.attachments[0].name, "sample.txt");
        assert_eq!(delegate.route.agent.as_deref(), Some("codex"));
        for input in [args, delegated] {
            let preview = DeliveryInputs::approval_arguments(&input).unwrap();
            assert_eq!(
                preview["attachments"],
                json!([{"name":"sample.txt","bytes":6}])
            );
            assert!(!preview.to_string().contains("c2VjcmV0"));
            assert!(!preview.to_string().contains("private schema value"));
        }
    }
    #[test]
    fn only_supplied_bytes_are_materialized_and_duplicate_names_are_independent() {
        let upload = |name: &str, body: &str| UploadedFile {
            name: name.into(),
            data_base64: STANDARD.encode(body),
        };
        for name in ["../key", r"C:\key", "CON.txt", "NUL .txt", "com¹.pdf", "."] {
            assert!(upload(name, "x").validate().is_err(), "{name}");
        }
        let inputs = DeliveryInputs {
            attachments: vec![upload("图.txt", "one"), upload("图.txt", "two")],
            output_schema: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let paths = inputs.materialize(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "two");
    }
}
