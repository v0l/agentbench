use serde_json::{Map, Value, json};

fn sample(schema: &Value, strings: &mut Vec<String>) -> Value {
    if let Some(first) = schema["enum"].get(0) {
        return first.clone();
    }
    match schema["type"].as_str() {
        Some("object") => Value::Object(
            schema["properties"]
                .as_object()
                .map(|fields| fields.iter().map(|(k, v)| (k.clone(), sample(v, strings))).collect::<Map<_, _>>())
                .unwrap_or_default(),
        ),
        Some("array") => json!([sample(&schema["items"], strings), sample(&schema["items"], strings)]),
        Some("integer" | "number") => json!(7),
        Some("boolean") => json!(true),
        _ => {
            strings.push(format!("mark{}end", strings.len()));
            json!(strings.last().unwrap())
        }
    }
}

fn shown(name: &str, input: &Value) -> String {
    [
        Some(agent_call::summary(name, input)),
        agent_call::shell_command(input).map(str::to_string),
        agent_call::body(name, input),
        agent_call::then_command(name, input).map(str::to_string),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n")
}

#[test]
fn every_string_of_every_tool_call_shape_is_shown() {
    let specs = agent_native::native::specs();
    assert!(specs.iter().any(|s| s.name == "edit_file"));
    for spec in specs {
        let all = spec.schema["properties"].as_object().cloned().unwrap_or_default();
        let mut shapes: Vec<Map<String, Value>> = vec![all.clone()];
        for one in all.keys() {
            let mut shape = all.clone();
            shape.retain(|k, _| k == one);
            shapes.push(shape);
        }
        for shape in shapes {
            let mut strings = Vec::new();
            let input = sample(&json!({"type": "object", "properties": shape}), &mut strings);
            let text = shown(&spec.name, &input);
            let command = agent_call::shell_command(&input);
            for mark in &strings {
                let is_shell_option = command.is_some() && command != Some(mark);
                assert!(is_shell_option || text.contains(mark), "{} hides {mark} of {input}: {text}", spec.name);
            }
        }
    }
}
