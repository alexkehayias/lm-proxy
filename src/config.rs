use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

/// A named upstream target
#[derive(Debug, Clone)]
pub struct Upstream {
    pub name: String,
    pub url: String,
}

impl Upstream {
    /// Returns the full URL for a given API path (e.g., "/chat/completions")
    pub fn url_for_path(&self, path: &str) -> String {
        format!("{}{}", self.url.trim_end_matches('/'), path)
    }
}

/// Where and how to post usage metrics.
///
/// Requests are signed with HMAC-SHA256 over `<timestamp>.<body>`, so the URL
/// and secret always travel together.
#[derive(Debug, Clone)]
pub struct MetricsConfig {
    pub url: String,
    pub secret: String,
}

/// Wire protocol used for the auto-mode classifier call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifierProtocol {
    /// OpenAI-compatible `POST {base}/chat/completions`.
    OpenAi,
    /// Anthropic Messages `POST {base}/messages`.
    Anthropic,
}

impl ClassifierProtocol {
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi => "/chat/completions",
            Self::Anthropic => "/messages",
        }
    }
}

impl FromStr for ClassifierProtocol {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "openai" | "open-ai" => Ok(Self::OpenAi),
            "anthropic" => Ok(Self::Anthropic),
            other => Err(format!(
                "unknown classifier protocol '{other}' (expected 'openai' or 'anthropic')"
            )),
        }
    }
}

/// Where to send Claude Code auto-mode classifier requests.
///
/// `base_url` already includes the API version segment (e.g.
/// `https://api.openai.com/v1`), matching the `--upstream` convention; the
/// protocol endpoint is appended to it.
#[derive(Debug, Clone)]
pub struct ClassifierConfig {
    pub model: String,
    pub base_url: String,
    pub protocol: ClassifierProtocol,
    pub api_key: Option<String>,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub upstreams: Vec<Upstream>,
    pub listen_addr: SocketAddr,
    pub metrics: Option<MetricsConfig>,
    pub classifier: Option<ClassifierConfig>,
}

impl Config {
    /// Find an upstream by name
    pub fn find_upstream(&self, name: &str) -> Option<&Upstream> {
        self.upstreams.iter().find(|u| u.name == name)
    }

    /// Get the default upstream (named "default", or the only one if there's exactly one)
    pub fn default_upstream(&self) -> Option<&Upstream> {
        self.find_upstream("default")
            .or_else(|| if self.upstreams.len() == 1 { self.upstreams.first() } else { None })
    }
}

/// CLI arguments using clap
#[derive(Debug, Default, clap::Parser)]
#[command(name = "lm-proxy")]
#[command(about = "A proxy server for forwarding HTTP requests to upstream APIs", long_about = None)]
pub struct Args {
    /// Upstream API URL(s). Repeatable: --upstream name=https://... or just --upstream https://...
    /// Without a name, the upstream is registered as "default".
    #[arg(long)]
    pub upstream: Vec<String>,

    /// Host address to listen on (e.g., 0.0.0.0 or 127.0.0.1)
    #[arg(long, default_value = "0.0.0.0")]
    pub host: String,

    /// Port to listen on
    #[arg(short, long, default_value_t = 3000)]
    pub port: u16,

    /// URL to post usage metrics to
    #[arg(long)]
    pub metrics_url: Option<String>,

    /// Shared secret used to sign metrics posts (the secret configured on the
    /// receiving proxy). Required when --metrics-url is set.
    #[arg(long)]
    pub metrics_secret: Option<String>,

    /// Model that answers Claude Code auto-mode safety checks. Setting this
    /// enables server-side auto mode for requests that carry `safeguards`.
    #[arg(long)]
    pub classifier_model: Option<String>,

    /// Where the classifier call goes: the name of a configured --upstream, or
    /// a base URL such as https://api.openai.com/v1. Defaults to the "default"
    /// upstream (or the only upstream when there is exactly one).
    #[arg(long)]
    pub classifier_upstream: Option<String>,

