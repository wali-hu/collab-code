//! Settings from environment variables. `.env.example` describes them.

use std::time::Duration;

use url::Url;

// No `Debug`, so that secrets cannot end up in a log by accident.
pub struct Config {
    pub listen_addr: String,
    /// Scheme, host and port that people see in the address bar.
    pub public_url: String,
    pub database_url: String,
    pub redis_url: String,
    pub redis_prefix: String,
    pub session_secret: String,
    pub link_secret: String,
    pub oauth: OAuth,
    pub repair_interval: Duration,
    pub compact_after_updates: usize,
}

pub struct OAuth {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: Url,
    pub token_url: Url,
    pub user_url: Url,
    pub state_seconds: u64,
}

/// Names the variable, never its value.
#[derive(Debug, thiserror::Error)]
#[error("{variable} {problem}")]
pub struct ConfigError {
    variable: &'static str,
    problem: &'static str,
}

const MIN_SECRET_CHARS: usize = 32;

fn fail<T>(variable: &'static str, problem: &'static str) -> Result<T, ConfigError> {
    Err(ConfigError { variable, problem })
}

/// Requests to such an address never cross a network.
fn is_this_machine(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    }
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::read(|name| std::env::var(name).ok())
    }

    fn read(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let text = |variable| match get(variable) {
            Some(value) if !value.is_empty() => Ok(value),
            _ => fail(variable, "is missing"),
        };
        let number = |variable, default| match get(variable) {
            Some(value) => match value.parse() {
                Ok(number) if number > 0 => Ok(number),
                _ => fail(variable, "is not a positive number"),
            },
            None => Ok(default),
        };

        let production = match text("APP_ENV")?.as_str() {
            "production" => true,
            "development" => false,
            _ => return fail("APP_ENV", "is neither development nor production"),
        };
        let secret = |variable| {
            let value: String = text(variable)?;
            if production && value.starts_with("change-me") {
                return fail(variable, "is still the example value");
            }
            if production && value.chars().count() < MIN_SECRET_CHARS {
                return fail(variable, "needs at least 32 characters");
            }
            Ok(value)
        };
        let url = |variable| {
            let Ok(url) = text(variable)?.parse::<Url>() else {
                return fail(variable, "is not a URL");
            };
            match url.scheme() {
                "https" => Ok(url),
                "http" if !production || is_this_machine(&url) => Ok(url),
                _ => fail(variable, "does not start with https://"),
            }
        };

        // The most important ones first, because only one problem is reported.
        let session_secret = secret("SESSION_SECRET")?;
        let link_secret = secret("LINK_SECRET")?;
        let client_secret = secret("OAUTH_CLIENT_SECRET")?;

        let public_url = url("PUBLIC_URL")?;
        if public_url.path() != "/" || public_url.query().is_some() {
            return fail("PUBLIC_URL", "has a path");
        }
        match get("RATE_LIMITS").as_deref() {
            None | Some("on") => {}
            Some("off") if !production => {}
            Some("off") => return fail("RATE_LIMITS", "cannot be off in production"),
            Some(_) => return fail("RATE_LIMITS", "is neither on nor off"),
        }
        Ok(Self {
            listen_addr: text("LISTEN_ADDR")?,
            public_url: public_url.origin().ascii_serialization(),
            database_url: text("DATABASE_URL")?,
            redis_url: text("REDIS_URL")?,
            redis_prefix: get("REDIS_PREFIX").unwrap_or_default(),
            session_secret,
            link_secret,
            oauth: OAuth {
                client_id: text("OAUTH_CLIENT_ID")?,
                client_secret,
                authorize_url: url("OAUTH_AUTHORIZE_URL")?,
                token_url: url("OAUTH_TOKEN_URL")?,
                user_url: url("OAUTH_USER_URL")?,
                state_seconds: number("OAUTH_STATE_SECONDS", 600)?,
            },
            repair_interval: Duration::from_secs(number("REPAIR_INTERVAL_SECONDS", 10)?),
            compact_after_updates: number("COMPACT_AFTER_UPDATES", 500)? as usize,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn example() -> HashMap<String, String> {
        include_str!("../../../.env.example")
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    fn production() -> HashMap<String, String> {
        let mut settings = example();
        for (name, value) in [
            ("APP_ENV", "production"),
            ("PUBLIC_URL", "https://collab.example/"),
        ] {
            settings.insert(name.into(), value.into());
        }
        for name in ["SESSION_SECRET", "LINK_SECRET", "OAUTH_CLIENT_SECRET"] {
            settings.insert(name.into(), "0123456789abcdef".repeat(2));
        }
        settings
    }

    fn problem(settings: &HashMap<String, String>) -> String {
        match Config::read(|name| settings.get(name).cloned()) {
            Ok(_) => "none".into(),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn the_example_works_in_development_only() {
        let mut settings = example();
        assert_eq!(problem(&settings), "none");
        settings.insert("APP_ENV".into(), "production".into());
        assert_ne!(problem(&settings), "none");
    }

    #[test]
    fn production_refuses_unsafe_settings() {
        assert_eq!(problem(&production()), "none");
        for (name, value, expected) in [
            (
                "APP_ENV",
                "prod",
                "APP_ENV is neither development nor production",
            ),
            (
                "SESSION_SECRET",
                "short",
                "SESSION_SECRET needs at least 32 characters",
            ),
            ("LINK_SECRET", "", "LINK_SECRET is missing"),
            (
                "PUBLIC_URL",
                "http://collab.example",
                "PUBLIC_URL does not start with https://",
            ),
            (
                "PUBLIC_URL",
                "https://collab.example/x",
                "PUBLIC_URL has a path",
            ),
            (
                "OAUTH_TOKEN_URL",
                "http://github.com",
                "OAUTH_TOKEN_URL does not start with https://",
            ),
            (
                "RATE_LIMITS",
                "off",
                "RATE_LIMITS cannot be off in production",
            ),
            (
                "REPAIR_INTERVAL_SECONDS",
                "0",
                "REPAIR_INTERVAL_SECONDS is not a positive number",
            ),
        ] {
            let mut settings = production();
            settings.insert(name.into(), value.into());
            assert_eq!(problem(&settings), expected);
        }
    }
}
