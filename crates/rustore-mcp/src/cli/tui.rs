//! `rustore-mcp ui` — TUI профилей ([`mcp_kit::tui`]): профили и их настройки с одобрением
//! прав на macOS, регистрации в Claude Code и Codex, права ключа RuStore API и инструменты
//! с вызовом.
//!
//! Здесь только сервисная часть ([`RuStoreAdapter`]): чтение, проверка и запись
//! `profiles.toml`, состояние ключа (замаскированный keyId, без самого ключа), проверка
//! прав ключа инструментом `auth_check`, сборка сервера и повторная регистрация командой
//! `serve --profile <имя>`. Сервер для инструментов собирается так же, как для `call`.
//!
//! Права ключа RuStore API (методы и приложения) отмечаются в консоли RuStore и через API не
//! читаются: `auth_check` узнаёт их пробными запросами чтения по разделам.

use std::path::{Path, PathBuf};

use anyhow::anyhow;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::Session;
use mcp_kit::registrations::{self, Registration, ServerIdentity};
use mcp_kit::removed;
use mcp_kit::settings::{ProfileConfig, SettingsSpec, ToolsetChoice};
use mcp_kit::tui::{self, Field, ProfileView, ServiceAdapter};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use rustore_api::auth::{AuthError, KEYRING_SERVICE, KeyStore, KeyringStore};
use rustore_mcp_core::available_toolsets;
use serde_json::Value;

use crate::cli::serve::{Preview, ServeSettings, Setup};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{EXE_STEM, IDENTITY, Scope, ServerSpec, codex};
use crate::profiles::{ProfileRepo, ProfileSettings};
use crate::ui::CaptureUi;

/// Инструмент проверки прав ключа (см. `rustore_mcp_core::auth_check`).
const AUTH_CHECK_TOOL: &str = "auth_check";

const UI_HELP: &str = "\
Tabs: 1 Profile (the state of the RuStore API key and the push credentials: the masked key ID, \
never a key or token), 2 Settings, 3 Clients (where the server is registered in Claude Code and \
Codex), 4 Account (what the key may do in RuStore, checked with read-only requests, as \
`rustore-mcp auth check`), 5 Tools (the tools the profile gives the agent, and calls to them).

Settings is the only place to change the access (read, write or destructive, and the extra \
directories for local files), toolsets, custom tools files, the request timeout, the response \
limit and the log level. Right arrow goes to the rows, Enter or space changes a row, x removes \
or resets it; r, w and d set the level, a adds a directory, t adds a tools file, * enables all \
toolsets, 0 returns to the default toolsets, u undoes the changes and s saves them. On macOS, \
saving more access than was approved asks for Touch ID or the macOS password; access that is \
not approved does not take effect. Restart the MCP client to apply the settings.

In Clients, f registers the selected entry again with only `serve --profile <NAME>`: entries \
made by earlier versions contain flags that no longer exist. The profile may not contain what \
was in those flags, so check its settings too.";

#[derive(Debug, Clone, Args)]
#[command(after_help = UI_HELP)]
pub struct UiArgs {}

pub async fn run(_args: UiArgs) -> anyhow::Result<()> {
    let adapter = RuStoreAdapter {
        repo: ProfileRepo::open_default()?,
        keys: &KeyringStore,
        exe: mcp_kit::exe::registration_path()
            .map_err(|err| anyhow!("cannot determine the path of rustore-mcp: {err}"))?,
        codex_home: codex::default_codex_home().ok(),
    };
    tui::run(&adapter).await.map_err(|err| anyhow!(err))
}

/// Сервисная часть TUI для RuStore.
pub struct RuStoreAdapter<'a> {
    pub repo: ProfileRepo,
    pub keys: &'a dyn KeyStore,
    /// Путь к бинарнику для повторной регистрации.
    pub exe: PathBuf,
    /// `$CODEX_HOME`; `None` — не определить (тогда Codex не регистрируется заново).
    pub codex_home: Option<PathBuf>,
}

