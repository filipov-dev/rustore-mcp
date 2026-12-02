//! Регистрация MCP-сервера в клиентах (Claude Code, Codex).

pub mod claude;
pub mod codex;

use std::path::Path;

use anyhow::{Context, bail};
use clap::ValueEnum;
use mcp_kit::registrations::{ServerIdentity, serve_args};

use crate::profiles::DEFAULT_PROFILE;

/// Абсолютный путь к бинарнику для тестов. В Windows путь без буквы диска не абсолютный,
/// поэтому `/usr/local/bin/...` там не годится.
#[cfg(test)]
pub(crate) const TEST_EXE: &str = if cfg!(windows) {
    r"C:\tools\rustore-mcp.exe"
} else {
    "/usr/local/bin/rustore-mcp"
};

/// Имя сервера в конфигурации MCP-клиентов для профиля `default`.
pub const DEFAULT_SERVER_NAME: &str = "rustore";

/// Префикс имени сервера для остальных профилей: `rustore-<профиль>`.
pub const PROFILE_SERVER_PREFIX: &str = "rustore-";

/// Имя исполняемого файла `rustore-mcp` без расширения: по нему узнаём свои записи в
/// конфигурации клиентов.
pub const EXE_STEM: &str = "rustore-mcp";

/// Как найти свои записи в конфигурации клиентов (`connect` и `ui`). Профиль `serve` из
/// переменной окружения не берётся, поэтому её имя пустое и ни с чем не совпадает.
pub const IDENTITY: ServerIdentity<'static> = ServerIdentity {
    exe_stem: EXE_STEM,
    default_profile: DEFAULT_PROFILE,
    profile_env: "",
};

/// Предел длины полного имени инструмента у клиентов (`mcp__<сервер>__<инструмент>`):
/// имя инструмента в API модели — не длиннее 64 символов.
pub const CLIENT_TOOL_NAME_LIMIT: usize = 64;

/// Самое длинное имя инструмента: генератор операций отклоняет имена длиннее 40 символов.
pub const MAX_TOOL_NAME_LEN: usize = 40;

/// Самое длинное имя сервера, при котором любой инструмент укладывается в
/// [`CLIENT_TOOL_NAME_LIMIT`]: 64 − 40 − `mcp__` − `__` = 17. `rustore` (7) влезает.
pub const MAX_SERVER_NAME_LEN: usize =
    CLIENT_TOOL_NAME_LIMIT - MAX_TOOL_NAME_LEN - "mcp__".len() - "__".len();

/// Поддерживаемые MCP-клиенты.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClientKind {
    /// Claude Code (`claude mcp add`).
    ClaudeCode,
    /// OpenAI Codex (`$CODEX_HOME/config.toml`).
    Codex,
}

impl ClientKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// Область конфигурации клиента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum Scope {
    /// Available in all projects of the current user.
    #[default]
    User,
    /// Shared with the project (Claude Code: `.mcp.json` in the current directory).
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// Имя сервера по умолчанию для профиля: `rustore` для `default`, иначе
/// `rustore-<профиль>` (`.` в имени профиля заменяется на `-`: в имени сервера точки нельзя).
pub fn default_server_name(profile: &str) -> String {
    if profile == DEFAULT_PROFILE {
        DEFAULT_SERVER_NAME.to_owned()
    } else {
        format!("{PROFILE_SERVER_PREFIX}{}", profile.replace('.', "-"))
    }
}

/// Проверяет имя сервера в конфигурации клиента. Оно становится ключом TOML Codex и
/// аргументом `claude mcp add`, поэтому допускаются только `[A-Za-z0-9_-]`, без `-` в
/// начале.
pub fn validate_server_name(name: &str) -> anyhow::Result<()> {
    let valid_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if name.is_empty() || !valid_chars || name.starts_with('-') {
        bail!(
            "invalid server name `{name}`: use characters from A-Z, a-z, 0-9, `_`, `-`, not \
             starting with `-`; choose one with --name"
        );
    }
    Ok(())
}

/// Проверяет имя новой записи, которое выбирают в `connect`. Кроме символов, проверяется
/// длина — не больше [`MAX_SERVER_NAME_LEN`]: иначе полные имена самых длинных инструментов
/// (`mcp__<сервер>__<инструмент>`) не уложатся в предел клиентов. У готовой записи имя не
/// меняется, поэтому её исправление в `ui` длину не проверяет.
pub fn validate_new_server_name(name: &str) -> anyhow::Result<()> {
    validate_server_name(name)?;
    if name.len() > MAX_SERVER_NAME_LEN {
        bail!(
            "server name `{name}` is longer than {MAX_SERVER_NAME_LEN} characters: clients name \
             tools mcp__<server>__<tool> and limit that to {CLIENT_TOOL_NAME_LIMIT} characters, \
             and tool names are up to {MAX_TOOL_NAME_LEN} characters; choose a shorter name with \
             --name"
        );
    }
    Ok(())
}

/// Команда запуска сервера, которую получает MCP-клиент: `serve --profile <имя>`. Ключа в
/// ней нет: `serve` берёт его из системного хранилища, а права и остальные настройки — из
/// профиля.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    /// Имя сервера в конфигурации клиента.
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

