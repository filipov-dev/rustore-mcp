//! `rustore-mcp auth` — ключи RuStore API профилей.
//!
//! Ключ (keyId и приватный ключ) принимается только из файла (`--key-file`, ответ на вопрос
//! в терминале) или из stdin (`--key-stdin`), хранится только в системном хранилище и нигде
//! не печатается. Команды, которая выводит ключ или токен, нет и быть не должно.
//!
//! `auth login` и `auth logout` не меняют настройки профиля. `auth status` кроме ключа
//! показывает действующие настройки сервера ([`ServerReport`]). `auth logout --forget`
//! удаляет профиль целиком, первыми — одобренные права (macOS).

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow, bail};
use clap::{Args, Subcommand};
use mcp_kit::AccessLevel as Level;
use mcp_kit::approval::{self, ApprovalStore};
use rustore_api::auth::{AuthError, KEYRING_SERVICE, KeyStore, KeyringStore};
use rustore_api::key::CONSOLE_HINT;
use rustore_api::spec::AccessLevel;
use rustore_mcp_core::FilePolicy;
use rustore_mcp_core::auth_check::{AppStatus, SectionStatus, check_access};
use rustore_mcp_core::composite::Context;

use crate::cli::key::load_key;
use crate::cli::serve::{ServeSettings, approval_text, log_level_text};
use crate::cli::tools::user_tools_file;
use crate::clients::EXE_STEM;
use crate::login::{KeySource, offer_to_delete_key_file, store_new_key};
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo, validate_package_name, validate_profile_name};
use crate::ui::{NonInteractiveUi, TerminalUi, Ui};
use crate::verify::{ApiVerifier, KeyVerifier};

pub mod push;

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Store a RuStore API key (key ID and private key) for a profile.
    ///
    /// The key is read from a file (--key-file, or a path asked in a terminal) or from stdin
    /// (--key-stdin), never from a command-line value or an environment variable. The file
    /// is either JSON {"keyId": ..., "privateKey": ...} (or {"key_id": ..., "client_secret":
    /// ...}, the credentials file of the RuStore publishing Gradle plugin) or only the private
    /// key (the Base64 text shown when the key is created, or PEM); then pass --key-id or
    /// answer the question. The key is checked by getting a token and listing the apps
    /// (GET /public/v1/application) and saved in the system keychain only if the check
    /// passes. It is never written to profiles.toml. Replaces the stored key if there is
    /// one. The settings of the profile do not change; a new profile is read-only.
    Login(LoginArgs),
    /// Show the profile, its key ID (masked), whether RuStore accepts the key, and the
    /// settings the server starts with.
    ///
    /// The settings are the access and its approval (macOS), directories, toolsets, custom
    /// tools, limits and logs. They are changed with `rustore-mcp ui`. If the server cannot
    /// start (no key or invalid settings), the command still prints all of this, then the
    /// reason, and exits with code 1. A failed check of the key by RuStore does not change
    /// the exit code. The private key and the token are never printed.
    Status(StatusArgs),
    /// Remove the stored key of the profile from the system keychain.
    ///
    /// The settings of the profile and its approved access stay; --forget removes them too.
    Logout(LogoutArgs),
    /// Check which sections of the RuStore API and which apps the key of the profile may use.
    ///
    /// Permissions of a key are ticked in the RuStore console (Company > RuStore API) per
    /// method and per app, and methods or apps added later are not added to an existing key.
    /// The check sends one read-only request per section (apps, releases, listing, reviews,
    /// purchases, subscriptions, catalog, access), on the apps of the company in turn, and
    /// prints whether each section is available and which apps the key can access. Response
    /// data is not printed. The same report is the auth_check tool of the MCP server.
    Check(CheckArgs),
    /// Store or remove the push project ID and service token of a profile (RuStore Push
    /// API, toolset `push`). They are kept apart from the RuStore API key.
    #[command(subcommand)]
    Push(push::PushCommand),
}

#[derive(Debug, Clone, Args)]
pub struct LoginArgs {
    /// Profile name.
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// Key ID (keyId) of the RuStore API key, shown next to the key in the RuStore console.
    /// Needed when the key file holds only the private key.
    #[arg(long, value_name = "ID")]
    pub key_id: Option<String>,
    /// File with the key: JSON with keyId and privateKey, or only the private key.
    #[arg(long, value_name = "PATH", conflicts_with = "key_stdin")]
    pub key_file: Option<PathBuf>,
    /// Read the key from stdin instead of a file. No questions are asked in this mode.
    #[arg(long)]
    pub key_stdin: bool,
    /// Default package name of the profile's apps (repeatable), shown to the agent.
    /// Replaces the saved list.
    #[arg(long = "package", value_name = "NAME")]
    pub packages: Vec<String>,
    /// Store the key without checking it against the RuStore API.
    #[arg(long)]
    pub no_verify: bool,
}

#[derive(Debug, Clone, Args)]
pub struct StatusArgs {
    /// Profile name.
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// Do not get a token and query the RuStore API.
    #[arg(long)]
    pub no_verify: bool,
}

#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// Profile name.
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// Print the report as JSON (the result of the auth_check tool).
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct LogoutArgs {
    /// Profile name.
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// Also remove the profile settings from profiles.toml, the push credentials of the
    /// profile from the system keychain and, on macOS, its approved access.
    ///
    /// The approved access is removed first: if that fails, nothing else is removed and the
    /// command can be run again.
    #[arg(long)]
    pub forget: bool,
}

