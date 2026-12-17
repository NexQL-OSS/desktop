//! Signing in with a cloud account instead of a stored password.
//!
//! A choice in the connection form becomes a `password_command` that asks the
//! person's own CLI (`aws`, `az` or `gcloud`) for a login token. The command
//! runs for every new connection, so a token is never kept past its short
//! life. `nexql-conn` hands the command to `sh -c`, or `cmd /C` on Windows,
//! so every value that goes into it is quoted or refused here.

use nexql_conn::{ConnError, ProfileConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignIn {
    #[default]
    Password,
    AwsIam,
    AzureEntra,
    GoogleIam,
    /// A `password_command` this app did not write.
    Custom,
}

impl SignIn {
    /// What anyone can pick. `Custom` is offered only where it is in use.
    pub const CHOICES: [Self; 4] = [
        Self::Password,
        Self::AwsIam,
        Self::AzureEntra,
        Self::GoogleIam,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Password => "Password",
            Self::AwsIam => "AWS RDS IAM",
            Self::AzureEntra => "Azure Entra ID",
            Self::GoogleIam => "Google Cloud SQL IAM",
            Self::Custom => "Custom",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Password => "",
            Self::AwsIam => {
                "Uses the AWS CLI (aws) and the account you are signed in with there. Host must be the RDS endpoint and User a database user with the rds_iam role."
            }
            Self::AzureEntra => {
                "Uses the Azure CLI (az) and the account you are signed in with there. User is your Entra name, such as you@example.com."
            }
            Self::GoogleIam => {
                "Uses the Google Cloud CLI (gcloud) and the account you are signed in with there. User is that account's email; for a service account, without .gserviceaccount.com."
            }
            Self::Custom => {
                "The password comes from the password_command in config.toml. It is kept as it is."
            }
        }
    }

    /// True for the choices whose token may only travel over TLS.
    pub fn is_cloud(self) -> bool {
        self.cli().is_some()
    }

    /// The program, its full name, and how to sign in with it.
    fn cli(self) -> Option<(&'static str, &'static str, &'static str)> {
        match self {
            Self::AwsIam => Some(("aws", "AWS CLI", "aws sso login")),
            Self::AzureEntra => Some(("az", "Azure CLI", "az login")),
            Self::GoogleIam => Some(("gcloud", "Google Cloud CLI", "gcloud auth login")),
            Self::Password | Self::Custom => None,
        }
    }
}

/// True when `sslmode` never falls back to a plain connection.
pub fn is_tls(sslmode: &str) -> bool {
    ["require", "verify-ca", "verify-full"]
        .iter()
        .any(|mode| sslmode.trim().eq_ignore_ascii_case(mode))
}

/// What a token is asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoginTarget<'a> {
    pub host: &'a str,
    pub port: u16,
    pub user: &'a str,
    /// AWS only. Read from the RDS endpoint when empty.
    pub region: Option<&'a str>,
    /// AWS only: a named profile of the AWS CLI.
    pub aws_profile: Option<&'a str>,
}

/// Apps started from the macOS Finder get a short `PATH` without the folders
/// these CLIs are installed in.
const MAC_PATH: &str =
    "PATH=\"$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/google-cloud-sdk/bin\" ";

/// The `password_command` for `sign_in` on this system. `None` for a password.
pub fn command(sign_in: SignIn, target: LoginTarget) -> Result<Option<String>, String> {
    let Some(command) = command_for(sign_in, target, cfg!(windows))? else {
        return Ok(None);
    };
    Ok(Some(if cfg!(target_os = "macos") {
        format!("{MAC_PATH}{command}")
    } else {
        command
    }))
}

fn command_for(
    sign_in: SignIn,
    target: LoginTarget,
    windows: bool,
) -> Result<Option<String>, String> {
    Ok(match sign_in {
        SignIn::Password | SignIn::Custom => None,
        SignIn::AwsIam => {
            let mut command = format!(
                "aws rds generate-db-auth-token --hostname {} --port {} --username {}",
                quote("Host", target.host, windows)?,
                target.port,
                quote("User", target.user, windows)?,
            );
            for (option, label, value) in [
                (
                    "--region",
                    "AWS region",
                    target.region.or_else(|| region_of(target.host)),
                ),
                ("--profile", "AWS profile", target.aws_profile),
            ] {
                if let Some(value) = value {
                    command.push_str(&format!(" {option} {}", quote(label, value, windows)?));
                }
            }
            Some(command)
        }
        SignIn::AzureEntra => Some(
            "az account get-access-token --resource https://ossrdbms-aad.database.windows.net \
             --query accessToken --output tsv"
                .into(),
        ),
        SignIn::GoogleIam => Some("gcloud sql generate-login-token".into()),
    })
}

/// `name.abc123.eu-west-1.rds.amazonaws.com` is in `eu-west-1`.
fn region_of(host: &str) -> Option<&str> {
    let (before, _) = host.split_once(".rds.amazonaws.com")?;
    before.rsplit_once('.').map(|(_, region)| region)
}

