//! Environment-driven gateway configuration.

use thiserror::Error;

pub const ENV_APP_ID: &str = "ZZZZOPS_APP_ID";
pub const ENV_APP_PRIVATE_KEY: &str = "ZZZZOPS_APP_PRIVATE_KEY";
pub const ENV_WEBHOOK_SECRET: &str = "ZZZZOPS_WEBHOOK_SECRET";
pub const ENV_OIDC_AUDIENCE: &str = "ZZZZOPS_OIDC_AUDIENCE";
pub const ENV_PORT: &str = "PORT";

pub const DEFAULT_OIDC_AUDIENCE: &str = "zzzzops-app";
pub const DEFAULT_PORT: u16 = 8080;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    Missing(&'static str),
    #[error("invalid value for environment variable {var}: {reason}")]
    Invalid { var: &'static str, reason: String },
}

/// Runtime configuration loaded from environment variables.
#[derive(Clone)]
pub struct Config {
    pub app_id: String,
    pub app_private_key_pem: String,
    pub webhook_secret: String,
    pub oidc_audience: String,
    pub port: u16,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("app_id", &self.app_id)
            .field("app_private_key_pem", &"<redacted>")
            .field("webhook_secret", &"<redacted>")
            .field("oidc_audience", &self.oidc_audience)
            .field("port", &self.port)
            .finish()
    }
}

impl Config {
    /// Load configuration from process environment variables.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Load configuration using a custom lookup function (for testing).
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let app_id = require_non_empty(&lookup, ENV_APP_ID)?;
        let raw_key = require_non_empty(&lookup, ENV_APP_PRIVATE_KEY)?;
        let app_private_key_pem = normalize_pem(&raw_key);
        let webhook_secret = require_non_empty(&lookup, ENV_WEBHOOK_SECRET)?;

        let oidc_audience = lookup(ENV_OIDC_AUDIENCE)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_OIDC_AUDIENCE.to_string());

        let port = match lookup(ENV_PORT)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            Some(raw) => raw.parse::<u16>().map_err(|_| ConfigError::Invalid {
                var: ENV_PORT,
                reason: format!("expected TCP port number, got '{raw}'"),
            })?,
            None => DEFAULT_PORT,
        };

        Ok(Self {
            app_id,
            app_private_key_pem,
            webhook_secret,
            oidc_audience,
            port,
        })
    }
}

fn require_non_empty<F>(lookup: &F, var: &'static str) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(var) {
        Some(v) if !v.trim().is_empty() => Ok(v),
        _ => Err(ConfigError::Missing(var)),
    }
}

fn normalize_pem(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = s[1..s.len() - 1].to_string();
    }
    if !s.contains('\n') {
        if s.contains("\\\\n") {
            s = s.replace("\\\\n", "\n");
        } else if s.contains("\\n") {
            s = s.replace("\\n", "\n");
        }
    }
    s.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup_from<'a>(entries: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = entries.iter().copied().collect();
        move |k: &str| map.get(k).map(|v| (*v).to_string())
    }

    #[test]
    fn loads_defaults_when_optional_vars_omitted() {
        let cfg = Config::from_lookup(lookup_from(&[
            (ENV_APP_ID, "12345"),
            (
                ENV_APP_PRIVATE_KEY,
                "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----",
            ),
            (ENV_WEBHOOK_SECRET, "s3cr3t"),
        ]))
        .expect("config should load");

        assert_eq!(cfg.app_id, "12345");
        assert_eq!(cfg.oidc_audience, DEFAULT_OIDC_AUDIENCE);
        assert_eq!(cfg.port, DEFAULT_PORT);
    }

    #[test]
    fn reports_missing_required_variable_name() {
        let err = Config::from_lookup(lookup_from(&[
            (ENV_APP_ID, "12345"),
            (ENV_APP_PRIVATE_KEY, "key"),
        ]))
        .unwrap_err();

        assert_eq!(err, ConfigError::Missing(ENV_WEBHOOK_SECRET));
        assert!(err.to_string().contains(ENV_WEBHOOK_SECRET));
    }

    #[test]
    fn normalizes_escaped_pem_newlines_and_parses_custom_port() {
        let cfg = Config::from_lookup(lookup_from(&[
            (ENV_APP_ID, "12345"),
            (ENV_APP_PRIVATE_KEY, "LINE1\\nLINE2"),
            (ENV_WEBHOOK_SECRET, "s3cr3t"),
            (ENV_OIDC_AUDIENCE, "custom-aud"),
            (ENV_PORT, "9090"),
        ]))
        .expect("config should load");

        assert_eq!(cfg.app_private_key_pem, "LINE1\nLINE2");
        assert_eq!(cfg.oidc_audience, "custom-aud");
        assert_eq!(cfg.port, 9090);
    }

    #[test]
    fn normalizes_double_escaped_and_quoted_pem() {
        let cfg = Config::from_lookup(lookup_from(&[
            (ENV_APP_ID, "12345"),
            (ENV_APP_PRIVATE_KEY, "\"LINE1\\\\nLINE2\\\\nLINE3\""),
            (ENV_WEBHOOK_SECRET, "s3cr3t"),
        ]))
        .expect("config should load");

        assert_eq!(cfg.app_private_key_pem, "LINE1\nLINE2\nLINE3");
    }

    #[test]
    fn rejects_invalid_port() {
        let err = Config::from_lookup(lookup_from(&[
            (ENV_APP_ID, "12345"),
            (ENV_APP_PRIVATE_KEY, "key"),
            (ENV_WEBHOOK_SECRET, "s3cr3t"),
            (ENV_PORT, "not-a-port"),
        ]))
        .unwrap_err();

        assert!(matches!(err, ConfigError::Invalid { var: ENV_PORT, .. }));
    }
}
