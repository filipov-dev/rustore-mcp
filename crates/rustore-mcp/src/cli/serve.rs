//! `rustore-mcp serve` — запуск MCP-сервера через stdio или HTTP (`--http-config`,
//! [`http_server`]: ключ на стороне сервера, клиенты приходят с токенами доступа).
//!
//! stdio: stdout занят протоколом MCP, всё остальное (логи, ошибки запуска) — только в stderr.
//! Ключ RuStore API берётся только из профиля в системном хранилище; по нему сервер получает
//! JWE-токен (обновляется по сроку и после 401, только в памяти). Переменные окружения ключ
//! не задают.
//!
//! Все настройки сервера через stdio — из профиля ([`ServeSettings`]): права (на macOS — в
//! пределах одобренных владельцем, [`mcp_kit::approval`]), наборы, файлы пользовательских
//! инструментов, таймаут, предел ответа и логи. Меняет их только `rustore-mcp ui`.
//! HTTP-режим настраивается своим файлом (см. [`http_server`]).
//!
//! Пользовательские инструменты ([`crate::cli::tools`]) читаются при запуске: в stdio — файл
//! пользователя и `tools_file` профиля, в HTTP — только `tools_file` файла настроек. Фильтры
//! `jq` выполняются в дочернем процессе этого бинарника ([`crate::cli::jq_worker`]).

mod http_server;
mod key_file;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use clap::Args;
use mcp_kit::approval::{self, ApprovalState, ApprovalStore};
use mcp_kit::settings::ProfileConfig;
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use rustore_api::auth::{AuthError, KeyStore, KeyringStore};
use rustore_api::executor::{ApiClient, ClientConfig};
use rustore_api::push::PushConfig;
use rustore_api::{AccessLevel, ApiKey, KeyTokens};
use rustore_mcp_core::{
    FilePolicy, RuStoreServer, ServerOptions, ToolRegistry, normalize_toolsets,
};
use tracing_subscriber::EnvFilter;

use crate::cli::key::load_key;
use crate::cli::{jq_worker, tools};
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo, ProfileSettings};

/// Уровень логов в stderr, если не задан ни в настройках (`log_level`), ни в `RUST_LOG`.
const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
Settings: the access level, the extra directories (allow_path), toolsets, custom tools files, \
the request timeout, the response limit and the log level are settings of the profile; change \
them with `rustore-mcp ui` (tab 2, Settings) and restart the MCP client. \
`rustore-mcp auth status` shows the settings in effect.

Access: read-only by default. Write access registers tools that create or modify data; \
destructive access also registers tools that delete data or publish to users. On macOS, access \
above read-only takes effect only after the owner approved it on this Mac (`rustore-mcp ui` \
asks for Touch ID or the macOS password); without the approval the server runs read-only and \
says so in stderr. Tools above the access level are not registered at all: calling them \
explains which access they need.

Toolsets: without a choice in the profile the default toolsets are enabled: apps, releases, \
reviews. With toolsets on demand the server starts with only `api_search`, `api_request`, \
`list_toolsets`, `enable_toolset` and `disable_toolset` (plus the toolsets chosen in the \
profile and the custom tools); the agent enables the toolsets it needs, and the client is \
notified that the tool list changed. Use it with clients that load all tool descriptions up \
front and reload the list on `notifications/tools/list_changed`.

Response filter: every API tool and `api_request` accept an optional `jq` argument (jaq \
dialect) applied to the JSON response after credentials are redacted; the response limit then \
applies to the filtered result. Filters run in a child process without environment, files or \
network, with a timeout.

Custom tools: tools defined in tools.toml next to profiles.toml (~/.config/rustore-mcp/tools.toml) \
are registered when the file exists; the profile can add more files. A custom tool calls one \
API operation with fixed arguments and an optional `jq` filter, and has the access level of \
that operation. Check the files with `rustore-mcp tools check`.

RuStore API key: read only from the profile in the system keychain (the key ID and the private \
key); store it with `rustore-mcp auth login`. The key is never read from environment variables \
or command-line arguments (the only exception is `key_file` of HTTP mode, below). The server \
signs a token request with the key, keeps the JWE token in memory only, renews it before it \
expires, and after HTTP 401 retries the request once with a new token. Default package names \
of the profile (`auth login --package`) are shown to the agent.