    /// API key for the classifier upstream. When omitted the incoming
    /// request's Authorization / x-api-key headers are reused.
    #[arg(long)]
    pub classifier_api_key: Option<String>,

    /// Classifier wire protocol: "openai" (chat completions) or "anthropic"
    /// (Messages API).
    #[arg(long, default_value = "openai")]
    pub classifier_protocol: String,

    /// Maximum seconds to wait for the classifier before marking tool calls
    /// unavailable with reason "timeout".
    #[arg(long, default_value_t = 30)]
    pub classifier_timeout_secs: u64,
}

impl Args {
    /// Convert CLI args to Config
    pub fn into_config(self) -> Result<Config, Box<dyn std::error::Error>> {
        let Args {
            upstream,
            host,
            port,
            metrics_url,
            metrics_secret,
            classifier_model,
            classifier_upstream,
            classifier_api_key,
            classifier_protocol,
            classifier_timeout_secs,
        } = self;

        let listen_addr_str = format!("{}:{}", host, port);
        let listen_addr = SocketAddr::from_str(&listen_addr_str)?;

        let upstreams = if upstream.is_empty() {
            vec![Upstream {
                name: "default".to_string(),
                url: "https://api.openai.com/v1".to_string(),
            }]
        } else {
            let mut seen = std::collections::HashSet::new();
            let mut upstreams: Vec<Upstream> = Vec::new();
            for entry in upstream {
                let (name, url) = if let Some(eq_pos) = entry.find('=') {
                    (entry[..eq_pos].to_string(), entry[eq_pos + 1..].to_string())
                } else {
                    ("default".to_string(), entry)
                };
                if seen.insert(name.clone()) {
                    upstreams.push(Upstream { name, url });
                } else if let Some(existing) = upstreams.iter_mut().find(|u| u.name == name) {
                    existing.url = url;
                }
            }
            upstreams
        };

        let metrics = match (metrics_url, metrics_secret) {
            (None, None) => None,
            (Some(url), Some(secret)) => Some(MetricsConfig { url, secret }),
            (Some(_), None) => return Err("--metrics-url requires --metrics-secret".into()),
            (None, Some(_)) => return Err("--metrics-secret requires --metrics-url".into()),
        };

        let classifier = build_classifier_config(
            classifier_model,
            classifier_upstream,
            classifier_api_key,
            &classifier_protocol,
            classifier_timeout_secs,
            &upstreams,
        )?;

        Ok(Config {
            upstreams,
            listen_addr,
            metrics,
            classifier,
        })
    }
}

