//! Git-native state loading, batched object/ref reads, CAS writes, `--policy-ref`, and prompt caching.

use crate::canon::{goal_bytes, hash_bytes, reject_floats, ZERO_OID};
use crate::capabilities::build_id;
use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::atomic_write;
use crate::git::batch::cat_file_batch;
use crate::git::leases::{lease_ref, parse_lease_commit, Lease};
use crate::git::runner::Git;
use crate::schema::policy::{missing_capabilities, validate_policy};
use crate::schema::workflow::validate_workflow;
use crate::schema::DOC_LIMIT;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Loaded repository policy, workflow, goals, leases, and integration metadata.
#[derive(Debug, Clone)]
pub struct RepoState {
    pub repo_root: std::path::PathBuf,
    pub remote: Option<String>,
    pub integration_branch: String,
    pub integration_tip: String,
    pub policy: Value,
    pub workflow: Value,
    pub prompts: BTreeMap<String, String>,
    pub prompt_hashes: BTreeMap<String, String>,
    pub policy_branches: Vec<String>,
    pub goals: BTreeMap<u64, Value>,
    pub goal_tips: BTreeMap<u64, String>,
    pub leases: BTreeMap<(u64, String), Lease>,
    pub invalid_goals: BTreeMap<u64, String>,
    pub preview_ref: Option<String>,
    pub offline: bool,
}

#[derive(Debug, Clone)]
struct LocalRefEntry {
    oid: String,
    committer_ts: i64,
}

pub fn goal_ref(ns: &str, id: u64) -> String {
    format!("refs/heads/{ns}/goal/g{id}")
}

pub fn work_ref(ns: &str, id: u64) -> String {
    format!("refs/heads/{ns}/work/g{id}")
}

pub fn stack_ref(ns: &str, id: u64) -> String {
    format!("refs/heads/{ns}/stack/g{id}")
}

