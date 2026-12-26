use std::fs;
use std::path::{Path, PathBuf};

use flow::error::FlowError;
use flow::prompts::load_prompt_from;

const ACTIVE_PROMPTS: [&str; 8] = [
    "plan",
    "step",
    "complete",
    "repair",
    "analyze",
    "analyze_graph",
    "craft_questions",
    "craft_synthesize",
];

// Assembled at compile time so this test file does not itself contain the forbidden substrings.
const FORBIDDEN: [&str; 3] = [
    concat!("handoff", ".md"),
    concat!("EMBEDDED_", "HANDOFF"),
    concat!("load_prompt", "(\"", "handoff", "\")"),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

#[test]
fn handoff_prompt_template_is_absent() {
    assert!(!repo_root().join("prompts").join(FORBIDDEN[0]).exists());
    assert!(matches!(
        load_prompt_from("handoff", None),
        Err(FlowError::Usage(_))
    ));
}

#[test]
fn no_stale_prompt_references_in_src_or_tests() {
    let self_path = fs::canonicalize(repo_root().join(file!())).expect("canonicalize self");
    let roots = [repo_root().join("src"), repo_root().join("tests")];
    let mut checked = 0usize;

    for root in roots {
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read_dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if fs::canonicalize(&path)
                    .map(|p| p == self_path)
                    .unwrap_or(false)
                {
                    continue;
                } else if let Ok(contents) = fs::read_to_string(&path) {
                    checked += 1;
                    for needle in FORBIDDEN {
                        assert!(
                            !contents.contains(needle),
                            "stale reference {needle:?} in {}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
    assert!(checked > 0, "expected source and test files to scan");
}

#[test]
fn all_active_embedded_prompts_load_non_empty() {
    for name in ACTIVE_PROMPTS {
        let content = load_prompt_from(name, None)
            .unwrap_or_else(|e| panic!("embedded prompt {name} should load: {e}"));
        assert!(!content.trim().is_empty(), "empty prompt: {name}");
    }
}
