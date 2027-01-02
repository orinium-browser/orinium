//! Graph traversal for module instantiation and evaluation order.

use super::record::ModuleRecord;
use std::collections::{HashMap, HashSet};

/// Returns the post-order evaluation order for `root`.
///
/// Dependencies come before the modules that import them. A cycle contributes
/// each module once; the module already being visited is simply skipped, which
/// is how ES module cycles are instantiated.
pub fn evaluation_order(records: &HashMap<String, ModuleRecord>, root: &str) -> Vec<String> {
    let mut order = Vec::new();
    let mut visiting = HashSet::new();
    let mut done = HashSet::new();
    visit(records, root, &mut visiting, &mut done, &mut order);
    order
}

fn visit(
    records: &HashMap<String, ModuleRecord>,
    url: &str,
    visiting: &mut HashSet<String>,
    done: &mut HashSet<String>,
    order: &mut Vec<String>,
) {
    if done.contains(url) {
        return;
    }
    if !visiting.insert(url.to_string()) {
        // Back edge: the module is already on the stack.
        return;
    }
    if let Some(record) = records.get(url) {
        for dependency in record.dependencies() {
            visit(records, dependency, visiting, done, order);
        }
    }
    visiting.remove(url);
    done.insert(url.to_string());
    order.push(url.to_string());
}
