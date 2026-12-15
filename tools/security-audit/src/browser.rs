//! Run the browser's own deterministic regression tests, without starting a GUI.
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{path::Path, process::Command};

// Use full names and verify every result. A Cargo filter matching zero tests
// exits successfully, so a removed or renamed guard must be reported separately.
pub const CHECKS: &[&str] = &[
    "platform::network::config::tests::tls_verification_is_enabled_by_default",
    "platform::network::core::tests::session_requests_bypass_cache_and_disabling_cookies_clears_the_session",
    "platform::network::cookie_store::tests::sessions_do_not_cross_origins_or_accept_invalid_secure_cookies",
    "platform::network::cookie_store::tests::sessions_respect_paths_and_replacement_and_expiry",
    "platform::network::core::tests::redirect_never_escalates_scheme_to_file",
    "platform::network::core::tests::redirect_never_escalates_scheme_to_resource",
    "platform::network::core::tests::redirect_strips_credentials_only_when_origin_changes",
    "platform::network::core::tests::decode_content_rejects_decompression_bomb",
    "platform::network::cache::tests::no_store_responses_are_not_cached",
    "platform::network::cache::tests::same_url_cache_entry_requires_matching_request_headers",
    "platform::io::tests::from_root_rejects_absolute_and_parent_paths",
    #[cfg(unix)]
    "platform::io::tests::rejects_symlink_escaping_root",
    "engine::origin::tests::non_default_ports_make_distinct_origins",
    "engine::origin::tests::scheme_and_host_differences_break_origin_equality",
    "engine::origin::tests::opaque_origins_never_compare_equal",
    "engine::permissions::tests::inherit_never_grants_more_than_the_parent",
    "engine::permissions::tests::privilege_never_reappears_down_the_tree",
    "engine::permissions::tests::for_child_frame_uses_the_child_origin_not_the_parent",
    "engine::permissions::tests::content_resource_page_gets_no_file_access",
    "engine::permissions::tests::web_page_reaches_network_only",
    "browser::core::resource_loader::tests::network_origin_cannot_read_local_file",
    "browser::core::resource_loader::tests::network_origin_cannot_reach_resource_scheme",
    "browser::core::resource_loader::tests::opaque_origin_cannot_reach_resource_or_file",
    "browser::core::resource_loader::tests::data_origin_cannot_reach_file_scheme",
    "browser::core::resource_loader::tests::data_origin_cannot_reach_resource_scheme",
    "browser::core::app::tests::opaque_pages_never_leak_referer_or_internal_scheme",
    "browser::core::app::tests::page_headers_cannot_override_cookie_policy",
    "browser::core::app::tests::opaque_fetch_sends_null_origin_but_no_referer",
    "browser::core::app::tests::pending_fetch_snapshots_privilege_at_request_time",
    "browser::core::tab::tests::ordinary_resource_page_gets_no_chrome_permissions",
    "browser::core::tab::tests::cross_origin_fetch_requires_matching_cors_header",
    "browser::core::tab::tests::headers_allow_cors_requires_exact_origin_value",
    "browser::core::tab::tests::scheme_capabilities_do_not_bypass_cors",
    "browser::core::tab::tests::cors_headers_do_not_grant_local_file_read",
    "engine::js::tests::fetch_exposes_only_cors_safelisted_and_expose_headers",
];

// Each scenario loads a real page in BrowserApp. List them explicitly so that
// a skipped, disabled or removed case cannot silently disappear from the audit.
pub const DYNAMIC_CHECKS: &[&str] = &[
    "browser::core::app::security_scenarios::form_post_redirect_and_feed_share_only_first_party_session",
    "browser::core::app::security_scenarios::same_origin_body_is_readable",
    "browser::core::app::security_scenarios::cors_matching_origin_allows_read",
    "browser::core::app::security_scenarios::cors_missing_origin_rejects_read",
    "browser::core::app::security_scenarios::cors_mismatched_origin_rejects_read",
    "browser::core::app::security_scenarios::cors_exposes_only_allowed_response_headers",
    "browser::core::app::security_scenarios::redirect_requires_cors_at_final_origin",
    "browser::core::app::security_scenarios::redirect_allows_read_with_cors_at_final_origin",
    "browser::core::app::security_scenarios::xhr_matching_origin_allows_read",
    "browser::core::app::security_scenarios::xhr_missing_origin_rejects_and_hides_body",
    "browser::core::app::security_scenarios::web_page_can_read_data_url",
    "browser::core::app::security_scenarios::web_page_cannot_read_file_url",
    "browser::core::app::security_scenarios::web_page_cannot_read_internal_resource",
];

#[derive(Default, Serialize)]
pub struct BrowserReport {
    pub passed: Vec<&'static str>,
    pub failed: Vec<&'static str>,
    pub not_run: Vec<&'static str>,
}

fn parse_results(output: &str, checks: &[&'static str]) -> BrowserReport {
    let mut report = BrowserReport::default();
    let results: std::collections::HashMap<_, _> = output
        .lines()
        .take_while(|line| *line != "failures:")
        .filter_map(|line| line.strip_prefix("test ")?.split_once(" ... "))
        .collect();
    for &name in checks {
        match results.get(name) {
            Some(&"ok") => report.passed.push(name),
            Some(&"FAILED") => report.failed.push(name),
            _ => report.not_run.push(name),
        }
    }
    report
}

pub fn run(root: &Path, offline: bool, checks: &[&'static str]) -> Result<BrowserReport> {
    let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo
        .current_dir(root)
        .args(["test", "--lib", "--locked", "--color", "never"]);
    if offline {
        cargo.arg("--offline");
    }
    let output = cargo
        .args(["--", "--exact", "--format", "pretty", "--test-threads=1"])
        .args(checks)
        .output()
        .context("could not start cargo test --lib")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = parse_results(&stdout, checks);
    if !output.status.success()
        && (report.failed.is_empty() || !stdout.contains("test result: FAILED."))
    {
        bail!(
            "cargo test did not finish ({})\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_ignored_tests_are_not_passes() {
        let report = parse_results(
            "test x ... ok\r\ntest y ... ignored\r\ntest z ... FAILED\r\nfailures:\ntest z ... ok\n",
            &["x", "y", "z", "missing"],
        );
        assert_eq!(report.passed, ["x"]);
        assert_eq!(report.failed, ["z"]);
        assert_eq!(report.not_run, ["y", "missing"]);
    }

    #[test]
    fn require_distinct_checks() {
        let names: std::collections::HashSet<_> = CHECKS.iter().chain(DYNAMIC_CHECKS).collect();
        assert!(!CHECKS.is_empty() && !DYNAMIC_CHECKS.is_empty());
        assert_eq!(CHECKS.len() + DYNAMIC_CHECKS.len(), names.len());
    }
}
