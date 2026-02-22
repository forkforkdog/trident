//! Reproducer output - Saves sequences as JSON + Rust test code

use super::{ShrinkableFlowCall, ShrinkOutcome};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

/// Save a reproducer to a specific directory as both JSON artifact and Rust test code.
pub fn save_reproducer(sequence: &[ShrinkableFlowCall], error_info: &str, dir: &str) {
    let _ = fs::create_dir_all(dir);
    let index = next_index(dir);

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

/// Save the shrunk reproducer with v2 shrink metadata.
pub fn save_shrunk_reproducer_with_meta(
    sequence: &[ShrinkableFlowCall],
    error_info: &str,
    outcome: &ShrinkOutcome,
) {
    let dir = ".fuzz-artifacts/shrunk";
    let _ = fs::create_dir_all(dir);
    let index = next_index(dir);

    save_json_with_meta(sequence, error_info, index, dir, outcome);
    save_rust_test(sequence, error_info, index, dir);

    eprintln!(
        "[REPRO] Saved shrunk #{} ({} flows, {} replays) to {}/",
        index,
        sequence.len(),
        outcome.stats.total_replays,
        dir,
    );
}

fn next_index(dir: &str) -> usize {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().map_or(false, |ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
        + 1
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

#[derive(serde::Serialize)]
struct SerializableReproducerWithMeta {
    error: String,
    flow_count: usize,
    sequence: Vec<ShrinkableFlowCall>,
    shrink_meta: ShrinkMeta,
}

#[derive(serde::Serialize)]
struct ShrinkMeta {
    algo: String,
    seed: u64,
    limit: usize,
    initial_len: usize,
    phase1_reverts_replaced: usize,
    phase2_noops_removed: usize,
    phase3_removals: usize,
    phase3_simplifications: usize,
    total_replays: usize,
}

fn save_json_with_meta(
    sequence: &[ShrinkableFlowCall],
    error_info: &str,
    index: usize,
    dir: &str,
    outcome: &ShrinkOutcome,
) {
    let filename = format!("{}/repro_{:03}.json", dir, index);

    let json = match serde_json::to_string_pretty(&SerializableReproducerWithMeta {
        error: error_info.to_string(),
        flow_count: sequence.len(),
        sequence: sequence.to_vec(),
        shrink_meta: ShrinkMeta {
            algo: "v2".to_string(),
            seed: outcome.config.seed,
            limit: outcome.config.limit,
            initial_len: outcome.stats.initial_len,
            phase1_reverts_replaced: outcome.stats.phase1_reverts_replaced,
            phase2_noops_removed: outcome.stats.phase2_noops_removed,
            phase3_removals: outcome.stats.phase3_removals,
            phase3_simplifications: outcome.stats.phase3_simplifications,
            total_replays: outcome.stats.total_replays,
        },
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
    // Use framework types — no dependency on harness PostconditionResult
    code.push_str("    use trident_fuzz::fuzzing::ShrinkableFlowCall;\n");
    code.push_str("    use trident_fuzz::fuzzing::ReplayResult;\n");
    code.push_str("    use trident_fuzz::fuzzing::FlowExecutor;\n");
    code.push_str("    use crate::FuzzTest;\n\n");
    code.push_str("    let mut fuzz = FuzzTest::new();\n");
    code.push_str("    fuzz.init();\n\n");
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
    code.push_str("        let result = fuzz.replay_call(call);\n");
    code.push_str("        match result {\n");
    code.push_str("            ReplayResult::InvariantViolation(msg) => {\n");
    code.push_str("                panic!(\"REPRODUCED at step {} ({}): {}\", i + 1, call.flow_name, msg);\n");
    code.push_str("            }\n");
    code.push_str("            ReplayResult::UnexpectedError(msg) => {\n");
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

// ========================================================================
// Atomic writes + property-keyed save functions
// ========================================================================

/// Process-global counter for unique temp file names.
static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically write content to a file using temp + rename.
/// Temp file name: `{path}.tmp.{pid}.{counter}` for uniqueness.
fn atomic_write(path: &str, content: &[u8]) -> std::io::Result<()> {
    let seq = WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{}.tmp.{}.{}", path, std::process::id(), seq);
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path).or_else(|_| {
        let _ = fs::remove_file(&tmp);
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            "rename failed",
        ))
    })
}

/// Save a reproducer keyed by property name (not incremental index).
/// Saves both JSON artifact and Rust test file.
/// Filename: `{dir}/{property_key}.json` + `{dir}/{property_key}.rs`
pub fn save_reproducer_by_property(
    sequence: &[ShrinkableFlowCall],
    error_info: &str,
    property_key: &str,
    dir: &str,
) {
    let _ = fs::create_dir_all(dir);
    let filename = format!("{}/{}.json", dir, property_key);

    let json = match serde_json::to_string_pretty(&SerializableReproducer {
        error: error_info.to_string(),
        flow_count: sequence.len(),
        sequence: sequence.to_vec(),
    }) {
        Ok(j) => j,
        Err(_) => build_json_manual(sequence, error_info),
    };

    if let Err(e) = atomic_write(&filename, json.as_bytes()) {
        eprintln!("[REPRO] Failed to write {}: {}", filename, e);
        return;
    }

    save_rust_test_by_property(sequence, error_info, property_key, dir);

    eprintln!(
        "[REPRO] Saved property [{}] ({} flows) to {}",
        property_key,
        sequence.len(),
        filename,
    );
}

/// Save a shrunk reproducer keyed by property name with v2 metadata.
/// Filename: `.fuzz-artifacts/shrunk/{property_key}.json`
pub fn save_shrunk_reproducer_by_property(
    sequence: &[ShrinkableFlowCall],
    error_info: &str,
    property_key: &str,
    outcome: &ShrinkOutcome,
) {
    let dir = ".fuzz-artifacts/shrunk";
    let _ = fs::create_dir_all(dir);
    let filename = format!("{}/{}.json", dir, property_key);

    let json = match serde_json::to_string_pretty(&SerializableReproducerWithMeta {
        error: error_info.to_string(),
        flow_count: sequence.len(),
        sequence: sequence.to_vec(),
        shrink_meta: ShrinkMeta {
            algo: "v2".to_string(),
            seed: outcome.config.seed,
            limit: outcome.config.limit,
            initial_len: outcome.stats.initial_len,
            phase1_reverts_replaced: outcome.stats.phase1_reverts_replaced,
            phase2_noops_removed: outcome.stats.phase2_noops_removed,
            phase3_removals: outcome.stats.phase3_removals,
            phase3_simplifications: outcome.stats.phase3_simplifications,
            total_replays: outcome.stats.total_replays,
        },
    }) {
        Ok(j) => j,
        Err(_) => build_json_manual(sequence, error_info),
    };

    if let Err(e) = atomic_write(&filename, json.as_bytes()) {
        eprintln!("[REPRO] Failed to write {}: {}", filename, e);
        return;
    }

    save_rust_test_by_property(sequence, error_info, property_key, dir);

    eprintln!(
        "[REPRO] Saved shrunk [{}] ({} flows, {} replays) to {}",
        property_key,
        sequence.len(),
        outcome.stats.total_replays,
        filename,
    );
}

fn save_rust_test_by_property(
    sequence: &[ShrinkableFlowCall],
    error_info: &str,
    property_key: &str,
    dir: &str,
) {
    let filename = format!("{}/{}.rs", dir, property_key);
    let fn_name = property_key.replace('-', "_").to_lowercase();
    let error_first_line = error_info.lines().next().unwrap_or("");

    let mut code = String::new();
    code.push_str("// Auto-generated reproducer for property: ");
    code.push_str(property_key);
    code.push_str("\n// Error: ");
    code.push_str(error_first_line);
    code.push_str(&format!("\n// Sequence length: {} flows\n", sequence.len()));
    code.push_str("//\n// Run with:\n");
    code.push_str("//   cargo test -p fuzz_tests --bin fuzz_0 -- --test-threads=1 reproduce_\n\n");

    code.push_str("#[test]\n");
    code.push_str("#[should_panic(expected = \"REPRODUCED\")]\n");
    code.push_str(&format!("fn reproduce_{}() {{\n", fn_name));
    code.push_str("    use trident_fuzz::fuzzing::ShrinkableFlowCall;\n");
    code.push_str("    use trident_fuzz::fuzzing::ReplayResult;\n");
    code.push_str("    use trident_fuzz::fuzzing::FlowExecutor;\n");
    code.push_str("    use super::FuzzTest;\n\n");
    code.push_str("    let mut fuzz = FuzzTest::new();\n");
    code.push_str("    fuzz.init();\n\n");
    code.push_str("    let calls: Vec<ShrinkableFlowCall> = vec![\n");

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
    code.push_str("        let result = fuzz.replay_call(call);\n");
    code.push_str("        match result {\n");
    code.push_str("            ReplayResult::InvariantViolation(msg) => {\n");
    code.push_str("                panic!(\"REPRODUCED at step {}/{} ({}): {}\", i + 1, calls.len(), call.flow_name, msg);\n");
    code.push_str("            }\n");
    code.push_str("            ReplayResult::UnexpectedError(msg) => {\n");
    code.push_str("                panic!(\"REPRODUCED at step {}/{} ({}): {}\", i + 1, calls.len(), call.flow_name, msg);\n");
    code.push_str("            }\n");
    code.push_str("            _ => {\n");
    code.push_str("                eprintln!(\"  Step {}/{} ({}): {:?}\", i + 1, calls.len(), call.flow_name, result);\n");
    code.push_str("            }\n");
    code.push_str("        }\n");
    code.push_str("    }\n\n");
    code.push_str("    panic!(\"NOT REPRODUCED: sequence completed without invariant violation\");\n");
    code.push_str("}\n");

    let _ = atomic_write(&filename, code.as_bytes());
}

fn escape_json(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}