Local files: file arguments of tools (uploads, `save_to` for downloads) must be inside the \
server's working directory (unless it is the filesystem root or the home directory), the system \
temp directory, or an extra directory of the profile. The temp directory is allowed for \
scratch files and downloads; other programs share it, so keep nothing private there. Paths are \
checked after resolving `..` and symbolic links: a link that leads outside these directories is \
rejected, and existing files are never overwritten.

Logs go to stderr only (stdout carries the MCP protocol). The level comes from the log level \
of the settings, otherwise from RUST_LOG, otherwise `warn`.

HTTP mode (--http-config): all settings come from the TOML file, and settings of a profile \
(access, toolsets, limits, custom tools, logs) are not used. The server listens on `listen` \
(default 127.0.0.1:8766) and serves MCP at /mcp (Streamable HTTP, stateless, JSON responses) \
and a health check at /health. Fields of the file: listen, allowed_hosts, allowed_origins, \
max_request_bytes (default 1048576), access (read, write or destructive; default read), \
toolsets, tools_file, timeout, max_response_bytes, log_level, profile, key_file, key_id, \
push_file and [[tokens]]. The RuStore API key stays on the server: it comes from `profile` \
(default `default`) or, in a container or a systemd service, from the secret file `key_file` \
(Unix only, mode 0600 or 0400; on Linux also a file of root or this user that an ACL opens only \
to this user, as systemd LoadCredential= does; set `key_id` when the file holds only the private \
key). Push credentials come from the secret file `push_file` (JSON {\"projectId\": ..., \
\"serviceToken\": ...}, the same permissions), otherwise from the profile; with `key_file` only from `push_file`. \
With any credentials of a profile, the access of the file must also be allowed for the profile \
and, on macOS, approved. Clients send only their access token in \
`Authorization: Bearer <access token>`; every [[tokens]] entry has name, sha256 (the SHA-256 of \
the token), access (not above the access of the file; default read) and toolsets (default: \
those of the file): \n\n  [[tokens]]\n  name = \"ci\"\n  sha256 = \"<64 hex characters>\"\n  access = \"read\"\n\n\
Make a token with `openssl rand -hex 32` and its hash with `printf %s \"$TOKEN\" | sha256sum`. \
Requests without a known token get HTTP 401. Local files and toolsets on demand are disabled. \
The Host header must be a loopback name, the `listen` address or one of allowed_hosts (a name \
for any port, or name:port); browser requests are rejected unless their Origin is in \
allowed_origins (`:*` for any port). Outside loopback, put the server behind a TLS reverse \
proxy.")]
pub struct ServeArgs {
    /// Profile with the RuStore API key and the settings [default: default].
    #[arg(long)]
    pub profile: Option<String>,
    /// Serve MCP over HTTP instead of stdio, with the settings from this TOML file. The
    /// profile is a field of the file: do not combine with --profile.
    #[arg(long, value_name = "FILE")]
    pub http_config: Option<PathBuf>,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    if let Some(path) = &args.http_config {
        if args.profile.is_some() {
            bail!(
                "--http-config cannot be used with --profile: name the profile in the file \
                 (`profile = \"<name>\"`)"
            );
        }
        return http_server::run_from_file(path).await;
    }
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    let settings = ServeSettings::load(args.profile.as_deref(), &repo, approvals.as_deref())?;
    settings.init_logging()?;
    let setup = Setup::load(&settings, &KeyringStore, &repo)?;
    settings.print_warning();
    tracing::info!(
        profile = %settings.name,
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        dynamic_toolsets = setup.options.dynamic_toolsets,
        custom_tools = setup.options.custom_tools.len(),
        roots = %setup.files.describe_roots(),
        "запуск MCP-сервера RuStore"
    );
    let server = setup.server()?;
    let running = server
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

/// Фильтр логов: из настроек (`log_level`), иначе `RUST_LOG`, иначе [`DEFAULT_LOG_LEVEL`].
fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid `log_level` `{level}`: {err}"))
        }
        None => {
            Ok(EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL)))
        }
    }
}

/// Логи — только в stderr: stdout занят протоколом MCP.
fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    // Повторная инициализация (тесты) не ошибка: остаётся первый подписчик.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

