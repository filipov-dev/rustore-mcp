//! `rustore-mcp call` — вызов инструментов сервера из консоли.
//!
//! Сервер собирается так же, как stdio-сервер `serve` (настройки профиля, одобрение на
//! macOS), и вызывается MCP-клиентом в этом же процессе ([`mcp_kit::call`]): проверка
//! аргументов, уровни доступа и вырезание секретов те же, что у агента. Если в профиле
//! включены наборы по запросу, доступны все наборы.

use std::process::ExitCode;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};
use rustore_api::auth::KeyringStore;

use crate::cli::serve::{ServeSettings, Setup};
use crate::clients::EXE_STEM;
use crate::profiles::ProfileRepo;

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With TOOL and \
--schema, prints the input schema of the tool. Otherwise calls the tool and prints its result; \
the exit code is 1 when the tool returns an error.

Options go before the first argument of the tool: after it, everything is an argument of the \
tool (`rustore-mcp call --profile work --yes TOOL name=value`).

Arguments: `name=value` takes the type from the tool's schema (numbers, booleans, JSON arrays \
and objects; a comma-separated list for an array of strings), `name:=JSON` is always JSON, and \
--args takes all arguments as one JSON object (`-` reads it from stdin). Examples:
  rustore-mcp call list_apps pageSize=5
  rustore-mcp call api_request method=GET path=/public/v1/application jq='[.content[].packageName]'

