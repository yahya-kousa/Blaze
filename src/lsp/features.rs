use super::{offset, position, Request};
use serde_json::{json, Value};
use std::{ops::Range, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Definition,
    Hover,
    Format,
}

pub enum Output {
    Definition {
        path: PathBuf,
        line: usize,
        character: usize,
    },
    Hover(String),
    Formatting {
        range: Range<usize>,
        text: String,
    },
}

pub struct ActionResult {
    pub session: u64,
    pub generation: u64,
    pub version: u64,
    pub result: Result<Output, String>,
}

pub struct Diagnostic {
    pub offset: usize,
    pub severity: u64,
    pub message: String,
}

pub struct Diagnostics {
    pub session: u64,
    pub version: u64,
    pub items: Vec<Diagnostic>,
}

impl Action {
    pub(super) fn request(self, uri: &str, request: &Request) -> (&'static str, Value) {
        let mut params = json!({"textDocument":{"uri":uri}});
        if self == Self::Format {
            params["options"] = json!({"tabSize":4,"insertSpaces":true});
            ("textDocument/formatting", params)
        } else {
            params["position"] = position(&request.doc, request.cursor);
            (
                if self == Self::Definition {
                    "textDocument/definition"
                } else {
                    "textDocument/hover"
                },
                params,
            )
        }
    }

    pub(super) fn result(self, value: &Value, request: &Request) -> Result<Output, String> {
        match self {
            Self::Definition => {
                let candidates = value
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
                candidates
                    .iter()
                    .find_map(definition)
                    .ok_or_else(|| "No file definition found".into())
            }
            Self::Hover => {
                let contents = &value["contents"];
                let values = contents
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(contents), Vec::as_slice);
                let text = values
                    .iter()
                    .filter_map(|value| value.as_str().or_else(|| value["value"].as_str()))
                    .filter(|text| !text.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if text.is_empty() {
                    Err("No hover information".into())
                } else {
                    Ok(Output::Hover(text.chars().take(16_384).collect()))
                }
            }
            Self::Format => formatting(value, request),
        }
    }
}

fn definition(value: &Value) -> Option<Output> {
    let uri = value["targetUri"]
        .as_str()
        .or_else(|| value["uri"].as_str())?;
    let path = crate::uri::parse_file_uri(uri).ok()?;
    let start = &value
        .get("targetSelectionRange")
        .or_else(|| value.get("targetRange"))
        .or_else(|| value.get("range"))?["start"];
    Some(Output::Definition {
        path,
        line: start["line"].as_u64()?.try_into().ok()?,
        character: start["character"].as_u64()?.try_into().ok()?,
    })
}

fn formatting(value: &Value, request: &Request) -> Result<Output, String> {
    let Some(edits) = value.as_array().filter(|edits| !edits.is_empty()) else {
        return Err("No formatting changes".into());
    };
    let mut edits = edits
        .iter()
        .map(|edit| {
            let start = offset(&request.doc, &edit["range"]["start"])?;
            let end = offset(&request.doc, &edit["range"]["end"])?;
            let text = edit["newText"]
                .as_str()
                .filter(|text| !text.contains('\0'))?;
            (start <= end).then_some((start, end, text))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or("Invalid formatting edit")?;
    edits.sort_by_key(|(start, _, _)| *start);
    let start = edits[0].0;
    let mut end = start;
    let mut text = String::new();
    for (a, b, replacement) in edits {
        if a < end {
            return Err("Overlapping formatting edits".into());
        }
        for chunk in request.doc.rope.slice(end..a).chunks() {
            text.push_str(chunk);
        }
        text.push_str(replacement);
        end = b;
    }
    if request.doc.rope.slice(start..end) == text.as_str() {
        return Err("No formatting changes".into());
    }
    Ok(Output::Formatting {
        range: start..end,
        text,
    })
}

pub(super) fn diagnostics(
    params: &Value,
    doc: &crate::buffer::Snapshot,
) -> Option<Vec<Diagnostic>> {
    if params["version"]
        .as_u64()
        .is_some_and(|version| version != doc.version)
    {
        return None;
    }
    let mut items: Vec<_> = params["diagnostics"]
        .as_array()?
        .iter()
        .filter_map(|item| {
            Some(Diagnostic {
                offset: offset(doc, &item["range"]["start"])?,
                severity: item["severity"].as_u64().unwrap_or(0),
                message: item["message"].as_str()?.chars().take(512).collect(),
            })
        })
        .take(500)
        .collect();
    items.sort_by_key(|item| item.offset);
    Some(items)
}
