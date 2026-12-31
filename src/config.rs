//! Validated configuration and isolated Laravel Rust environment construction.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::PathBuf;

use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};

use crate::error::ConfigError;

const EXTRA_ENV_ALLOWLIST: &[&str] = &["APP_NAME"];
const DATABASE_ENV_ALLOWLIST: &[&str] = &[
    "DB_CONNECTION",
    "DATABASE_URL",
    "DB_MAX_CONNECTIONS",
    "DB_TIME_PRECISION",
    "DB_READ_HOSTS",
    "DB_WRITE_URL",
    "DB_STICKY",
];
const REQUIRED_RUNTIME_DIRECTORIES: &[&str] = &["public", "resources", "storage"];

/// Configuration supplied by the desktop application before starting the server.
///
/// Validation happens inside [`DesktopServer::start`](crate::DesktopServer::start)
/// before the process-wide start gate is consumed, so an invalid configuration
/// returns [`DesktopError::Config`](crate::DesktopError::Config) without
/// affecting a later start attempt.
///
/// Environment values may contain credentials. `Debug` output therefore shows
/// only key names, and validation errors never echo values.
#[derive(Clone, PartialEq, Eq)]
pub struct DesktopConfig {
    /// Absolute path to the prepared Laravel runtime root.
    ///
    /// The root must be an existing directory containing the `public`,
    /// `resources`, and `storage` directories. The package canonicalizes this
    /// path and sets `APP_BASE_PATH` to it; it never falls back to the process
    /// working directory.
    pub app_base_path: PathBuf,
    /// Reviewed non-security application metadata environment entries.
    ///
    /// Only `APP_NAME` is accepted.
    pub extra_env: Vec<(String, String)>,
    /// Reviewed Laravel Rust default-database connection environment entries.
    ///
    /// The accepted keys are `DB_CONNECTION`, `DATABASE_URL`,
    /// `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`,
    /// `DB_WRITE_URL`, and `DB_STICKY`. The application must enable the
    /// matching Laravel Rust database feature.
    pub database_env: Vec<(String, String)>,
}

impl fmt::Debug for DesktopConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let extra_keys: Vec<&str> = self.extra_env.iter().map(|(key, _)| key.as_str()).collect();
        let database_keys: Vec<&str> = self
            .database_env
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();

        f.debug_struct("DesktopConfig")
            .field("app_base_path", &self.app_base_path)
            .field("extra_env_keys", &extra_keys)
            .field("database_env_keys", &database_keys)
            .finish()
    }
}

pub(crate) struct ValidatedConfig {
    app_base_path: String,
    extra_env: Vec<(String, String)>,
    database_env: Vec<(String, String)>,
}

impl DesktopConfig {
    pub(crate) fn validate(&self) -> Result<ValidatedConfig, ConfigError> {
        if !self.app_base_path.is_absolute() {
            return Err(ConfigError::BasePathNotAbsolute(self.app_base_path.clone()));
        }

        let canonical = fs::canonicalize(&self.app_base_path).map_err(|source| {
            ConfigError::BasePathCanonicalize {
                path: self.app_base_path.clone(),
                source,
            }
        })?;

        if !canonical.is_dir() {
            return Err(ConfigError::BasePathNotDirectory(canonical));
        }

        for name in REQUIRED_RUNTIME_DIRECTORIES {
            let path = canonical.join(name);
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(ConfigError::RuntimeDirectoryNotDirectory { name, path });
                }
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ConfigError::MissingRuntimeDirectory { name, path });
                }
                Err(source) => {
                    return Err(ConfigError::RuntimeDirectoryMetadata { name, path, source });
                }
            }
        }

        let app_base_path = canonical
            .to_str()
            .ok_or_else(|| ConfigError::BasePathNotUtf8(canonical.clone()))?
            .to_owned();

        validate_allowlist(
            &self.extra_env,
            "extra_env",
            EXTRA_ENV_ALLOWLIST,
            ConfigError::DisallowedExtraEnvKey,
        )?;
        validate_allowlist(
            &self.database_env,
            "database_env",
            DATABASE_ENV_ALLOWLIST,
            ConfigError::DisallowedDatabaseEnvKey,
        )?;

        Ok(ValidatedConfig {
            app_base_path,
            extra_env: self.extra_env.clone(),
            database_env: self.database_env.clone(),
        })
    }
}

fn validate_allowlist(
    entries: &[(String, String)],
    field: &'static str,
    allowlist: &[&str],
    disallowed: fn(String) -> ConfigError,
) -> Result<(), ConfigError> {
    let mut seen = HashSet::with_capacity(entries.len());

    for (key, _) in entries {
        if !allowlist.contains(&key.as_str()) {
            return Err(disallowed(key.clone()));
        }
        if !seen.insert(key.as_str()) {
            return Err(ConfigError::DuplicateEnvKey {
                field,
                key: key.clone(),
            });
        }
    }

    Ok(())
}