/// Настройки профиля, с которыми работает сервер через stdio (`serve`, `call`, `ui`).
pub struct ServeSettings {
    pub name: String,
    /// Профиль, как он записан в `profiles.toml`.
    pub profile: ProfileSettings,
    /// Настройки сервера; права — действующие: записанные в профиле и одобренные (macOS).
    pub config: ProfileConfig,
    pub approval: ApprovalState,
    /// Предупреждение для stderr: права профиля урезаны до одобренных.
    pub warning: Option<String>,
}

impl ServeSettings {
    /// Читает настройки профиля; одобренные права — из `approvals` (`None` на платформах
    /// без одобрения). Ключ не читается.
    pub fn load(
        profile: Option<&str>,
        repo: &ProfileRepo,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        let name = profile.unwrap_or(DEFAULT_PROFILE);
        let profile = repo.settings(name)?;
        let mut config = profile.config();
        let verified = approval::verify(approvals, name, &config.access)
            .with_context(|| settings_error(name))?;
        let warning = verified.warning(EXE_STEM, name);
        config.access = verified.effective;
        Ok(Self {
            name: name.to_owned(),
            profile,
            config,
            approval: verified.state,
            warning,
        })
    }

    /// Настройки для `call` и `ui`: включать наборы по запросу там некому.
    pub fn for_console(mut self) -> anyhow::Result<Self> {
        // Наборы профиля проверяются, даже если их заменяют все наборы.
        toolsets(&self.config.toolsets).with_context(|| settings_error(&self.name))?;
        self.config.toolsets = self.config.console_toolsets();
        self.config.dynamic_toolsets = false;
        Ok(self)
    }

    /// Что `serve` соберёт из этих настроек; ошибка — почему он не запустится.
    pub fn preview(&self, repo: &ProfileRepo) -> anyhow::Result<Preview> {
        Preview::new(&self.config, repo).with_context(|| settings_error(&self.name))
    }

    /// Настраивает логи процесса.
    pub fn init_logging(&self) -> anyhow::Result<()> {
        init_logging(self.config.limits.log_level.as_deref())
            .with_context(|| settings_error(&self.name))
    }

    /// Печатает предупреждение об урезанных правах в stderr.
    pub fn print_warning(&self) {
        if let Some(warning) = &self.warning {
            eprintln!("{EXE_STEM}: {warning}");
        }
    }
}

/// Начало сообщения об ошибке в настройках профиля.
fn settings_error(profile: &str) -> String {
    format!("invalid settings of profile `{profile}` (change them with `{EXE_STEM} ui`)")
}

/// Наборы из настроек; пусто — наборы по умолчанию (`None`).
fn toolsets(names: &[String]) -> anyhow::Result<Option<Vec<String>>> {
    let toolsets = normalize_toolsets(names).map_err(|err| anyhow!(err))?;
    Ok((!toolsets.is_empty()).then_some(toolsets))
}

/// Настройки ядра из общих настроек профиля или файла HTTP-режима. Неверная настройка —
/// ошибка: файл могли изменить руками. `user_tools` — `tools.toml` пользователя.
fn server_options(
    config: &ProfileConfig,
    user_tools: Option<&Path>,
) -> anyhow::Result<ServerOptions> {
    config.validate().map_err(|err| anyhow!(err))?;
    Ok(ServerOptions {
        max_access: api_level(config.access.level),
        toolsets: toolsets(&config.toolsets)?,
        dynamic_toolsets: config.dynamic_toolsets,
        custom_tools: tools::load(user_tools, &config.tools_file)?,
        jq: jq_worker::current_runner(),
        ..ServerOptions::default()
    })
}

/// Клиент API с пределами из настроек, без ключа и push.
fn client_config(config: &ProfileConfig) -> anyhow::Result<ClientConfig> {
    let mut client = ClientConfig::new(None)
        .map_err(|err| anyhow!("cannot configure the RuStore API client: {err}"))?;
    client.timeout = Duration::from_secs(config.limits.timeout_secs());
    client.max_response_bytes = config.limits.response_bytes();
    Ok(client)
}

/// Что сервер соберёт из настроек профиля.
pub struct Preview {
    pub options: ServerOptions,
    pub registry: ToolRegistry,
    pub files: FilePolicy,
}