/// Returns true when remote network fetches should be skipped.
pub fn is_offline(offline_flag: bool) -> bool {
    offline_flag
        || std::env::var("ZZZOPS_OFFLINE").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Resolves remote name (defaults to `origin` if configured).
pub fn resolve_remote(git: &Git, requested: Option<&str>) -> Result<Option<String>> {
    if let Some(r) = requested {
        if git.has_remote(r)? {
            return Ok(Some(r.to_string()));
        }
        return Err(Refused::new(
            ErrorCode::Remote,
            format!("remote {r:?} not configured"),
        ));
    }
    if git.has_remote("origin")? {
        return Ok(Some("origin".to_string()));
    }
    Ok(None)
}

/// Loads policy, workflow, prompts, goals, and leases from local/remote Git state.
pub fn load_state(
    git: &Git,
    remote_opt: Option<&str>,
    integration_opt: Option<&str>,
    policy_ref_opt: Option<&str>,
    known_ops: &[&str],
) -> Result<RepoState> {
    load_state_with_opts(
        git,
        remote_opt,
        integration_opt,
        policy_ref_opt,
        known_ops,
        false,
    )
}

/// Loads repository state with explicit `--offline` network control and batched Git I/O.
pub fn load_state_with_opts(
    git: &Git,
    remote_opt: Option<&str>,
    integration_opt: Option<&str>,
    policy_ref_opt: Option<&str>,
    known_ops: &[&str],
    offline_flag: bool,
) -> Result<RepoState> {
    let offline = is_offline(offline_flag);
    let remote = resolve_remote(git, remote_opt)?;
    let base_branch = integration_opt.unwrap_or("main");

    let (local_refs, remote_policy_branches) =
        sync_refs(git, remote.as_deref(), base_branch, offline)?;

    let (
        _policy_from_branch,
        integration_branch,
        integration_tip,
        policy,
        workflow,
        prompts,
        prompt_hashes,
    ) = load_policy_and_workflow(
        git,
        remote.as_deref(),
        integration_opt,
        policy_ref_opt,
        known_ops,
        &local_refs,
        offline,
    )?;

    let policy_branches = list_policy_branches(
        &git.namespace,
        &local_refs,
        &remote_policy_branches,
        policy_ref_opt,
    );
    let (goals, goal_tips, invalid_goals, leases) = load_goals_and_leases_batch(git, &local_refs)?;

    Ok(RepoState {
        repo_root: git.repo_root.clone(),
        remote,
        integration_branch,
        integration_tip,
        policy,
        workflow,
        prompts,
        prompt_hashes,
        policy_branches,
        goals,
        goal_tips,
        leases,
        invalid_goals,
        preview_ref: policy_ref_opt.map(String::from),
        offline,
    })
}

fn read_local_refs(git: &Git, remote: Option<&str>) -> Result<BTreeMap<String, LocalRefEntry>> {
    let ns = &git.namespace;
    let ns_prefix = format!("refs/heads/{ns}/");
    let mut args = vec![
        "for-each-ref",
        "--format=%(objectname)\t%(committerdate:unix)\t%(refname)",
        &ns_prefix,
    ];
    let remote_prefix;
    if let Some(r) = remote {
        remote_prefix = format!("refs/remotes/{r}/");
        args.push(&remote_prefix);
    }

    let out = git.run(&args)?;
    let mut map = BTreeMap::new();
    if out.rc != 0 {
        return Ok(map);
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(oid) = parts.next() else { continue };
        let Some(ts_str) = parts.next() else { continue };
        let Some(rname) = parts.next() else { continue };
        let committer_ts = ts_str.trim().parse::<i64>().unwrap_or(0);
        map.insert(
            rname.trim().to_string(),
            LocalRefEntry {
                oid: oid.trim().to_string(),
                committer_ts,
            },
        );
    }
    Ok(map)
}

fn sync_refs(
    git: &Git,
    remote: Option<&str>,
    base_branch: &str,
    offline: bool,
) -> Result<(BTreeMap<String, LocalRefEntry>, BTreeSet<String>)> {
    let mut local_refs = read_local_refs(git, remote)?;
    let mut remote_policy_branches = BTreeSet::new();

    if offline {
        return Ok((local_refs, remote_policy_branches));
    }
    let Some(r) = remote else {
        return Ok((local_refs, remote_policy_branches));
    };

    let ns = &git.namespace;
    let ls_out = git.run(&[
        "ls-remote",
        "--refs",
        r,
        &format!("refs/heads/{base_branch}"),
        &format!("refs/heads/{ns}/*"),
    ])?;
    if ls_out.rc != 0 {
        return Ok((local_refs, remote_policy_branches));
    }

    let mut remote_refs = BTreeMap::new();
    for line in String::from_utf8_lossy(&ls_out.stdout).lines() {
        if let Some((oid, rname)) = line.split_once('\t') {
            remote_refs.insert(rname.trim().to_string(), oid.trim().to_string());
        }
    }

    let policy_prefix = format!("refs/heads/{ns}/policy/");
    let goal_prefix = format!("refs/heads/{ns}/goal/g");
    let lease_prefix = format!("refs/heads/{ns}/lease/");

    for rname in remote_refs.keys() {
        if rname.starts_with(&policy_prefix) {
            remote_policy_branches.insert(rname.trim_start_matches("refs/heads/").to_string());
        }
    }

    // Prune local goal/lease refs that no longer exist on the remote.
    let mut mutated_local = false;
    for (rname, entry) in &local_refs {
        if (rname.starts_with(&goal_prefix) || rname.starts_with(&lease_prefix))
            && !remote_refs.contains_key(rname)
        {
            let _ = git.run(&["update-ref", "-d", rname, &entry.oid]);
            mutated_local = true;
        }
    }

    let mut fetch_refspecs = Vec::new();
    let base_remote_key = format!("refs/heads/{base_branch}");
    if let Some(roid) = remote_refs.get(&base_remote_key) {
        let tracking_key = format!("refs/remotes/{r}/{base_branch}");
        if local_refs.get(&tracking_key).map(|e| &e.oid) != Some(roid) {
            fetch_refspecs.push(format!("{base_remote_key}:{tracking_key}"));
        }
    }

    for (rname, roid) in &remote_refs {
        if (rname.starts_with(&goal_prefix) || rname.starts_with(&lease_prefix))
            && local_refs.get(rname).map(|e| &e.oid) != Some(roid)
        {
            fetch_refspecs.push(format!("+{rname}:{rname}"));
        }
    }

    if !fetch_refspecs.is_empty() {
        let mut args: Vec<&str> = vec!["fetch", "--quiet", "--no-tags", r];
        for spec in &fetch_refspecs {
            args.push(spec.as_str());
        }
        let _ = git.run(&args);
        mutated_local = true;
    }

    if mutated_local {
        local_refs = read_local_refs(git, remote)?;
    }

    Ok((local_refs, remote_policy_branches))
}

#[allow(clippy::type_complexity)]
#[allow(clippy::too_many_arguments)]
fn load_policy_and_workflow(
    git: &Git,
    remote: Option<&str>,
    integration_opt: Option<&str>,
    policy_ref_opt: Option<&str>,
    known_ops: &[&str],
    local_refs: &BTreeMap<String, LocalRefEntry>,
    offline: bool,
) -> Result<(
    bool,
    String,
    String,
    Value,
    Value,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
)> {
    let base_branch = integration_opt.unwrap_or("main").to_string();
    let base_rev = resolve_integration_rev(git, remote, &base_branch, local_refs)?;
    let target_rev = if let Some(pref) = policy_ref_opt {
        resolve_policy_rev(git, remote, pref, offline)?
    } else {
        base_rev.clone()
    };

    let specs = vec![
        format!("{target_rev}:.zzzops/POLICY.json"),
        format!("{target_rev}:.zzzops/workflow.json"),
    ];
    let mut objs = cat_file_batch(git, &specs)?;
    let wf_obj = objs.pop().flatten();
    let pol_obj = objs.pop().flatten();

    let disk_policy = git.repo_root.join(".zzzops").join("POLICY.json");
    let use_disk = pol_obj.is_none() && policy_ref_opt.is_none() && disk_policy.is_file();

    let policy_bytes = if use_disk {
        std::fs::read(&disk_policy).map_err(|e| {
            Refused::new(
                ErrorCode::PolicyInvalid,
                format!("failed reading .zzzops/POLICY.json: {e}"),
            )
        })?
    } else {
        pol_obj
            .ok_or_else(|| {
                Refused::new(
                    ErrorCode::NotBootstrapped,
                    "repository is not bootstrapped: missing .zzzops/POLICY.json",
                )
                .with_hint("Run `zzzzops bootstrap --commit` to initialize .zzzops/")
            })?
            .data
    };
    let policy: Value = serde_json::from_slice(&policy_bytes).map_err(|e| {
        Refused::new(
            ErrorCode::PolicyInvalid,
            format!("invalid .zzzops/POLICY.json: {e}"),
        )
    })?;
    if policy.get("schema_version").and_then(Value::as_u64) == Some(1) {
        return Err(Refused::new(
            ErrorCode::LegacyPolicy,
            "legacy schema_version 1 POLICY.json detected",
        ));
    }
    let pol_errs = validate_policy(&policy);
    if !pol_errs.is_empty() {
        return Err(Refused::new(ErrorCode::PolicyInvalid, pol_errs.join("; ")));
    }
    let missing_caps = missing_capabilities(&policy["settings"])
        .map_err(|e| Refused::new(ErrorCode::PolicyInvalid, e))?;
    if !missing_caps.is_empty() {
        return Err(Refused::new(
            ErrorCode::EngineTooOld,
            format!(
                "engine missing required capabilities: {}",
                missing_caps.join(", ")
            ),
        )
        .with_details(serde_json::json!({"missing": missing_caps})));
    }

    let mut configured_branch = policy["settings"]["integration_branch"]
        .as_str()
        .unwrap_or("main")
        .to_string();
    if let Some(req) = integration_opt {
        if req != configured_branch {
            let configured_exists = local_refs
                .contains_key(&format!("refs/heads/{configured_branch}"))
                || remote.is_some_and(|r| {
                    local_refs.contains_key(&format!("refs/remotes/{r}/{configured_branch}"))
                });
            if configured_exists {
                return Err(Refused::new(
                    ErrorCode::WrongIntegrationBranch,
                    format!(
                        "integration branch {req:?} does not match policy {configured_branch:?}"
                    ),
                ));
            }
            configured_branch = req.to_string();
        }
    }

    let wf_bytes = if use_disk {
        let disk_wf = git.repo_root.join(".zzzops").join("workflow.json");
        std::fs::read(&disk_wf)
            .map_err(|_| Refused::new(ErrorCode::PolicyInvalid, "missing .zzzops/workflow.json"))?
    } else {
        wf_obj
            .ok_or_else(|| Refused::new(ErrorCode::PolicyInvalid, "missing .zzzops/workflow.json"))?
            .data
    };
    let workflow: Value = serde_json::from_slice(&wf_bytes).map_err(|e| {
        Refused::new(
            ErrorCode::PolicyInvalid,
            format!("invalid .zzzops/workflow.json: {e}"),
        )
    })?;

    let (prompts, prompt_hashes) = if use_disk {
        load_prompts_from_disk(&git.repo_root)?
    } else {
        load_prompts_from_rev(git, &target_rev)?
    };
    let wf_errs = validate_workflow(
        &workflow,
        Some(&policy),
        |p| prompts.contains_key(p),
        known_ops,
    );
    if !wf_errs.is_empty() {
        return Err(Refused::new(ErrorCode::PolicyInvalid, wf_errs.join("; ")));
    }

    Ok((
        policy_ref_opt.is_some(),
        configured_branch,
        base_rev,
        policy,
        workflow,
        prompts,
        prompt_hashes,
    ))
}

fn resolve_integration_rev(
    git: &Git,
    remote: Option<&str>,
    branch: &str,
    local_refs: &BTreeMap<String, LocalRefEntry>,
) -> Result<String> {
    if let Some(r) = remote {
        let remote_ref = format!("refs/remotes/{r}/{branch}");
        if let Some(entry) = local_refs.get(&remote_ref) {
            return Ok(entry.oid.clone());
        }
        if let Some(oid) = git.rev_parse_opt(&remote_ref)? {
            return Ok(oid);
        }
    }
    git.rev_parse_opt(&format!("refs/heads/{branch}"))?
        .or_else(|| git.rev_parse_opt("HEAD").ok().flatten())
        .ok_or_else(|| {
            Refused::new(
                ErrorCode::NotBootstrapped,
                format!("integration branch {branch:?} not found"),
            )
        })
}

fn resolve_policy_rev(
    git: &Git,
    remote: Option<&str>,
    pref: &str,
    offline: bool,
) -> Result<String> {
    let ns = &git.namespace;
    let candidates = [
        pref.to_string(),
        format!("refs/heads/{ns}/policy/{pref}"),
        format!("refs/heads/{pref}"),
    ];
    for c in &candidates {
        if let Some(oid) = git.rev_parse_opt(c)? {
            return Ok(oid);
        }
    }
    if !offline {
        if let Some(r) = remote {
            for suffix in [format!("{ns}/policy/{pref}"), pref.to_string()] {
                let refspec = format!("refs/heads/{suffix}:refs/remotes/{r}/{suffix}");
                let _ = git.run(&["fetch", "--quiet", r, &refspec]);
                if let Some(oid) = git.rev_parse_opt(&format!("refs/remotes/{r}/{suffix}"))? {
                    return Ok(oid);
                }
            }
        }
    }
    Err(Refused::new(
        ErrorCode::NotFound,
        format!("--policy-ref {pref:?} not found"),
    ))
}

fn load_prompts_from_rev(
    git: &Git,
    rev: &str,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let cacheable = !rev.is_empty() && rev.chars().all(|c| c.is_ascii_hexdigit());
    let cache_dir = git.repo_root.join(".zzzops").join("cache");
    let cache_path = cache_dir.join(format!("prompts-{rev}.json"));

    if cacheable && cache_path.is_file() {
        if let Ok(bytes) = std::fs::read(&cache_path) {
            if let Ok(cached) = serde_json::from_slice::<Value>(&bytes) {
                if cached.get("rev").and_then(Value::as_str) == Some(rev) {
                    if let (Some(p_obj), Some(h_obj)) = (
                        cached.get("prompts").and_then(Value::as_object),
                        cached.get("hashes").and_then(Value::as_object),
                    ) {
                        let mut prompts = BTreeMap::new();
                        let mut hashes = BTreeMap::new();
                        let mut ok = true;
                        for (k, v) in p_obj {
                            if let Some(s) = v.as_str() {
                                prompts.insert(k.clone(), s.to_string());
                            } else {
                                ok = false;
                            }
                        }
                        for (k, v) in h_obj {
                            if let Some(s) = v.as_str() {
                                hashes.insert(k.clone(), s.to_string());
                            } else {
                                ok = false;
                            }
                        }
                        if ok {
                            return Ok((prompts, hashes));
                        }
                    }
                }
            }
        }
    }

    let out = git.run(&["ls-tree", "-r", "--name-only", rev, ".zzzops/prompts"])?;
    let mut prompts = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    if out.rc != 0 {
        return Ok((prompts, hashes));
    }

    let mut items: Vec<(String, String)> = Vec::new();
    let mut specs: Vec<String> = Vec::new();
    for path in String::from_utf8_lossy(&out.stdout).lines() {
        let trimmed = path.trim();
        if let Some(name) = trimmed.strip_prefix(".zzzops/prompts/") {
            items.push((name.to_string(), trimmed.to_string()));
            specs.push(format!("{rev}:{trimmed}"));
        }
    }

    let objs = cat_file_batch(git, &specs)?;
    for ((name, _), obj_opt) in items.into_iter().zip(objs) {
        if let Some(obj) = obj_opt {
            hashes.insert(name.clone(), format!("v1:sha256:{}", hash_bytes(&obj.data)));
            prompts.insert(name, String::from_utf8_lossy(&obj.data).to_string());
        }
    }

    if cacheable && !prompts.is_empty() {
        let payload = json!({
            "rev": rev,
            "prompts": prompts,
            "hashes": hashes,
        });
        if let Ok(encoded) = serde_json::to_vec(&payload) {
            let cache_ignore = cache_dir.join(".gitignore");
            if !cache_ignore.exists() {
                let _ = atomic_write(&cache_ignore, b"*\n");
            }
            let _ = atomic_write(&cache_path, &encoded);
        }
    }

    Ok((prompts, hashes))
}

fn load_prompts_from_disk(
    repo_root: &std::path::Path,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let dir = repo_root.join(".zzzops").join("prompts");
    let mut prompts = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok((prompts, hashes));
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Ok(data) = std::fs::read(&path) {
            hashes.insert(name.to_string(), format!("v1:sha256:{}", hash_bytes(&data)));
            prompts.insert(name.to_string(), String::from_utf8_lossy(&data).to_string());
        }
    }
    Ok((prompts, hashes))
}

