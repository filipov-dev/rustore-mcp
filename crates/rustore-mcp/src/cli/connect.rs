//! `rustore-mcp connect` — подключение сервера к MCP-клиенту одной командой.
//!
//! Сценарий: ключ RuStore API профиля (рабочий сохранённый можно оставить, иначе — новый из
//! файла: `--key-file` или путь, который спросит терминал) → проверка получением токена и
//! списка приложений → ключ в системное хранилище, клиент и имена пакетов в
//! `profiles.toml` (новый профиль — только чтение; настройки существующего не меняются) →
//! запись сервера в конфигурацию клиента после подтверждения. Права и остальные настройки
//! меняет только `rustore-mcp ui`, поэтому одобрения `connect` не просит. Ключ не проходит
//! через агента и не попадает ни в аргументы, ни в конфигурацию клиента: клиент получает
//! только команду `rustore-mcp serve --profile <профиль>`.

use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use mcp_kit::registrations::ConfigPaths;
use rustore_api::auth::{AuthError, KeyStore, KeyringStore};

use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{
    ClientKind, Scope, ServerSpec, codex, default_server_name, validate_new_server_name,
};
use crate::login::{KeySource, offer_to_delete_key_file, store_new_key};
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo, validate_package_name, validate_profile_name};
use crate::ui::{TerminalUi, Ui};
use crate::verify::{ApiVerifier, KeyVerifier};

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
The server works with one RuStore API key of a company: create it in the RuStore console \
(Company > RuStore API), tick the API methods and the apps it may use, and save the private key \
to a file. connect reads the key from --key-file (or asks for the path in a terminal), checks it \
by getting a token and listing the apps, and stores it only in the system keychain under the \
profile name. If the profile already has a working key, connect offers to keep it.

The client config gets only the command `rustore-mcp serve --profile <profile>`; never the key, \
tokens or settings. The settings are in the profile: the access, the extra directories, \
toolsets, custom tools and limits are changed only with `rustore-mcp ui`. A new profile is \
read-only. connect does not change the settings of an existing profile.

If the client already has an entry with this name: an entry that runs rustore-mcp (for example, \
with flags of earlier versions) gets the new command. Codex keeps the rest of the entry. Claude \
Code can only replace the whole entry, so connect first reads the entry: if it already has this \
command, it stays as it is; if it sets environment variables, connect changes nothing (even with \
--yes) and says what to do. An entry of another server is replaced only after an explicit answer \
in a terminal.

The server name in the client is rustore for the default profile and rustore-<profile> for \
others; it may not be longer than 17 characters, so that the full tool names \
(mcp__<server>__<tool>) fit the 64-character limit of the clients. Use a separate profile for \
every company key.")]
pub struct ConnectArgs {
    /// MCP client to register the server in.
    #[arg(value_enum)]
    pub client: ClientKind,
    /// Profile name (one profile per RuStore API key).
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// MCP server name in the client config [default: rustore for the default profile,
    /// rustore-<profile> for others].
    #[arg(long)]
    pub name: Option<String>,
    /// Where to register the server in the client. Codex supports only `user`.
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,
    /// File with the RuStore API key: JSON with keyId and privateKey, or only the private
    /// key (then pass --key-id or answer the question).
    #[arg(long, value_name = "PATH")]
    pub key_file: Option<PathBuf>,
    /// Key ID (keyId) of the key, shown next to it in the RuStore console.
    #[arg(long, value_name = "ID")]
    pub key_id: Option<String>,
    /// Default package name of the profile's apps (repeatable), shown to the agent.
    #[arg(long = "package", value_name = "NAME")]
    pub packages: Vec<String>,
    /// Do not ask for confirmation: keep a working stored key and change the client config.
    ///
    /// An entry with the same name that does not run rustore-mcp is never replaced with --yes.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Store the key without checking it against the RuStore API.
    #[arg(long)]
    pub no_verify: bool,
}

