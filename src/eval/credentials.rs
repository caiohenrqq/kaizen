use super::{
    at,
    scenario::{Harness, Scenario},
};
use crate::{git, retro::structured_claude_budgeted};
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CLAUDE_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const CODEX_HOME_HINT: &str =
    "Set CODEX_HOME to your account home, such as ~/.local/share/codex-cli-accounts/<account>.";
const REFRESH_MARGIN: Duration = Duration::from_mins(5);
const RENEWAL_MODEL: &str = "haiku";
const RENEWAL_BUDGET_USD: f64 = 0.05;

pub(super) enum Credential {
    File(PathBuf),
    ClaudeToken(OsString),
}

impl Credential {
    pub fn select(harness: Harness) -> Result<Self, String> {
        if matches!(harness, Harness::Claude)
            && let Some(token) = env::var_os(CLAUDE_TOKEN)
        {
            return if token.is_empty() {
                Err(format!("{CLAUDE_TOKEN} is empty"))
            } else {
                Ok(Self::ClaudeToken(token))
            };
        }
        let source = source_path(harness)?;
        let metadata = fs::metadata(&source).map_err(|error| {
            if error.kind() == ErrorKind::NotFound && matches!(harness, Harness::Codex) {
                format!("{}. {CODEX_HOME_HINT}", at(&source, &error))
            } else {
                at(&source, &error)
            }
        })?;
        if !metadata.is_file() {
            return Err(format!("{}: expected a credentials file", source.display()));
        }
        Ok(Self::File(source))
    }

    /// Makes one small Claude call when the saved login is too old, because only the CLI can renew it.
    pub fn renew(&self, checkout: &Path, scenario: &Scenario) -> Result<(), String> {
        let Self::File(source) = self else {
            return Ok(());
        };
        let check = || {
            let bytes = fs::read(source).map_err(|error| at(source, &error))?;
            check_expiry(source, &bytes, scenario, SystemTime::now())
        };
        if scenario.harness != Harness::Claude || check().is_ok() {
            return Ok(());
        }
        // Only a lost network matters here. The Claude call reports any other failure.
        let _ = git::when_online(|| git::run(&["ls-remote", "origin", "HEAD"]));
        let call = structured_claude_budgeted(
            checkout,
            RENEWAL_MODEL,
            &json!({"type": "object"}),
            "Return an empty object.",
            true,
            Some(RENEWAL_BUDGET_USD),
        );
        check().map_err(|error| match call {
            Ok(_) => error,
            Err(call) => format!("{error} Renewal: {call}"),
        })
    }

    pub fn copy_to(&self, home: &Path, scenario: &Scenario) -> Result<(), String> {
        let Self::File(source) = self else {
            return Ok(());
        };
        let bytes = fs::read(source).map_err(|error| at(source, &error))?;
        check_expiry(source, &bytes, scenario, SystemTime::now())?;
        let target = scenario
            .harness
            .config_dir(home)
            .join(scenario.harness.credential_name());
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)
            .and_then(|mut file| {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
                file.write_all(&bytes)
            })
            .map_err(|error| at(&target, &error))
    }

    pub fn configure(&self, command: &mut Command) {
        if let Self::ClaudeToken(token) = self {
            command.env(CLAUDE_TOKEN, token);
        }
    }
}

fn source_path(harness: Harness) -> Result<PathBuf, String> {
    let home = || env::var_os("HOME").map(|home| harness.config_dir(Path::new(&home)));
    let directory = match harness {
        Harness::Claude => home().ok_or("Set HOME to locate Claude's credentials.")?,
        Harness::Codex => match env::var_os("CODEX_HOME") {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            Some(_) => return Err(format!("CODEX_HOME is empty. {CODEX_HOME_HINT}")),
            None => home().ok_or(CODEX_HOME_HINT)?,
        },
    };
    Ok(directory.join(harness.credential_name()))
}

fn check_expiry(
    source: &Path,
    bytes: &[u8],
    scenario: &Scenario,
    now: SystemTime,
) -> Result<(), String> {
    let auth: Value = serde_json::from_slice(bytes)
        .map_err(|_| format!("{}: invalid credential JSON", source.display()))?;
    let expiry = match scenario.harness {
        Harness::Claude => auth["claudeAiOauth"]["expiresAt"].as_u64()
            .map(Duration::from_millis)
            .ok_or_else(|| format!(
                "{}: missing or invalid claudeAiOauth.expiresAt. Start a normal Claude session first.",
                source.display()
            ))?,
        Harness::Codex => {
            let Some(expiry) = auth["tokens"]["access_token"].as_str().and_then(jwt_expiry) else {
                return Ok(());
            };
            expiry
        }
    };
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("check credential expiry: {error}"))?;
    if expiry
        <= now
            .saturating_add(scenario.timeout)
            .saturating_add(REFRESH_MARGIN)
    {
        let expiry = if expiry <= now {
            "has expired".into()
        } else {
            let seconds = expiry.saturating_sub(now).as_secs().max(1);
            format!("expires in {}m {}s", seconds / 60, seconds % 60)
        };
        let oauth_hint = if scenario.harness == Harness::Claude {
            " Or set CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`."
        } else {
            ""
        };
        return Err(format!(
            "{}: access token {expiry} (minimum remaining lifetime is the scenario timeout plus 5 minutes). Start a normal {} session first to refresh the login.{oauth_hint}",
            source.display(),
            scenario.harness.name()
        ));
    }
    Ok(())
}

fn jwt_expiry(token: &str) -> Option<Duration> {
    let (_, rest) = token.split_once('.')?;
    let (payload, _) = rest.split_once('.')?;
    let mut bytes = Vec::new();
    let mut buffer = 0u16;
    let mut remaining = 0;
    // Decode the base64url payload only. Codex authenticates the token itself.
    for byte in payload.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u16::from(value);
        remaining += 6;
        if remaining >= 8 {
            remaining -= 8;
            bytes.push(u8::try_from((buffer >> remaining) & 0xff).ok()?);
        }
    }
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims["exp"].as_u64().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_claude_expiry_at_the_margin_in_milliseconds() {
        let scenario =
            Scenario::parse(include_str!("../../evals/commit-attribution/scenario.toml")).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1);
        let deadline = 1000 + (scenario.timeout + REFRESH_MARGIN).as_millis();
        let check = |expires| {
            let auth = format!(r#"{{"claudeAiOauth":{{"expiresAt":{expires}}}}}"#);
            check_expiry(
                Path::new(".credentials.json"),
                auth.as_bytes(),
                &scenario,
                now,
            )
        };
        assert!(check(deadline).is_err());
        assert!(check(deadline + 1).is_ok());
    }
}