fn list_policy_branches(
    ns: &str,
    local_refs: &BTreeMap<String, LocalRefEntry>,
    remote_policy_branches: &BTreeSet<String>,
    preview_ref: Option<&str>,
) -> Vec<String> {
    let prefix = format!("refs/heads/{ns}/policy/");
    let mut found = remote_policy_branches.clone();
    for rname in local_refs.keys() {
        if rname.starts_with(&prefix) {
            found.insert(rname.trim_start_matches("refs/heads/").to_string());
        }
    }
    if let Some(pref) = preview_ref {
        found.retain(|b| b != pref && !b.ends_with(&format!("/{pref}")));
    }
    found.into_iter().collect()
}

#[allow(clippy::type_complexity)]
fn load_goals_and_leases_batch(
    git: &Git,
    local_refs: &BTreeMap<String, LocalRefEntry>,
) -> Result<(
    BTreeMap<u64, Value>,
    BTreeMap<u64, String>,
    BTreeMap<u64, String>,
    BTreeMap<(u64, String), Lease>,
)> {
    let ns = &git.namespace;
    let goal_prefix = format!("refs/heads/{ns}/goal/g");
    let lease_prefix = format!("refs/heads/{ns}/lease/");

    let mut goal_refs: Vec<(u64, String)> = Vec::new();
    let mut lease_refs: Vec<(String, i64)> = Vec::new();

    for (rname, entry) in local_refs {
        if let Some(id_str) = rname.strip_prefix(&goal_prefix) {
            if let Ok(gid) = id_str.parse::<u64>() {
                goal_refs.push((gid, entry.oid.clone()));
            }
        } else if rname.starts_with(&lease_prefix) {
            lease_refs.push((entry.oid.clone(), entry.committer_ts));
        }
    }

    let mut specs = Vec::with_capacity(goal_refs.len() + lease_refs.len());
    for (_, oid) in &goal_refs {
        specs.push(format!("{oid}:goal.json"));
    }
    for (oid, _) in &lease_refs {
        specs.push(oid.clone());
    }

    let objs = cat_file_batch(git, &specs)?;
    let (goal_objs, lease_objs) = objs.split_at(goal_refs.len());

    let mut goals = BTreeMap::new();
    let mut tips = BTreeMap::new();
    let mut invalid = BTreeMap::new();

    for ((gid, oid), obj_opt) in goal_refs.into_iter().zip(goal_objs) {
        tips.insert(gid, oid);
        match obj_opt {
            Some(obj) => match serde_json::from_slice::<Value>(&obj.data) {
                Ok(doc) => {
                    goals.insert(gid, doc);
                }
                Err(e) => {
                    invalid.insert(gid, format!("invalid goal.json: {e}"));
                }
            },
            None => {
                invalid.insert(gid, "missing goal.json on goal ref".into());
            }
        }
    }

    let mut leases = BTreeMap::new();
    for ((oid, last_active), obj_opt) in lease_refs.into_iter().zip(lease_objs) {
        if let Some(obj) = obj_opt {
            let msg = extract_commit_message(&obj.data);
            if let Some(lease) = parse_lease_commit(&msg, &oid, last_active, Some(last_active)) {
                leases.insert((lease.goal, lease.node.clone()), lease);
            }
        }
    }

    Ok((goals, tips, invalid, leases))
}