Settings: the same as for `serve`: access (approved on this Mac on macOS), directories, \
toolsets, limits and custom tools come from the profile and are changed with `rustore-mcp ui`. \
With toolsets on demand, every toolset is available. Destructive tools ask for confirmation \
unless --yes is given.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    /// Profile with the RuStore API key [default: default].
    #[arg(long)]
    pub profile: Option<String>,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    let settings =
        ServeSettings::load(args.profile.as_deref(), &repo, approvals.as_deref())?.for_console()?;
    settings.init_logging()?;
    let setup = Setup::load(&settings, &KeyringStore, &repo)?;
    settings.print_warning();
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Собирает сервер из `setup` и выполняет `call`. Отдельно от [`run`] для тестов.
pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use clap::Parser;
    use rustore_api::auth::{KeyStore, MemoryStore};
    use rustore_api::testing;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::profiles::ProfileSettings;

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        call: CallCommand,
    }

    fn parse(args: &[&str]) -> CallCommand {
        let mut argv = vec!["call"];
        argv.extend_from_slice(args);
        Wrapper::try_parse_from(argv).unwrap().call
    }

    #[derive(Default)]
    struct BufferIo {
        out: Vec<u8>,
        confirm: bool,
        asked: Vec<String>,
    }

    impl call::CallIo for BufferIo {
        fn out(&mut self) -> &mut dyn Write {
            &mut self.out
        }
        fn read_stdin(&mut self) -> io::Result<String> {
            Ok(String::new())
        }
        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_owned());
            Ok(self.confirm)
        }
    }

    /// Профиль во временном каталоге, ключ в памяти, API — wiremock: системный keychain и
    /// сеть не трогаются.
    fn load_setup(
        args: &CallCommand,
        settings: ProfileSettings,
        api: &MockServer,
    ) -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        repo.upsert("ci", settings).unwrap();
        let store = MemoryStore::new();
        store.set("ci", &testing::api_key()).unwrap();
        let settings = ServeSettings::load(args.profile.as_deref(), &repo, None)
            .unwrap()
            .for_console()
            .unwrap();
        let mut setup = Setup::load(&settings, &store, &repo).unwrap();
        setup.config.base_url = api.uri().parse().unwrap();
        // В тестах текущий бинарник — тестовый, подкоманды `jq-worker` у него нет.
        setup.options.jq = rustore_mcp_core::JqRunner::in_process();
        (dir, setup)
    }

    fn settings(write: bool, destructive: bool) -> ProfileSettings {
        ProfileSettings {
            allow_write: write,
            allow_destructive: destructive,
            // Наборы по запросу в профиле не мешают консоли.
            dynamic_toolsets: true,
            ..ProfileSettings::default()
        }
    }

    #[test]
    fn options_go_before_the_first_tool_argument() {
        let args = parse(&[
            "--profile",
            "ci",
            "--yes",
            "list_apps",
            "pageSize=5",
            "appName=Demo",
        ]);
        assert_eq!(args.profile.as_deref(), Some("ci"));
        assert_eq!(args.call.tool.as_deref(), Some("list_apps"));
        assert_eq!(args.call.params, ["pageSize=5", "appName=Demo"]);
        assert!(args.call.yes);
        assert_eq!(parse(&[]).profile, None);
        let args = parse(&["list_apps", "--yes", "pageSize=5", "--raw"]);
        assert!(args.call.yes && !args.call.raw);
        assert_eq!(args.call.params, ["pageSize=5", "--raw"]);
        // Настройки — только из профиля.
        for option in [
            "--allow-write",
            "--allow-destructive",
            "--allow-path=/srv",
            "--toolsets=all",
            "--tools-file=t.toml",
            "--timeout=5",
            "--max-response-bytes=5",
        ] {
            assert!(
                Wrapper::try_parse_from(["call", option, "list_apps"]).is_err(),
                "{option}"
            );
        }
    }

    #[tokio::test]
    async fn static_toolsets_of_the_profile_are_used() {
        let api = MockServer::start().await;
        let args = parse(&["--profile", "ci"]);
        let settings = ProfileSettings {
            toolsets: vec!["apps".into()],
            ..ProfileSettings::default()
        };
        let (_dir, setup) = load_setup(&args, settings, &api);
        let mut io = BufferIo::default();
        call_with(setup, &args.call, &mut io).await.unwrap();
        let list = String::from_utf8(io.out).unwrap();
        assert!(list.contains("list_apps"), "{list}");
        assert!(!list.contains("list_payments_by_date"), "{list}");
    }

    #[tokio::test]
    async fn lists_and_calls_tools_within_the_profile_access() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/public/auth/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"jwe": "jwe-call-test-token", "ttl": 900}
            })))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/public/v1/application"))
            .and(query_param("pageSize", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": "OK",
                "body": {"content": [{"packageName": "com.example.demo", "appName": "Demo"}]}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let args = parse(&["--profile", "ci"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api);
        let mut io = BufferIo::default();
        let outcome = call_with(setup, &args.call, &mut io).await.unwrap();
        assert_eq!(outcome.exit_code(), 0);
        let list = String::from_utf8(io.out).unwrap();
        assert!(list.contains("list_apps"), "{list}");
        // Все наборы, но только чтение: инструментов записи нет.
        assert!(list.contains("list_payments_by_date"), "{list}");
        assert!(!list.contains("create_draft_version"), "{list}");
        assert!(!list.contains("enable_toolset"), "{list}");

        let args = parse(&["--profile", "ci", "list_apps", "pageSize=5"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api);
        let mut io = BufferIo::default();
        call_with(setup, &args.call, &mut io).await.unwrap();
        let out = String::from_utf8(io.out).unwrap();
        assert!(out.contains("com.example.demo"), "{out}");
        // Токен доступа агенту не показывается.
        assert!(!out.contains("jwe-call-test-token"), "{out}");
    }

    #[tokio::test]
    async fn destructive_tools_ask_first() {
        let api = MockServer::start().await;
        let args = parse(&[
            "--profile",
            "ci",
            "delete_review_answer",
            "packageName=com.example.demo",
            "feedbackId=5",
        ]);
        let (_dir, setup) = load_setup(&args, settings(true, true), &api);
        let mut io = BufferIo::default();
        let err = call_with(setup, &args.call, &mut io).await.unwrap_err();
        assert!(err.to_string().contains("delete_review_answer"), "{err}");
        assert_eq!(io.asked.len(), 1);
        assert!(api.received_requests().await.unwrap().is_empty());
    }
}
