use oxc_syntax::{identifier::is_white_space, line_terminator::is_line_terminator};
use wasm_bindgen::prelude::*;

fn is_whitespace(unit: &u16) -> bool {
    char::from_u32(u32::from(*unit)).is_some_and(|ch| is_white_space(ch) || is_line_terminator(ch))
}

fn clean_text(mut value: Vec<u16>, escape: bool) -> Vec<u16> {
    let mut previous_cr = false;
    value.retain_mut(|unit| {
        let skip = *unit == 10 && previous_cr;
        previous_cr = *unit == 13;
        if previous_cr {
            *unit = 10;
        }
        !skip
    });

    let lines: Vec<_> = value.split(|unit| *unit == 10).collect();
    let last_content = lines
        .iter()
        .rposition(|line| line.iter().any(|unit| !matches!(*unit, 9 | 32)))
        .unwrap_or(0);
    let mut result = Vec::with_capacity(value.len());

    for (index, line) in lines.iter().enumerate() {
        let start = if index == 0 {
            0
        } else {
            line.iter()
                .position(|unit| !is_whitespace(unit))
                .unwrap_or(line.len())
        };
        let end = if index + 1 == lines.len() {
            line.len()
        } else {
            line.iter()
                .rposition(|unit| !is_whitespace(unit))
                .map_or(0, |end| end + 1)
        };
        if start >= end {
            continue;
        }
        for &unit in &line[start..end] {
            let entity = if escape {
                match unit {
                    38 => "&amp;",
                    60 => "&lt;",
                    62 => "&gt;",
                    34 => "&quot;",
                    39 => "&#x27;",
                    _ => "",
                }
            } else {
                ""
            };
            if entity.is_empty() {
                result.push(if unit == 9 { 32 } else { unit });
            } else {
                result.extend(entity.encode_utf16());
            }
        }
        if index != last_content {
            result.push(32);
        }
    }
    result
}

#[wasm_bindgen]
pub fn normalize_jsx_text(value: Vec<u16>, escape: bool) -> Vec<u16> {
    clean_text(value, escape)
}

mod module;

#[wasm_bindgen]
pub fn try_compile_module(
    source: &str,
    filename: &str,
    options: &str,
) -> Result<Option<String>, JsError> {
    host_request(options, |options| {
        module::compile(source, filename, options, module::Pass::Compile)
    })
}

#[wasm_bindgen]
pub fn plan_module(source: &str, filename: &str, options: &str) -> Result<Option<String>, JsError> {
    host_request(options, |options| {
        module::compile(source, filename, options, module::Pass::Plan)
    })
}

#[wasm_bindgen]
pub fn prepare_primitives(source: &str, options: &str) -> Result<Option<String>, JsError> {
    host_request(options, |options| {
        module::compile(source, "", options, module::Pass::PreparePrimitives)
    })
}

fn host_request<T: serde::Serialize>(
    options: &str,
    request: impl FnOnce(&module::Options) -> Option<T>,
) -> Result<Option<String>, JsError> {
    let Ok(options) = serde_json::from_str(options) else {
        return Ok(None);
    };
    Ok(request(&options)
        .map(|result| serde_json::to_string(&result))
        .transpose()?)
}
