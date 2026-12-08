//! Engine capability registry and build provenance (SPEC §4.5, §3.9).

use std::collections::BTreeSet;

/// All supported v3.1.0+ and Software Factory v0.2.0 capabilities declared in compile-time static storage.
pub const CAPABILITIES: &[&str] = &[
    "blocked_findings",
    "check_receipts",
    "conditional_review_routes",
    "done_means",
    "factory_supervisor",
    "finding_follows",
    "insertable_release_targets",
    "lens_findings",
    "lenses",
    "local_memory",
    "merge_sync",
    "preserved_test_provenance",
    "quality_layer",
    "release_lines",
    "round_budget",
    "stability_guards",
    "test_cost",
];

pub fn supported_set() -> BTreeSet<&'static str> {
    CAPABILITIES.iter().copied().collect()
}

/// Capabilities implied by deprecated `settings.engine.min` version strings.
pub fn legacy_caps(min_version: &str) -> Option<&'static [&'static str]> {
    match min_version {
        "1.0.0" => Some(&[]),
        "1.1.0" => Some(&["lens_findings"]),
        "1.2.0" => Some(&["lens_findings", "finding_follows"]),
        "1.3.0" => Some(&["lens_findings", "finding_follows", "lenses"]),
        _ => None,
    }
}

/// Engine build string recorded in `--version`, `validate`, and `Engine:` trailers.
pub fn build_id() -> String {
    format!("{} rust-native", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_all_eleven_v31_capabilities() {
        let caps = supported_set();
        for expected in [
            "blocked_findings",
            "conditional_review_routes",
            "finding_follows",
            "insertable_release_targets",
            "lens_findings",
            "lenses",
            "merge_sync",
            "preserved_test_provenance",
            "release_lines",
            "round_budget",
            "test_cost",
            "check_receipts",
            "done_means",
            "factory_supervisor",
            "local_memory",
            "quality_layer",
            "stability_guards",
        ] {
            assert!(caps.contains(expected), "missing capability {expected}");
        }
    }

    #[test]
    fn legacy_caps_maps_known_versions() {
        assert_eq!(legacy_caps("1.0.0"), Some(&[][..]));
        assert_eq!(legacy_caps("1.3.0").unwrap().len(), 3);
        assert_eq!(legacy_caps("9.9.9"), None);
    }
}