pub async fn run(args: ConnectArgs) -> anyhow::Result<()> {
    let exe =
        mcp_kit::exe::registration_path().context("cannot determine the path of rustore-mcp")?;
    let codex_home = match args.client {
        ClientKind::Codex => codex::default_codex_home()?,
        ClientKind::ClaudeCode => PathBuf::new(),
    };
    let verifier = if args.no_verify {
        None
    } else {
        Some(ApiVerifier::new()?)
    };
    let mut env = ConnectEnv {
        store: &KeyringStore,
        repo: &ProfileRepo::open_default()?,
        verifier: verifier.as_ref(),
        runner: &mut SystemRunner,
        ui: &mut TerminalUi,
        exe,
        paths: ConfigPaths::discover(std::env::current_dir().ok().as_deref()),
        codex_home,
    };
    connect(&mut env, &args).await
}

/// Зависимости `connect`; в тестах подменяются хранилищем в памяти и временными каталогами.
pub struct ConnectEnv<'a, V> {
    pub store: &'a dyn KeyStore,
    pub repo: &'a ProfileRepo,
    /// Проверка ключа; `None` — `--no-verify`.
    pub verifier: Option<&'a V>,
    pub runner: &'a mut dyn CommandRunner,
    pub ui: &'a mut dyn Ui,
    pub exe: PathBuf,
    /// Файлы, в которых ищется готовая запись Claude Code.
    pub paths: ConfigPaths,
    pub codex_home: PathBuf,
}

pub async fn connect<V: KeyVerifier>(
    env: &mut ConnectEnv<'_, V>,
    args: &ConnectArgs,
) -> anyhow::Result<()> {
    let client = args.client;
    let profile = args.profile.as_str();
    validate_profile_name(profile)?;

    // Всё, что можно проверить без вопросов, — до первого вопроса пользователю.
    for package in &args.packages {
        validate_package_name(package)?;
    }
    env.repo.settings(profile)?;
    let name = args
        .name
        .clone()
        .unwrap_or_else(|| default_server_name(profile));
    validate_new_server_name(&name)?;
    let spec = ServerSpec::new(&name, &env.exe, profile)?;
    let up_to_date = match client {
        ClientKind::ClaudeCode => claude::is_up_to_date(&env.paths, args.scope, &spec)?,
        ClientKind::Codex => {
            codex::ensure_scope(args.scope)?;
            false
        }
    };
    if client == ClientKind::ClaudeCode && !up_to_date {
        claude::ensure_available(env.runner)?;
    }

    let key_file = profile_key(env, args, profile).await?;

    // Профиль читается перед самой записью: пока шли вопросы, его настройки могли изменить.
    let mut settings = env.repo.settings(profile)?;
    settings.client = Some(client.name().to_owned());
    if !args.packages.is_empty() {
        settings.packages = args.packages.clone();
    }
    env.repo.upsert(profile, settings)?;
    env.ui.say(&format!(
        "Profile `{profile}` saved to {}.",
        env.repo.path().display()
    ));

    let registered = match client {
        ClientKind::ClaudeCode if up_to_date => {
            env.ui.say("Claude Code config already up to date.");
            true
        }
        ClientKind::ClaudeCode => {
            claude::register(env.runner, env.ui, args.scope, &spec, args.yes)?
        }
        ClientKind::Codex => codex::register(env.ui, &env.codex_home, &spec, args.yes)?,
    };
    if registered {
        env.ui.say(&format!(
            "Done: {} now runs `{}` as MCP server `{}`. Restart the client to pick it up.",
            client.display_name(),
            spec.display(),
            spec.name
        ));
    } else {
        env.ui.say(&format!(
            "{} config was not changed. The key and profile are kept; re-run \
             `rustore-mcp connect {}` to register later.",
            client.display_name(),
            client.name()
        ));
    }
    env.ui.say(&format!(
        "The access (read-only for a new profile), directories, toolsets and the other settings \
         of profile `{profile}` are changed with `rustore-mcp ui`."
    ));
    if let Some(file) = &key_file {
        offer_to_delete_key_file(env.ui, file);
    }
    Ok(())
}