impl ValidatedConfig {
    /// Builds the isolated environment fixed for this desktop server instance.
    pub(crate) fn isolated_env(&self, base_url: &str) -> Env {
        let mut vars = Vec::with_capacity(self.extra_env.len() + self.database_env.len() + 10);

        // Allowlisted entries are applied first; fixed package values are
        // applied last so they always take precedence.
        vars.extend(self.extra_env.iter().cloned());
        vars.extend(self.database_env.iter().cloned());

        vars.push(("APP_BASE_PATH".to_owned(), self.app_base_path.clone()));
        vars.push(("APP_ENV".to_owned(), "production".to_owned()));
        vars.push(("APP_DEBUG".to_owned(), "false".to_owned()));
        vars.push(("APP_URL".to_owned(), base_url.to_owned()));
        vars.push((
            "APP_KEY".to_owned(),
            Encrypter::generate_key(Cipher::Aes256Cbc),
        ));
        vars.push(("CACHE_STORE".to_owned(), "memory".to_owned()));
        vars.push(("SESSION_DRIVER".to_owned(), "memory".to_owned()));
        vars.push(("QUEUE_CONNECTION".to_owned(), "sync".to_owned()));
        vars.push(("LOG_CHANNEL".to_owned(), "stderr".to_owned()));
        vars.push(("LOG_LEVEL".to_owned(), "warn".to_owned()));

        Env::from_iter(vars)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use laravel::Application;
    use laravel::config::app::Environment;
    use tempfile::TempDir;

    use super::DesktopConfig;
    use crate::error::ConfigError;

    fn app_root() -> (TempDir, PathBuf) {
        let temp = tempfile::tempdir().expect("temporary directory");
        for name in ["public", "resources", "storage"] {
            fs::create_dir(temp.path().join(name)).expect("runtime directory");
        }
        let path = temp.path().canonicalize().expect("canonical app root");
        (temp, path)
    }

    fn valid_config(app_root: PathBuf) -> DesktopConfig {
        DesktopConfig {
            app_base_path: app_root,
            extra_env: vec![("APP_NAME".to_owned(), "Configured Desktop App".to_owned())],
            database_env: vec![
                ("DB_CONNECTION".to_owned(), "sqlite".to_owned()),
                (
                    "DATABASE_URL".to_owned(),
                    "sqlite:///tmp/app.sqlite?mode=rwc".to_owned(),
                ),
                ("DB_MAX_CONNECTIONS".to_owned(), "4".to_owned()),
                ("DB_TIME_PRECISION".to_owned(), "3".to_owned()),
                ("DB_READ_HOSTS".to_owned(), "replica.local".to_owned()),
                (
                    "DB_WRITE_URL".to_owned(),
                    "sqlite:///tmp/write.sqlite?mode=rwc".to_owned(),
                ),
                ("DB_STICKY".to_owned(), "true".to_owned()),
            ],
        }
    }

    #[test]
    fn builds_isolated_fixed_environment_and_fresh_keys() {
        let (_temp, root) = app_root();
        let config = valid_config(root.clone());
        let validated = config.validate().expect("valid config");
        let base_url = "http://127.0.0.1:43123";
        let env = validated.isolated_env(base_url);

        let debug = format!("{env:?}");
        assert!(debug.contains("APP_BASE_PATH"));
        assert!(debug.contains("DATABASE_URL"));
        assert!(!debug.contains("sqlite:///tmp"));
        assert!(!debug.contains(&("APP_KEY".to_owned() + "\", \"base64:")));

        let first = Application::configure()
            .replace_env(env)
            .try_create()
            .expect("Laravel application with isolated environment");
        let first_key = first.config().app.key.clone().expect("fresh APP_KEY");
        assert!(first_key.starts_with("base64:"));
        assert_eq!(first.config().app.name, "Configured Desktop App");
        assert_eq!(first.config().app.url, base_url);
        assert_eq!(first.config().app.base_path, root);
        assert_eq!(first.config().app.env, Environment::Production);
        assert!(!first.config().app.debug);
        assert_eq!(first.config().logging.level.as_str(), "warn");

        let second = Application::configure()
            .replace_env(validated.isolated_env(base_url))
            .try_create()
            .expect("second Laravel application");
        let second_key = second.config().app.key.clone().expect("second APP_KEY");
        assert_ne!(first_key, second_key);
    }

    #[test]
    fn rejects_relative_missing_and_incomplete_base_paths() {
        let relative = DesktopConfig {
            app_base_path: PathBuf::from("relative/app"),
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };
        assert!(matches!(
            relative.validate().err(),
            Some(ConfigError::BasePathNotAbsolute(_))
        ));

        let missing = DesktopConfig {
            app_base_path: std::env::temp_dir().join("laravel-rust-desktop-does-not-exist"),
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };
        assert!(matches!(
            missing.validate().err(),
            Some(ConfigError::BasePathCanonicalize { .. })
        ));

        let (_temp, root) = app_root();
        fs::remove_dir(root.join("resources")).expect("remove resources directory");
        let incomplete = DesktopConfig {
            app_base_path: root,
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };
        assert!(matches!(
            incomplete.validate().err(),
            Some(ConfigError::MissingRuntimeDirectory {
                name: "resources",
                ..
            })
        ));

        let (_temp, root) = app_root();
        fs::remove_dir(root.join("storage")).expect("remove storage directory");
        fs::write(root.join("storage"), b"not a directory").expect("storage file");
        let not_directory = DesktopConfig {
            app_base_path: root,
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };
        assert!(matches!(
            not_directory.validate().err(),
            Some(ConfigError::RuntimeDirectoryNotDirectory {
                name: "storage",
                ..
            })
        ));

        let file_path = std::env::temp_dir().join(format!(
            "laravel-rust-desktop-base-path-file-{}",
            std::process::id()
        ));
        fs::write(&file_path, b"file").expect("base path file");
        let file_config = DesktopConfig {
            app_base_path: file_path.clone(),
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };
        assert!(matches!(
            file_config.validate().err(),
            Some(ConfigError::BasePathNotDirectory(_))
        ));
        let _ = fs::remove_file(file_path);
    }

    #[test]
    fn rejects_disallowed_and_duplicate_keys_without_echoing_values() {
        let (_temp, root) = app_root();

        let extra_secret = "extra-secret-value";
        let disallowed_extra = DesktopConfig {
            app_base_path: root.clone(),
            extra_env: vec![("APP_ENV".to_owned(), extra_secret.to_owned())],
            database_env: Vec::new(),
        };
        let error = match disallowed_extra.validate() {
            Ok(_) => panic!("disallowed extra_env key must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(error, ConfigError::DisallowedExtraEnvKey(ref key) if key == "APP_ENV"));
        assert!(!error.to_string().contains(extra_secret));

        let database_secret = "postgres://user:super-secret@localhost/db";
        let disallowed_database = DesktopConfig {
            app_base_path: root.clone(),
            extra_env: Vec::new(),
            database_env: vec![("DATABASE_SECRET".to_owned(), database_secret.to_owned())],
        };
        let error = match disallowed_database.validate() {
            Ok(_) => panic!("disallowed database_env key must be rejected"),
            Err(error) => error,
        };
        assert!(
            matches!(error, ConfigError::DisallowedDatabaseEnvKey(ref key) if key == "DATABASE_SECRET")
        );
        assert!(!error.to_string().contains(database_secret));

        let wrong_list = DesktopConfig {
            app_base_path: root.clone(),
            extra_env: vec![("DB_CONNECTION".to_owned(), "sqlite".to_owned())],
            database_env: vec![("APP_NAME".to_owned(), "Wrong list".to_owned())],
        };
        assert!(matches!(
            wrong_list.validate().err(),
            Some(ConfigError::DisallowedExtraEnvKey(_))
        ));

        let duplicate = DesktopConfig {
            app_base_path: root,
            extra_env: vec![
                ("APP_NAME".to_owned(), "One".to_owned()),
                ("APP_NAME".to_owned(), "Two".to_owned()),
            ],
            database_env: Vec::new(),
        };
        assert!(matches!(
            duplicate.validate().err(),
            Some(ConfigError::DuplicateEnvKey {
                field: "extra_env",
                ref key,
            }) if key == "APP_NAME"
        ));
    }

    #[test]
    fn debug_output_redacts_environment_values() {
        let (_temp, root) = app_root();
        let secret = "postgres://desktop:top-secret@localhost/app";
        let config = DesktopConfig {
            app_base_path: root,
            extra_env: vec![("APP_NAME".to_owned(), "Visible name".to_owned())],
            database_env: vec![("DATABASE_URL".to_owned(), secret.to_owned())],
        };

        let debug = format!("{config:?}");
        assert!(debug.contains("extra_env_keys"));
        assert!(debug.contains("database_env_keys"));
        assert!(debug.contains("APP_NAME"));
        assert!(debug.contains("DATABASE_URL"));
        assert!(!debug.contains(secret));
        assert!(!debug.contains("Visible name"));
    }
}