impl RuStoreAdapter<'_> {
    /// Сервер с настройками профиля, как для `call`.
    fn setup(&self, profile: &str) -> anyhow::Result<Setup> {
        let approvals = approval::platform_store(EXE_STEM);
        let settings =
            ServeSettings::load(Some(profile), &self.repo, approvals.as_deref())?.for_console()?;
        Setup::load(&settings, self.keys, &self.repo)
    }

    async fn session(&self, profile: &str) -> Result<Session, String> {
        let setup = self.setup(profile).map_err(|err| format!("{err:#}"))?;
        let server = setup.server().map_err(|err| format!("{err:#}"))?;
        Session::start(server).await.map_err(|err| err.to_string())
    }

    fn profile_fields(&self, name: &str, settings: &ProfileSettings) -> Vec<Field> {
        let key = match self.keys.get(name) {
            Ok(key) => format!(
                "{} (RSA {} bits), in the system keychain (service `{KEYRING_SERVICE}`)",
                key.key_id().masked(),
                key.bits()
            ),
            Err(AuthError::NotFound { .. }) => format!(
                "missing: run `rustore-mcp auth login --profile {name} --key-file <key-file>`"
            ),
            Err(err) => format!("cannot read the keychain: {err}"),
        };
        let push = crate::cli::auth::push::describe(self.keys, name)
            .unwrap_or_else(|err| format!("cannot read the keychain: {err}"));
        let packages = if settings.packages.is_empty() {
            "-".to_owned()
        } else {
            settings.packages.join(", ")
        };
        vec![
            Field::new("API key", key),
            Field::new("Push", push),
            Field::new("Packages", packages),
            Field::new(
                "Connected to",
                settings.client.clone().unwrap_or_else(|| "-".into()),
            ),
        ]
    }
}

impl ServiceAdapter for RuStoreAdapter<'_> {
    fn bin(&self) -> &str {
        EXE_STEM
    }

    fn service_name(&self) -> &str {
        "RuStore"
    }

    fn identity(&self) -> ServerIdentity<'_> {
        IDENTITY
    }

    fn load_profiles(&self) -> Result<Vec<ProfileView>, String> {
        let profiles = self.repo.list().map_err(|err| format!("{err:#}"))?;
        Ok(profiles
            .iter()
            .map(|(name, settings)| ProfileView {
                name: name.clone(),
                config: settings.config(),
                fields: self.profile_fields(name, settings),
            })
            .collect())
    }

    fn settings(&self) -> SettingsSpec {
        SettingsSpec {
            toolsets: available_toolsets()
                .into_iter()
                .map(|toolset| ToolsetChoice {
                    slug: toolset.slug.to_owned(),
                    description: toolset.description.to_owned(),
                    default: toolset.default,
                })
                .collect(),
            dynamic_toolsets: true,
            grants: Vec::new(),
        }
    }

    fn check_config(&self, config: &ProfileConfig) -> Result<(), String> {
        Preview::new(config, &self.repo)
            .map(drop)
            .map_err(|err| format!("{err:#}"))
    }

    fn save_config(&self, profile: &str, config: &ProfileConfig) -> Result<(), String> {
        let save = || {
            let mut settings = self.repo.settings(profile)?;
            settings.set_config(config);
            self.repo.upsert(profile, settings)
        };
        save().map_err(|err: anyhow::Error| format!("{err:#}"))
    }

    async fn check_account(&self, profile: &str) -> Result<Vec<Field>, String> {
        let session = self.session(profile).await?;
        let result = session.call(AUTH_CHECK_TOOL, JsonObject::new()).await;
        session.close().await;
        let result = result.map_err(|err| err.to_string())?;
        Ok(report_fields(&result))
    }

    async fn tools(&self, profile: &str) -> Result<Vec<Tool>, String> {
        let session = self.session(profile).await?;
        let tools = session.tools().await.map_err(|err| err.to_string());
        session.close().await;
        tools
    }

    async fn call_tool(
        &self,
        profile: &str,
        tool: &str,
        arguments: JsonObject,
    ) -> Result<CallToolResult, String> {
        let session = self.session(profile).await?;
        let result = session
            .call(tool, arguments)
            .await
            .map_err(|err| err.to_string());
        session.close().await;
        result
    }

    fn reregister(&self, registration: &Registration) -> Result<String, String> {
        reregister(
            &mut SystemRunner,
            registration,
            &self.exe,
            self.codex_home.as_deref(),
            std::env::current_dir().ok().as_deref(),
        )
    }
}