/// Ключ профиля: рабочий сохранённый можно оставить, иначе — новый из файла. Возвращает
/// путь файла нового ключа (его можно предложить удалить в конце).
async fn profile_key<V: KeyVerifier>(
    env: &mut ConnectEnv<'_, V>,
    args: &ConnectArgs,
    profile: &str,
) -> anyhow::Result<Option<PathBuf>> {
    // Новый ключ из флага заменяет сохранённый без вопросов.
    if args.key_file.is_none() {
        let stored = match env.store.get(profile) {
            Ok(key) => Some(key),
            Err(AuthError::NotFound { .. }) => None,
            Err(err @ AuthError::Corrupted { .. }) => {
                env.ui.say(&format!("{err}; a new key is needed."));
                None
            }
            Err(err) => return Err(err.into()),
        };
        let keep = match (&stored, env.verifier) {
            (None, _) => false,
            (Some(key), Some(verifier)) => match verifier.check(key).await {
                Ok(outcome) => {
                    env.ui.say(&format!(
                        "Profile `{profile}` already has a working key {}: {outcome}.",
                        key.key_id().masked()
                    ));
                    args.yes || env.ui.confirm("Keep the stored key?", true)?
                }
                Err(err) => {
                    env.ui.say(&format!(
                        "The stored key of profile `{profile}` does not work ({err:#}); a new \
                         key is needed."
                    ));
                    false
                }
            },
            (Some(key), None) => {
                env.ui.say(&format!(
                    "Profile `{profile}` already has a stored key {} (not checked: \
                     --no-verify).",
                    key.key_id().masked()
                ));
                args.yes || env.ui.confirm("Keep the stored key?", true)?
            }
        };
        if keep {
            env.ui.say("Keeping the stored key.");
            return Ok(None);
        }
    }
    let source = match &args.key_file {
        Some(path) => KeySource::File(path),
        None => KeySource::Ask,
    };
    let new_key = store_new_key(
        env.store,
        env.verifier,
        env.ui,
        profile,
        source,
        args.key_id.as_deref(),
    )
    .await?;
    Ok(new_key.file)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use mcp_kit::settings::{Limits, ProfileConfig};
    use mcp_kit::{AccessLevel, ProfileAccess};
    use rustore_api::auth::MemoryStore;
    use rustore_api::{ApiKey, testing};

    use super::*;
    use crate::clients::TEST_EXE;
    use crate::clients::claude::testing::FakeRunner;
    use crate::profiles::ProfileSettings;
    use crate::ui::testing::ScriptedUi;
    use crate::verify::testing::{EditingVerifier, FakeVerifier};

    struct Fixture {
        dir: tempfile::TempDir,
        store: MemoryStore,
        repo: ProfileRepo,
        verifier: FakeVerifier,
        no_verify: bool,
        runner: FakeRunner,
        ui: ScriptedUi,
        paths: ConfigPaths,
        codex_home: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self {
                store: MemoryStore::new(),
                repo: ProfileRepo::in_dir(dir.path().join("config")),
                verifier: FakeVerifier {
                    apps: Some(1),
                    ..FakeVerifier::default()
                },
                no_verify: false,
                runner: FakeRunner::default(),
                ui: ScriptedUi::default(),
                paths: ConfigPaths {
                    claude_json: Some(dir.path().join(".claude.json")),
                    project_mcp_json: Some(dir.path().join(".mcp.json")),
                    codex_config: None,
                },
                codex_home: dir.path().join("codex"),
                dir,
            }
        }

        fn answers(&mut self, values: &[&str]) {
            self.ui.answers = values.iter().map(|value| (*value).to_owned()).collect();
        }

        /// Файл ключа в формате JSON с keyId.
        fn key_file(&self) -> PathBuf {
            let path = self.dir.path().join("key.json");
            let text = serde_json::json!({
                "keyId": testing::TEST_KEY_ID,
                "privateKey": testing::private_key_base64()
            });
            fs::write(&path, text.to_string()).unwrap();
            path
        }

        async fn connect(&mut self, args: &ConnectArgs) -> anyhow::Result<()> {
            let mut env = ConnectEnv {
                store: &self.store,
                repo: &self.repo,
                verifier: (!self.no_verify).then_some(&self.verifier),
                runner: &mut self.runner,
                ui: &mut self.ui,
                exe: PathBuf::from(TEST_EXE),
                paths: self.paths.clone(),
                codex_home: self.codex_home.clone(),
            };
            connect(&mut env, args).await
        }

        /// Записывает запись `rustore` в конфигурацию Claude Code (`.claude.json` или
        /// `.mcp.json`).
        fn claude_entry(&self, scope: Scope, command: &str, env: serde_json::Value) {
            let path = match scope {
                Scope::User => &self.paths.claude_json,
                Scope::Project => &self.paths.project_mcp_json,
            };
            let config = serde_json::json!({"mcpServers": {"rustore": {
                "command": command, "args": ["serve", "--profile", "default"], "env": env
            }}});
            fs::write(path.as_ref().unwrap(), config.to_string()).unwrap();
        }

        fn codex_config(&self) -> Option<String> {
            fs::read_to_string(codex::config_path(&self.codex_home)).ok()
        }
    }

    fn args(client: ClientKind) -> ConnectArgs {
        ConnectArgs {
            client,
            profile: DEFAULT_PROFILE.into(),
            name: None,
            scope: Scope::User,
            key_file: None,
            key_id: None,
            packages: Vec::new(),
            yes: false,
            no_verify: false,
        }
    }

    /// Аргументы `serve` в TOML-записи Codex.
    fn toml_args(args: &[&str]) -> String {
        format!("args = {args:?}")
    }

    #[tokio::test]
    async fn first_codex_run_stores_key_profile_and_config() {
        let mut fx = Fixture::new();
        let file = fx.key_file();
        fx.answers(&["y"]);
        let mut args = args(ClientKind::Codex);
        args.key_file = Some(file.clone());
        args.packages = vec!["com.example.app".into()];

        fx.connect(&args).await.unwrap();

        assert_eq!(
            fx.store.get("default").unwrap().key_id().as_str(),
            testing::TEST_KEY_ID
        );
        // Новый профиль — только чтение, наборы по умолчанию.
        assert_eq!(
            fx.repo.get("default").unwrap().unwrap(),
            ProfileSettings {
                client: Some("codex".into()),
                packages: vec!["com.example.app".into()],
                ..ProfileSettings::default()
            }
        );

        let config = fx.codex_config().unwrap();
        assert!(config.contains("[mcp_servers.rustore]"), "{config}");
        assert!(
            config.contains(&toml_args(&["serve", "--profile", "default"])),
            "{config}"
        );
        // Ключ не выводится и не попадает ни в конфиг клиента, ни в профили.
        let output = fx.ui.text();
        let private = testing::private_key_base64();
        for text in [
            &output,
            &config,
            &fs::read_to_string(fx.repo.path()).unwrap(),
        ] {
            assert!(!text.contains(testing::TEST_KEY_ID), "{text}");
            assert!(!text.contains(&private[..64]), "{text}");
        }
        assert!(output.contains("Key is valid"), "{output}");
        assert!(output.contains("`rustore-mcp ui`"), "{output}");
        // Без терминала файл ключа не трогается.
        assert!(file.exists());
        assert!(fx.runner.calls.is_empty());
    }

    #[tokio::test]
    async fn rerun_keeps_working_key_or_replaces_broken_one() {
        let mut fx = Fixture::new();
        fx.store.set("ci", &testing::api_key()).unwrap();
        let mut args = args(ClientKind::Codex);
        args.profile = "ci".into();
        // «Оставить ключ?» — по умолчанию да; затем запись конфига.
        fx.answers(&["", "y"]);
        fx.connect(&args).await.unwrap();
        assert_eq!(
            fx.ui.questions,
            ["Keep the stored key?", "Write the Codex config?"]
        );
        let config = fx.codex_config().unwrap();
        assert!(config.contains("[mcp_servers.rustore-ci]"), "{config}");
        assert!(fx.ui.text().contains("already has a working key"));

        // `--yes` оставляет рабочий ключ без вопроса.
        let mut fx = Fixture::new();
        fx.store.set("default", &testing::api_key()).unwrap();
        let mut yes = args.clone();
        yes.profile = DEFAULT_PROFILE.into();
        yes.yes = true;
        fx.connect(&yes).await.unwrap();
        assert!(fx.ui.questions.is_empty());

        // Неработающий ключ заменяется новым из файла, о котором спрашивает терминал.
        let mut fx = Fixture::new();
        fx.verifier = FakeVerifier::failing("RuStore rejected the API key");
        fx.store.set("default", &testing::api_key()).unwrap();
        let mut fx_ui = ScriptedUi::answering(&[]);
        std::mem::swap(&mut fx.ui, &mut fx_ui);
        let err = fx.connect(&yes).await.unwrap_err();
        assert!(fx.ui.text().contains("does not work"), "{}", fx.ui.text());
        assert!(err.to_string().contains("--key-file"), "{err}");
    }

    #[tokio::test]
    async fn key_file_replaces_stored_key_and_can_be_deleted() {
        let mut fx = Fixture::new();
        let other = ApiKey::new("other-key-id-0002", &testing::private_key_base64()).unwrap();
        fx.store.set("default", &other).unwrap();
        let file = fx.key_file();
        // Терминал: запись конфига, затем удаление файла ключа.
        fx.ui = ScriptedUi::answering(&["y", "y"]);
        let mut args = args(ClientKind::Codex);
        args.key_file = Some(file.clone());
        fx.connect(&args).await.unwrap();
        assert_eq!(
            fx.store.get("default").unwrap().key_id().as_str(),
            testing::TEST_KEY_ID
        );
        assert!(!file.exists(), "{}", fx.ui.text());
        assert!(fx.ui.text().contains("replaced"), "{}", fx.ui.text());
    }

    #[tokio::test]
    async fn keeps_the_settings_of_an_existing_profile() {
        let mut settings = ProfileSettings {
            client: Some("claude-code".into()),
            packages: vec!["com.example.app".into()],
            ..ProfileSettings::default()
        };
        settings.set_config(&ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Destructive, vec!["/srv/apk".into()]),
            toolsets: vec!["push".into()],
            dynamic_toolsets: true,
            tools_file: vec!["/srv/tools.toml".into()],
            limits: Limits {
                timeout: Some(30),
                max_response_bytes: Some(4096),
                log_level: Some("info".into()),
            },
        });
        for client in [ClientKind::Codex, ClientKind::ClaudeCode] {
            let mut fx = Fixture::new();
            fx.store.set("default", &testing::api_key()).unwrap();
            fx.repo.upsert("default", settings.clone()).unwrap();
            let mut args = args(client);
            args.yes = true;
            fx.connect(&args).await.unwrap();

            let saved = fx.repo.get("default").unwrap().unwrap();
            let expected = ProfileSettings {
                client: Some(client.name().into()),
                ..settings.clone()
            };
            assert_eq!(saved, expected);
            // Настройки профиля в регистрацию не попадают.
            if client == ClientKind::Codex {
                let config = fx.codex_config().unwrap();
                assert!(
                    config.contains(&toml_args(&["serve", "--profile", "default"])),
                    "{config}"
                );
            } else {
                let add = &fx.runner.calls[1];
                assert!(add.ends_with(&["serve", "--profile", "default"].map(String::from)));
            }
        }
    }

    #[tokio::test]
    async fn settings_changed_during_the_questions_are_kept() {
        let mut fx = Fixture::new();
        let wide = ProfileSettings {
            allow_write: true,
            allow_destructive: true,
            ..ProfileSettings::default()
        };
        fx.repo.upsert("default", wide).unwrap();
        fx.store.set("default", &testing::api_key()).unwrap();
        let narrowed = ProfileSettings {
            timeout: Some(30),
            ..ProfileSettings::default()
        };
        let verifier = EditingVerifier {
            repo: &fx.repo,
            profile: "default",
            settings: narrowed.clone(),
        };
        let mut env = ConnectEnv {
            store: &fx.store,
            repo: &fx.repo,
            verifier: Some(&verifier),
            runner: &mut fx.runner,
            ui: &mut fx.ui,
            exe: PathBuf::from(TEST_EXE),
            paths: fx.paths.clone(),
            codex_home: fx.codex_home.clone(),
        };
        let mut args = args(ClientKind::Codex);
        args.yes = true;
        connect(&mut env, &args).await.unwrap();
        let expected = ProfileSettings {
            client: Some("codex".into()),
            ..narrowed
        };
        assert_eq!(fx.repo.get("default").unwrap(), Some(expected));
    }

    #[tokio::test]
    async fn declined_config_write_keeps_key_and_profile() {
        let mut fx = Fixture::new();
        let mut args = args(ClientKind::Codex);
        args.key_file = Some(fx.key_file());
        fx.answers(&["n"]);
        fx.connect(&args).await.unwrap();
        assert!(fx.codex_config().is_none());
        assert!(fx.store.contains("default").unwrap());
        assert_eq!(
            fx.repo.get("default").unwrap().unwrap().client.as_deref(),
            Some("codex")
        );
        assert!(fx.ui.text().contains("config was not changed"));
    }

    #[tokio::test]
    async fn failed_check_stores_nothing() {
        let mut fx = Fixture::new();
        fx.verifier = FakeVerifier::failing("RuStore rejected the API key");
        let mut args = args(ClientKind::Codex);
        args.key_file = Some(fx.key_file());
        let err = fx.connect(&args).await.unwrap_err();
        assert!(err.to_string().contains("Nothing was stored"), "{err}");
        assert!(!fx.store.contains("default").unwrap());
        assert!(fx.codex_config().is_none());
        assert_eq!(fx.repo.get("default").unwrap(), None);

        // --no-verify сохраняет ключ без проверки.
        fx.no_verify = true;
        let mut args = args.clone();
        args.no_verify = true;
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.store.contains("default").unwrap());
        assert!(fx.ui.text().contains("--no-verify"));
    }

    #[tokio::test]
    async fn claude_flow_with_custom_name_and_project_scope() {
        let mut fx = Fixture::new();
        fx.store.set("default", &testing::api_key()).unwrap();
        fx.answers(&["", "y"]);
        let mut args = args(ClientKind::ClaudeCode);
        args.scope = Scope::Project;
        args.name = Some("rustore-work".into());
        fx.connect(&args).await.unwrap();

        assert_eq!(
            fx.runner.calls,
            [
                vec!["--version".to_owned()],
                claude::add_args(
                    Scope::Project,
                    &ServerSpec {
                        name: "rustore-work".into(),
                        command: TEST_EXE.into(),
                        args: vec!["serve".into(), "--profile".into(), "default".into()],
                    }
                )
            ]
        );
        let settings = fx.repo.get("default").unwrap().unwrap();
        assert_eq!(settings.client.as_deref(), Some("claude-code"));
        assert!(fx.codex_config().is_none());
    }

    #[tokio::test]
    async fn claude_entry_with_environment_is_not_replaced() {
        for (scope, yes) in [
            (Scope::User, false),
            (Scope::User, true),
            (Scope::Project, true),
        ] {
            let mut fx = Fixture::new();
            let env = serde_json::json!({"HTTPS_PROXY": "s3cr3t", "RUST_LOG": "s3cr3t"});
            fx.claude_entry(scope, "/old/rustore-mcp", env);
            let mut args = args(ClientKind::ClaudeCode);
            args.key_file = Some(fx.key_file());
            args.scope = scope;
            args.yes = yes;
            let err = format!("{:#}", fx.connect(&args).await.unwrap_err());
            let spec = ServerSpec::new("rustore", TEST_EXE.as_ref(), "default").unwrap();
            for expected in [
                "`rustore`",
                "(HTTPS_PROXY, RUST_LOG)",
                &format!("`{}`", spec.display()),
                &format!("`claude mcp remove --scope {} rustore`", scope.as_str()),
            ] {
                assert!(err.contains(expected), "{expected}\n{err}");
            }
            assert!(!err.contains("s3cr3t"), "{err}");
            // Ни ключ, ни профиль, ни Claude Code не тронуты.
            assert!(fx.runner.calls.is_empty());
            assert!(fx.ui.output.is_empty() && fx.ui.questions.is_empty());
            assert!(!fx.store.contains("default").unwrap());
            assert_eq!(fx.repo.get("default").unwrap(), None);
        }

        // Запись другой области и чужая запись не мешают: их `connect` не заменяет сам.
        for (scope, command) in [
            (Scope::Project, "/old/rustore-mcp"),
            (Scope::User, "/bin/other"),
        ] {
            let mut fx = Fixture::new();
            fx.claude_entry(scope, command, serde_json::json!({"TOKEN": "s3cr3t"}));
            fx.store.set("default", &testing::api_key()).unwrap();
            let mut args = args(ClientKind::ClaudeCode);
            args.yes = true;
            fx.connect(&args).await.unwrap();
            assert_eq!(fx.runner.calls.len(), 2);
        }
    }

    #[tokio::test]
    async fn claude_entry_with_the_same_command_stays() {
        let mut fx = Fixture::new();
        fx.claude_entry(
            Scope::User,
            TEST_EXE,
            serde_json::json!({"RUST_LOG": "info"}),
        );
        fx.store.set("default", &testing::api_key()).unwrap();
        let mut args = args(ClientKind::ClaudeCode);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.runner.calls.is_empty());
        let text = fx.ui.text();
        assert!(text.contains("already up to date"), "{text}");
        assert!(fx.repo.get("default").unwrap().is_some());
    }

    #[tokio::test]
    async fn claude_entry_without_environment_is_replaced() {
        let mut fx = Fixture::new();
        fx.claude_entry(Scope::User, "/old/rustore-mcp", serde_json::json!({}));
        fx.store.set("default", &testing::api_key()).unwrap();
        fx.runner.results = [
            claude::CommandOutput {
                success: true,
                ..Default::default()
            },
            claude::testing::exists(),
            claude::testing::get_output("/old/rustore-mcp"),
        ]
        .into();
        let mut args = args(ClientKind::ClaudeCode);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        let spec = ServerSpec::new("rustore", TEST_EXE.as_ref(), "default").unwrap();
        assert_eq!(
            fx.runner.calls[1..],
            [
                claude::add_args(Scope::User, &spec),
                claude::get_args("rustore"),
                claude::remove_args(Scope::User, "rustore"),
                claude::add_args(Scope::User, &spec),
            ]
        );
    }

    #[tokio::test]
    async fn unreadable_claude_config_stops_connect() {
        let mut fx = Fixture::new();
        fs::write(fx.paths.claude_json.as_ref().unwrap(), "{broken").unwrap();
        let mut args = args(ClientKind::ClaudeCode);
        args.yes = true;
        let err = fx.connect(&args).await.unwrap_err().to_string();
        assert!(err.contains("nothing was changed"), "{err}");
        assert!(fx.runner.calls.is_empty());

        // Файл другой области не мешает.
        fx.store.set("default", &testing::api_key()).unwrap();
        args.scope = Scope::Project;
        fx.connect(&args).await.unwrap();
        assert_eq!(fx.runner.calls.len(), 2);
    }

    #[tokio::test]
    async fn claude_missing_cli_fails_before_questions() {
        let mut fx = Fixture::new();
        fx.runner.results = [claude::CommandOutput {
            success: false,
            stderr: "broken".into(),
            ..Default::default()
        }]
        .into();
        let err = fx.connect(&args(ClientKind::ClaudeCode)).await.unwrap_err();
        assert!(err.to_string().contains("broken"), "{err}");
        assert!(fx.ui.output.is_empty());
        assert!(fx.ui.questions.is_empty());
    }

    #[tokio::test]
    async fn invalid_input_fails_before_questions() {
        let mut cases = Vec::new();
        let mut codex_project = args(ClientKind::Codex);
        codex_project.scope = Scope::Project;
        cases.push((codex_project, "--scope user"));
        let mut profile = args(ClientKind::Codex);
        profile.profile = "--evil".into();
        cases.push((profile, "invalid profile name"));
        let mut name = args(ClientKind::Codex);
        name.name = Some("a b".into());
        cases.push((name, "invalid server name"));
        // Профиль с длинным именем: имя сервера по умолчанию длиннее 17 символов.
        let mut long = args(ClientKind::Codex);
        long.profile = "claude-code".into();
        cases.push((long, "longer than 17"));
        let mut package = args(ClientKind::Codex);
        package.packages = vec!["bad package".into()];
        cases.push((package, "invalid package name"));

        for (args, expected) in cases {
            let mut fx = Fixture::new();
            let err = fx.connect(&args).await.unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
            assert!(fx.ui.output.is_empty());
            assert_eq!(fx.repo.get(&args.profile).ok().flatten(), None);
        }
    }
}
