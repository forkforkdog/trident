//! Reproducer output - Saves sequences as JSON + Rust test code

use super::ShrinkableFlowCall;
use std::fs::{self, OpenOptions};
use std::io::Write;

/// Save a reproducer to a specific directory as both JSON artifact and Rust test code.
pub fn save_reproducer(sequence: &[ShrinkableFlowCall], error_info: &str, dir: &str) {
    let _ = fs::create_dir_all(dir);

    // Find next index
    let index = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().map_or(false, |ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
        + 1;

    save_json(sequence, error_info, index, dir);
    save_rust_test(sequence, error_info, index, dir);

    eprintln!(
        "[REPRO] Saved reproducer #{} ({} flows) to {}/",
        index,
        sequence.len(),
        dir,
    );
}

/// Save the shrunk reproducer to the default `.fuzz-artifacts/shrunk/` directory.
pub fn save_shrunk_reproducer(sequence: &[ShrinkableFlowCall], error_info: &str) {
    save_reproducer(sequence, error_info, ".fuzz-artifacts/shrunk");
}

fn save_json(sequence: &[ShrinkableFlowCall], error_info: &str, index: usize, dir: &str) {
    let filename = format!("{}/repro_{:03}.json", dir, index);

    let json = match serde_json::to_string_pretty(&SerializableReproducer {
        error: error_info.to_string(),
        flow_count: sequence.len(),
        sequence: sequence.to_vec(),
    }) {
        Ok(j) => j,
        Err(_) => build_json_manual(sequence, error_info),
    };

    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&filename)
    {
        let _ = file.write_all(json.as_bytes());
    }
}

#[derive(serde::Serialize)]
struct SerializableReproducer {
    error: String,
    flow_count: usize,
    sequence: Vec<ShrinkableFlowCall>,
}

fn build_json_manual(sequence: &[ShrinkableFlowCall], error_info: &str) -> String {
    let mut json = String::new();
    json.push_str("{\n");
    json.push_str(&format!(
        "  \"error\": \"{}\",\n",
        escape_json(error_info)
    ));
    json.push_str(&format!("  \"flow_count\": {},\n", sequence.len()));
    json.push_str("  \"sequence\": [\n");

    for (i, call) in sequence.iter().enumerate() {
        json.push_str("    {\n");
        json.push_str(&format!(
            "      \"flow_name\": \"{}\",\n",
            escape_json(&call.flow_name)
        ));
        json.push_str("      \"seeds\": {");
        let seed_pairs: Vec<String> = call
            .seeds
            .iter()
            .map(|(k, v)| format!("\"{}\": {}", escape_json(k), v))
            .collect();
        json.push_str(&seed_pairs.join(", "));
        json.push_str("}\n");
        json.push_str("    }");
        if i < sequence.len() - 1 {
            json.push(',');
        }
        json.push('\n');
    }

    json.push_str("  ]\n");
    json.push_str("}\n");
    json
}

fn save_rust_test(sequence: &[ShrinkableFlowCall], error_info: &str, index: usize, dir: &str) {
    let filename = format!("{}/test_repro_{:03}.rs", dir, index);

    let mut code = String::new();
    code.push_str("//! Auto-generated reproducer\n");
    code.push_str(&format!(
        "//! Error: {}\n",
        error_info.lines().next().unwrap_or("")
    ));
    code.push_str(&format!(
        "//! Sequence length: {} flows\n\n",
        sequence.len()
    ));

    code.push_str("#[test]\n");
    code.push_str("#[should_panic(expected = \"REPRODUCED\")]\n");
    code.push_str(&format!("fn test_repro_{:03}() {{\n", index));
    code.push_str("    use trident_fuzz::fuzzing::ShrinkableFlowCall;\n");
    code.push_str("    use crate::FuzzTest;\n");
    code.push_str("    use crate::postconditions::base::PostconditionResult;\n\n");
    code.push_str("    let mut fuzz = FuzzTest::new();\n");
    code.push_str("    fuzz.start();\n\n");
    code.push_str("    let calls = vec![\n");

    for call in sequence.iter() {
        if call.is_noop() {
            continue;
        }
        let seed_args: Vec<String> = call
            .seeds
            .iter()
            .map(|(k, v)| format!("(\"{}\", {})", k, v))
            .collect();
        code.push_str(&format!(
            "        ShrinkableFlowCall::new(\"{}\", vec![{}]),\n",
            call.flow_name,
            seed_args.join(", ")
        ));
    }

    code.push_str("    ];\n\n");

    code.push_str("    for (i, call) in calls.iter().enumerate() {\n");
    code.push_str("        let result = fuzz.execute_flow_call(call);\n");
    code.push_str("        match result {\n");
    code.push_str("            PostconditionResult::InvariantViolation(msg) => {\n");
    code.push_str("                panic!(\"REPRODUCED at step {} ({}): {}\", i + 1, call.flow_name, msg);\n");
    code.push_str("            }\n");
    code.push_str("            PostconditionResult::UnexpectedError(msg) => {\n");
    code.push_str("                panic!(\"REPRODUCED at step {} ({}): {}\", i + 1, call.flow_name, msg);\n");
    code.push_str("            }\n");
    code.push_str("            _ => {\n");
    code.push_str("                eprintln!(\"  Step {} ({}): {:?}\", i + 1, call.flow_name, result);\n");
    code.push_str("            }\n");
    code.push_str("        }\n");
    code.push_str("    }\n\n");
    code.push_str("    panic!(\"NOT REPRODUCED: sequence completed without invariant violation\");\n");
    code.push_str("}\n");

    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&filename)
    {
        let _ = file.write_all(code.as_bytes());
    }
}

fn escape_json(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}