fn build_classifier_config(
    model: Option<String>,
    upstream: Option<String>,
    api_key: Option<String>,
    protocol: &str,
    timeout_secs: u64,
    upstreams: &[Upstream],
) -> Result<Option<ClassifierConfig>, Box<dyn std::error::Error>> {
    let Some(model) = model else {
        if upstream.is_some() || api_key.is_some() {
            return Err(
                "--classifier-upstream/--classifier-api-key require --classifier-model".into(),
            );
        }
        return Ok(None);
    };

    if timeout_secs == 0 {
        return Err("--classifier-timeout-secs must be greater than 0".into());
    }

    let protocol = ClassifierProtocol::from_str(protocol)?;

    let base_url = match upstream {
        Some(value) if value.starts_with("http://") || value.starts_with("https://") => value,
        Some(name) => upstreams
            .iter()
            .find(|upstream| upstream.name == name)
            .map(|upstream| upstream.url.clone())
            .ok_or_else(|| {
                format!(
                    "--classifier-upstream '{name}' is neither a configured upstream name nor an http(s) URL"
                )
            })?,
        None => upstreams
            .iter()
            .find(|upstream| upstream.name == "default")
            .or_else(|| {
                if upstreams.len() == 1 {
                    upstreams.first()
                } else {
                    None
                }
            })
            .map(|upstream| upstream.url.clone())
            .ok_or(
                "--classifier-upstream is required when there is no default upstream to fall back to",
            )?,
    };

    Ok(Some(ClassifierConfig {
        model,
        base_url,
        protocol,
        api_key,
        timeout: Duration::from_secs(timeout_secs),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_upstream(name: &str, url: &str) -> Upstream {
        Upstream {
            name: name.to_string(),
            url: url.to_string(),
        }
    }

    fn test_config(upstreams: Vec<Upstream>, metrics: Option<MetricsConfig>) -> Config {
        Config {
            upstreams,
            listen_addr: SocketAddr::from(([0, 0, 0, 0], 3000)),
            metrics,
            classifier: None,
        }
    }

    fn test_args(
        upstream: Vec<&str>,
        metrics_url: Option<&str>,
        metrics_secret: Option<&str>,
    ) -> Args {
        Args {
            upstream: upstream.into_iter().map(str::to_string).collect(),
            host: "0.0.0.0".to_string(),
            port: 3000,
            metrics_url: metrics_url.map(str::to_string),
            metrics_secret: metrics_secret.map(str::to_string),
            classifier_model: None,
            classifier_upstream: None,
            classifier_api_key: None,
            classifier_protocol: "openai".to_string(),
            classifier_timeout_secs: 30,
        }
    }

    fn classifier_args(upstream: Vec<&str>, model: &str, classifier_upstream: Option<&str>) -> Args {
        Args {
            classifier_model: Some(model.to_string()),
            classifier_upstream: classifier_upstream.map(str::to_string),
            ..test_args(upstream, None, None)
        }
    }

    #[test]
    fn test_upstream_url_for_path() {
        let upstream = test_upstream("default", "https://api.openai.com/v1");

        assert_eq!(
            upstream.url_for_path("/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );

        let upstream2 = test_upstream("default", "http://localhost:8080/v1");

        assert_eq!(
            upstream2.url_for_path("/chat/completions"),
            "http://localhost:8080/v1/chat/completions"
        );
    }

    #[test]
    fn test_upstream_url_for_path_trims_trailing_slash() {
        let upstream = test_upstream("default", "https://api.openai.com/v1/");

        assert_eq!(
            upstream.url_for_path("/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn test_find_upstream() {
        let config = test_config(
            vec![
                test_upstream("openai", "https://api.openai.com/v1"),
                test_upstream("anthropic", "https://api.anthropic.com/v1"),
            ],
            None,
        );

        assert_eq!(config.find_upstream("openai").unwrap().url, "https://api.openai.com/v1");
        assert_eq!(config.find_upstream("anthropic").unwrap().url, "https://api.anthropic.com/v1");
        assert!(config.find_upstream("nonexistent").is_none());
    }

    #[test]
    fn test_default_upstream_named_default() {
        let config = test_config(
            vec![
                test_upstream("default", "https://api.openai.com/v1"),
                test_upstream("other", "https://other.example.com"),
            ],
            None,
        );

        assert_eq!(config.default_upstream().unwrap().url, "https://api.openai.com/v1");
    }

    #[test]
    fn test_default_upstream_single() {
        let config = test_config(
            vec![test_upstream("openai", "https://api.openai.com/v1")],
            None,
        );

        assert_eq!(config.default_upstream().unwrap().name, "openai");
    }

    #[test]
    fn test_default_upstream_none() {
        let config = test_config(
            vec![
                test_upstream("openai", "https://api.openai.com/v1"),
                test_upstream("anthropic", "https://api.anthropic.com/v1"),
            ],
            None,
        );

        assert!(config.default_upstream().is_none());
    }

    #[test]
    fn test_args_with_single_unnamed_upstream() {
        let args = test_args(
            vec!["https://api.anthropic.com"],
            Some("http://localhost:9090/metrics"),
            Some("test-secret"),
        );
        let args = Args {
            host: "127.0.0.1".to_string(),
            port: 8080,
            ..args
        };

        let config = args.into_config().expect("should create config");
        assert_eq!(config.upstreams.len(), 1);
        assert_eq!(config.upstreams[0].name, "default");
        assert_eq!(config.upstreams[0].url, "https://api.anthropic.com");
        assert_eq!(config.listen_addr.to_string(), "127.0.0.1:8080");

        let metrics = config.metrics.expect("metrics should be configured");
        assert_eq!(metrics.url, "http://localhost:9090/metrics");
        assert_eq!(metrics.secret, "test-secret");
    }

    #[test]
    fn test_args_with_named_upstreams() {
        let args = test_args(
            vec![
                "openai=https://api.openai.com/v1",
                "anthropic=https://api.anthropic.com/v1",
            ],
            None,
            None,
        );

        let config = args.into_config().expect("should create config");
        assert_eq!(config.upstreams.len(), 2);
        assert_eq!(config.upstreams[0].name, "openai");
        assert_eq!(config.upstreams[0].url, "https://api.openai.com/v1");
        assert_eq!(config.upstreams[1].name, "anthropic");
        assert_eq!(config.upstreams[1].url, "https://api.anthropic.com/v1");
    }

    #[test]
    fn test_args_empty_upstream_defaults() {
        let args = test_args(vec![], None, None);

        let config = args.into_config().expect("should create config");
        assert_eq!(config.upstreams.len(), 1);
        assert_eq!(config.upstreams[0].name, "default");
        assert_eq!(config.upstreams[0].url, "https://api.openai.com/v1");
        assert!(config.metrics.is_none());
    }

    #[test]
    fn test_into_config_invalid_ip() {
        let args = Args {
            host: "not-an-ip".to_string(),
            ..test_args(vec!["https://api.openai.com/v1"], None, None)
        };

        let result = args.into_config();
        assert!(result.is_err());
    }

    #[test]
    fn test_into_config_port_zero() {
        let args = Args {
            port: 0,
            ..test_args(vec!["https://api.openai.com/v1"], None, None)
        };

        let result = args.into_config();
        assert!(result.is_ok());
    }

    #[test]
    fn test_into_config_requires_metrics_secret_with_url() {
        let result = test_args(vec![], Some("https://example.com/hook"), None).into_config();
        assert!(result.is_err());
    }

    #[test]
    fn test_into_config_requires_metrics_url_with_secret() {
        let result = test_args(vec![], None, Some("test-secret")).into_config();
        assert!(result.is_err());
    }

    #[test]
    fn test_config_with_metrics() {
        let config = test_config(
            vec![test_upstream("default", "https://api.openai.com/v1")],
            Some(MetricsConfig {
                url: "http://localhost:8080/metrics".to_string(),
                secret: "test-secret".to_string(),
            }),
        );

        let metrics = config.metrics.expect("metrics should be configured");
        assert_eq!(metrics.url, "http://localhost:8080/metrics");
    }

    #[test]
    fn test_config_without_metrics() {
        let config = test_config(
            vec![test_upstream("default", "https://api.openai.com/v1")],
            None,
        );

        assert!(config.metrics.is_none());
    }

    #[test]
    fn test_config_ipv4_loopback() {
        let args = Args {
            host: "127.0.0.1".to_string(),
            port: 8080,
            ..test_args(vec!["https://api.openai.com/v1"], None, None)
        };

        let config = args.into_config().expect("should create config");
        assert_eq!(config.listen_addr.to_string(), "127.0.0.1:8080");
    }

    #[test]
    fn test_args_duplicate_upstream_names_last_wins() {
        let args = test_args(
            vec![
                "default=https://api.openai.com/v1",
                "default=https://other.example.com/api",
            ],
            None,
            None,
        );

        let config = args.into_config().expect("should create config");
        assert_eq!(config.upstreams.len(), 1);
        assert_eq!(config.upstreams[0].name, "default");
        assert_eq!(config.upstreams[0].url, "https://other.example.com/api");
    }

    #[test]
    fn test_args_multiple_upstreams_mixed_format() {
        let args = test_args(
            vec![
                "default=https://api.openai.com/v1",
                "https://other.example.com/api", // no name -> becomes default, last-wins
            ],
            None,
            None,
        );

        let config = args.into_config().expect("should create config");
        assert_eq!(config.upstreams.len(), 1);
        assert_eq!(config.upstreams[0].name, "default");
        assert_eq!(config.upstreams[0].url, "https://other.example.com/api");
    }

    #[test]
    fn test_classifier_disabled_by_default() {
        let config = test_args(vec![], None, None)
            .into_config()
            .expect("should create config");
        assert!(config.classifier.is_none());
    }

    #[test]
    fn test_classifier_resolves_named_upstream() {
        let args = classifier_args(
            vec![
                "anthropic=https://api.anthropic.com/v1",
                "openai=https://api.openai.com/v1",
            ],
            "claude-haiku",
            Some("anthropic"),
        );
        let config = args.into_config().expect("should create config");
        let classifier = config.classifier.expect("classifier should be configured");
        assert_eq!(classifier.model, "claude-haiku");
        assert_eq!(classifier.base_url, "https://api.anthropic.com/v1");
        assert_eq!(classifier.protocol, ClassifierProtocol::OpenAi);
        assert_eq!(classifier.timeout, Duration::from_secs(30));
    }

    #[test]
    fn test_classifier_accepts_url_and_protocol() {
        let args = Args {
            classifier_protocol: "anthropic".to_string(),
            classifier_api_key: Some("sk-test".to_string()),
            classifier_timeout_secs: 5,
            ..classifier_args(vec![], "claude-haiku", Some("http://localhost:8080/v1"))
        };
        let config = args.into_config().expect("should create config");
        let classifier = config.classifier.expect("classifier should be configured");
        assert_eq!(classifier.base_url, "http://localhost:8080/v1");
        assert_eq!(classifier.protocol, ClassifierProtocol::Anthropic);
        assert_eq!(classifier.api_key.as_deref(), Some("sk-test"));
        assert_eq!(classifier.timeout, Duration::from_secs(5));
    }

    #[test]
    fn test_classifier_defaults_to_single_upstream() {
        let args = classifier_args(vec!["https://api.openai.com/v1"], "cheap", None);
        let config = args.into_config().expect("should create config");
        let classifier = config.classifier.expect("classifier should be configured");
        assert_eq!(classifier.base_url, "https://api.openai.com/v1");
    }

    #[test]
    fn test_classifier_requires_upstream_when_ambiguous() {
        let args = classifier_args(
            vec![
                "openai=https://api.openai.com/v1",
                "anthropic=https://api.anthropic.com/v1",
            ],
            "cheap",
            None,
        );
        assert!(args.into_config().is_err());
    }

    #[test]
    fn test_classifier_unknown_upstream_name_is_error() {
        let args = classifier_args(
            vec!["openai=https://api.openai.com/v1"],
            "cheap",
            Some("nope"),
        );
        assert!(args.into_config().is_err());
    }

    #[test]
    fn test_classifier_settings_require_model() {
        let args = Args {
            classifier_upstream: Some("openai".to_string()),
            ..test_args(vec!["openai=https://api.openai.com/v1"], None, None)
        };
        assert!(args.into_config().is_err());
    }

    #[test]
    fn test_classifier_rejects_unknown_protocol() {
        let args = Args {
            classifier_protocol: "grpc".to_string(),
            ..classifier_args(vec!["https://api.openai.com/v1"], "cheap", None)
        };
        assert!(args.into_config().is_err());
    }

    #[test]
    fn test_classifier_rejects_zero_timeout() {
        let args = Args {
            classifier_timeout_secs: 0,
            ..classifier_args(vec!["https://api.openai.com/v1"], "cheap", None)
        };
        assert!(args.into_config().is_err());
    }
}