/// Сколько приложений показывать в TUI; остальные — числом.
const MAX_APPS_SHOWN: usize = 10;

/// Отчёт `auth_check` строками TUI: разделы API, приложения, пояснения. Тела ответов в
/// отчёт не попадают (это обеспечивает сам инструмент).
fn report_fields(result: &CallToolResult) -> Vec<Field> {
    let text = result
        .content
        .iter()
        .find_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    if result.is_error == Some(true) {
        let first: String = text
            .lines()
            .next()
            .unwrap_or("error")
            .chars()
            .take(200)
            .collect();
        return vec![Field::new("Check", format!("failed: {first}"))];
    }
    let report: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let str_of = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_owned();
    let mut fields = Vec::new();
    for section in report["sections"].as_array().into_iter().flatten() {
        let status = str_of(section, "status").replace('_', " ");
        let mut value = format!(
            "{status} ({} \"{}\")",
            str_of(section, "method"),
            str_of(section, "method_title")
        );
        if status != "available"
            && let Some(detail) = section["detail"].as_str()
        {
            value.push_str(&format!(": {detail}"));
        }
        fields.push(Field::new(str_of(section, "toolset"), value));
    }
    let apps = report["apps"].as_array().cloned().unwrap_or_default();
    let accessible = apps
        .iter()
        .filter(|app| app["status"] == "accessible")
        .count();
    let mut summary = format!("{accessible} of {} accessible", apps.len());
    if report["apps_source"] == "profile" {
        summary.push_str(" (default packages of the profile)");
    } else if report["apps_complete"] == false {
        summary.push_str(", the list is incomplete");
    }
    fields.push(Field::new("Apps", summary));
    for app in apps.iter().take(MAX_APPS_SHOWN) {
        let mut value = str_of(app, "status").replace('_', " ");
        if let Some(name) = app["appName"].as_str() {
            value.push_str(&format!(", {name}"));
        }
        fields.push(Field::new(
            format!("  {}", str_of(app, "packageName")),
            value,
        ));
    }
    if apps.len() > MAX_APPS_SHOWN {
        fields.push(Field::new(
            "  ...",
            format!("{} more", apps.len() - MAX_APPS_SHOWN),
        ));
    }
    for note in report["notes"].as_array().into_iter().flatten() {
        if let Some(note) = note.as_str() {
            fields.push(Field::new("Note", note));
        }
    }
    fields.push(Field::new(
        "Key permissions",
        "ticked per API method and per app in the RuStore console (Company > RuStore API); \
         methods and apps added later are not added to an existing key",
    ));
    fields
}

/// Регистрирует запись заново: команда — этот бинарник, аргументы —
/// [`Registration::repaired_args`]. В Codex остальное в записи сохраняется, а `claude mcp`
/// заменяет запись целиком: запись с переменными окружения, запись `local` и запись другого
/// проекта исправляются вручную. То, что это `serve` через stdio, проверил `mcp_kit`.
fn reregister(
    runner: &mut dyn CommandRunner,
    registration: &Registration,
    exe: &Path,
    codex_home: Option<&Path>,
    cwd: Option<&Path>,
) -> Result<String, String> {
    let name = registration.name.as_str();
    let mut spec = ServerSpec::new(name, exe, &registration.serve.profile)
        .map_err(|err| format!("{err:#}"))?;
    spec.args = registration.repaired_args();
    let removed = if registration.serve.removed.is_empty() {
        String::new()
    } else {
        format!(
            ". Removed options: {}. The profile may not have these settings: check them on tab \
             2 (Settings)",
            removed::describe(&registration.serve.removed)
        )
    };
    let by_hand = |reason: &str| {
        format!(
            "`{name}` {reason}; change its command there by hand to `{}`{removed}",
            spec.display()
        )
    };

    match registration.client {
        registrations::Client::ClaudeCode => {
            let scope = match &registration.scope {
                registrations::Scope::User => Scope::User,
                registrations::Scope::Project(dir) if Some(dir.as_path()) == cwd => Scope::Project,
                other => return Err(by_hand(&format!("is registered for {other}"))),
            };
            // Значения переменных программа не читает и в аргументы `claude` не передаёт:
            // новая запись их потеряла бы.
            if !registration.env_names.is_empty() {
                return Err(by_hand(&format!(
                    "sets environment variables ({}) that a new registration would lose",
                    registration.env_names.join(", ")
                )));
            }
            let mut ui = CaptureUi::default();
            let done = claude::register(runner, &mut ui, scope, &spec, true)
                .map_err(|err| format!("{err:#}"))?;
            if !done {
                return Err(ui
                    .lines
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "not changed".into()));
            }
        }
        registrations::Client::Codex => {
            let home = codex_home.ok_or("cannot determine $CODEX_HOME")?;
            codex::repair(home, &spec).map_err(|err| format!("{err:#}"))?;
        }
    }
    Ok(format!(
        "{} now runs `{}` as `{name}`; restart the client to pick it up{removed}",
        registration.client.display_name(),
        spec.display(),
    ))
}