/// One value as one word of the command, or why it cannot be one.
fn quote(label: &str, value: &str, windows: bool) -> Result<String, String> {
    if value.is_empty() {
        return Err(format!("{label} is required for this sign-in."));
    }
    // A leading dash would be read as an option, and the AWS CLI loads
    // `file://` values from disk. `${env:…}` is expanded before the shell sees
    // the command, quotes or not.
    if value.starts_with('-') || value.contains("://") || value.contains("${") {
        return Err(format!("{label} \"{value}\" cannot be used here."));
    }
    if let Some(bad) = value.chars().find(|c| !c.is_ascii() || c.is_control()) {
        return Err(format!(
            "{label} cannot contain {bad:?} with this sign-in."
        ));
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || "._@:/+-".contains(c);
    if value.chars().all(plain) {
        return Ok(value.to_string());
    }
    if windows {
        // `cmd` has no quoting that survives the way the command is started.
        return Err(format!(
            "{label} can only have letters, digits and . _ @ : / + - with this sign-in on Windows."
        ));
    }
    Ok(format!("'{}'", value.replace('\'', r"'\''")))
}

/// Splits what [`quote`] put together. `None` for an open quote.
fn words(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        if c == ' ' {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_with(String::new);
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => word.push(c),
                }
            },
            '\\' => word.push(chars.next()?),
            c => word.push(c),
        }
    }
    words.extend(word);
    Some(words)
}

/// Which cloud CLI a command asks for a token, whoever wrote it.
fn cloud_of(command: &str) -> Option<SignIn> {
    let command = command.strip_prefix(MAC_PATH).unwrap_or(command).trim();
    [
        ("aws rds generate-db-auth-token", SignIn::AwsIam),
        ("az account get-access-token", SignIn::AzureEntra),
        ("gcloud sql generate-login-token", SignIn::GoogleIam),
    ]
    .into_iter()
    .find(|(start, _)| command.starts_with(start))
    .map(|(_, sign_in)| sign_in)
}

/// A saved `password_command` as the form shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detected {
    pub sign_in: SignIn,
    pub region: Option<String>,
    pub aws_profile: Option<String>,
}

/// Reads `command` back. Only a command this app would write again, word for
/// word, for this server is one of the cloud choices. Anything else (another
/// host, extra options) is `Custom`, so that saving never changes it.
pub fn detect(command: Option<&str>, host: &str, port: u16, user: &str) -> Detected {
    let Some(command) = command else {
        return Detected::default();
    };
    let custom = Detected {
        sign_in: SignIn::Custom,
        ..Detected::default()
    };
    let Some(sign_in) = cloud_of(command) else {
        return custom;
    };
    let bare = command.strip_prefix(MAC_PATH).unwrap_or(command);
    let Some(words) = words(bare) else {
        return custom;
    };
    let option = |name: &str| {
        let at = words.iter().position(|w| w == name)?;
        words.get(at + 1).cloned()
    };
    let found = Detected {
        sign_in,
        region: option("--region"),
        aws_profile: option("--profile"),
    };
    let target = LoginTarget {
        host,
        port,
        user,
        region: found.region.as_deref(),
        aws_profile: found.aws_profile.as_deref(),
    };
    match command_for(sign_in, target, cfg!(windows)) {
        Ok(Some(again)) if again == bare => found,
        _ => custom,
    }
}

/// [`detect`] for a saved profile.
fn detect_profile(profile: &ProfileConfig) -> SignIn {
    detect(
        profile.password_command.as_deref(),
        profile.host.as_deref().unwrap_or_default(),
        profile.port.unwrap_or(5432),
        profile.user.as_deref().unwrap_or_default(),
    )
    .sign_in
}

/// Holds a cloud sign-in to TLS: a token must never cross the network in the
/// clear. Modes that merely prefer TLS are raised to `require`. A profile given
/// as a URL was written by hand and says itself what it wants.
pub fn enforce_tls(profile: &ProfileConfig) -> Result<Option<ProfileConfig>, String> {
    let sign_in = detect_profile(profile);
    let sslmode = profile.sslmode.as_deref().unwrap_or_default();
    if profile.url.is_some() || !sign_in.is_cloud() || is_tls(sslmode) {
        return Ok(None);
    }
    if sslmode.eq_ignore_ascii_case("disable") {
        return Err(tls_needed(sign_in));
    }
    Ok(Some(ProfileConfig {
        sslmode: Some("require".into()),
        ..profile.clone()
    }))
}

pub fn tls_needed(sign_in: SignIn) -> String {
    format!(
        "{} needs an encrypted connection. Set SSL / TLS to Require, Verify CA or Verify Full.",
        sign_in.label()
    )
}

/// Why no password could be found, naming the CLI when one was asked.
pub fn explain(profile: &ProfileConfig, error: &ConnError) -> String {
    let cloud = profile.password_command.as_deref().and_then(cloud_of);
    let Some((sign_in, (program, name, login))) = cloud.and_then(|s| Some((s, s.cli()?))) else {
        return error.to_string();
    };
    match error {
        // 127 is how `sh` says that there is no such program.
        ConnError::PasswordCommand(why)
            if why.contains("status: 127") || (cfg!(windows) && !is_installed(program)) =>
        {
            format!(
                "{} needs the {name}, and \"{program}\" was not found. Install it, run \"{login}\", then restart NexQL if it is still not found.",
                sign_in.label()
            )
        }
        ConnError::PasswordCommand(why) => format!(
            "The {name} gave no login token. You may need to run \"{login}\". It said: {}",
            why.trim()
        ),
        ConnError::EmptyPasswordCommand => {
            format!("The {name} gave no login token. You may need to run \"{login}\".")
        }
        other => other.to_string(),
    }
}

