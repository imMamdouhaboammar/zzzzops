//! Workflow DAG parsing, topological sorting, selector parsing, and graph queries (SPEC §3.1).

use crate::canon::find_floats;
use crate::schema::{get_dotted, node_id_re, KEYED_TYPES, OUTPUT_TYPES, WORKFLOW_SCHEMA};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Parsed selector expression (`goal.spec`, `design.doc`, `implement.code.change`, `deps.design.doc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Goal {
        field: String,
    },
    Node {
        node: String,
        out: String,
        sub: Option<String>,
    },
    Deps {
        node: String,
        out: String,
        sub: Option<String>,
    },
}

impl Selector {
    pub fn parse(raw: &str) -> Option<Self> {
        let parts: Vec<&str> = raw.split('.').collect();
        match parts.as_slice() {
            ["goal", rest @ ..] if !rest.is_empty() && rest.iter().all(|p| !p.is_empty()) => {
                Some(Self::Goal {
                    field: rest.join("."),
                })
            }
            ["deps", node, out, rest @ ..]
                if node_id_re().is_match(node)
                    && !out.is_empty()
                    && rest.iter().all(|p| !p.is_empty()) =>
            {
                Some(Self::Deps {
                    node: (*node).to_string(),
                    out: (*out).to_string(),
                    sub: (!rest.is_empty()).then(|| rest.join(".")),
                })
            }
            [node, out, rest @ ..]
                if node_id_re().is_match(node)
                    && !out.is_empty()
                    && rest.iter().all(|p| !p.is_empty()) =>
            {
                Some(Self::Node {
                    node: (*node).to_string(),
                    out: (*out).to_string(),
                    sub: (!rest.is_empty()).then(|| rest.join(".")),
                })
            }
            _ => None,
        }
    }

    pub fn upstream_node(&self) -> Option<&str> {
        match self {
            Self::Node { node, .. } => Some(node),
            _ => None,
        }
    }
}

/// Validated, topologically sorted workflow graph.
#[derive(Debug, Clone)]
pub struct Graph {
    pub name: String,
    pub nodes: BTreeMap<String, Value>,
    pub terminal: Vec<String>,
    pub order: Vec<String>,
    pub selectors: BTreeMap<String, BTreeMap<String, Selector>>,
    pub predecessors: BTreeMap<String, BTreeSet<String>>,
    pub successors: BTreeMap<String, BTreeSet<String>>,
    pub ancestors_map: BTreeMap<String, BTreeSet<String>>,
}

impl Graph {
    pub fn build(name: &str, gdef: &Value) -> Result<Self, String> {
        let nodes_obj = gdef
            .get("nodes")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("graph {name}: nodes must be an object"))?;
        let terminal: Vec<String> = gdef
            .get("terminal")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("graph {name}: terminal must be an array"))?
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();

        let mut nodes = BTreeMap::new();
        let mut selectors = BTreeMap::new();
        let mut preds: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut succs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (nid, ndef) in nodes_obj {
            nodes.insert(nid.clone(), ndef.clone());
            preds.entry(nid.clone()).or_default();
            succs.entry(nid.clone()).or_default();
            let mut node_sels = BTreeMap::new();
            if let Some(inputs) = ndef.get("inputs").and_then(Value::as_object) {
                for (iname, idef) in inputs {
                    let from = idef.get("from").and_then(Value::as_str).ok_or_else(|| {
                        format!("graph {name}.{nid}.inputs.{iname}: missing 'from'")
                    })?;
                    let sel = Selector::parse(from).ok_or_else(|| {
                        format!("graph {name}.{nid}.inputs.{iname}: invalid selector {from:?}")
                    })?;
                    if let Some(up) = sel.upstream_node() {
                        if !nodes_obj.contains_key(up) {
                            return Err(format!(
                                "graph {name}.{nid}: unknown upstream node {up:?}"
                            ));
                        }
                        preds.entry(nid.clone()).or_default().insert(up.to_string());
                        succs.entry(up.to_string()).or_default().insert(nid.clone());
                    }
                    node_sels.insert(iname.clone(), sel);
                }
            }
            selectors.insert(nid.clone(), node_sels);
        }

        let order = topo_sort(&nodes, &preds, &succs, name)?;
        let ancestors_map = compute_ancestors(&order, &preds);

        Ok(Self {
            name: name.to_string(),
            nodes,
            terminal,
            order,
            selectors,
            predecessors: preds,
            successors: succs,
            ancestors_map,
        })
    }

    pub fn ancestors(&self, node: &str) -> BTreeSet<String> {
        self.ancestors_map.get(node).cloned().unwrap_or_default()
    }

    pub fn is_review(&self, node: &str) -> bool {
        self.nodes
            .get(node)
            .and_then(|n| n.get("review"))
            .is_some_and(Value::is_object)
    }

    pub fn subject(&self, node: &str) -> Option<&str> {
        self.nodes
            .get(node)?
            .get("review")?
            .get("subject")?
            .as_str()
    }

    pub fn filter_of(&self, node: &str) -> Option<&str> {
        self.nodes.get(node)?.get("review")?.get("filter")?.as_str()
    }

    pub fn lens_defs(&self, node: &str) -> Option<&serde_json::Map<String, Value>> {
        self.nodes.get(node)?.get("lenses")?.as_object()
    }

    pub fn kind(&self, node: &str) -> Option<&str> {
        self.nodes.get(node)?.get("kind")?.as_str()
    }

    pub fn node_output_types(&self, node: &str) -> BTreeMap<String, String> {
        let Some(ndef) = self.nodes.get(node) else {
            return BTreeMap::new();
        };
        let mut out = implicit_outputs(ndef);
        if let Some(explicit) = ndef.get("outputs").and_then(Value::as_object) {
            for (k, v) in explicit {
                if let Some(t) = v.as_str() {
                    out.insert(k.clone(), t.to_string());
                }
            }
        }
        out
    }

    pub fn selector_type(&self, sel: &Selector) -> String {
        match sel {
            Selector::Goal { .. } => "string".to_string(),
            Selector::Node { sub: Some(_), .. } | Selector::Deps { sub: Some(_), .. } => {
                "string".to_string()
            }
            Selector::Node {
                node,
                out,
                sub: None,
            }
            | Selector::Deps {
                node,
                out,
                sub: None,
            } => self
                .node_output_types(node)
                .get(out)
                .cloned()
                .unwrap_or_else(|| "string".to_string()),
        }
    }
}

pub fn implicit_outputs(ndef: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let kind = ndef.get("kind").and_then(Value::as_str).unwrap_or("");
    let is_rev = ndef.get("review").is_some_and(Value::is_object);
    match kind {
        "agent" if is_rev => {
            out.insert("decision".into(), "string".into());
            out.insert("summary".into(), "text".into());
            out.insert("findings".into(), "list".into());
        }
        "agent" => {
            out.insert("summary".into(), "text".into());
        }
        "human" => {
            out.insert("decision".into(), "string".into());
            out.insert("quote".into(), "text".into());
            out.insert("decided_by".into(), "string".into());
            out.insert("summary".into(), "text".into());
        }
        _ => {}
    }
    out
}

fn topo_sort(
    nodes: &BTreeMap<String, Value>,
    preds: &BTreeMap<String, BTreeSet<String>>,
    succs: &BTreeMap<String, BTreeSet<String>>,
    graph_name: &str,
) -> Result<Vec<String>, String> {
    let mut indeg: BTreeMap<String, usize> =
        preds.iter().map(|(k, v)| (k.clone(), v.len())).collect();
    let mut queue: VecDeque<String> = indeg
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(u) = queue.pop_front() {
        order.push(u.clone());
        if let Some(nexts) = succs.get(&u) {
            for v in nexts {
                if let Some(d) = indeg.get_mut(v) {
                    *d -= 1;
                    if *d == 0 {
                        queue.push_back(v.clone());
                    }
                }
            }
        }
    }
    if order.len() != nodes.len() {
        return Err(format!("graph {graph_name} contains a dependency cycle"));
    }
    Ok(order)
}

fn compute_ancestors(
    order: &[String],
    preds: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for nid in order {
        let mut anc = BTreeSet::new();
        if let Some(ps) = preds.get(nid) {
            for p in ps {
                anc.insert(p.clone());
                if let Some(p_anc) = map.get(p) {
                    anc.extend(p_anc.iter().cloned());
                }
            }
        }
        map.insert(nid.clone(), anc);
    }
    map
}

/// Validates `.zzzops/workflow.json` against policy instructions and prompt/op registries.
pub fn validate_workflow<F>(
    wf: &Value,
    policy: Option<&Value>,
    prompt_exists: F,
    known_ops: &[&str],
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut errors = Vec::new();
    if !find_floats(wf).is_empty() {
        errors.push("workflow must not contain floats or out-of-range integers".into());
    }
    let Some(root) = wf.as_object() else {
        return vec!["workflow must be a JSON object".into()];
    };
    if root.get("schema").and_then(Value::as_u64) != Some(WORKFLOW_SCHEMA) {
        errors.push(format!("workflow schema must be {WORKFLOW_SCHEMA}"));
    }
    let Some(graphs) = root.get("graphs").and_then(Value::as_object) else {
        errors.push("workflow.graphs must be an object".into());
        return errors;
    };
    if !graphs.contains_key("default") {
        errors.push("workflow.graphs.default is required".into());
    }
    for (gname, gdef) in graphs {
        validate_single_graph(gname, gdef, policy, &prompt_exists, known_ops, &mut errors);
    }
    errors
}

fn validate_single_graph<F>(
    gname: &str,
    gdef: &Value,
    policy: Option<&Value>,
    prompt_exists: &F,
    known_ops: &[&str],
    errors: &mut Vec<String>,
) where
    F: Fn(&str) -> bool,
{
    let graph = match Graph::build(gname, gdef) {
        Ok(g) => g,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    if graph.terminal.is_empty() {
        errors.push(format!("graph {gname}: terminal must be non-empty"));
    }
    for t in &graph.terminal {
        if !graph.nodes.contains_key(t) {
            errors.push(format!("graph {gname}: unknown terminal node {t:?}"));
        }
    }
    for (nid, ndef) in &graph.nodes {
        validate_node(
            gname,
            nid,
            ndef,
            &graph,
            policy,
            prompt_exists,
            known_ops,
            errors,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_node<F>(
    gname: &str,
    nid: &str,
    ndef: &Value,
    graph: &Graph,
    policy: Option<&Value>,
    prompt_exists: &F,
    known_ops: &[&str],
    errors: &mut Vec<String>,
) where
    F: Fn(&str) -> bool,
{
    if !node_id_re().is_match(nid) {
        errors.push(format!("graph {gname}: invalid node id {nid:?}"));
    }
    let kind = ndef.get("kind").and_then(Value::as_str).unwrap_or("");
    if !matches!(kind, "agent" | "human" | "op") {
        errors.push(format!("graph {gname}.{nid}: invalid kind {kind:?}"));
    }
    if matches!(kind, "agent" | "human") {
        match ndef.get("prompt").and_then(Value::as_str) {
            Some(p) if prompt_exists(p) => {}
            Some(p) => errors.push(format!("graph {gname}.{nid}: missing prompt file {p:?}")),
            None => errors.push(format!("graph {gname}.{nid}: prompt is required")),
        }
    }
    if kind == "op" {
        match ndef.get("op").and_then(Value::as_str) {
            Some(op) if known_ops.contains(&op) => {}
            Some(op) => errors.push(format!("graph {gname}.{nid}: unknown op {op:?}")),
            None => errors.push(format!("graph {gname}.{nid}: op name is required")),
        }
    }
    validate_node_outputs_and_lenses(gname, nid, ndef, graph, policy, prompt_exists, errors);
}

fn validate_node_outputs_and_lenses<F>(
    gname: &str,
    nid: &str,
    ndef: &Value,
    graph: &Graph,
    policy: Option<&Value>,
    prompt_exists: &F,
    errors: &mut Vec<String>,
) where
    F: Fn(&str) -> bool,
{
    if let Some(outs) = ndef.get("outputs").and_then(Value::as_object) {
        for (k, v) in outs {
            let t = v.as_str().unwrap_or("");
            if !OUTPUT_TYPES.contains(&t) {
                errors.push(format!(
                    "graph {gname}.{nid}.outputs.{k}: unknown type {t:?}"
                ));
            }
            let _ = KEYED_TYPES;
        }
    }
    if let Some(rev) = ndef.get("review").and_then(Value::as_object) {
        let Some(subj) = rev.get("subject").and_then(Value::as_str) else {
            errors.push(format!("graph {gname}.{nid}.review: subject is required"));
            return;
        };
        if !graph.nodes.contains_key(subj) {
            errors.push(format!(
                "graph {gname}.{nid}.review: unknown subject {subj:?}"
            ));
        }
    }
    if let Some(lenses) = ndef.get("lenses").and_then(Value::as_object) {
        for (lname, ldef) in lenses {
            if let Some(p) = ldef.get("prompt").and_then(Value::as_str) {
                if !prompt_exists(p) {
                    errors.push(format!(
                        "graph {gname}.{nid}.lenses.{lname}: missing prompt {p:?}"
                    ));
                }
            } else {
                errors.push(format!(
                    "graph {gname}.{nid}.lenses.{lname}: missing prompt"
                ));
            }
        }
    }
    if let Some(pol) = policy {
        if let Some(settings) = pol.get("settings") {
            if let Some(pol_keys) = ndef.get("policy").and_then(Value::as_array) {
                for pk in pol_keys.iter().filter_map(Value::as_str) {
                    if get_dotted(settings, pk).is_none() {
                        errors.push(format!(
                            "graph {gname}.{nid}: missing policy setting {pk:?}"
                        ));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::DEFAULT_TEMPLATES;

    #[test]
    fn default_workflow_parses_and_validates() {
        let wf_raw = DEFAULT_TEMPLATES
            .iter()
            .find(|t| t.rel_path == "workflow.json")
            .unwrap()
            .content;
        let pol_raw = DEFAULT_TEMPLATES
            .iter()
            .find(|t| t.rel_path == "POLICY.json")
            .unwrap()
            .content;
        let wf: Value = serde_json::from_str(wf_raw).unwrap();
        let pol: Value = serde_json::from_str(pol_raw).unwrap();
        let ops = &[
            "git.base",
            "checks.run",
            "git.integrate",
            "github.merge",
            "git.line_sync",
            "git.line_finish",
            "git.forward_prepare",
            "git.forward_finish",
        ];
        let errs = validate_workflow(
            &wf,
            Some(&pol),
            |p| {
                DEFAULT_TEMPLATES
                    .iter()
                    .any(|t| t.rel_path == format!("prompts/{p}"))
            },
            ops,
        );
        assert!(errs.is_empty(), "workflow validation errors: {errs:?}");
    }
}