#[cfg(test)]
mod tests {
    use mcp_kit::ProfileAccess;
    use mcp_kit::registrations::ServeInvocation;
    use mcp_kit::settings::Limits;
    use rustore_api::auth::MemoryStore;
    use rustore_api::testing;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::clients::TEST_EXE;
    use crate::clients::claude::testing::FakeRunner;

    fn adapter<'a>(dir: &Path, keys: &'a MemoryStore) -> RuStoreAdapter<'a> {
        RuStoreAdapter {
            repo: ProfileRepo::in_dir(dir.join("config")),
            keys,
            exe: PathBuf::from(TEST_EXE),
            codex_home: Some(dir.join("codex")),
        }
    }

    #[test]
    fn shows_profiles_without_the_key_and_saves_settings() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        keys.set("work", &testing::api_key()).unwrap();
        let adapter = adapter(dir.path(), &keys);
        adapter
            .repo
            .upsert(
                "work",
                ProfileSettings {
                    client: Some("codex".into()),
                    packages: vec!["com.example.app".into()],
                    allow_write: true,
                    ..ProfileSettings::default()
                },
            )
            .unwrap();
        adapter
            .repo
            .upsert("empty", ProfileSettings::default())
            .unwrap();

        let profiles = adapter.load_profiles().unwrap();
        assert_eq!(profiles.len(), 2);
        let work = profiles.iter().find(|p| p.name == "work").unwrap();
        assert_eq!(work.config.access.level, mcp_kit::AccessLevel::Write);
        let text = format!("{:?}", work.fields);
        assert!(text.contains("test***0001 (RSA 2048 bits)"), "{text}");
        assert!(text.contains("com.example.app"), "{text}");
        assert!(text.contains("Push"), "{text}");
        // Ни keyId целиком, ни приватного ключа.
        assert!(!text.contains(testing::TEST_KEY_ID), "{text}");
        assert!(
            !text.contains(&testing::private_key_base64()[..64]),
            "{text}"
        );
        let empty = profiles.iter().find(|p| p.name == "empty").unwrap();
        assert!(format!("{:?}", empty.fields).contains("auth login --profile empty"));

        let config = ProfileConfig {
            access: ProfileAccess::new(
                mcp_kit::AccessLevel::Destructive,
                vec![dir.path().join("files")],
            ),
            toolsets: vec!["reviews".into()],
            dynamic_toolsets: true,
            tools_file: vec![dir.path().join("my-tools.toml")],
            limits: Limits {
                timeout: Some(10),
                max_response_bytes: Some(1000),
                log_level: Some("info".into()),
            },
        };
        adapter.save_config("work", &config).unwrap();
        let saved = adapter.repo.get("work").unwrap().unwrap();
        assert_eq!(saved.config(), config);
        // Остальные настройки профиля не тронуты.
        assert_eq!(saved.packages, ["com.example.app"]);
        assert_eq!(saved.client.as_deref(), Some("codex"));
    }

    #[test]
    fn check_config_finds_what_stops_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        let adapter = adapter(dir.path(), &keys);
        let spec = adapter.settings();
        assert!(spec.dynamic_toolsets && spec.grants.is_empty());
        assert_eq!(
            spec.enabled_toolsets(&ProfileConfig::default()),
            rustore_mcp_core::DEFAULT_TOOLSETS
        );
        assert!(spec.toolsets.iter().all(|t| !t.description.is_empty()));
        let every = ProfileConfig {
            toolsets: spec.toolsets.iter().map(|t| t.slug.clone()).collect(),
            ..ProfileConfig::default()
        };
        adapter.check_config(&every).unwrap();
        adapter.check_config(&ProfileConfig::default()).unwrap();

        let error = |config: ProfileConfig| adapter.check_config(&config).unwrap_err();
        let err = error(ProfileConfig {
            toolsets: vec!["nope".into()],
            ..ProfileConfig::default()
        });
        assert!(err.contains("unknown toolset `nope`"), "{err}");
        let err = error(ProfileConfig {
            limits: Limits {
                log_level: Some("rustore_mcp=loud".into()),
                ..Limits::default()
            },
            ..ProfileConfig::default()
        });
        assert!(err.contains("invalid `log_level`"), "{err}");
        let err = error(ProfileConfig {
            limits: Limits {
                timeout: Some(0),
                ..Limits::default()
            },
            ..ProfileConfig::default()
        });
        assert!(err.contains("`timeout`"), "{err}");
        let missing = dir.path().join("missing");
        let err = error(ProfileConfig {
            access: ProfileAccess::new(mcp_kit::AccessLevel::Read, vec![missing.clone()]),
            ..ProfileConfig::default()
        });
        assert!(err.contains("missing"), "{err}");
        let err = error(ProfileConfig {
            tools_file: vec![missing],
            ..ProfileConfig::default()
        });
        assert!(err.contains("cannot read the custom tools file"), "{err}");

        // Имена в файле профиля сверяются с `tools.toml` пользователя.
        let sample = crate::cli::tools::tests::SAMPLE;
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let extra = dir.path().join("project.toml");
        std::fs::write(&extra, sample).unwrap();
        let config = ProfileConfig {
            tools_file: vec![extra],
            ..ProfileConfig::default()
        };
        adapter.check_config(&config).unwrap();
        std::fs::write(config_dir.join("tools.toml"), sample).unwrap();
        let err = error(config);
        assert!(err.contains("defined more than once"), "{err}");
    }

    #[test]
    fn report_is_shown_as_fields() {
        let report = json!({
            "sections": [
                {"toolset": "apps", "section": "Apps", "status": "available",
                 "method": "list_apps", "method_title": "Get apps"},
                {"toolset": "purchases", "section": "Payments", "status": "denied",
                 "method": "list_payments_by_date", "method_title": "Payments",
                 "detail": "RuStore returned 403"},
                {"toolset": "subscriptions", "section": "Subscriptions",
                 "status": "not_checked", "method": "get_subscription_v5",
                 "method_title": "Subscription"}
            ],
            "apps": [
                {"packageName": "com.example.one", "appName": "One", "status": "accessible"},
                {"packageName": "com.example.two", "status": "denied"}
            ],
            "apps_source": "list_apps",
            "apps_complete": true,
            "notes": ["Tick the methods in the console."]
        });
        let ok = CallToolResult::success(vec![ContentBlock::text(report.to_string())]);
        let fields = report_fields(&ok);
        let text = format!("{fields:?}");
        assert!(text.contains("available (list_apps"), "{text}");
        assert!(text.contains("denied (list_payments_by_date"), "{text}");
        assert!(text.contains("RuStore returned 403"), "{text}");
        assert!(text.contains("not checked"), "{text}");
        assert!(text.contains("1 of 2 accessible"), "{text}");
        assert!(text.contains("com.example.one"), "{text}");
        assert!(text.contains("Tick the methods"), "{text}");
        assert!(text.contains("RuStore console"), "{text}");

        let err = CallToolResult::error(vec![ContentBlock::text("RuStore rejected the key\nmore")]);
        let fields = report_fields(&err);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].value, "failed: RuStore rejected the key");
    }

    /// Проверка ключа идёт через сервер с правами профиля: токен и пробные запросы — в
    /// wiremock, приватный ключ и токен в поля не попадают.
    #[tokio::test]
    async fn check_account_runs_auth_check_through_the_server() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/public/auth/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"jwe": "jwe-ui-test-token", "ttl": 900}
            })))
            .mount(&api)
            .await;
        // Ключу не выдан ни один метод: все пробные запросы получают 403.
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "code": "FORBIDDEN",
                "message": "Access denied"
            })))
            .mount(&api)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        keys.set("work", &testing::api_key()).unwrap();
        let adapter = adapter(dir.path(), &keys);
        adapter
            .repo
            .upsert(
                "work",
                ProfileSettings {
                    packages: vec!["com.example.app".into()],
                    ..ProfileSettings::default()
                },
            )
            .unwrap();
        let mut setup = adapter.setup("work").unwrap();
        setup.config.base_url = api.uri().parse().unwrap();
        setup.options.jq = rustore_mcp_core::JqRunner::in_process();
        let session = Session::start(setup.server().unwrap()).await.unwrap();
        let result = session
            .call(AUTH_CHECK_TOOL, JsonObject::new())
            .await
            .unwrap();
        session.close().await;
        let text = format!("{:?}", report_fields(&result));
        assert!(text.contains("denied"), "{text}");
        assert!(text.contains("com.example.app"), "{text}");
        assert!(!text.contains("jwe-ui-test-token"), "{text}");
    }

    #[test]
    fn identity_matches_own_registrations() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        let adapter = adapter(dir.path(), &keys);
        let found = registrations::codex_toml(
            &format!(
                "[mcp_servers.rustore]\ncommand = {TEST_EXE:?}\nargs = [\"serve\", \"--profile\", \"codex\", \"--allow-write\"]\n\n[mcp_servers.other]\ncommand = \"/usr/bin/node\"\nargs = []\n"
            ),
            &adapter.identity(),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].serve.profile, "codex");
        assert_eq!(found[0].serve.removed, ["--allow-write"]);
    }

    fn registration(client: registrations::Client, scope: registrations::Scope) -> Registration {
        Registration {
            client,
            scope,
            name: "rustore-work".into(),
            command: PathBuf::from(TEST_EXE),
            args: vec![],
            env_names: vec![],
            enabled: true,
            serve: ServeInvocation {
                subcommand: Some("serve".into()),
                profile: "work".into(),
                removed: vec!["--allow-write".into(), "--toolsets apps".into()],
                ..ServeInvocation::default()
            },
        }
    }

    #[test]
    fn reregisters_codex_with_the_profile_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex");
        std::fs::create_dir_all(&home).unwrap();
        let entry = |args: &[&str]| {
            format!(
                "[mcp_servers.rustore-work]\ncommand = {TEST_EXE:?}\nargs = {args:?}  # ours\nenabled = false\ntool_timeout_sec = 30\n\n[mcp_servers.rustore-work.env]\nRUST_LOG = \"old-value\"\n"
            )
        };
        let path = codex::config_path(&home);
        let old = [
            "serve",
            "--profile",
            "work",
            "--allow-write",
            "--toolsets",
            "apps",
        ];
        std::fs::write(&path, entry(&old)).unwrap();
        let mut runner = FakeRunner::default();
        let mut reg = registration(registrations::Client::Codex, registrations::Scope::User);
        reg.env_names = vec!["RUST_LOG".into()];
        let message =
            reregister(&mut runner, &reg, Path::new(TEST_EXE), Some(&home), None).unwrap();
        assert!(message.contains("Codex now runs"), "{message}");
        assert!(
            message.contains("Removed options: `--allow-write`, `--toolsets apps`"),
            "{message}"
        );
        assert!(message.contains("tab 2 (Settings)"), "{message}");
        assert!(!message.contains("old-value"), "{message}");
        // Остальное в записи осталось.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            entry(&["serve", "--profile", "work"])
        );
        assert!(runner.calls.is_empty());

        reg.serve.removed.clear();
        let message =
            reregister(&mut runner, &reg, Path::new(TEST_EXE), Some(&home), None).unwrap();
        assert!(!message.contains("Removed options"), "{message}");
    }

    #[test]
    fn reregisters_claude_code_with_the_profile_only() {
        let here = Path::new(if cfg!(windows) { r"C:\here" } else { "/here" });
        for (scope, name) in [
            (registrations::Scope::User, "user"),
            (registrations::Scope::Project(here.into()), "project"),
        ] {
            let reg = registration(registrations::Client::ClaudeCode, scope);
            let mut runner = FakeRunner::default();
            let message =
                reregister(&mut runner, &reg, Path::new(TEST_EXE), None, Some(here)).unwrap();
            assert!(message.contains("Claude Code now runs"), "{message}");
            assert!(message.contains("tab 2 (Settings)"), "{message}");
            assert_eq!(
                runner.calls,
                [[
                    "mcp",
                    "add",
                    "--scope",
                    name,
                    "rustore-work",
                    "--",
                    TEST_EXE,
                    "serve",
                    "--profile",
                    "work"
                ]]
            );
        }
    }

    /// Имя готовой записи может быть длиннее предела для новых имён.
    #[test]
    fn reregisters_entries_with_long_names() {
        let name = "rustore-claude-code";
        assert!(crate::clients::validate_new_server_name(name).is_err());
        let reg = |client| Registration {
            name: name.into(),
            ..registration(client, registrations::Scope::User)
        };

        let mut runner = FakeRunner::default();
        let claude = reg(registrations::Client::ClaudeCode);
        reregister(&mut runner, &claude, Path::new(TEST_EXE), None, None).unwrap();
        assert_eq!(runner.calls.len(), 1);
        assert_eq!(runner.calls[0][4], name);

        let dir = tempfile::tempdir().unwrap();
        let path = codex::config_path(dir.path());
        std::fs::write(
            &path,
            format!("[mcp_servers.{name}]\ncommand = {TEST_EXE:?}\nargs = [\"serve\"]\n"),
        )
        .unwrap();
        let codex = reg(registrations::Client::Codex);
        reregister(
            &mut runner,
            &codex,
            Path::new(TEST_EXE),
            Some(dir.path()),
            None,
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(r#"args = ["serve", "--profile", "work"]"#),
            "{text}"
        );

        // Остальные проверки имени остались.
        for name in ["--evil", "a b"] {
            let mut bad = reg(registrations::Client::ClaudeCode);
            bad.name = name.into();
            let mut runner = FakeRunner::default();
            let err = reregister(&mut runner, &bad, Path::new(TEST_EXE), None, None).unwrap_err();
            assert!(err.contains("invalid server name"), "{err}");
            assert!(runner.calls.is_empty());
        }
    }

    #[test]
    fn other_registrations_are_changed_by_hand() {
        let (here, elsewhere) = if cfg!(windows) {
            (r"C:\here", r"C:\elsewhere")
        } else {
            ("/here", "/elsewhere")
        };
        let claude = |scope| registration(registrations::Client::ClaudeCode, scope);
        let mut with_env = claude(registrations::Scope::User);
        with_env.env_names = vec!["RUST_LOG".into()];
        for (reg, reason) in [
            (
                claude(registrations::Scope::Project(elsewhere.into())),
                elsewhere,
            ),
            (claude(registrations::Scope::Local(here.into())), "local"),
            (with_env, "(RUST_LOG)"),
        ] {
            let mut runner = FakeRunner::default();
            let cwd = Some(Path::new(here));
            let err = reregister(&mut runner, &reg, Path::new(TEST_EXE), None, cwd).unwrap_err();
            assert!(err.contains(reason), "{err}");
            assert!(err.contains("serve --profile work`"), "{err}");
            assert!(err.contains("Removed options: `--allow-write`"), "{err}");
            assert!(err.contains("tab 2 (Settings)"), "{err}");
            assert!(runner.calls.is_empty());
        }
    }
}