pub async fn run(command: AuthCommand) -> anyhow::Result<()> {
    let store = KeyringStore;
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    match command {
        AuthCommand::Login(args) => {
            let verifier = if args.no_verify {
                None
            } else {
                Some(ApiVerifier::new()?)
            };
            if args.key_stdin {
                // stdin занят ключом: вопросов нет.
                let mut stdin = std::io::stdin().lock();
                login(
                    &store,
                    &repo,
                    verifier.as_ref(),
                    &mut NonInteractiveUi,
                    &args,
                    Some(&mut stdin),
                )
                .await
            } else {
                login(
                    &store,
                    &repo,
                    verifier.as_ref(),
                    &mut TerminalUi,
                    &args,
                    None,
                )
                .await
            }
        }
        AuthCommand::Status(args) => {
            let verifier = if args.no_verify {
                None
            } else {
                Some(ApiVerifier::new()?)
            };
            status(
                &store,
                &repo,
                approvals.as_deref(),
                verifier.as_ref(),
                &mut TerminalUi,
                &args.profile,
            )
            .await
        }
        AuthCommand::Logout(args) => logout(
            &store,
            &repo,
            approvals.as_deref(),
            &mut TerminalUi,
            &args.profile,
            args.forget,
        ),
        AuthCommand::Check(args) => {
            check(&store, &repo, &ApiVerifier::new()?, &mut TerminalUi, &args).await
        }
        AuthCommand::Push(push::PushCommand::Login(args)) => {
            if args.token_stdin {
                // stdin занят токеном: вопросов нет.
                let mut stdin = std::io::stdin().lock();
                push::login(&store, &mut NonInteractiveUi, &args, Some(&mut stdin))
            } else {
                push::login(&store, &mut TerminalUi, &args, None)
            }
        }
        AuthCommand::Push(push::PushCommand::Logout(args)) => {
            push::logout(&store, &mut TerminalUi, &args.profile)
        }
    }
}

/// `auth login`: читает ключ, проверяет и сохраняет; при `--package` обновляет профиль.
/// `stdin` — поток ключа для `--key-stdin` (в тестах — подмена).
pub async fn login<V: KeyVerifier>(
    store: &dyn KeyStore,
    repo: &ProfileRepo,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    args: &LoginArgs,
    stdin: Option<&mut dyn Read>,
) -> anyhow::Result<()> {
    validate_profile_name(&args.profile)?;
    for package in &args.packages {
        validate_package_name(package)?;
    }
    // Файл профилей читается до ключа: испорченный файл не должен оставить ключ без профиля.
    repo.settings(&args.profile)?;
    let source = match (&args.key_file, args.key_stdin, stdin) {
        (Some(path), _, _) => KeySource::File(path),
        (None, true, Some(reader)) => KeySource::Reader(reader),
        (None, true, None) => bail!("--key-stdin: stdin is not available"),
        (None, false, _) => KeySource::Ask,
    };
    let new_key = store_new_key(
        store,
        verifier,
        ui,
        &args.profile,
        source,
        args.key_id.as_deref(),
    )
    .await?;
    // Перед записью профиль читается ещё раз: пока шли вопросы, его настройки могли изменить.
    let settings = repo.get(&args.profile)?;
    if !args.packages.is_empty() || settings.is_none() {
        let mut settings = settings.unwrap_or_default();
        if !args.packages.is_empty() {
            settings.packages = args.packages.clone();
        }
        repo.upsert(&args.profile, settings)?;
        if !args.packages.is_empty() {
            ui.say(&format!(
                "Default packages of profile `{}`: {}.",
                args.profile,
                args.packages.join(", ")
            ));
        }
    }
    if let Some(file) = &new_key.file {
        offer_to_delete_key_file(ui, file);
    }
    Ok(())
}

/// Настройки, с которыми запустится сервер через stdio: те же проверки, что при запуске,
/// без ключа и сети.
struct ServerReport {
    /// Строки вывода: название и значение.
    lines: Vec<(&'static str, String)>,
    /// Почему сервер с такими настройками не запустится.
    problem: Option<String>,
}

impl ServerReport {
    fn new(profile: &str, repo: &ProfileRepo, approvals: Option<&dyn ApprovalStore>) -> Self {
        let settings = match ServeSettings::load(Some(profile), repo, approvals) {
            Ok(settings) => settings,
            Err(err) => {
                return Self {
                    lines: Vec::new(),
                    problem: Some(format!("{err:#}")),
                };
            }
        };
        let (preview, problem) = match settings.preview(repo) {
            Ok(preview) => (Some(preview), None),
            Err(err) => (None, Some(format!("{err:#}"))),
        };
        let preview = preview.as_ref();
        let config = &settings.config;
        let unknown = || "unknown, see the error below".to_owned();

        let level = config.access.level;
        let mut lines = vec![
            ("Access", format!("{level} ({})", access_description(level))),
            ("Approval", approval_text(&settings.approval)),
        ];
        if let Some(warning) = &settings.warning {
            lines.push(("Warning", warning.clone()));
        }
        lines.push((
            "Files",
            preview.map_or_else(unknown, |preview| preview.files.describe_roots()),
        ));
        // В динамическом режиме это наборы при запуске, остальные агент включает сам.
        let toolsets = match preview {
            Some(preview) => preview.registry.enabled_toolsets().join(","),
            None => config.toolsets.join(","),
        };
        lines.push((
            "Toolsets",
            match (config.toolsets.is_empty(), config.dynamic_toolsets) {
                (true, true) => "none".to_owned(),
                (true, false) => format!("{toolsets} (default)"),
                (false, _) => toolsets,
            },
        ));
        let dynamic = if config.dynamic_toolsets { "on" } else { "off" };
        lines.push(("Dynamic", dynamic.to_owned()));
        lines.push((
            "Tools",
            preview.map_or_else(unknown, |preview| preview.registry.len().to_string()),
        ));
        lines.push((
            "Custom",
            preview.map_or_else(unknown, |preview| {
                let tools = &preview.options.custom_tools;
                let registered = tools
                    .iter()
                    .filter(|tool| preview.registry.get(&tool.name).is_some())
                    .count();
                format!("{} defined, {registered} registered", tools.len())
            }),
        ));
        let user_file = user_tools_file(repo);
        let missing = if user_file.exists() {
            ""
        } else {
            " (not found)"
        };
        lines.push(("Tool file", format!("{}{missing}", user_file.display())));
        for path in &config.tools_file {
            lines.push(("Tool file", path.display().to_string()));
        }
        lines.push((
            "Limits",
            format!(
                "timeout {} s, responses up to {} bytes",
                config.limits.timeout_secs(),
                config.limits.response_bytes()
            ),
        ));
        lines.push(("Logs", log_level_text(config.limits.log_level.as_deref())));
        Self { lines, problem }
    }
}

fn access_description(level: Level) -> &'static str {
    match level {
        Level::Read => "read tools only",
        Level::Write => "read and write tools, no delete",
        Level::Destructive => "read, write and delete tools",
    }
}