impl Preview {
    /// Проверяет настройки профиля так же, как запуск `serve`, но без сети, ключа и
    /// одобрения. Права — из `config`, как есть.
    pub fn new(config: &ProfileConfig, repo: &ProfileRepo) -> anyhow::Result<Self> {
        log_filter(config.limits.log_level.as_deref())?;
        let options = server_options(config, Some(&tools::user_tools_file(repo)))?;
        let registry = ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;
        let files =
            FilePolicy::with_defaults(&config.access.allow_path).map_err(|err| anyhow!(err))?;
        Ok(Self {
            options,
            registry,
            files,
        })
    }
}

/// Всё, что нужно для запуска сервера: настройки ядра, политика файлов, клиент API и ключ.
pub struct Setup {
    pub options: ServerOptions,
    pub files: FilePolicy,
    /// Настройки клиента API без источника токенов: его собирает [`Setup::server`] по
    /// `config.base_url` (тесты подменяют адрес до сборки).
    pub config: ClientConfig,
    pub key: ApiKey,
}

impl Setup {
    /// Собирает сервер из настроек профиля и его учётных данных (ключ и push — из `store`).
    pub fn load(
        settings: &ServeSettings,
        store: &dyn KeyStore,
        repo: &ProfileRepo,
    ) -> anyhow::Result<Self> {
        let ServeSettings {
            name,
            profile,
            config: saved,
            ..
        } = settings;
        // Настройки проверяются до обращения к хранилищу ключей.
        let options = server_options(saved, Some(&tools::user_tools_file(repo)))
            .with_context(|| settings_error(name))?;
        let files = FilePolicy::with_defaults(&saved.access.allow_path)
            .map_err(|err| anyhow!(err))
            .with_context(|| settings_error(name))?;
        let key = load_key(store, name).with_context(|| format!("cannot load profile `{name}`"))?;
        let mut config = client_config(saved)?;
        config.push = load_push(store, name)?;
        Ok(Self {
            options: ServerOptions {
                profile: Some(name.clone()),
                packages: profile.packages.clone(),
                ..options
            },
            files,
            config,
            key,
        })
    }

    pub fn server(self) -> anyhow::Result<RuStoreServer> {
        let mut config = self.config;
        let tokens = KeyTokens::with_base_url(self.key, &config.base_url)
            .map_err(|err| anyhow!("cannot use the RuStore API key: {err}"))?;
        config.tokens = Some(Arc::new(tokens));
        let client = ApiClient::new(config)
            .map_err(|err| anyhow!("cannot create the RuStore API client: {err}"))?;
        RuStoreServer::new(client, self.options, self.files).map_err(|err| anyhow!(err))
    }
}

/// Учётные данные push профиля, если они сохранены (`auth push login`). Без них сервер
/// работает как обычно, а инструменты набора `push` отвечают, как их настроить; испорченная
/// запись тоже не мешает запуску.
fn load_push(store: &dyn KeyStore, profile: &str) -> anyhow::Result<Option<PushConfig>> {
    match store.get_push(profile) {
        Ok(credentials) => PushConfig::new(&credentials)
            .map(Some)
            .map_err(|err| anyhow!("cannot configure the RuStore Push API client: {err}")),
        Err(AuthError::PushNotFound { .. }) => Ok(None),
        Err(err) => {
            tracing::warn!("push notifications are not available: {err}");
            Ok(None)
        }
    }
}

/// Уровень доступа ядра по уровню из mcp-kit.
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

/// Откуда берётся уровень логов, для `auth status`.
pub fn log_level_text(level: Option<&str>) -> String {
    level.map_or_else(
        || format!("RUST_LOG, otherwise {DEFAULT_LOG_LEVEL}"),
        str::to_owned,
    )
}