/// Windows: whether `program` is on the `PATH`, as `cmd` would look it up.
fn is_installed(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            ["exe", "cmd", "bat"]
                .iter()
                .any(|ext| dir.join(format!("{program}.{ext}")).is_file())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RDS: &str = "app.abc123.eu-west-1.rds.amazonaws.com";

    fn target<'a>(user: &'a str, aws_profile: Option<&'a str>) -> LoginTarget<'a> {
        LoginTarget {
            host: RDS,
            port: 5432,
            user,
            region: None,
            aws_profile,
        }
    }

    #[test]
    fn aws_command_names_the_server_user_region_and_profile() {
        let command = command_for(SignIn::AwsIam, target("app", Some("prod")), true)
            .unwrap()
            .unwrap();
        assert_eq!(
            command,
            format!(
                "aws rds generate-db-auth-token --hostname {RDS} --port 5432 --username app \
                 --region eu-west-1 --profile prod"
            )
        );
        assert_eq!(region_of("db.internal"), None);
    }

    #[test]
    fn values_cannot_break_out_of_the_command() {
        assert_eq!(
            quote("User", "a'; rm -rf ~ #", false).unwrap(),
            r"'a'\''; rm -rf ~ #'"
        );
        assert_eq!(quote("User", "$(id)", false).unwrap(), "'$(id)'");
        for bad in ["a&calc", "a b", "%PATH%", "a\"b", "a^b", "a|b", "$(id)"] {
            assert!(quote("User", bad, true).is_err(), "{bad}");
        }
        for windows in [false, true] {
            for bad in [
                "",
                "--endpoint-url=x",
                "file:///etc/passwd",
                "${env:X}",
                "a\nb",
                "é",
            ] {
                assert!(quote("User", bad, windows).is_err(), "{bad:?}");
            }
        }
    }

    #[test]
    fn saved_commands_are_recognised_only_when_they_are_ours() {
        // Quoting is not available on Windows.
        let name = if cfg!(windows) { "team" } else { "my team's" };
        let saved = command(SignIn::AwsIam, target("app", Some(name)))
            .unwrap()
            .unwrap();
        let found = detect(Some(&saved), RDS, 5432, "app");
        assert_eq!(found.sign_in, SignIn::AwsIam);
        assert_eq!(found.region.as_deref(), Some("eu-west-1"));
        assert_eq!(found.aws_profile.as_deref(), Some(name));
        // The command is for another server than the profile's.
        assert_eq!(
            detect(Some(&saved), "db-alias.corp", 5432, "app").sign_in,
            SignIn::Custom
        );
        for sign_in in [SignIn::AzureEntra, SignIn::GoogleIam] {
            let saved = command(sign_in, target("me@x.org", None)).unwrap().unwrap();
            assert_eq!(detect(Some(&saved), RDS, 5432, "me@x.org").sign_in, sign_in);
            let more = format!("{saved} --verbose");
            assert_eq!(
                detect(Some(&more), RDS, 5432, "me@x.org").sign_in,
                SignIn::Custom
            );
        }
        assert_eq!(
            detect(Some("op read op://v/p"), RDS, 5432, "app").sign_in,
            SignIn::Custom
        );
        assert_eq!(detect(None, RDS, 5432, "app").sign_in, SignIn::Password);
    }

    #[test]
    fn tokens_only_travel_over_tls() {
        let mut profile = ProfileConfig {
            host: Some("db".into()),
            user: Some("me".into()),
            password_command: command(SignIn::GoogleIam, target("me", None)).unwrap(),
            ..Default::default()
        };
        let raised = enforce_tls(&profile).unwrap().unwrap();
        assert_eq!(raised.sslmode.as_deref(), Some("require"));
        profile.sslmode = Some("disable".into());
        assert!(enforce_tls(&profile).is_err());
        profile.sslmode = Some("verify-full".into());
        assert!(enforce_tls(&profile).unwrap().is_none());
        // Someone's own command is theirs to run as they like.
        profile.password_command = Some("op read op://v/p".into());
        profile.sslmode = None;
        assert!(enforce_tls(&profile).unwrap().is_none());
    }

    #[test]
    fn a_missing_cli_is_named() {
        let profile = ProfileConfig {
            password_command: Some("az account get-access-token --output tsv".into()),
            ..Default::default()
        };
        let missing =
            ConnError::PasswordCommand("exit exit status: 127: sh: az: command not found".into());
        assert!(explain(&profile, &missing).contains("\"az\" was not found"));
        let other = ConnError::Config("bad".into());
        assert_eq!(explain(&profile, &other), other.to_string());
    }
}