/// `auth status`: ключ и push профиля и действующие настройки сервера. Если сервер не
/// запустится, после отчёта — ошибка с причинами. Неудачная проверка ключа в RuStore запуску
/// не мешает и ошибкой не считается.
pub async fn status<V: KeyVerifier>(
    store: &dyn KeyStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    profile: &str,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    let settings = repo.get(profile)?;
    ui.say(&format!("Profile:   {profile}"));
    let key = match store.get(profile) {
        Ok(key) => Some(key),
        Err(AuthError::NotFound { .. }) => None,
        Err(err @ AuthError::Corrupted { .. }) => {
            ui.say(&format!("Key:       {err}"));
            None
        }
        Err(err) => return Err(err.into()),
    };
    match &key {
        Some(key) => ui.say(&format!(
            "Key:       {} (RSA {} bits), stored in the system keychain (service \
             `{KEYRING_SERVICE}`)",
            key.key_id().masked(),
            key.bits()
        )),
        None => ui.say(&format!(
            "Key:       not found; store one with `rustore-mcp auth login --profile {profile} \
             --key-file <key-file>`"
        )),
    }
    let check = match (&key, verifier) {
        (Some(key), Some(verifier)) => match verifier.check(key).await {
            Ok(outcome) => format!("ok: {outcome}"),
            Err(err) => format!("failed: {err:#}"),
        },
        (Some(_), None) => "not checked (--no-verify)".to_owned(),
        (None, _) => "-".to_owned(),
    };
    ui.say(&format!("Check:     {check}"));
    ui.say(&format!("Push:      {}", push::describe(store, profile)?));
    match &settings {
        Some(settings) => {
            let packages = if settings.packages.is_empty() {
                "-".to_owned()
            } else {
                settings.packages.join(", ")
            };
            ui.say(&format!("Packages:  {packages}"));
            ui.say(&format!(
                "Client:    {}",
                settings.client.as_deref().unwrap_or("-")
            ));
        }
        None => ui.say("Settings:  none (read-only defaults)"),
    }
    let report = ServerReport::new(profile, repo, approvals);
    for (label, value) in report.lines {
        ui.say(&format!("{:<11}{value}", format!("{label}:")));
    }
    ui.say(&format!("Profiles:  {}", repo.path().display()));
    let no_key = key
        .is_none()
        .then(|| "it has no valid RuStore API key".to_owned());
    let problems: Vec<String> = no_key.into_iter().chain(report.problem).collect();
    if !problems.is_empty() {
        bail!(
            "profile `{profile}` is not ready, the server cannot start: {}",
            problems.join("; ")
        );
    }
    Ok(())
}