/// Состояние одобрения для `auth status`.
pub fn approval_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::NotRequired => {
            "not used on this platform (the key's permissions in the RuStore console limit the \
             access)"
                .to_owned()
        }
        ApprovalState::ReadOnly => "not needed (read-only)".to_owned(),
        ApprovalState::Approved => "approved on this Mac".to_owned(),
        ApprovalState::Missing => "not approved on this Mac".to_owned(),
        ApprovalState::Exceeds { approved } => {
            format!("only `{}` is approved on this Mac", approved.summary())
        }
        ApprovalState::Unavailable(reason) => format!("cannot read the keychain: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::AccessLevel as Level;
    use mcp_kit::ProfileAccess;
    use mcp_kit::approval::testing::MemoryStore as Approvals;
    use rmcp::model::CallToolRequestParams;
    use rustore_api::auth::MemoryStore;
    use rustore_api::testing;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::cli::tools::tests::SAMPLE;

    fn settings(write: bool, destructive: bool, toolsets: &[&str]) -> ProfileSettings {
        ProfileSettings {
            packages: vec!["com.example.app".into()],
            allow_write: write,
            allow_destructive: destructive,
            toolsets: toolsets.iter().map(|s| s.to_string()).collect(),
            ..ProfileSettings::default()
        }
    }

    /// Профиль во временном каталоге и ключ в памяти: системный keychain не трогаем.
    fn fixture(
        saved: Option<ProfileSettings>,
        key: bool,
    ) -> (tempfile::TempDir, ProfileRepo, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        let store = MemoryStore::new();
        if let Some(saved) = saved {
            repo.upsert("ci", saved).unwrap();
        }
        if key {
            store.set("ci", &testing::api_key()).unwrap();
        }
        (dir, repo, store)
    }

    fn load(repo: &ProfileRepo, approvals: Option<&dyn ApprovalStore>) -> ServeSettings {
        ServeSettings::load(Some("ci"), repo, approvals).unwrap()
    }

    /// Сервер из настроек профиля `ci`, как при запуске `serve`.
    fn try_setup(repo: &ProfileRepo, store: &MemoryStore) -> anyhow::Result<Setup> {
        Setup::load(&load(repo, None), store, repo)
    }

    fn setup_error(repo: &ProfileRepo, store: &MemoryStore) -> String {
        format!("{:#}", try_setup(repo, store).err().unwrap())
    }

    #[test]
    fn defaults() {
        let (_dir, repo, store) = fixture(None, true);
        // Ключ без записи в файле профилей: настройки по умолчанию.
        let setup = try_setup(&repo, &store).unwrap();
        assert_eq!(setup.key.key_id().as_str(), testing::TEST_KEY_ID);
        assert_eq!(setup.options.profile.as_deref(), Some("ci"));
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(setup.options.toolsets, None);
        assert!(!setup.options.dynamic_toolsets);
        assert!(setup.options.local_machine);
        assert_eq!(setup.config.timeout, Duration::from_secs(60));
        assert_eq!(setup.config.max_response_bytes, 256 * 1024);

        let settings = ServeSettings::load(None, &repo, None).unwrap();
        assert_eq!(settings.name, DEFAULT_PROFILE);
        assert!(ServeSettings::load(Some("a b"), &repo, None).is_err());
    }

    #[test]
    fn profile_access_combinations() {
        let (_dir, repo, store) = fixture(None, true);
        for (write, destructive, level) in [
            (false, false, AccessLevel::Read),
            (true, false, AccessLevel::Write),
            (true, true, AccessLevel::Destructive),
        ] {
            repo.upsert("ci", settings(write, destructive, &[]))
                .unwrap();
            let options = try_setup(&repo, &store).unwrap().options;
            assert_eq!(
                options.max_access, level,
                "write={write} destructive={destructive}"
            );
        }
        // Профиль, написанный вручную, без allow_write: удаление подразумевает запись.
        std::fs::write(repo.path(), "[profiles.ci]\nallow_destructive = true\n").unwrap();
        let options = try_setup(&repo, &store).unwrap().options;
        assert_eq!(options.max_access, AccessLevel::Destructive);
    }

    #[test]
    fn settings_come_from_the_profile() {
        let (_dir, repo, store) = fixture(Some(settings(true, true, &["reviews"])), true);
        let options = try_setup(&repo, &store).unwrap().options;
        assert_eq!(options.max_access, AccessLevel::Destructive);
        assert_eq!(options.toolsets, Some(vec!["reviews".to_owned()]));
        assert_eq!(options.packages, ["com.example.app"]);

        repo.upsert("ci", settings(true, false, &["catalog", " access"]))
            .unwrap();
        let options = try_setup(&repo, &store).unwrap().options;
        assert_eq!(options.max_access, AccessLevel::Write);
        assert_eq!(
            options.toolsets,
            Some(vec!["catalog".to_owned(), "access".to_owned()])
        );

        repo.upsert("ci", settings(false, false, &["all"])).unwrap();
        let options = try_setup(&repo, &store).unwrap().options;
        assert_eq!(
            options.toolsets.unwrap().len(),
            rustore_api::spec::toolsets().len()
        );

        repo.upsert(
            "ci",
            ProfileSettings {
                timeout: Some(600),
                max_response_bytes: Some(1024),
                dynamic_toolsets: true,
                ..settings(false, false, &["listing"])
            },
        )
        .unwrap();
        let setup = try_setup(&repo, &store).unwrap();
        assert_eq!(setup.config.timeout, Duration::from_secs(600));
        assert_eq!(setup.config.max_response_bytes, 1024);
        assert!(setup.options.dynamic_toolsets);
        assert_eq!(setup.options.toolsets, Some(vec!["listing".to_owned()]));
    }

    #[test]
    fn wrong_settings_stop_the_start_and_the_preview() {
        let (dir, repo, store) = fixture(None, true);
        let broken = dir.path().join("broken.toml");
        std::fs::write(&broken, "[[tools]]\nname = \"x\"\n").unwrap();
        let base = || settings(false, false, &[]);
        for (saved, expected) in [
            (
                settings(false, false, &["repos"]),
                "unknown toolset `repos`",
            ),
            (
                ProfileSettings {
                    timeout: Some(0),
                    ..base()
                },
                "timeout",
            ),
            (
                ProfileSettings {
                    max_response_bytes: Some(0),
                    ..base()
                },
                "max_response_bytes",
            ),
            (
                ProfileSettings {
                    tools_file: vec![broken.clone()],
                    ..base()
                },
                "broken.toml",
            ),
            (
                ProfileSettings {
                    tools_file: vec!["relative.toml".into()],
                    ..base()
                },
                "relative.toml",
            ),
        ] {
            repo.upsert("ci", saved).unwrap();
            for err in [
                setup_error(&repo, &store),
                // Настройки проверяются до чтения ключа.
                setup_error(&repo, &MemoryStore::new()),
                format!("{:#}", load(&repo, None).preview(&repo).err().unwrap()),
            ] {
                assert!(err.contains(expected), "{err}");
                assert!(err.contains("settings of profile `ci`"), "{err}");
                assert!(err.contains("rustore-mcp ui"), "{err}");
            }
        }

        repo.upsert(
            "ci",
            ProfileSettings {
                log_level: Some("no such=filter=".into()),
                ..base()
            },
        )
        .unwrap();
        let settings = load(&repo, None);
        for err in [
            settings.init_logging().unwrap_err(),
            settings.preview(&repo).err().unwrap(),
        ] {
            assert!(format!("{err:#}").contains("`log_level`"), "{err:#}");
        }
    }

    #[test]
    fn log_level_of_the_settings_wins() {
        assert_eq!(log_filter(Some("debug")).unwrap().to_string(), "debug");
        assert!(log_filter(None).is_ok());
    }

    #[test]
    fn unapproved_access_runs_read_only_with_a_warning() {
        let (dir, repo, store) = fixture(None, true);
        let extra = dir.path().join("extra");
        std::fs::create_dir(&extra).unwrap();
        let extra = extra.canonicalize().unwrap();
        repo.upsert(
            "ci",
            ProfileSettings {
                allow_path: vec![extra.clone()],
                ..settings(true, true, &[])
            },
        )
        .unwrap();
        let approvals = Approvals::default();
        let loaded = load(&repo, Some(&approvals));
        let warning = loaded.warning.as_deref().unwrap();
        assert!(warning.contains("not approved on this Mac"), "{warning}");
        assert!(warning.contains("rustore-mcp ui"), "{warning}");
        assert_eq!(loaded.approval, ApprovalState::Missing);
        assert_eq!(approval_text(&loaded.approval), "not approved on this Mac");
        let setup = Setup::load(&loaded, &store, &repo).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert!(!setup.files.roots().contains(&extra));
        // `call` и `ui` получают те же права.
        let console = load(&repo, Some(&approvals)).for_console().unwrap();
        assert_eq!(console.config.access, ProfileAccess::read_only());

        approvals
            .save("ci", &ProfileAccess::new(Level::Write, vec![]))
            .unwrap();
        let loaded = load(&repo, Some(&approvals));
        let state = approval_text(&loaded.approval);
        assert!(state.contains("only `write` is approved"), "{state}");
        assert!(loaded.warning.is_some());
        let setup = Setup::load(&loaded, &store, &repo).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert!(!setup.files.roots().contains(&extra));

        approvals
            .save(
                "ci",
                &ProfileAccess::new(Level::Destructive, vec![extra.clone()]),
            )
            .unwrap();
        let loaded = load(&repo, Some(&approvals));
        assert_eq!(loaded.warning, None);
        let setup = Setup::load(&loaded, &store, &repo).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
        assert!(setup.files.roots().contains(&extra));
    }

    #[test]
    fn console_gets_all_toolsets_of_a_profile_with_toolsets_on_demand() {
        let load_console = |dynamic, toolsets: &[&str]| {
            let (_dir, repo, _store) = fixture(
                Some(ProfileSettings {
                    dynamic_toolsets: dynamic,
                    ..settings(false, false, toolsets)
                }),
                false,
            );
            load(&repo, None)
                .for_console()
                .map(|settings| settings.config)
        };
        let config = load_console(true, &["apps"]).unwrap();
        assert!(!config.dynamic_toolsets);
        assert_eq!(config.toolsets, ["all"]);
        let config = load_console(false, &["apps"]).unwrap();
        assert_eq!(config.toolsets, ["apps"]);
        // Неизвестный набор — ошибка, даже если включены все.
        let err = load_console(true, &["nope"]).unwrap_err();
        assert!(format!("{err:#}").contains("unknown toolset `nope`"));
    }

    #[test]
    fn directories_of_the_profile_are_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let extra = dir.path().join("builds");
        std::fs::create_dir(&extra).unwrap();
        let saved = |path: PathBuf| ProfileSettings {
            allow_path: vec![path],
            ..settings(false, false, &[])
        };
        let (_profiles, repo, store) = fixture(Some(saved(extra.clone())), true);
        let setup = try_setup(&repo, &store).unwrap();
        assert!(setup.files.roots().contains(&extra.canonicalize().unwrap()));

        // Несуществующий каталог — ошибка запуска, а не молча пустой список.
        repo.upsert("ci", saved(dir.path().join("missing")))
            .unwrap();
        let err = ServeSettings::load(Some("ci"), &repo, None)
            .and_then(|settings| Setup::load(&settings, &store, &repo))
            .err()
            .unwrap();
        let err = format!("{err:#}");
        assert!(err.contains("settings of profile `ci`"), "{err}");
        assert!(err.contains("missing"), "{err}");
    }

    #[test]
    fn custom_tools_are_loaded_from_the_profile() {
        let (dir, repo, store) = fixture(Some(settings(false, false, &[])), true);
        let count = || try_setup(&repo, &store).unwrap().options.custom_tools.len();
        assert_eq!(count(), 0);
        let user = dir.path().join("config").join("tools.toml");
        std::fs::write(&user, SAMPLE).unwrap();
        assert_eq!(count(), 2);

        std::fs::remove_file(&user).unwrap();
        let mine = dir.path().join("mine.toml");
        std::fs::write(&mine, SAMPLE).unwrap();
        repo.upsert(
            "ci",
            ProfileSettings {
                tools_file: vec![mine],
                ..settings(false, false, &[])
            },
        )
        .unwrap();
        assert_eq!(count(), 2);
    }

    #[tokio::test]
    async fn http_config_cannot_be_used_with_a_profile() {
        let start = |profile: Option<&str>| {
            run(ServeArgs {
                profile: profile.map(str::to_owned),
                http_config: Some("/no/http.toml".into()),
            })
        };
        let err = format!("{:#}", start(Some("ci")).await.unwrap_err());
        assert!(err.contains("cannot be used with --profile"), "{err}");
        let err = format!("{:#}", start(None).await.unwrap_err());
        assert!(err.contains("/no/http.toml"), "{err}");
    }

    #[test]
    fn setup_requires_a_key() {
        let (_dir, repo, store) = fixture(Some(settings(false, false, &[])), false);
        let err = setup_error(&repo, &store);
        assert!(err.contains("cannot load profile `ci`"), "{err}");
        assert!(err.contains("auth login --profile ci"), "{err}");
    }

    /// Учётные данные push профиля попадают в клиент; без них сервер запускается как обычно.
    #[test]
    fn push_credentials_are_loaded_from_the_profile() {
        let (_dir, repo, store) = fixture(Some(settings(false, false, &[])), true);
        assert!(try_setup(&repo, &store).unwrap().config.push.is_none());

        let token = "push-service-token-abcdef0123456789";
        let push = rustore_api::push::PushCredentials::new("myproject-b5ae1", token).unwrap();
        store.set_push("ci", &push).unwrap();
        let setup = try_setup(&repo, &store).unwrap();
        assert_eq!(
            setup.config.push.as_ref().map(|p| p.project_id.as_str()),
            Some("myproject-b5ae1")
        );
    }

    /// JWE-токен, который выпускает подменённый `/public/auth/`.
    const SERVE_TOKEN: &str = "jwe-serve-test-token";

    async fn mount_token(api: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/public/auth/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"jwe": SERVE_TOKEN, "ttl": 900}
            })))
            .expect(1)
            .mount(api)
            .await;
    }

    const TOOLS_TOML: &str = r#"
