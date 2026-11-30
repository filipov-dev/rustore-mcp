//! Бинарник `rustore-mcp`: CLI и транспорт MCP-сервера RuStore API.
//!
//! `main` только разбирает аргументы и вызывает модуль подкоманды из [`cli`].

mod cli;
mod clients;
mod login;
mod profiles;
mod ui;
mod verify;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mcp_kit::removed::{self, Parsed};

/// MCP server and CLI for the RuStore API.
#[derive(Debug, Parser)]
#[command(name = "rustore-mcp", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the MCP server over stdio with the settings of the profile (read-only by
    /// default), or over HTTP with a config file.
    Serve(cli::serve::ServeArgs),
    /// Call a tool of the server from the console, with the access of the profile; without
    /// a tool, list the tools.
    Call(cli::call::CallCommand),
    /// Manage the RuStore API keys of profiles in the system keychain.
    #[command(subcommand)]
    Auth(cli::auth::AuthCommand),
    /// Give the RuStore API key of a profile to another program (the RuStore publishing
    /// Gradle plugin, fastlane, scripts) in a temporary file.
    #[command(subcommand)]
    Key(cli::key::KeyCommand),
    /// Register the server in an MCP client (Claude Code or Codex) for a profile.
    ///
    /// Stores the RuStore API key of the profile in the system keychain (or keeps a working
    /// one), then adds `rustore-mcp serve --profile <profile>` to the client config after
    /// confirmation. The key never goes to the client config, and the settings of the
    /// profile do not change.
    Connect(cli::connect::ConnectArgs),
    /// List and check the custom tools of a profile.
    #[command(subcommand)]
    Tools(cli::tools::ToolsCommand),
    /// View the profiles and change their settings: access and its approval, toolsets,
    /// custom tools and limits; also registrations in MCP clients, what the key may do in
    /// RuStore, and the tools.
    Ui(cli::tui::UiArgs),
    /// Internal: run one `jq` filter for `serve` (JSON on stdin and stdout).
    #[command(name = "jq-worker", hide = true)]
    JqWorker,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Спецификация встроена в бинарник; ссылка на неё не даёт линковщику её выбросить.
    let _ = rustore_mcp_core::rustore_api::OPENAPI_JSON.len();
    // Регистрации прежних версий запускают `serve` с удалёнными флагами: агент получает
    // сервер, который объясняет, что исправить, а человек — сообщение в терминале.
    let cli = match removed::parse::<Cli>(clients::EXE_STEM) {
        Parsed::Cli(cli) => cli,
        Parsed::Removed(removed) => return removed.report().await,
    };
    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let done = |()| ExitCode::SUCCESS;
    match cli.command {
        Command::Serve(args) => cli::serve::run(args).await.map(done),
        // Код завершения `call` — 1, если инструмент вернул ошибку.
        Command::Call(args) => cli::call::run(args).await,
        Command::Auth(command) => cli::auth::run(command).await.map(done),
        // Код завершения — код дочерней команды.
        Command::Key(command) => cli::key::run(command).await,
        Command::Connect(args) => cli::connect::run(args).await.map(done),
        Command::Tools(command) => cli::tools::run(command).map(done),
        Command::Ui(args) => cli::tui::run(args).await.map(done),
        Command::JqWorker => cli::jq_worker::run().map(done),
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn server_settings_are_not_arguments() {
        // Параметры команд, которые запускают сервер, читают его настройки или регистрируют
        // его в клиенте.
        let known: [(&[&str], &[&str]); 11] = [
            (&["serve"], &["profile", "http_config"]),
            (
                &["call"],
                &["profile", "tool", "params", "args", "schema", "yes", "raw"],
            ),
            (&["tools", "list"], &["profile"]),
            (&["tools", "check"], &["profile"]),
            (&["ui"], &[]),
            (
                &["auth", "login"],
                &[
                    "profile",
                    "key_id",
                    "key_file",
                    "key_stdin",
                    "packages",
                    "no_verify",
                ],
            ),
            (&["auth", "status"], &["profile", "no_verify"]),
            (&["auth", "logout"], &["profile", "forget"]),
            (&["auth", "check"], &["profile", "json"]),
            (
                &["auth", "push", "login"],
                &["profile", "project_id", "token_file", "token_stdin"],
            ),
            (
                &["connect"],
                &[
                    "client",
                    "profile",
                    "name",
                    "scope",
                    "key_file",
                    "key_id",
                    "packages",
                    "yes",
                    "no_verify",
                ],
            ),
        ];
        let mut cli = Cli::command();
        cli.build();
        for (path, expected) in known {
            let command = path
                .iter()
                .fold(&cli, |command, name| command.find_subcommand(name).unwrap());
            let mut args: Vec<&str> = command
                .get_arguments()
                .map(|arg| arg.get_id().as_str())
                .filter(|id| *id != "help")
                .collect();
            let mut expected = expected.to_vec();
            args.sort_unstable();
            expected.sort_unstable();
            assert_eq!(args, expected, "{path:?}");
        }
    }

    #[test]
    fn help_has_no_removed_flags() {
        fn check(command: &mut clap::Command) {
            let help = command.render_long_help().to_string();
            for flag in [
                "--allow-",
                "--toolsets",
                "--dynamic-toolsets",
                "--tools-file",
                "--timeout",
                "--max-re",
                "--log-level",
                "--status",
                "--http ",
                "--http)",
                "--listen",
                "--access-tokens",
                "--push-file",
                "without access flags",
            ] {
                assert!(!help.contains(flag), "{flag} in `{}`", command.get_name());
            }
            for subcommand in command.get_subcommands_mut() {
                check(subcommand);
            }
        }
        check(&mut Cli::command());
    }

    #[test]
    fn old_registrations_are_recognized_before_anything_else() {
        let removed = |args: &[&str]| {
            let args: Vec<_> = ["rustore-mcp"]
                .iter()
                .chain(args)
                .map(std::ffi::OsString::from)
                .collect();
            matches!(
                removed::parse_from::<Cli>(clients::EXE_STEM, &args, false),
                Ok(Parsed::Removed(_))
            )
        };
        assert!(removed(&["serve", "--profile", "ci", "--allow-write"]));
        assert!(removed(&["serve", "--profile", "ci", "--dynamic-toolsets"]));
        assert!(removed(&["serve", "--http", "--access-tokens", "t.toml"]));
        assert!(removed(&["serve", "--http", "--push-file", "push.json"]));
        assert!(!removed(&["serve", "--profile", "ci"]));
        assert!(!removed(&["serve", "--http-config", "http.toml"]));
        assert!(!removed(&["jq-worker"]));
        // У `auth` и `connect` свои `--key-file` и `--key-id`.
        for command in [&["connect", "codex"][..], &["auth", "login"]] {
            let args = [command, &["--key-file", "key.json", "--key-id", "1"]].concat();
            assert!(!removed(&args), "{args:?}");
        }
    }
}