/// `auth check`: отчёт о правах ключа из ядра ([`check_access`]), напечатанный таблицей или
/// JSON. Логика проверки — в ядре, здесь только ключ профиля, клиент и вывод.
pub async fn check(
    store: &dyn KeyStore,
    repo: &ProfileRepo,
    verifier: &ApiVerifier,
    ui: &mut dyn Ui,
    args: &CheckArgs,
) -> anyhow::Result<()> {
    let profile = args.profile.as_str();
    let key = load_key(store, profile)?;
    let packages = repo
        .get(profile)?
        .map(|settings| settings.packages)
        .unwrap_or_default();
    let client = verifier
        .client(&key)
        .await
        .map_err(|err| anyhow!("RuStore did not issue a token for the key: {err:#}"))?;
    let ctx = Context::new(client, FilePolicy::disabled(), AccessLevel::Read, packages);
    let report = check_access(&ctx)
        .await
        .map_err(|err| anyhow!("the check failed: {err}"))?;
    if args.json {
        ui.say(&serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    ui.say(&format!("Profile:   {profile}"));
    ui.say(&format!("Key:       {}", key.key_id().masked()));
    ui.say("");
    let width = report
        .sections
        .iter()
        .map(|section| section.toolset.len())
        .max()
        .unwrap_or(0);
    ui.say(&format!(
        "{:width$}  {:11}  Method (tool and its name in the RuStore console)",
        "Section", "Status"
    ));
    for section in &report.sections {
        ui.say(&format!(
            "{:width$}  {:11}  {} \"{}\"",
            section.toolset,
            section.status.as_str(),
            section.method,
            section.method_title
        ));
        if section.status != SectionStatus::Available
            && let Some(detail) = &section.detail
        {
            ui.say(&format!("{:width$}  {:11}  {detail}", "", ""));
        }
    }
    ui.say("");
    let accessible = report.accessible_apps().count();
    let source = if report.apps_source == "profile" {
        " (default packages of the profile)"
    } else {
        ""
    };
    ui.say(&format!(
        "Apps:      {accessible} of {} accessible{source}{}",
        report.apps.len(),
        if report.apps_complete || report.apps_source == "profile" {
            ""
        } else {
            ", the list is incomplete"
        }
    ));
    let width = report
        .apps
        .iter()
        .map(|app| app.package_name.len())
        .max()
        .unwrap_or(0);
    for app in &report.apps {
        let mut line = format!("  {:width$}  {:11}", app.package_name, app.status.as_str());
        if let Some(name) = &app.app_name {
            line.push_str(&format!("  {name}"));
        }
        if let Some(id) = &app.app_id {
            line.push_str(&format!(" (appId {id})"));
        }
        ui.say(line.trim_end());
        if app.status != AppStatus::Accessible
            && let Some(detail) = &app.detail
        {
            ui.say(&format!("  {:width$}  {detail}", ""));
        }
    }
    for note in &report.notes {
        ui.say("");
        ui.say(&format!("Note: {note}"));
    }
    Ok(())
}

/// `auth logout`: удаляет ключ; с `forget` — весь профиль, первыми — одобренные права из
/// `approvals` (`None` на платформах без одобрения), даже если профиля в файле нет.
pub fn logout(
    store: &dyn KeyStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    ui: &mut dyn Ui,
    profile: &str,
    forget: bool,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    if !forget {
        return remove_key(store, ui, profile);
    }
    // Испорченный файл профилей обнаруживается до удаления.
    repo.settings(profile)?;
    // Если одобрение удалить не удалось, ключ, push и настройки остаются: команду можно
    // повторить.
    approval::forget_with(approvals, profile, || Ok::<_, anyhow::Error>(())).with_context(
        || {
            format!(
                "cannot remove the approved access of profile `{profile}`; nothing was removed, \
                 run the command again"
            )
        },
    )?;
    remove_key(store, ui, profile)?;
    // Профиль забывается целиком: вместе с ним и учётные данные push.
    match store.delete_push(profile) {
        Ok(()) => ui.say(&format!(
            "Push credentials of profile `{profile}` removed from the system keychain."
        )),
        Err(AuthError::PushNotFound { .. }) => {}
        Err(err) => return Err(err.into()),
    }
    if repo.remove(profile)? {
        ui.say(&format!(
            "Profile `{profile}` removed from {}.",
            repo.path().display()
        ));
    } else {
        ui.say(&format!("Profile `{profile}` has no saved settings."));
    }
    Ok(())
}

fn remove_key(store: &dyn KeyStore, ui: &mut dyn Ui, profile: &str) -> anyhow::Result<()> {
    match store.delete(profile) {
        Ok(()) => ui.say(&format!(
            "Key of profile `{profile}` removed from the system keychain. If it is no longer \
             needed anywhere, also delete it in the {CONSOLE_HINT}."
        )),
        Err(AuthError::NotFound { .. }) => {
            ui.say(&format!("No key stored for profile `{profile}`."));
        }
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rustore_api::auth::MemoryStore;
    use rustore_api::{ApiKey, testing};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use mcp_kit::ProfileAccess;
    use mcp_kit::approval::testing::MemoryStore as Approvals;
    use mcp_kit::settings::{Limits, ProfileConfig};
    use rustore_api::push::PushCredentials;
    use rustore_mcp_core::{ServerOptions, ToolRegistry};

    use super::*;
    use crate::cli::tools::tests::SAMPLE;
    use crate::profiles::ProfileSettings;
    use crate::ui::testing::ScriptedUi;
    use crate::verify::testing::{EditingVerifier, FakeVerifier};

    fn args(profile: &str) -> LoginArgs {
        LoginArgs {
            profile: profile.into(),
            key_id: None,
            key_file: None,
            key_stdin: false,
            packages: Vec::new(),
            no_verify: false,
        }
    }

    struct Setup {
        dir: tempfile::TempDir,
        repo: ProfileRepo,
        store: MemoryStore,
    }

    impl Setup {
        /// Файл ключа в формате JSON с keyId.
        fn json_key_file(&self, name: &str) -> PathBuf {
            let path = self.dir.path().join(name);
            let text = json!({
                "keyId": testing::TEST_KEY_ID,
                "privateKey": testing::private_key_base64()
            });
            fs::write(&path, text.to_string()).unwrap();
            path
        }

        /// Файл только с приватным ключом.
        fn bare_key_file(&self, name: &str) -> PathBuf {
            let path = self.dir.path().join(name);
            fs::write(&path, testing::private_key_base64()).unwrap();
            path
        }

        /// Записывает настройки сервера в профиль.
        fn save(&self, profile: &str, config: &ProfileConfig) {
            let mut settings = self.repo.settings(profile).unwrap();
            settings.set_config(config);
            self.repo.upsert(profile, settings).unwrap();
        }

        /// Вывод `auth status --no-verify` и ошибка, с которой команда завершилась.
        async fn status(
            &self,
            profile: &str,
            approvals: Option<&dyn ApprovalStore>,
        ) -> (String, Option<String>) {
            let mut ui = ScriptedUi::default();
            let result =
                status::<FakeVerifier>(&self.store, &self.repo, approvals, None, &mut ui, profile)
                    .await;
            (ui.text(), result.err().map(|err| format!("{err:#}")))
        }

        /// Вывод успешного `auth status --no-verify`.
        async fn status_text(
            &self,
            profile: &str,
            approvals: Option<&dyn ApprovalStore>,
        ) -> String {
            let (text, err) = self.status(profile, approvals).await;
            assert_eq!(err, None, "{text}");
            text
        }
    }

    /// Хранилище, в котором запись ключа не разбирается.
    struct CorruptedKeys;

    impl KeyStore for CorruptedKeys {
        fn get(&self, profile: &str) -> Result<ApiKey, AuthError> {
            Err(AuthError::Corrupted {
                profile: profile.to_owned(),
            })
        }

        fn set(&self, _profile: &str, _key: &ApiKey) -> Result<(), AuthError> {
            unreachable!()
        }

        fn delete(&self, _profile: &str) -> Result<(), AuthError> {
            unreachable!()
        }
    }

    fn push() -> PushCredentials {
        PushCredentials::new("myproject-b5ae1", "push-service-token-abcdef0123456789").unwrap()
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        Setup {
            dir,
            repo,
            store: MemoryStore::new(),
        }
    }

    fn no_stdin() -> Option<&'static mut dyn Read> {
        None
    }

    #[tokio::test]
    async fn login_status_logout_with_flags() {
        let s = setup();
        let verifier = FakeVerifier {
            apps: Some(2),
            ..FakeVerifier::default()
        };
        let file = s.json_key_file("key.json");
        let mut ui = ScriptedUi::default();
        let login_args = LoginArgs {
            key_file: Some(file.clone()),
            packages: vec!["com.example.app".into()],
            ..args("codex")
        };
        login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ui,
            &login_args,
            no_stdin(),
        )
        .await
        .unwrap();
        assert_eq!(verifier.checked(), [testing::TEST_KEY_ID]);
        assert_eq!(
            s.store.get("codex").unwrap().key_id().as_str(),
            testing::TEST_KEY_ID
        );
        let text = ui.text();
        assert!(text.contains("Key is valid"), "{text}");
        assert!(text.contains("saved in the system keychain"), "{text}");
        assert!(!text.contains(testing::TEST_KEY_ID), "{text}");
        assert!(!text.contains(&testing::private_key_base64()), "{text}");
        // Без терминала файл не удаляется и вопроса нет.
        assert!(file.exists());
        assert!(ui.questions.is_empty());
        let settings = s.repo.get("codex").unwrap().unwrap();
        assert_eq!(settings.packages, ["com.example.app"]);

        let mut ui = ScriptedUi::default();
        status(&s.store, &s.repo, None, Some(&verifier), &mut ui, "codex")
            .await
            .unwrap();
        let text = ui.text();
        assert!(text.contains("Key:       test***"), "{text}");
        assert!(text.contains("listed 2 apps"), "{text}");
        assert!(text.contains("Packages:  com.example.app"), "{text}");
        assert!(text.contains("Push:      not configured"), "{text}");
        assert!(!text.contains(testing::TEST_KEY_ID), "{text}");

        // Push настроен: статус показывает это без токена, `--forget` удаляет и его.
        s.store.set_push("codex", &push()).unwrap();
        let text = s.status_text("codex", None).await;
        assert!(text.contains("Push:      configured"), "{text}");
        assert!(!text.contains("push-service-token"), "{text}");

        let mut ui = ScriptedUi::default();
        logout(&s.store, &s.repo, None, &mut ui, "codex", true).unwrap();
        assert!(!s.store.contains("codex").unwrap());
        assert!(s.store.get_push("codex").is_err());
        assert!(s.repo.get("codex").unwrap().is_none());
        assert!(ui.text().contains("Company > RuStore API"), "{}", ui.text());

        // Без ключа: отчёт целиком, затем ошибка.
        let (text, err) = s.status("codex", None).await;
        assert!(text.contains("Key:       not found"), "{text}");
        assert!(text.contains("auth login --profile codex"), "{text}");
        assert!(text.contains("Profiles:  "), "{text}");
        assert_eq!(
            err.as_deref(),
            Some(
                "profile `codex` is not ready, the server cannot start: it has no valid RuStore \
                 API key"
            )
        );

        // Испорченная запись ключа — тоже ошибка.
        let mut ui = ScriptedUi::default();
        let err = status::<FakeVerifier>(&CorruptedKeys, &s.repo, None, None, &mut ui, "codex")
            .await
            .unwrap_err();
        assert!(ui.text().contains("Profiles:  "), "{}", ui.text());
        assert!(
            err.to_string().contains("no valid RuStore API key"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn status_shows_the_settings_in_effect() {
        let s = setup();
        s.store.set("ci", &testing::api_key()).unwrap();
        // Профиля в файле нет: значения по умолчанию.
        let text = s.status_text("ci", None).await;
        for expected in [
            "Settings:  none (read-only defaults)",
            "Access:    read (read tools only)",
            "Toolsets:  apps,releases,reviews (default)",
            "Dynamic:   off",
            "Custom:    0 defined, 0 registered",
            "tools.toml (not found)",
            "Limits:    timeout 60 s, responses up to 262144 bytes",
            "Logs:      RUST_LOG, otherwise warn",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }

        // Профиль только с allow_destructive (записан вручную) — тоже удаление и запись.
        let config_dir = s.repo.path().parent().unwrap();
        fs::create_dir_all(config_dir).unwrap();
        fs::write(s.repo.path(), "[profiles.ci]\nallow_destructive = true\n").unwrap();
        let text = s.status_text("ci", None).await;
        let registry = ToolRegistry::new(&ServerOptions {
            max_access: AccessLevel::Destructive,
            ..ServerOptions::default()
        })
        .unwrap();
        for expected in [
            "Access:    destructive (read, write and delete tools)",
            "Approval:  not used on this platform",
            &format!("Tools:     {}", registry.len()),
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }

        // Наборы по запросу, инструменты пользователя, каталоги, пределы и логи.
        let (files, extra) = (s.dir.path().join("files"), s.dir.path().join("extra.toml"));
        fs::create_dir_all(&files).unwrap();
        fs::write(&extra, SAMPLE).unwrap();
        let mut config = ProfileConfig {
            access: ProfileAccess::new(Level::Read, vec![files]),
            toolsets: Vec::new(),
            dynamic_toolsets: true,
            tools_file: vec![extra],
            limits: Limits {
                timeout: Some(30),
                max_response_bytes: Some(4096),
                log_level: Some("info".into()),
            },
        };
        s.save("ci", &config);
        let text = s.status_text("ci", None).await;
        for expected in [
            "Access:    read (read tools only)",
            "Toolsets:  none",
            "Dynamic:   on",
            // Инструмент записи определён, но без права записи не зарегистрирован.
            "Custom:    2 defined, 1 registered",
            "extra.toml",
            "Limits:    timeout 30 s, responses up to 4096 bytes",
            "Logs:      info",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
        let line = |text: &str, label: &str| {
            let line = text.lines().find(|line| line.starts_with(label));
            line.unwrap_or_default().to_owned()
        };
        assert!(line(&text, "Files:").contains("files"), "{text}");

        config.access.level = Level::Write;
        config.toolsets = vec!["catalog".into()];
        s.save("ci", &config);
        let text = s.status_text("ci", None).await;
        assert_eq!(line(&text, "Toolsets:"), "Toolsets:  catalog");
        assert!(text.contains("2 defined, 2 registered"), "{text}");

        // На macOS действуют только одобренные права.
        let approvals = Approvals::default();
        let text = s.status_text("ci", Some(&approvals)).await;
        assert!(text.contains("Access:    read"), "{text}");
        assert!(
            text.contains("Approval:  not approved on this Mac"),
            "{text}"
        );
        assert!(text.contains("Warning:   profile `ci`"), "{text}");
        assert!(text.contains("2 defined, 1 registered"), "{text}");
        approvals.save("ci", &config.access).unwrap();
        let text = s.status_text("ci", Some(&approvals)).await;
        assert!(text.contains("Access:    write"), "{text}");
        assert!(text.contains("Approval:  approved on this Mac"), "{text}");
        assert!(!text.contains("Warning:"), "{text}");
    }

    #[tokio::test]
    async fn status_shows_settings_that_stop_the_server() {
        let s = setup();
        s.store.set("ci", &testing::api_key()).unwrap();
        let missing = s.dir.path().join("missing");
        let config = ProfileConfig::default;
        let limits = |limits: Limits| ProfileConfig { limits, ..config() };
        for (bad, expected) in [
            (
                ProfileConfig {
                    toolsets: vec!["nope".into()],
                    ..config()
                },
                "unknown toolset `nope`",
            ),
            (
                ProfileConfig {
                    access: ProfileAccess::new(Level::Read, vec![missing.clone()]),
                    ..config()
                },
                "missing",
            ),
            (
                ProfileConfig {
                    tools_file: vec![missing.clone()],
                    ..config()
                },
                "cannot read the custom tools file",
            ),
            (
                limits(Limits {
                    timeout: Some(0),
                    ..Limits::default()
                }),
                "`timeout`",
            ),
            (
                limits(Limits {
                    log_level: Some("rustore_mcp=loud".into()),
                    ..Limits::default()
                }),
                "invalid `log_level`",
            ),
        ] {
            s.save("ci", &bad);
            let (text, err) = s.status("ci", None).await;
            let err = err.unwrap_or_else(|| panic!("{text}"));
            assert!(err.contains("profile `ci` is not ready"), "{err}");
            assert!(err.contains(expected), "{err}");
            assert!(err.contains("`rustore-mcp ui`"), "{err}");
            assert!(!err.contains("RuStore API key"), "{err}");
            // Отчёт выведен целиком, причина — только в ошибке.
            assert!(text.contains("Key:       test***"), "{text}");
            assert!(text.contains("Profiles:  "), "{text}");
            assert!(!text.contains("cannot start"), "{text}");
        }

        // Несколько причин — в одной ошибке.
        let bad = ProfileConfig {
            toolsets: vec!["nope".into()],
            ..config()
        };
        s.save("nokey", &bad);
        let err = s.status("nokey", None).await.1.unwrap();
        assert!(err.contains("no valid RuStore API key; "), "{err}");
        assert!(err.contains("unknown toolset `nope`"), "{err}");
    }

    #[tokio::test]
    async fn login_and_logout_keep_the_settings_and_the_approval() {
        let s = setup();
        let config = ProfileConfig {
            access: ProfileAccess::new(Level::Destructive, vec![s.dir.path().to_path_buf()]),
            toolsets: vec!["push".into()],
            dynamic_toolsets: true,
            tools_file: vec![s.dir.path().join("tools.toml")],
            limits: Limits {
                timeout: Some(30),
                max_response_bytes: Some(4096),
                log_level: Some("info".into()),
            },
        };
        s.save("ci", &config);
        let approvals = Approvals::default();
        approvals.save("ci", &config.access).unwrap();

        let login_args = |profile: &str, packages: &[&str]| LoginArgs {
            key_file: Some(s.json_key_file("key.json")),
            packages: packages.iter().map(|name| (*name).to_owned()).collect(),
            ..args(profile)
        };
        for login_args in [
            login_args("ci", &["com.example.new"]),
            login_args("new", &[]),
        ] {
            let mut ui = ScriptedUi::default();
            login::<FakeVerifier>(&s.store, &s.repo, None, &mut ui, &login_args, no_stdin())
                .await
                .unwrap();
        }
        let mut expected = ProfileSettings {
            packages: vec!["com.example.new".into()],
            ..ProfileSettings::default()
        };
        expected.set_config(&config);
        assert_eq!(s.repo.get("ci").unwrap(), Some(expected.clone()));
        // Новый профиль — только чтение, без наборов по запросу.
        assert_eq!(s.repo.get("new").unwrap(), Some(ProfileSettings::default()));

        s.store.set_push("ci", &push()).unwrap();
        let mut ui = ScriptedUi::default();
        logout(&s.store, &s.repo, Some(&approvals), &mut ui, "ci", false).unwrap();
        assert!(!s.store.contains("ci").unwrap());
        assert!(s.store.get_push("ci").is_ok());
        assert_eq!(s.repo.get("ci").unwrap(), Some(expected));
        assert_eq!(approvals.load("ci").unwrap(), Some(config.access));
    }

    #[tokio::test]
    async fn settings_changed_during_login_are_kept() {
        let s = setup();
        let wide = ProfileConfig {
            access: ProfileAccess::new(Level::Destructive, Vec::new()),
            ..ProfileConfig::default()
        };
        s.save("ci", &wide);
        let narrowed = ProfileSettings {
            timeout: Some(30),
            ..ProfileSettings::default()
        };
        let verifier = EditingVerifier {
            repo: &s.repo,
            profile: "ci",
            settings: narrowed.clone(),
        };
        let args = LoginArgs {
            key_file: Some(s.json_key_file("key.json")),
            packages: vec!["com.example.new".into()],
            ..args("ci")
        };
        let mut ui = ScriptedUi::default();
        login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ui,
            &args,
            no_stdin(),
        )
        .await
        .unwrap();
        let expected = ProfileSettings {
            packages: vec!["com.example.new".into()],
            ..narrowed
        };
        assert_eq!(s.repo.get("ci").unwrap(), Some(expected));
    }

    #[test]
    fn forget_removes_the_approval_before_anything_else() {
        let s = setup();
        let config = ProfileConfig {
            access: ProfileAccess::new(Level::Write, Vec::new()),
            ..ProfileConfig::default()
        };
        s.save("ci", &config);
        let saved = s.repo.get("ci").unwrap();
        s.store.set("ci", &testing::api_key()).unwrap();
        s.store.set_push("ci", &push()).unwrap();
        let mut approvals = Approvals::default();
        approvals.save("ci", &config.access).unwrap();
        approvals.save("other", &config.access).unwrap();
        let forget = |approvals: &Approvals| {
            let mut ui = ScriptedUi::default();
            let result = logout(&s.store, &s.repo, Some(approvals), &mut ui, "ci", true);
            (result, ui.text())
        };

        // Одобрение не удалилось — ключ, push и настройки остались.
        approvals.broken = true;
        let (result, text) = forget(&approvals);
        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("nothing was removed"), "{err}");
        assert_eq!(text, "");
        assert!(s.store.contains("ci").unwrap());
        assert!(s.store.get_push("ci").is_ok());
        assert_eq!(s.repo.get("ci").unwrap(), saved);

        // Повтор удаляет всё; одобрение другого профиля остаётся.
        approvals.broken = false;
        let (result, text) = forget(&approvals);
        result.unwrap();
        assert!(text.contains("Profile `ci` removed"), "{text}");
        assert_eq!(approvals.load("ci").unwrap(), None);
        assert!(approvals.load("other").unwrap().is_some());
        assert!(!s.store.contains("ci").unwrap());
        assert!(s.store.get_push("ci").is_err());
        assert_eq!(s.repo.get("ci").unwrap(), None);

        // Профиля в файле и ключа уже нет: одобрение всё равно удаляется.
        approvals.save("ci", &config.access).unwrap();
        let (result, text) = forget(&approvals);
        result.unwrap();
        assert!(text.contains("has no saved settings"), "{text}");
        assert_eq!(approvals.load("ci").unwrap(), None);
    }

    #[tokio::test]
    async fn login_reads_stdin_and_asks_in_a_terminal() {
        let s = setup();
        let verifier = FakeVerifier::default();

        // stdin: только приватный ключ, keyId флагом.
        let private = testing::private_key_base64();
        let mut reader = private.as_bytes();
        let mut ui = ScriptedUi::default();
        let stdin_args = LoginArgs {
            key_stdin: true,
            key_id: Some("id-from-flag".into()),
            ..args("ci")
        };
        login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ui,
            &stdin_args,
            Some(&mut reader),
        )
        .await
        .unwrap();
        assert_eq!(s.store.get("ci").unwrap().key_id().as_str(), "id-from-flag");

        // stdin без keyId: ошибка, ничего не сохранено.
        let mut reader = private.as_bytes();
        let stdin_args = LoginArgs {
            key_stdin: true,
            ..args("ci2")
        };
        let err = login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ScriptedUi::default(),
            &stdin_args,
            Some(&mut reader),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("--key-id"), "{err}");
        assert!(!s.store.contains("ci2").unwrap());

        // Терминал: путь к файлу, keyId и удаление файла — ответами на вопросы.
        let file = s.bare_key_file("bare.txt");
        let path = file.display().to_string();
        let mut ui = ScriptedUi::answering(&[&path, "id-from-answer", "y"]);
        login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ui,
            &args("term"),
            no_stdin(),
        )
        .await
        .unwrap();
        assert_eq!(
            s.store.get("term").unwrap().key_id().as_str(),
            "id-from-answer"
        );
        assert!(!file.exists(), "{}", ui.text());
        assert_eq!(ui.questions.len(), 3, "{:?}", ui.questions);

        // Без терминала и без флага ключа — подсказка.
        let err = login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ScriptedUi::default(),
            &args("none"),
            no_stdin(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("--key-file"), "{err}");
    }

    #[tokio::test]
    async fn failures_store_nothing() {
        let s = setup();
        let file = s.json_key_file("key.json");
        let failing = FakeVerifier::failing("RuStore rejected the API key");
        let login_args = LoginArgs {
            key_file: Some(file.clone()),
            ..args("bad")
        };
        let err = login(
            &s.store,
            &s.repo,
            Some(&failing),
            &mut ScriptedUi::default(),
            &login_args,
            no_stdin(),
        )
        .await
        .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("Nothing was stored"), "{text}");
        assert!(text.contains("--no-verify"), "{text}");
        assert!(!s.store.contains("bad").unwrap());
        assert!(s.repo.get("bad").unwrap().is_none());

        // --no-verify: проверки нет, ключ сохранён.
        let no_verify = LoginArgs {
            no_verify: true,
            ..login_args.clone()
        };
        let mut ui = ScriptedUi::default();
        login::<FakeVerifier>(&s.store, &s.repo, None, &mut ui, &no_verify, no_stdin())
            .await
            .unwrap();
        assert!(s.store.contains("bad").unwrap());
        assert!(ui.text().contains("--no-verify"), "{}", ui.text());

        // Испорченный файл, неверный пакет, неверное имя профиля.
        let broken = s.dir.path().join("broken.json");
        fs::write(
            &broken,
            "{\"keyId\": \"x\", \"privateKey\": \"secret-ish\"}",
        )
        .unwrap();
        let err = login::<FakeVerifier>(
            &s.store,
            &s.repo,
            None,
            &mut ScriptedUi::default(),
            &LoginArgs {
                key_file: Some(broken),
                ..args("broken")
            },
            no_stdin(),
        )
        .await
        .unwrap_err();
        assert!(!format!("{err:#}").contains("secret-ish"), "{err:#}");
        assert!(!s.store.contains("broken").unwrap());
        let err = login::<FakeVerifier>(
            &s.store,
            &s.repo,
            None,
            &mut ScriptedUi::default(),
            &LoginArgs {
                packages: vec!["not a package".into()],
                ..login_args.clone()
            },
            no_stdin(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("package name"), "{err}");
        assert!(
            login::<FakeVerifier>(
                &s.store,
                &s.repo,
                None,
                &mut ScriptedUi::default(),
                &args("-bad"),
                no_stdin(),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn check_prints_sections_and_apps() {
        use wiremock::matchers::path_regex;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/public/auth/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"jwe": "jwe-token-for-tests", "ttl": 900}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/public/v1/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"content": [
                    {"packageName": "com.example.one", "appName": "One", "appId": 11},
                    {"packageName": "com.example.two", "appName": "Two", "appId": 12}
                ]}
            })))
            .mount(&server)
            .await;
        // Первое приложение доступно, кроме платежей; второе — нет.
        Mock::given(method("GET"))
            .and(path("/public/applications/11/invoices"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "code": "FORBIDDEN", "message": "Access denied"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("(com\\.example\\.one|/11/)"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK", "body": {"content": []}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/public/"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "code": "FORBIDDEN", "message": "Access denied"
            })))
            .mount(&server)
            .await;
        let s = setup();
        s.store.set("work", &testing::api_key()).unwrap();
        let verifier = ApiVerifier::with_base_url(&server.uri()).unwrap();
        let check_args = CheckArgs {
            profile: "work".into(),
            json: false,
        };
        let mut ui = ScriptedUi::default();
        check(&s.store, &s.repo, &verifier, &mut ui, &check_args)
            .await
            .unwrap();
        let text = ui.text();
        assert!(text.contains("Key:       test***"), "{text}");
        assert!(text.contains("apps           available"), "{text}");
        assert!(text.contains("purchases      denied"), "{text}");
        assert!(text.contains("is not ticked for the key"), "{text}");
        assert!(text.contains("listing        not checked"), "{text}");
        assert!(text.contains("Apps:      1 of 2 accessible"), "{text}");
        assert!(
            text.contains("com.example.one  accessible   One (appId 11)"),
            "{text}"
        );
        assert!(text.contains("com.example.two  denied"), "{text}");
        assert!(!text.contains("jwe-token-for-tests"), "{text}");
        assert!(!text.contains(testing::TEST_KEY_ID), "{text}");

        let mut ui = ScriptedUi::default();
        let json_args = CheckArgs {
            json: true,
            ..check_args
        };
        check(&s.store, &s.repo, &verifier, &mut ui, &json_args)
            .await
            .unwrap();
        let report: serde_json::Value = serde_json::from_str(&ui.text()).unwrap();
        assert_eq!(report["sections"][0]["status"], "available");
        assert_eq!(report["apps"][1]["status"], "denied");

        // Без ключа — подсказка про auth login.
        let err = check(
            &s.store,
            &s.repo,
            &verifier,
            &mut ScriptedUi::default(),
            &CheckArgs {
                profile: "nokey".into(),
                json: false,
            },
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("auth login --profile nokey"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn login_and_status_against_mock_rustore() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/public/auth/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"jwe": "jwe-token-for-tests", "ttl": 900}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/public/v1/application"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "code": "FORBIDDEN",
                "message": "Access denied"
            })))
            .mount(&server)
            .await;
        let verifier = ApiVerifier::with_base_url(&server.uri()).unwrap();
        let s = setup();
        let file = s.json_key_file("key.json");
        let err = login(
            &s.store,
            &s.repo,
            Some(&verifier),
            &mut ScriptedUi::default(),
            &LoginArgs {
                key_file: Some(file),
                ..args("mock")
            },
            no_stdin(),
        )
        .await
        .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("tick the API methods"), "{text}");
        assert!(text.contains("Nothing was stored"), "{text}");
        assert!(!text.contains("jwe-token-for-tests"), "{text}");
        assert!(!s.store.contains("mock").unwrap());

        // Status показывает неудачную проверку, но не падает.
        s.store.set("mock", &testing::api_key()).unwrap();
        let mut ui = ScriptedUi::default();
        status(&s.store, &s.repo, None, Some(&verifier), &mut ui, "mock")
            .await
            .unwrap();
        assert!(ui.text().contains("Check:     failed"), "{}", ui.text());
        assert!(!ui.text().contains("jwe-token-for-tests"), "{}", ui.text());
    }
}