[[tools]]
name = "my_app_reviews"
description = "Latest reviews of my app"
operation = "list_reviews"
jq = ".[] | {commentId, text}"

[tools.args]
packageName = "com.example.app"

[[tools]]
name = "draft_my_app"
description = "Create a draft version of my app"
operation = "create_draft_version"
args = { packageName = "com.example.app" }
"#;

    /// Свой инструмент из `tools.toml` рядом с профилями появляется у агента и вызывает
    /// операцию со своим фильтром.
    #[tokio::test]
    async fn serves_custom_tools_from_config_dir() {
        let api = MockServer::start().await;
        mount_token(&api).await;
        Mock::given(method("GET"))
            .and(path("/public/v1/application/com.example.app/comment"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": [{"commentId": 1, "text": "One", "appVersionName": "1.0"}]
            })))
            .expect(1)
            .mount(&api)
            .await;

        let (dir, repo, store) = fixture(Some(settings(false, false, &[])), true);
        std::fs::write(dir.path().join("config/tools.toml"), TOOLS_TOML).unwrap();
        let mut setup = try_setup(&repo, &store).unwrap();
        setup.config.base_url = api.uri().parse().unwrap();
        // В тестах текущий бинарник — тестовый, подкоманды `jq-worker` у него нет.
        setup.options.jq = rustore_mcp_core::JqRunner::in_process();
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let tools = client.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|t| t.name == "my_app_reviews"));
        assert!(!tools.iter().any(|t| t.name == "draft_my_app"));

        let result = client
            .call_tool(CallToolRequestParams::new("my_app_reviews"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let text = result.content[0].as_text().unwrap().text.clone();
        assert_eq!(text, r#"{"commentId":1,"text":"One"}"#);

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }

    /// Сервер из профиля целиком: initialize, tools/list и вызов через in-memory транспорт,
    /// API — wiremock.
    #[tokio::test]
    async fn serves_tools_from_profile() {
        let api = MockServer::start().await;
        mount_token(&api).await;
        Mock::given(method("GET"))
            .and(path("/public/v1/application"))
            .and(header("public-token", SERVE_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"content": [], "totalElements": 0}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let (_dir, repo, store) = fixture(Some(settings(false, false, &[])), true);
        let mut setup = try_setup(&repo, &store).unwrap();
        setup.config.base_url = api.uri().parse().unwrap();
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();

        let info = client.peer_info().unwrap();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("auth login --profile ci"),
            "{instructions}"
        );
        let tools = client.list_all_tools().await.unwrap();
        assert!(
            tools.iter().any(|t| t.name == "list_apps"),
            "{:?}",
            tools.iter().map(|t| &t.name).collect::<Vec<_>>()
        );
        assert!(
            tools
                .iter()
                .all(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true))
        );

        let result = client
            .call_tool(CallToolRequestParams::new("list_apps"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }
}
