//! The login, from the environment or a YAML file in the user's config
//! directory (normally `~/.config/pcast-tui/config.yaml`).

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

const TEMPLATE: &str = "\
# Pocket Casts login for pcast-tui. Keep this file private.
# Put values in single quotes; write a single quote within one as ''.
email: ''
password: ''
";

pub struct Login {
    pub email: String,
    pub password: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    email: Option<String>,
    password: Option<String>,
}

/// The login to use. `POCKETCASTS_EMAIL` and `POCKETCASTS_PASSWORD` take
/// precedence over the file, which is created for the user to fill in if
/// there's none and it's needed.
pub fn login() -> anyhow::Result<Login> {
    let path = config_dir().map(|dir| dir.join(env!("CARGO_PKG_NAME")).join("config.yaml"));
    login_from(|name| std::env::var(name).ok(), path)
}

/// `$XDG_CONFIG_HOME` or `~/.config`, on macOS too, as is usual for
/// terminal programs; `dirs` would pick `~/Library/Application Support`.
#[cfg(unix)]
fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(dirs::home_dir()?.join(".config")))
}

#[cfg(not(unix))]
fn config_dir() -> Option<PathBuf> {
    dirs::config_dir()
}

fn login_from(
    env: impl Fn(&str) -> Option<String>,
    path: Option<PathBuf>,
) -> anyhow::Result<Login> {
    let set = |value: Option<String>| value.filter(|v| !v.is_empty());
    let email = set(env("POCKETCASTS_EMAIL"));
    let password = set(env("POCKETCASTS_PASSWORD"));
    if let (Some(email), Some(password)) = (&email, &password) {
        return Ok(Login {
            email: email.clone(),
            password: password.clone(),
        });
    }

    let path = path.context("set POCKETCASTS_EMAIL and POCKETCASTS_PASSWORD")?;
    let Some(config) = read(&path)? else {
        create(&path).with_context(|| format!("couldn't create {}", path.display()))?;
        bail!(
            "no login yet: fill in your email and password in {}",
            path.display()
        );
    };
    let missing = |name| format!("no {name} in {}", path.display());
    Ok(Login {
        email: email
            .or(set(config.email))
            .with_context(|| missing("email"))?,
        password: password
            .or(set(config.password))
            .with_context(|| missing("password"))?,
    })
}

/// Read the file, or return `None` if it doesn't exist.
fn read(path: &Path) -> anyhow::Result<Option<Config>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("couldn't read {}", path.display())),
    };
    #[cfg(unix)]
    if is_exposed(path) {
        eprintln!(
            "Warning: other users may be able to read your password; run: chmod 600 '{}'",
            path.display()
        );
    }
    match serde_saphyr::from_str(&text) {
        Ok(config) => Ok(Some(config)),
        // The error itself quotes the file, and so maybe the password.
        Err(err) => {
            let line = err
                .location()
                .map(|at| format!(" at line {}", at.line()))
                .unwrap_or_default();
            bail!(
                "{} isn't valid{line}; values with special characters need quotes",
                path.display()
            )
        }
    }
}

#[cfg(unix)]
fn is_exposed(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o077 != 0)
}

/// Write the template, readable only by the user.
fn create(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(TEMPLATE.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config file that's removed again afterwards.
    struct TempConfig(PathBuf);

    impl TempConfig {
        fn new(name: &str) -> Self {
            let dir = format!("{}-{name}-{}", env!("CARGO_PKG_NAME"), std::process::id());
            Self(std::env::temp_dir().join(dir))
        }

        fn path(&self) -> PathBuf {
            self.0.join("pcast-tui").join("config.yaml")
        }

        fn write(&self, text: &str) {
            fs::create_dir_all(self.path().parent().unwrap()).unwrap();
            fs::write(self.path(), text).unwrap();
        }

        fn login(&self, env: &[(&str, &str)]) -> Result<(String, String), String> {
            let env = |name: &str| {
                let (_, value) = env.iter().find(|(n, _)| *n == name)?;
                Some(value.to_string())
            };
            login_from(env, Some(self.path()))
                .map(|login| (login.email, login.password))
                .map_err(|err| format!("{err:#} {err:?}"))
        }
    }

    impl Drop for TempConfig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pair(email: &str, password: &str) -> Result<(String, String), String> {
        Ok((email.into(), password.into()))
    }

    #[test]
    fn reads_the_file() {
        let config = TempConfig::new("read");
        config.write("email: me@example.com\npassword: 'it''s #1: secret'\n");
        assert_eq!(config.login(&[]), pair("me@example.com", "it's #1: secret"));
        // Passwords that look like something else stay as written.
        for password in ["00123", "1e5", "true"] {
            config.write(&format!("email: a\npassword: {password}\n"));
            assert_eq!(config.login(&[]), pair("a", password));
        }
    }

    #[test]
    fn environment_comes_first() {
        let config = TempConfig::new("env");
        let email = ("POCKETCASTS_EMAIL", "env@example.com");
        let password = ("POCKETCASTS_PASSWORD", "from-env");
        // With both set, the file isn't needed, nor created.
        assert_eq!(
            config.login(&[email, password]),
            pair("env@example.com", "from-env")
        );
        assert!(!config.path().exists());

        config.write("email: file@example.com\npassword: from-file\n");
        assert_eq!(config.login(&[email]), pair("env@example.com", "from-file"));
        assert_eq!(
            config.login(&[password, ("POCKETCASTS_EMAIL", "")]),
            pair("file@example.com", "from-env")
        );
    }

    #[test]
    fn creates_a_file_to_fill_in() {
        let config = TempConfig::new("create");
        let err = config.login(&[]).unwrap_err();
        assert!(err.contains("fill in") && err.contains("config.yaml"));
        assert_eq!(fs::read_to_string(config.path()).unwrap(), TEMPLATE);
        #[cfg(unix)]
        assert!(!is_exposed(&config.path()));
        // Still empty.
        assert!(config.login(&[]).unwrap_err().contains("no email in"));

        let filled = TEMPLATE
            .replace("email: ''", "email: 'a'")
            .replace("password: ''", "password: 'b'");
        config.write(&filled);
        assert_eq!(config.login(&[]), pair("a", "b"));
    }

    #[test]
    fn errors_do_not_show_the_password() {
        let config = TempConfig::new("errors");
        for password in [
            "hunter2: x",
            "[hunter2]",
            "\"hunter2",
            "*hunter2",
            "@hunter2",
        ] {
            config.write(&format!("email: a\npassword: {password}\n"));
            let err = config.login(&[]).unwrap_err();
            assert!(err.contains("isn't valid at line 2"), "{err}");
            assert!(!err.contains("hunter2"), "{err}");
        }
    }
}
