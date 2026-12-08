//! Changed-file scoped QualityLayer scanners (built-in Rust engines + optional external SARIF tools).

use crate::error::Result;
use crate::exec::{run_bounded_command, BoundedExecOpts};
use crate::quality::sarif::{is_within_root, parse_sarif, redact_secret, QualityFinding};
use crate::quality::QualityConfig;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

const MAX_FILES_PER_SCAN: usize = 2_000;
const MAX_FILE_BYTES: u64 = 1_048_576;
const CHAINED_CAST_PAT: &str = concat!("as ", "unknown ", "as ");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanKind {
    Secrets,
    Dependencies,
    Workflows,
    Code,
    Health,
    Review,
}

impl ScanKind {
    pub const ALL: [Self; 6] = [
        Self::Secrets,
        Self::Dependencies,
        Self::Workflows,
        Self::Code,
        Self::Health,
        Self::Review,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Secrets => "secrets",
            Self::Dependencies => "dependencies",
            Self::Workflows => "workflows",
            Self::Code => "code",
            Self::Health => "health",
            Self::Review => "review",
        }
    }

    pub const fn default_external_bin(self) -> &'static str {
        match self {
            Self::Secrets => "betterleaks",
            Self::Dependencies => "osv-scanner",
            Self::Workflows => "zizmor",
            Self::Code => "opengrep",
            Self::Health => "qlty",
            Self::Review => "openreview",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanState {
    Clean,
    Findings,
    NotNeeded,
    NotChecked,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotChecked {
    pub path: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub kind: ScanKind,
    pub scanner: String,
    pub name: String,
    pub version: String,
    pub state: ScanState,
    pub scanned: usize,
    pub findings: Vec<QualityFinding>,
    pub not_checked: Vec<NotChecked>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityReport {
    pub root: String,
    pub code_tree: String,
    pub changed_files: Vec<String>,
    pub scans: Vec<ScanResult>,
    pub total_findings: usize,
    pub blocking_findings: usize,
    pub all_checked: bool,
    pub passed: bool,
    pub elapsed_ms: u64,
}

/// Routes changed repository-relative paths to the scan kinds that apply.
pub fn scan_targets(paths: &[String]) -> BTreeMap<ScanKind, Vec<String>> {
    let mut map: BTreeMap<ScanKind, Vec<String>> = BTreeMap::new();
    for k in ScanKind::ALL {
        map.insert(k, Vec::new());
    }

    let mut seen = BTreeSet::new();
    for p in paths {
        let norm = p.trim().trim_start_matches("./").to_string();
        if norm.is_empty() || !seen.insert(norm.clone()) {
            continue;
        }
        if map[&ScanKind::Secrets].len() < MAX_FILES_PER_SCAN {
            map.get_mut(&ScanKind::Secrets).unwrap().push(norm.clone());
        }
        if map[&ScanKind::Review].len() < MAX_FILES_PER_SCAN {
            map.get_mut(&ScanKind::Review).unwrap().push(norm.clone());
        }
        if is_lockfile(&norm) {
            map.get_mut(&ScanKind::Dependencies)
                .unwrap()
                .push(norm.clone());
        }
        if is_workflow_file(&norm) {
            map.get_mut(&ScanKind::Workflows)
                .unwrap()
                .push(norm.clone());
        }
        if is_code_file(&norm) {
            map.get_mut(&ScanKind::Code).unwrap().push(norm.clone());
            map.get_mut(&ScanKind::Health).unwrap().push(norm);
        }
    }
    map
}

fn is_lockfile(path: &str) -> bool {
    let base = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    matches!(
        base,
        "Cargo.lock"
            | "bun.lock"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "deno.lock"
            | "uv.lock"
            | "poetry.lock"
            | "Pipfile.lock"
            | "go.mod"
            | "Gemfile.lock"
            | "composer.lock"
            | "pom.xml"
    ) || (base.starts_with("requirements") && base.ends_with(".txt"))
}

fn is_workflow_file(path: &str) -> bool {
    (path.starts_with(".github/workflows/") && (path.ends_with(".yml") || path.ends_with(".yaml")))
        || path == "action.yml"
        || path == "action.yaml"
        || path.ends_with("/action.yml")
        || path.ends_with("/action.yaml")
        || path == ".github/dependabot.yml"
}

fn is_code_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// Discovers an external scanner executable in `ZZZOPS_TOOL_HOME`, `~/.qualitylayer/tools`, or `PATH`.
pub fn discover_external_tool(bin: &str) -> Option<PathBuf> {
    if std::env::var("ZZZOPS_BUILTIN_SCANNERS_ONLY")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return None;
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(custom) = std::env::var("ZZZOPS_TOOL_HOME") {
        if !custom.trim().is_empty() {
            search_dirs.push(PathBuf::from(custom));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        search_dirs.push(PathBuf::from(home).join(".qualitylayer").join("tools"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        search_dirs.extend(std::env::split_paths(&path_var));
    }

    let exe_name = if cfg!(windows) {
        format!("{bin}.exe")
    } else {
        bin.to_string()
    };

    for dir in search_dirs {
        let direct = dir.join(&exe_name);
        if is_executable(&direct) {
            return Some(direct);
        }
        let nested = dir.join(bin).join(&exe_name);
        if is_executable(&nested) {
            return Some(nested);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Runs all enabled QualityLayer scans in parallel over `changed_files`.
pub fn run_quality_scan(
    root: &Path,
    code_tree: &str,
    changed_files: &[String],
    cfg: &QualityConfig,
) -> Result<QualityReport> {
    let total_start = Instant::now();
    if !cfg.enabled {
        let scans = ScanKind::ALL
            .iter()
            .map(|&kind| ScanResult {
                kind,
                scanner: kind.default_external_bin().into(),
                name: kind.as_str().into(),
                version: "off".into(),
                state: ScanState::Off,
                scanned: 0,
                findings: Vec::new(),
                not_checked: Vec::new(),
                elapsed_ms: 0,
            })
            .collect();
        return Ok(QualityReport {
            root: root.display().to_string(),
            code_tree: code_tree.to_string(),
            changed_files: changed_files.to_vec(),
            scans,
            total_findings: 0,
            blocking_findings: 0,
            all_checked: true,
            passed: true,
            elapsed_ms: 0,
        });
    }

    let targets = scan_targets(changed_files);
    let scans: Vec<ScanResult> = std::thread::scope(|scope| {
        let handles: Vec<_> = ScanKind::ALL
            .iter()
            .map(|&kind| {
                let files = targets.get(&kind).cloned().unwrap_or_default();
                scope.spawn(move || {
                    run_single_scan(kind, root, &files, cfg.max_findings, cfg.builtin_only)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("scanner worker panicked"))
            .collect()
    });

    let total_findings: usize = scans.iter().map(|s| s.findings.len()).sum();
    let blocking_findings: usize = scans
        .iter()
        .flat_map(|s| s.findings.iter())
        .filter(|f| f.blocking)
        .count();
    let all_checked = scans
        .iter()
        .all(|s| !matches!(s.state, ScanState::NotChecked));
    let blocking_ok = !cfg.fail_on_blocking || blocking_findings == 0;
    let checked_ok = !cfg.require_external_scanners || all_checked;

    Ok(QualityReport {
        root: root.display().to_string(),
        code_tree: code_tree.to_string(),
        changed_files: changed_files.to_vec(),
        scans,
        total_findings,
        blocking_findings,
        all_checked,
        passed: blocking_ok && checked_ok,
        elapsed_ms: total_start.elapsed().as_millis() as u64,
    })
}

fn run_single_scan(
    kind: ScanKind,
    root: &Path,
    files: &[String],
    max_findings: usize,
    builtin_only: bool,
) -> ScanResult {
    let start = Instant::now();
    if files.is_empty() {
        return ScanResult {
            kind,
            scanner: kind.default_external_bin().into(),
            name: kind.as_str().into(),
            version: "n/a".into(),
            state: ScanState::NotNeeded,
            scanned: 0,
            findings: Vec::new(),
            not_checked: Vec::new(),
            elapsed_ms: 0,
        };
    }

    let ext_bin = if builtin_only {
        None
    } else {
        discover_external_tool(kind.default_external_bin())
    };
    match kind {
        ScanKind::Secrets => {
            let mut res = run_builtin_secrets(root, files, max_findings, start);
            if let Some(bin) = ext_bin {
                if let Some(ext) = run_external_sarif(kind, &bin, root, files, max_findings, start)
                {
                    merge_external_into_builtin(&mut res, ext, max_findings);
                }
            }
            res
        }
        ScanKind::Health => {
            let mut res = run_builtin_health(root, files, max_findings, start);
            if let Some(bin) = ext_bin {
                if root.join(".qlty").exists() {
                    if let Some(ext) =
                        run_external_sarif(kind, &bin, root, files, max_findings, start)
                    {
                        merge_external_into_builtin(&mut res, ext, max_findings);
                    }
                }
            }
            res
        }
        ScanKind::Workflows => {
            let mut res = run_builtin_workflows(root, files, max_findings, start);
            if let Some(bin) = ext_bin {
                if let Some(ext) = run_external_sarif(kind, &bin, root, files, max_findings, start)
                {
                    merge_external_into_builtin(&mut res, ext, max_findings);
                }
            }
            res
        }
        ScanKind::Review => {
            run_openreview_gate(ext_bin.as_deref(), root, files, max_findings, start)
        }
        ScanKind::Dependencies | ScanKind::Code => {
            if let Some(bin) = ext_bin {
                if let Some(res) = run_external_sarif(kind, &bin, root, files, max_findings, start)
                {
                    return res;
                }
            }
            // Strict QualityLayer rule: missing external scanner is `not_checked`, NEVER `clean`.
            ScanResult {
                kind,
                scanner: kind.default_external_bin().into(),
                name: kind.default_external_bin().into(),
                version: "missing".into(),
                state: ScanState::NotChecked,
                scanned: 0,
                findings: Vec::new(),
                not_checked: vec![NotChecked {
                    path: None,
                    reason: format!("{} binary not installed", kind.default_external_bin()),
                }],
                elapsed_ms: start.elapsed().as_millis() as u64,
            }
        }
    }
}

fn run_openreview_gate(
    ext_bin: Option<&Path>,
    root: &Path,
    files: &[String],
    max_findings: usize,
    start: Instant,
) -> ScanResult {
    let Some(bin) = ext_bin else {
        return ScanResult {
            kind: ScanKind::Review,
            scanner: "openreview".into(),
            name: "openreview".into(),
            version: "missing".into(),
            state: ScanState::NotChecked,
            scanned: 0,
            findings: Vec::new(),
            not_checked: vec![NotChecked {
                path: None,
                reason: "openreview binary not installed".into(),
            }],
            elapsed_ms: start.elapsed().as_millis() as u64,
        };
    };

    let repo = std::env::var("OPENREVIEW_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let pr = std::env::var("OPENREVIEW_PR")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let (Some(repo), Some(pr)) = (repo, pr) else {
        return ScanResult {
            kind: ScanKind::Review,
            scanner: "openreview".into(),
            name: "openreview".into(),
            version: "installed".into(),
            state: ScanState::NotChecked,
            scanned: 0,
            findings: Vec::new(),
            not_checked: vec![NotChecked {
                path: None,
                reason: "openreview installed; set OPENREVIEW_REPO and OPENREVIEW_PR for PR-scoped review".into(),
            }],
            elapsed_ms: start.elapsed().as_millis() as u64,
        };
    };

    let opts = BoundedExecOpts {
        cwd: root.to_path_buf(),
        timeout_ms: 120_000,
        ..Default::default()
    };
    let bin_s = bin.to_string_lossy().into_owned();
    let args = ["review", "--repo", &repo, "--pr", &pr, "--dry-run"];
    match run_bounded_command(&bin_s, &args, &opts) {
        Ok(out) if !out.timed_out && out.exit_code == Some(0) => {
            let stdout_s = String::from_utf8_lossy(&out.stdout);
            let mut findings = Vec::new();
            for line in stdout_s.lines() {
                if findings.len() >= max_findings {
                    break;
                }
                let trimmed = line.trim();
                let low = trimmed.to_ascii_lowercase();
                if low.contains("[blocker]") || low.contains("blocker:") {
                    let seq = findings.len() + 1;
                    findings.push(QualityFinding {
                        id: format!("openreview:review:{seq}"),
                        scanner: "openreview".into(),
                        kind: "review".into(),
                        rule: "openreview.blocker".into(),
                        severity: "error".into(),
                        blocking: true,
                        message: trimmed.chars().take(240).collect(),
                        path: files.first().cloned().unwrap_or_default(),
                        line: 0,
                        end_line: 0,
                    });
                }
            }
            let state = if findings.is_empty() {
                ScanState::Clean
            } else {
                ScanState::Findings
            };
            ScanResult {
                kind: ScanKind::Review,
                scanner: "openreview".into(),
                name: "openreview".into(),
                version: "cli".into(),
                state,
                scanned: files.len(),
                findings,
                not_checked: Vec::new(),
                elapsed_ms: start.elapsed().as_millis() as u64,
            }
        }
        Ok(out) => ScanResult {
            kind: ScanKind::Review,
            scanner: "openreview".into(),
            name: "openreview".into(),
            version: "cli".into(),
            state: ScanState::NotChecked,
            scanned: 0,
            findings: Vec::new(),
            not_checked: vec![NotChecked {
                path: None,
                reason: if out.timed_out {
                    "openreview timed out after 120s".into()
                } else {
                    format!("openreview exited with {:?}", out.exit_code)
                },
            }],
            elapsed_ms: start.elapsed().as_millis() as u64,
        },
        Err(e) => ScanResult {
            kind: ScanKind::Review,
            scanner: "openreview".into(),
            name: "openreview".into(),
            version: "error".into(),
            state: ScanState::NotChecked,
            scanned: 0,
            findings: Vec::new(),
            not_checked: vec![NotChecked {
                path: None,
                reason: format!("openreview execution failed: {e}"),
            }],
            elapsed_ms: start.elapsed().as_millis() as u64,
        },
    }
}

fn merge_external_into_builtin(base: &mut ScanResult, ext: ScanResult, max_findings: usize) {
    if matches!(ext.state, ScanState::Findings) {
        let remaining = max_findings.saturating_sub(base.findings.len());
        base.findings
            .extend(ext.findings.into_iter().take(remaining));
        base.state = ScanState::Findings;
        base.scanner = format!("{}+{}", base.scanner, ext.scanner);
    }
    base.elapsed_ms = base.elapsed_ms.max(ext.elapsed_ms);
}

fn run_external_sarif(
    kind: ScanKind,
    bin: &Path,
    root: &Path,
    files: &[String],
    max_findings: usize,
    start: Instant,
) -> Option<ScanResult> {
    let bin_name = kind.default_external_bin();
    let timeout_ms = match kind {
        ScanKind::Secrets | ScanKind::Workflows | ScanKind::Health => 30_000,
        ScanKind::Dependencies => 60_000,
        ScanKind::Code | ScanKind::Review => 120_000,
    };

    let args: Vec<String> = match kind {
        ScanKind::Secrets => vec![
            "detect".into(),
            "--no-git".into(),
            "--source".into(),
            ".".into(),
            "--report-format".into(),
            "sarif".into(),
            "--report-path".into(),
            "-".into(),
            "--exit-code".into(),
            "0".into(),
        ],
        ScanKind::Dependencies => {
            let mut a = vec!["scan".into(), "--format".into(), "sarif".into()];
            for f in files {
                a.push("--lockfile".into());
                a.push(f.clone());
            }
            a
        }
        ScanKind::Workflows => {
            let mut a = vec!["--format".into(), "sarif".into()];
            a.extend(files.iter().cloned());
            a
        }
        ScanKind::Code => {
            let mut a = vec!["scan".into(), "--sarif".into()];
            a.extend(files.iter().cloned());
            a
        }
        ScanKind::Health => {
            let mut a = vec!["smells".into(), "--no-duplication".into(), "--sarif".into()];
            a.extend(files.iter().cloned());
            a
        }
        ScanKind::Review => return None,
    };

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let bin_str = bin.to_string_lossy().to_string();
    let opts = BoundedExecOpts {
        cwd: root.to_path_buf(),
        timeout_ms,
        ..Default::default()
    };

    let Ok(out) = run_bounded_command(&bin_str, &arg_refs, &opts) else {
        return None;
    };
    if out.timed_out || out.output_exceeded || out.stdout.is_empty() {
        return Some(ScanResult {
            kind,
            scanner: bin_name.into(),
            name: bin_name.into(),
            version: "external".into(),
            state: ScanState::NotChecked,
            scanned: 0,
            findings: Vec::new(),
            not_checked: vec![NotChecked {
                path: None,
                reason: if out.timed_out {
                    format!("{bin_name} exceeded {timeout_ms}ms timeout")
                } else {
                    format!("{bin_name} produced empty or oversized output")
                },
            }],
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
    }

    match parse_sarif(&out.stdout, bin_name, kind.as_str(), root, max_findings) {
        Ok((findings, _)) => Some(ScanResult {
            kind,
            scanner: bin_name.into(),
            name: bin_name.into(),
            version: "external".into(),
            state: if findings.is_empty() {
                ScanState::Clean
            } else {
                ScanState::Findings
            },
            scanned: files.len(),
            findings,
            not_checked: Vec::new(),
            elapsed_ms: start.elapsed().as_millis() as u64,
        }),
        Err(e) => Some(ScanResult {
            kind,
            scanner: bin_name.into(),
            name: bin_name.into(),
            version: "external".into(),
            state: ScanState::NotChecked,
            scanned: 0,
            findings: Vec::new(),
            not_checked: vec![NotChecked {
                path: None,
                reason: format!("{bin_name} SARIF parse failed: {e}"),
            }],
            elapsed_ms: start.elapsed().as_millis() as u64,
        }),
    }
}

struct SecretRule {
    id: &'static str,
    regex: Regex,
}

fn secret_rules() -> &'static [SecretRule] {
    static RULES: OnceLock<Vec<SecretRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            SecretRule {
                id: "aws-access-key",
                regex: Regex::new(r"AKIA[0-9A-Z]{16}").unwrap(),
            },
            SecretRule {
                id: "github-pat",
                regex: Regex::new(r"gh[pousr]_[A-Za-z0-9_]{36,}").unwrap(),
            },
            SecretRule {
                id: "stripe-live-key",
                regex: Regex::new(r"sk_live_[A-Za-z0-9]{16,}").unwrap(),
            },
            SecretRule {
                id: "llm-provider-key",
                regex: Regex::new(r"sk-(?:ant-|proj-)[A-Za-z0-9_-]{20,}").unwrap(),
            },
            SecretRule {
                id: "private-key-header",
                regex: Regex::new(r"-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----")
                    .unwrap(),
            },
            SecretRule {
                id: "hardcoded-credential-literal",
                regex: Regex::new(
                    r#"(?i)(?:api_key|secret_key|password|auth_token)\s*[:=]\s*["']([^"'\s]{12,})["']"#,
                )
                .unwrap(),
            },
        ]
    })
}

fn read_checked_text(root: &Path, rel: &str) -> std::result::Result<Option<String>, NotChecked> {
    let candidate = Path::new(rel);
    if !is_within_root(root, candidate) {
        return Err(NotChecked {
            path: Some(rel.to_string()),
            reason: "path escapes repository root".into(),
        });
    }
    let full = root.join(candidate);
    let Ok(meta) = std::fs::metadata(&full) else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(NotChecked {
            path: Some(rel.to_string()),
            reason: format!("file exceeds {MAX_FILE_BYTES} bytes"),
        });
    }
    let bytes = std::fs::read(&full).map_err(|e| NotChecked {
        path: Some(rel.to_string()),
        reason: format!("unreadable file: {e}"),
    })?;
    if bytes.contains(&0) {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn run_builtin_secrets(
    root: &Path,
    files: &[String],
    max_findings: usize,
    start: Instant,
) -> ScanResult {
    let mut findings = Vec::new();
    let mut not_checked = Vec::new();
    let mut scanned = 0usize;

    for rel in files {
        let text = match read_checked_text(root, rel) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(nc) => {
                not_checked.push(nc);
                continue;
            }
        };
        scanned += 1;
        for (idx, line) in text.lines().enumerate() {
            if findings.len() >= max_findings {
                break;
            }
            for rule in secret_rules() {
                if let Some(cap) = rule.regex.captures(line) {
                    let matched = cap
                        .get(1)
                        .or_else(|| cap.get(0))
                        .map(|m| m.as_str())
                        .unwrap_or("");
                    if rule.id == "hardcoded-credential-literal" && is_placeholder_value(matched) {
                        continue;
                    }
                    let seq = findings.len() + 1;
                    findings.push(QualityFinding {
                        id: format!("builtin-secrets:secrets:{seq}"),
                        scanner: "builtin-secrets".into(),
                        kind: "secrets".into(),
                        rule: rule.id.into(),
                        severity: "error".into(),
                        blocking: true,
                        message: format!(
                            "Potential secret ({}) detected: {}",
                            rule.id,
                            redact_secret(matched)
                        ),
                        path: rel.clone(),
                        line: (idx + 1) as u64,
                        end_line: (idx + 1) as u64,
                    });
                    break;
                }
            }
        }
    }

    let state = if !findings.is_empty() {
        ScanState::Findings
    } else if !not_checked.is_empty() && scanned == 0 {
        ScanState::NotChecked
    } else {
        ScanState::Clean
    };

    ScanResult {
        kind: ScanKind::Secrets,
        scanner: "builtin-secrets".into(),
        name: "Builtin Secrets".into(),
        version: "0.2.0".into(),
        state,
        scanned,
        findings,
        not_checked,
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

fn is_placeholder_value(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    ["todo", "example", "test", "dummy", "placeholder", "xxx"]
        .iter()
        .any(|p| lower.contains(p))
        || lower.contains("${")
        || lower.contains('<')
}

fn run_builtin_health(
    root: &Path,
    files: &[String],
    max_findings: usize,
    start: Instant,
) -> ScanResult {
    static EMPTY_CATCH_RE: OnceLock<Regex> = OnceLock::new();
    let empty_catch =
        EMPTY_CATCH_RE.get_or_init(|| Regex::new(r"catch\s*(?:\([^)]*\))?\s*\{\s*\}").unwrap());

    let mut findings = Vec::new();
    let mut not_checked = Vec::new();
    let mut scanned = 0usize;

    for rel in files {
        let text = match read_checked_text(root, rel) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(nc) => {
                not_checked.push(nc);
                continue;
            }
        };
        scanned += 1;

        let line_count = text.lines().count();
        if line_count > 1000 && findings.len() < max_findings {
            let seq = findings.len() + 1;
            findings.push(QualityFinding {
                id: format!("builtin-health:health:{seq}"),
                scanner: "builtin-health".into(),
                kind: "health".into(),
                rule: "oversized-file".into(),
                severity: "warning".into(),
                blocking: false,
                message: format!("File has {line_count} lines (> 1000 line threshold)"),
                path: rel.clone(),
                line: 1,
                end_line: line_count as u64,
            });
        }

        let mut brace_depth: i32 = 0;
        let mut reported_depth = false;
        let is_ts = rel.ends_with(".ts") || rel.ends_with(".tsx");

        for (idx, line) in text.lines().enumerate() {
            if findings.len() >= max_findings {
                break;
            }
            let trimmed = line.trim();
            if trimmed.starts_with("<<<<<<<") || trimmed.starts_with(">>>>>>>") {
                let seq = findings.len() + 1;
                findings.push(QualityFinding {
                    id: format!("builtin-health:health:{seq}"),
                    scanner: "builtin-health".into(),
                    kind: "health".into(),
                    rule: "merge-conflict-marker".into(),
                    severity: "error".into(),
                    blocking: true,
                    message: "Unresolved Git merge conflict marker".into(),
                    path: rel.clone(),
                    line: (idx + 1) as u64,
                    end_line: (idx + 1) as u64,
                });
            }
            if is_ts && line.contains(CHAINED_CAST_PAT) {
                let seq = findings.len() + 1;
                findings.push(QualityFinding {
                    id: format!("builtin-health:health:{seq}"),
                    scanner: "builtin-health".into(),
                    kind: "health".into(),
                    rule: "chained-type-assertion".into(),
                    severity: "warning".into(),
                    blocking: false,
                    message: "Chained unsafe type assertion".into(),
                    path: rel.clone(),
                    line: (idx + 1) as u64,
                    end_line: (idx + 1) as u64,
                });
            }
            if empty_catch.is_match(line) {
                let seq = findings.len() + 1;
                findings.push(QualityFinding {
                    id: format!("builtin-health:health:{seq}"),
                    scanner: "builtin-health".into(),
                    kind: "health".into(),
                    rule: "empty-catch".into(),
                    severity: "warning".into(),
                    blocking: false,
                    message: "Empty catch block swallows errors silently".into(),
                    path: rel.clone(),
                    line: (idx + 1) as u64,
                    end_line: (idx + 1) as u64,
                });
            }
            if !trimmed.starts_with("//") && !trimmed.starts_with('#') {
                for ch in trimmed.chars() {
                    if ch == '{' {
                        brace_depth += 1;
                        if brace_depth > 5 && !reported_depth && findings.len() < max_findings {
                            reported_depth = true;
                            let seq = findings.len() + 1;
                            findings.push(QualityFinding {
                                id: format!("builtin-health:health:{seq}"),
                                scanner: "builtin-health".into(),
                                kind: "health".into(),
                                rule: "deep-nesting".into(),
                                severity: "warning".into(),
                                blocking: false,
                                message: format!("Brace nesting depth {brace_depth} exceeds 5"),
                                path: rel.clone(),
                                line: (idx + 1) as u64,
                                end_line: (idx + 1) as u64,
                            });
                        }
                    } else if ch == '}' {
                        brace_depth = (brace_depth - 1).max(0);
                    }
                }
            }
        }
    }

    let state = if !findings.is_empty() {
        ScanState::Findings
    } else if !not_checked.is_empty() && scanned == 0 {
        ScanState::NotChecked
    } else {
        ScanState::Clean
    };

    ScanResult {
        kind: ScanKind::Health,
        scanner: "builtin-health".into(),
        name: "Builtin Code Health".into(),
        version: "0.2.0".into(),
        state,
        scanned,
        findings,
        not_checked,
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

fn run_builtin_workflows(
    root: &Path,
    files: &[String],
    max_findings: usize,
    start: Instant,
) -> ScanResult {
    static USES_RE: OnceLock<Regex> = OnceLock::new();
    static INJECT_RE: OnceLock<Regex> = OnceLock::new();
    let uses_re = USES_RE.get_or_init(|| Regex::new(r"uses:\s*([^\s#]+)").unwrap());
    let inject_re = INJECT_RE.get_or_init(|| {
        Regex::new(r"\$\{\{\s*github\.event\.(?:issue|pull_request|comment)\.(?:title|body)")
            .unwrap()
    });

    let mut findings = Vec::new();
    let mut not_checked = Vec::new();
    let mut scanned = 0usize;

    for rel in files {
        let text = match read_checked_text(root, rel) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(nc) => {
                not_checked.push(nc);
                continue;
            }
        };
        scanned += 1;
        let has_prt = text.contains("pull_request_target");
        let has_checkout = text.contains("actions/checkout");
        if has_prt && has_checkout && findings.len() < max_findings {
            let seq = findings.len() + 1;
            findings.push(QualityFinding {
                id: format!("builtin-workflows:workflows:{seq}"),
                scanner: "builtin-workflows".into(),
                kind: "workflows".into(),
                rule: "pull-request-target-checkout".into(),
                severity: "error".into(),
                blocking: true,
                message: "Workflow combines `pull_request_target` with `actions/checkout`".into(),
                path: rel.clone(),
                line: 1,
                end_line: 1,
            });
        }

        for (idx, line) in text.lines().enumerate() {
            if findings.len() >= max_findings {
                break;
            }
            if inject_re.is_match(line) {
                let seq = findings.len() + 1;
                findings.push(QualityFinding {
                    id: format!("builtin-workflows:workflows:{seq}"),
                    scanner: "builtin-workflows".into(),
                    kind: "workflows".into(),
                    rule: "script-injection".into(),
                    severity: "error".into(),
                    blocking: true,
                    message: "Untrusted GitHub event title/body interpolated in workflow run block"
                        .into(),
                    path: rel.clone(),
                    line: (idx + 1) as u64,
                    end_line: (idx + 1) as u64,
                });
            }
            if let Some(cap) = uses_re.captures(line) {
                let action_ref = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                if !action_ref.starts_with("./") {
                    if let Some((_, ver)) = action_ref.split_once('@') {
                        let pinned_sha =
                            ver.len() == 40 && ver.chars().all(|c| c.is_ascii_hexdigit());
                        if !pinned_sha {
                            let seq = findings.len() + 1;
                            findings.push(QualityFinding {
                                id: format!("builtin-workflows:workflows:{seq}"),
                                scanner: "builtin-workflows".into(),
                                kind: "workflows".into(),
                                rule: "unpinned-uses".into(),
                                severity: "warning".into(),
                                blocking: false,
                                message: format!(
                                    "Action `{action_ref}` is not pinned to a 40-char commit SHA"
                                ),
                                path: rel.clone(),
                                line: (idx + 1) as u64,
                                end_line: (idx + 1) as u64,
                            });
                        }
                    }
                }
            }
        }
    }

    let state = if !findings.is_empty() {
        ScanState::Findings
    } else if !not_checked.is_empty() && scanned == 0 {
        ScanState::NotChecked
    } else {
        ScanState::Clean
    };

    ScanResult {
        kind: ScanKind::Workflows,
        scanner: "builtin-workflows".into(),
        name: "Builtin Workflow Guard".into(),
        version: "0.2.0".into(),
        state,
        scanned,
        findings,
        not_checked,
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn routes_changed_paths_accurately() {
        let paths = vec![
            "Cargo.lock".into(),
            ".github/workflows/ci.yml".into(),
            "src/main.rs".into(),
            "README.md".into(),
        ];
        let map = scan_targets(&paths);
        assert_eq!(map[&ScanKind::Secrets].len(), 4);
        assert_eq!(map[&ScanKind::Dependencies], vec!["Cargo.lock"]);
        assert_eq!(map[&ScanKind::Workflows], vec![".github/workflows/ci.yml"]);
        assert_eq!(map[&ScanKind::Code], vec!["src/main.rs"]);
        assert_eq!(map[&ScanKind::Health], vec!["src/main.rs"]);
    }

    #[test]
    fn builtin_scanners_detect_redacted_secrets_conflicts_and_workflow_risks() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();

        let fake_aws = format!("AKIA{}", "IOSFODNN7EXAMPLE");
        std::fs::write(
            root.join("src/bad.ts"),
            format!(
                "const key = \"{fake_aws}\";\n<<<<<<< HEAD\nconst x = 1 {CHAINED_CAST_PAT}string;\n"
            ),
        )
        .unwrap();
        std::fs::write(
            root.join(".github/workflows/pr.yml"),
            "on: pull_request_target\njobs:\n  t:\n    steps:\n      - uses: actions/checkout@v4\n",
        )
        .unwrap();
        std::fs::write(root.join("Cargo.lock"), "# lock\n").unwrap();

        let files = vec![
            "src/bad.ts".into(),
            ".github/workflows/pr.yml".into(),
            "Cargo.lock".into(),
        ];
        let cfg = QualityConfig {
            builtin_only: true,
            ..Default::default()
        };
        let report = run_quality_scan(root, "tree1", &files, &cfg).unwrap();
        assert!(!report.passed);
        assert!(report.blocking_findings >= 3);

        let secret_scan = report
            .scans
            .iter()
            .find(|s| s.kind == ScanKind::Secrets)
            .unwrap();
        assert_eq!(secret_scan.state, ScanState::Findings);
        assert!(!secret_scan.findings[0].message.contains(&fake_aws));
        assert!(secret_scan.findings[0].message.contains("AKIA***LE"));

        let dep_scan = report
            .scans
            .iter()
            .find(|s| s.kind == ScanKind::Dependencies)
            .unwrap();
        assert_eq!(dep_scan.state, ScanState::NotChecked);
    }
}