pub fn extract_commit_message(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    if let Some((_, body)) = text.split_once("\n\n") {
        body.to_string()
    } else {
        String::new()
    }
}

/// Atomically writes `new_doc` to `refs/heads/<ns>/goal/g<id>` using CAS (`--force-with-lease`).
pub fn write_goal_cas(
    git: &Git,
    remote: Option<&str>,
    goal_id: u64,
    old_tip: Option<&str>,
    new_doc: &Value,
    verb: &str,
    outcome: &str,
) -> Result<String> {
    reject_floats(new_doc, "goal.json")?;
    let bytes = goal_bytes(new_doc);
    if bytes.len() > DOC_LIMIT {
        return Err(Refused::new(
            ErrorCode::TooLarge,
            format!(
                "goal.json ({} bytes) exceeds limit of {DOC_LIMIT} bytes",
                bytes.len()
            ),
        ));
    }
    let blob = git.hash_blob(&bytes)?;
    let tree = git.mktree_single("goal.json", &blob)?;
    let state = new_doc["state"].as_str().unwrap_or("open");
    let msg = format!(
        "zzzops {verb} G{goal_id}\n\n\
         Outcome: {outcome}\n\
         State: {state}\n\
         Engine: {}\n",
        build_id()
    );
    let new_tip = git.commit_tree(&tree, old_tip, &msg)?;
    let rname = goal_ref(&git.namespace, goal_id);
    let lease_old = old_tip.unwrap_or(ZERO_OID);
    if let Some(r) = remote {
        git.push_cas(r, &[(&rname, &new_tip, lease_old)])?;
    }
    git.update_ref_cas(&rname, &new_tip, old_tip)?;
    Ok(new_tip)
}