impl ServerSpec {
    /// `exe` — абсолютный путь к бинарнику, который переживает обновление
    /// ([`mcp_kit::exe::registration_path`]). Здесь он не меняется.
    pub fn new(name: &str, exe: &Path, profile: &str) -> anyhow::Result<Self> {
        validate_server_name(name)?;
        if !exe.is_absolute() {
            bail!("executable path `{}` is not absolute", exe.display());
        }
        let command = exe
            .to_str()
            .with_context(|| format!("executable path `{}` is not valid UTF-8", exe.display()))?
            .to_owned();
        Ok(Self {
            name: name.to_owned(),
            command,
            args: serve_args(profile),
        })
    }

    /// Команда целиком для показа пользователю.
    pub fn display(&self) -> String {
        shell_join(
            std::iter::once(self.command.as_str()).chain(self.args.iter().map(String::as_str)),
        )
    }
}

/// Запускает ли команда `command` бинарник `rustore-mcp` (по имени файла, с `.exe` или без).
pub fn is_own_command(command: &str) -> bool {
    // Разделители обеих систем: конфиг мог быть записан на другой ОС.
    let file = command.rsplit(['/', '\\']).next().unwrap_or(command);
    // Имя с `.exe` — путь Windows, где регистр в именах файлов не различается
    // (`RUSTORE-MCP.EXE` — тот же файл). Без `.exe` имя сравнивается точно.
    match file.len().checked_sub(".exe".len()) {
        Some(split)
            if file.is_char_boundary(split) && file[split..].eq_ignore_ascii_case(".exe") =>
        {
            file[..split].eq_ignore_ascii_case(EXE_STEM)
        }
        _ => file == EXE_STEM,
    }
}

/// Склеивает аргументы в строку для показа, экранируя их как в POSIX shell.
pub fn shell_join<'a>(args: impl IntoIterator<Item = &'a str>) -> String {
    args.into_iter()
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | ',' | ':' | '=' | '@' | '+')
        });
    if safe {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn server_spec_args() {
        let exe = PathBuf::from(TEST_EXE);
        let spec = ServerSpec::new("rustore", &exe, "codex").unwrap();
        assert_eq!(spec.name, "rustore");
        assert_eq!(spec.command, TEST_EXE);
        assert_eq!(spec.args, ["serve", "--profile", "codex"]);
        assert_eq!(
            spec.display(),
            shell_join([TEST_EXE, "serve", "--profile", "codex"])
        );
    }

    #[test]
    fn server_spec_requires_absolute_path_and_valid_name() {
        assert!(ServerSpec::new("rustore", Path::new("rustore-mcp"), "x").is_err());
        let exe = PathBuf::from(TEST_EXE);
        for bad in ["", "-x", "a b", "a.b", "a/b", "рустор"] {
            assert!(ServerSpec::new(bad, &exe, "x").is_err(), "{bad}");
            assert!(validate_new_server_name(bad).is_err(), "{bad}");
        }
        for good in ["rustore", "rustore_2", "rustore-codex", &"x".repeat(17)] {
            validate_new_server_name(good).unwrap();
        }
        // Предел длины — только для новых имён.
        let long = "rustore-claude-code";
        ServerSpec::new(long, &exe, "x").unwrap();
        let err = validate_new_server_name(long).unwrap_err();
        assert!(err.to_string().contains("--name"), "{err}");
    }

    #[test]
    fn default_server_names() {
        assert_eq!(MAX_SERVER_NAME_LEN, 17);
        assert_eq!(default_server_name("default"), "rustore");
        assert_eq!(default_server_name("ci"), "rustore-ci");
        assert_eq!(default_server_name("a.b"), "rustore-a-b");
    }

    #[test]
    fn recognizes_own_command() {
        assert!(is_own_command("/opt/homebrew/bin/rustore-mcp"));
        assert!(is_own_command(r"C:\tools\rustore-mcp.exe"));
        assert!(is_own_command("rustore-mcp"));
        // Пути Windows: регистр не важен, разделители `\` и `/`, путь из `%LOCALAPPDATA%`.
        assert!(is_own_command(r"C:\Tools\RUSTORE-MCP.EXE"));
        assert!(is_own_command(
            r"C:\Users\u\AppData\Local\Programs\rustore-mcp\rustore-mcp.exe"
        ));
        assert!(is_own_command("C:/tools/RuStore-Mcp.Exe"));
        assert!(is_own_command("rustore-mcp.exe"));
        assert!(!is_own_command(r"C:\tools\rustore-mcp-old.exe"));
        assert!(!is_own_command(r"C:\tools\rustore-mcp.exe.bak"));
        assert!(!is_own_command(r"C:\rustore-mcp\node.exe"));
        // Без `.exe` имя сравнивается точно: в Unix это другой файл.
        assert!(!is_own_command("/usr/local/bin/RuStore-MCP"));
        assert!(!is_own_command(".exe"));
        assert!(!is_own_command("рустор.exe"));
        assert!(!is_own_command("/usr/bin/node"));
        assert!(!is_own_command("/opt/legacy-rustore/dist/index.js"));
        assert!(!is_own_command("legacy_rustore_mcp"));
    }

    #[test]
    fn shell_join_quotes_unsafe_args() {
        assert_eq!(
            shell_join(["/My Apps/bin", "it's", "plain-arg"]),
            r"'/My Apps/bin' 'it'\''s' plain-arg"
        );
    }
}