/// Atomically writes a lease commit to `refs/heads/<ns>/lease/g<id>/<node>`.
pub fn write_lease_cas(
    git: &Git,
    remote: Option<&str>,
    goal_id: u64,
    node: &str,
    old_tip: Option<&str>,
    message: &str,
) -> Result<String> {
    let new_tip = git.commit_tree(crate::canon::EMPTY_TREE_OID, old_tip, message)?;
    let rname = lease_ref(&git.namespace, goal_id, node);
    let lease_old = old_tip.unwrap_or(ZERO_OID);
    if let Some(r) = remote {
        git.push_cas(r, &[(&rname, &new_tip, lease_old)])?;
    }
    git.update_ref_cas(&rname, &new_tip, old_tip)?;
    Ok(new_tip)
}

/// Deletes a lease ref atomically when finishing a phase.
pub fn delete_lease_cas(
    git: &Git,
    remote: Option<&str>,
    goal_id: u64,
    node: &str,
    old_tip: &str,
) -> Result<()> {
    let rname = lease_ref(&git.namespace, goal_id, node);
    if let Some(r) = remote {
        git.push_cas(r, &[(&rname, ZERO_OID, old_tip)])?;
    }
    let out = git.run(&["update-ref", "-d", &rname, old_tip])?;
    if out.rc != 0 {
        return Err(EngineError(format!("failed deleting lease {rname}: {}", out.stderr)).into());
    }
    Ok(())
}

/// Finds goals matching an idempotent `request_key`.
pub fn find_request_key(goals: &BTreeMap<u64, Value>, key: &str) -> Vec<u64> {
    goals
        .iter()
        .filter(|(_, doc)| doc.get("request_key").and_then(Value::as_str) == Some(key))
        .map(|(gid, _)| *gid)
        .collect()
}
