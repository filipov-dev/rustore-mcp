//! Codex: запись `[mcp_servers.<имя>]` в `$CODEX_HOME/config.toml`.
//!
//! Файл правится через `toml_edit`, чтобы сохранить комментарии, форматирование и чужие записи.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value};

use super::{ServerSpec, is_own_command};
use crate::ui::Ui;

/// Переменная окружения Codex с каталогом его конфигурации.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";

/// Каталог конфигурации Codex: `$CODEX_HOME`, иначе `~/.codex`.
pub fn codex_home(env_value: Option<OsString>, home: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(dir) = env_value.filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    home.map(|home| home.join(".codex"))
        .context("cannot determine the home directory; set CODEX_HOME")
}

/// Каталог конфигурации Codex текущего пользователя.
pub fn default_codex_home() -> anyhow::Result<PathBuf> {
    codex_home(std::env::var_os(CODEX_HOME_ENV), dirs::home_dir())
}

/// Путь к `config.toml` в каталоге Codex.
pub fn config_path(codex_home: &Path) -> PathBuf {
    codex_home.join("config.toml")
}

/// Прежняя запись с тем же именем.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousEntry {
    /// Имена ключей прежней записи. Значения не возвращаются и не показываются: в чужой или
    /// старой записи в `env` мог лежать токен.
    pub keys: Vec<String>,
    /// Запись запускала `rustore-mcp`.
    pub own: bool,
}

/// Записывает `command` и `args` сервера в документ. Остальные записи не меняются. Если
/// запись `<имя>` уже есть, она остаётся на своём месте (с комментариями над заголовком): у
/// своей записи прочие поля (`env`, таймауты, `enabled`) сохраняются, чужая заменяется
/// целиком.
pub fn apply_entry(
    doc: &mut DocumentMut,
    spec: &ServerSpec,
) -> anyhow::Result<Option<PreviousEntry>> {
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = Table::new();
            // Без отдельного пустого заголовка `[mcp_servers]`.
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .context("`mcp_servers` in the Codex config is not a table; edit it manually")?;

    let Some(item) = servers.get_mut(&spec.name) else {
        servers.insert(&spec.name, new_entry(spec));
        return Ok(None);
    };
    let previous = match item.as_table_like_mut() {
        Some(entry) => {
            let previous = PreviousEntry {
                keys: entry.iter().map(|(key, _)| key.to_owned()).collect(),
                own: is_own_entry(entry),
            };
            if !previous.own {
                entry.clear();
            }
            set_command(entry, spec);
            previous
        }
        None => {
            let keys = vec![format!("<{}>", item.type_name())];
            *item = new_entry(spec);
            PreviousEntry { keys, own: false }
        }
    };
    Ok(Some(previous))
}

/// Запускает ли запись `rustore-mcp`.
fn is_own_entry(entry: &dyn TableLike) -> bool {
    entry
        .get("command")
        .and_then(Item::as_str)
        .is_some_and(is_own_command)
}

fn new_entry(spec: &ServerSpec) -> Item {
    let mut table = Table::new();
    set_command(&mut table, spec);
    Item::Table(table)
}

/// Меняет в записи только `command` и `args`. Одинаковые значения не переписываются: у них
/// остаётся своё форматирование.
fn set_command(entry: &mut dyn TableLike, spec: &ServerSpec) {
    if entry.get("command").and_then(Item::as_str) != Some(spec.command.as_str()) {
        set_value(entry, "command", spec.command.as_str().into());
    }
    let same_args = entry
        .get("args")
        .and_then(Item::as_array)
        .is_some_and(|args| {
            args.iter()
                .map(Value::as_str)
                .eq(spec.args.iter().map(|arg| Some(arg.as_str())))
        });
    if !same_args {
        set_value(entry, "args", Array::from_iter(&spec.args).into());
    }
}

/// Меняет значение поля, сохраняя комментарий в его строке.
fn set_value(entry: &mut dyn TableLike, key: &str, mut new: Value) {
    match entry.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        None => {
            entry.insert(key, Item::Value(new));
        }
    }
}

/// Запись сервера в виде TOML для показа пользователю.
pub fn render_entry(spec: &ServerSpec) -> anyhow::Result<String> {
    let mut doc = DocumentMut::new();
    apply_entry(&mut doc, spec)?;
    Ok(doc.to_string())
}

/// Регистрирует сервер в Codex. Возвращает `false`, если пользователь отказался.
///
/// Чужая запись с тем же именем (не `rustore-mcp`) заменяется только после явного ответа в
/// терминале: `yes` её не перезаписывает.
pub fn register(
    ui: &mut dyn Ui,
    codex_home: &Path,
    spec: &ServerSpec,
    yes: bool,
) -> anyhow::Result<bool> {
    let name = spec.name.as_str();
    let path = config_path(codex_home);
    let original = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    let mut doc: DocumentMut = original
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let previous = apply_entry(&mut doc, spec)?;

    let mut message = format!(
        "Codex config {} will get:\n\n{}",
        path.display(),
        render_entry(spec)?.trim_end()
    );
    let foreign = previous.as_ref().is_some_and(|previous| !previous.own);
    if let Some(previous) = &previous {
        let keys = previous.keys.join(", ");
        message.push_str(&if previous.own {
            format!(
                "\n\nIt updates `command` and `args` of the existing `{name}` entry \
                 (rustore-mcp; keys: {keys}) and keeps the rest."
            )
        } else {
            format!(
                "\n\nIt replaces the existing `{name}` entry (another server, not \
                 rustore-mcp; keys: {keys})."
            )
        });
    }
    ui.say(&message);
    if foreign {
        ui.say("To keep that entry, re-run connect with another --name.");
        if yes {
            bail!(
                "Codex config already has another MCP server named `{name}`; it was not \
                 changed. Choose another name with --name, or re-run without --yes to replace it"
            );
        }
        if !ui.confirm(&format!("Replace the other server `{name}`?"), false)? {
            return Ok(false);
        }
    } else if !yes && !ui.confirm("Write the Codex config?", false)? {
        return Ok(false);
    }

    let updated = doc.to_string();
    if updated == original {
        ui.say("Codex config already up to date.");
        return Ok(true);
    }
    if !codex_home.exists() {
        fs::create_dir_all(codex_home)
            .with_context(|| format!("failed to create {}", codex_home.display()))?;
    }
    // Запись по исходному пути (а не через rename), чтобы не сломать symlink на dotfiles.
    fs::write(&path, updated).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

/// Меняет в своей записи только `command` и `args`: окружение, `enabled` и остальное
/// остаются. Записи нет, или она запускает не `rustore-mcp`, — ошибка.
pub fn repair(codex_home: &Path, spec: &ServerSpec) -> anyhow::Result<()> {
    let path = config_path(codex_home);
    let original =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut doc: DocumentMut = original
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let entry = doc
        .get_mut("mcp_servers")
        .and_then(|servers| servers.get_mut(&spec.name))
        .and_then(Item::as_table_like_mut)
        .filter(|entry| is_own_entry(*entry))
        .with_context(|| {
            format!(
                "{} has no MCP server `{}` that runs rustore-mcp",
                path.display(),
                spec.name
            )
        })?;
    set_command(entry, spec);
    let updated = doc.to_string();
    if updated != original {
        fs::write(&path, updated).with_context(|| format!("failed to write {}", path.display()))?;
    }
    Ok(())
}

/// Проверка, которую делаем до ввода ключа: Codex поддерживает только пользовательскую область.
pub fn ensure_scope(scope: super::Scope) -> anyhow::Result<()> {
    if scope != super::Scope::User {
        bail!("Codex supports only `--scope user` (config in $CODEX_HOME/config.toml)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::testing::ScriptedUi;

    fn spec() -> ServerSpec {
        ServerSpec {
            name: "rustore".into(),
            command: "/usr/local/bin/rustore-mcp".into(),
            args: vec!["serve".into(), "--profile".into(), "codex".into()],
        }
    }

    fn answers(values: &[&str]) -> ScriptedUi {
        ScriptedUi {
            answers: values.iter().map(|value| (*value).to_owned()).collect(),
            ..Default::default()
        }
    }

    /// Конфиг с чужим сервером под другим именем и прежней записью `rustore`.
    const EXISTING: &str = r#"# Codex config
model = "gpt-5"  # inline comment

[mcp_servers.legacy_store_mcp]
url = "http://localhost:9903/mcp"
bearer_token_env_var = "LEGACY_TOKEN"

# our server
[mcp_servers.rustore]
command = "/opt/homebrew/bin/rustore-mcp"
args = ["serve", "--profile", "old"]
env = { SOME = "old-secret-value" }

[profiles.fast]
model = "gpt-5-mini"
"#;

    #[test]
    fn codex_home_resolution() {
        assert_eq!(
            codex_home(Some("/tmp/codex".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/tmp/codex")
        );
        assert_eq!(
            codex_home(Some("".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/home/u").join(".codex")
        );
        assert!(codex_home(None, None).is_err());
    }

    #[test]
    fn codex_home_resolution_windows() {
        // В Windows `dirs::home_dir()` — `%USERPROFILE%`; `CODEX_HOME` берётся как есть.
        assert_eq!(
            codex_home(Some(r"D:\codex".into()), Some(r"C:\Users\u".into())).unwrap(),
            PathBuf::from(r"D:\codex")
        );
        assert_eq!(
            codex_home(None, Some(r"C:\Users\u".into())).unwrap(),
            PathBuf::from(r"C:\Users\u").join(".codex")
        );
    }

    #[test]
    fn windows_path_round_trips_through_toml() {
        let exe = r"C:\Users\u\AppData\Local\Programs\rustore-mcp\rustore-mcp.exe";
        let spec = ServerSpec {
            command: exe.into(),
            ..spec()
        };
        let mut doc = DocumentMut::new();
        apply_entry(&mut doc, &spec).unwrap();
        // Обратные косые черты в TOML экранируются или пишутся литеральной строкой:
        // после разбора путь тот же.
        let parsed: DocumentMut = doc.to_string().parse().unwrap();
        assert_eq!(
            parsed["mcp_servers"]["rustore"]["command"].as_str(),
            Some(exe)
        );

        // Прежняя запись с Windows-путём (любая форма строки TOML) — своя.
        for existing in [
            "[mcp_servers.rustore]\ncommand = 'C:\\Tools\\rustore-mcp.exe'\n",
            "[mcp_servers.rustore]\ncommand = \"C:\\\\Tools\\\\RUSTORE-MCP.EXE\"\n",
        ] {
            let mut doc: DocumentMut = existing.parse().unwrap();
            let previous = apply_entry(&mut doc, &spec).unwrap().unwrap();
            assert!(previous.own, "{existing}");
        }
    }

    #[test]
    fn adds_entry_to_empty_config() {
        let mut doc = DocumentMut::new();
        assert_eq!(apply_entry(&mut doc, &spec()).unwrap(), None);
        assert_eq!(
            doc.to_string(),
            "[mcp_servers.rustore]\ncommand = \"/usr/local/bin/rustore-mcp\"\nargs = [\"serve\", \"--profile\", \"codex\"]\n"
        );
    }

    #[test]
    fn updates_own_entry_and_preserves_everything_else() {
        let mut doc: DocumentMut = EXISTING.parse().unwrap();
        let previous = apply_entry(&mut doc, &spec()).unwrap().unwrap();
        assert_eq!(previous.keys, ["command", "args", "env"]);
        assert!(previous.own);

        assert_eq!(doc.to_string(), updated_existing());
    }

    /// [`EXISTING`] после записи [`spec`]: в своей записи меняются только команда и
    /// аргументы.
    fn updated_existing() -> String {
        let updated = EXISTING
            .replace(
                "/opt/homebrew/bin/rustore-mcp",
                "/usr/local/bin/rustore-mcp",
            )
            .replace("\"old\"", "\"codex\"");
        assert!(updated.contains("env = { SOME ="));
        assert_ne!(updated, EXISTING);
        updated
    }

    #[test]
    fn own_entry_keeps_its_other_fields_and_comments() {
        let old = r#"# ours
[mcp_servers.rustore]
# installed by hand
command = "/usr/local/bin/rustore-mcp"  # path
args = ["serve", "--profile", "codex", "--allow-write"]  # old flags
startup_timeout_sec = 30  # slow disk

[mcp_servers.rustore.env]
RUST_LOG = "info"  # logs
"#;
        let mut doc: DocumentMut = old.parse().unwrap();
        assert!(apply_entry(&mut doc, &spec()).unwrap().unwrap().own);
        assert_eq!(doc.to_string(), old.replace(", \"--allow-write\"", ""));

        // Чужая запись заменяется целиком.
        let foreign = old.replace("/usr/local/bin/rustore-mcp", "npx");
        let mut doc: DocumentMut = foreign.parse().unwrap();
        assert!(!apply_entry(&mut doc, &spec()).unwrap().unwrap().own);
        let text = doc.to_string();
        assert!(
            !text.contains("env") && !text.contains("startup_timeout_sec"),
            "{text}"
        );
    }

    #[test]
    fn entry_with_the_same_command_is_not_reformatted() {
        let old = r#"[mcp_servers]
rustore = { command = "/usr/local/bin/rustore-mcp", args = [ "serve", "--profile", "codex" ], enabled = false }
"#;
        let mut doc: DocumentMut = old.parse().unwrap();
        assert!(apply_entry(&mut doc, &spec()).unwrap().unwrap().own);
        assert_eq!(doc.to_string(), old);
    }

    #[test]
    fn repair_changes_only_the_command_of_own_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = config_path(dir.path());
        assert!(repair(dir.path(), &spec()).is_err());
        fs::write(&path, EXISTING).unwrap();
        // Повторный вызов ничего не меняет.
        for _ in 0..2 {
            repair(dir.path(), &spec()).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), updated_existing());
        }

        // Чужая запись и запись, которой нет, не меняются и не создаются.
        for name in ["legacy_store_mcp", "missing"] {
            let target = ServerSpec {
                name: name.into(),
                ..spec()
            };
            let err = repair(dir.path(), &target).unwrap_err();
            assert!(err.to_string().contains("has no MCP server"), "{err}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), updated_existing());

        // Встроенная таблица тоже сохраняет остальные поля.
        fs::write(
            &path,
            "[mcp_servers]\nrustore = { command = \"rustore-mcp\", args = [\"serve\", \"--allow-write\"], enabled = false }\n",
        )
        .unwrap();
        repair(dir.path(), &spec()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(r#"args = ["serve", "--profile", "codex"]"#)
                && text.contains("enabled = false"),
            "{text}"
        );
    }

    #[test]
    fn register_writes_file_in_temp_codex_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        let mut ui = answers(&["y"]);
        assert!(register(&mut ui, &home, &spec(), false).unwrap());
        let text = fs::read_to_string(config_path(&home)).unwrap();
        assert!(text.contains("[mcp_servers.rustore]"));
        assert!(
            ui.text()
                .contains("args = [\"serve\", \"--profile\", \"codex\"]")
        );

        // Повторный запуск ничего не меняет.
        assert!(register(&mut ui, &home, &spec(), true).unwrap());
        assert_eq!(fs::read_to_string(config_path(&home)).unwrap(), text);
        assert!(ui.text().contains("already up to date"));
    }

    #[test]
    fn register_keeps_file_when_declined() {
        for ui in [answers(&["n"]), answers(&[""])] {
            let mut ui = ui;
            let dir = tempfile::tempdir().unwrap();
            fs::write(config_path(dir.path()), EXISTING).unwrap();
            assert!(!register(&mut ui, dir.path(), &spec(), false).unwrap());
            assert_eq!(
                fs::read_to_string(config_path(dir.path())).unwrap(),
                EXISTING
            );
            let text = ui.text();
            assert!(
                text.contains(
                    "updates `command` and `args` of the existing `rustore` entry \
                     (rustore-mcp; keys: command, args, env) and keeps the rest"
                ),
                "{text}"
            );
            // Значения прежней записи (в том числе `env`) не показываются.
            assert!(!text.contains("old-secret-value"), "{text}");
        }
    }

    #[test]
    fn foreign_entry_needs_explicit_answer() {
        let foreign = ServerSpec {
            name: "legacy_store_mcp".into(),
            ..spec()
        };
        let dir = tempfile::tempdir().unwrap();
        fs::write(config_path(dir.path()), EXISTING).unwrap();

        // `--yes` чужую запись не перезаписывает.
        let mut ui = ScriptedUi::default();
        let err = register(&mut ui, dir.path(), &foreign, true).unwrap_err();
        assert!(err.to_string().contains("--name"), "{err}");
        assert_eq!(
            fs::read_to_string(config_path(dir.path())).unwrap(),
            EXISTING
        );
        assert!(ui.text().contains("another server, not rustore-mcp"));

        let mut ui = answers(&["n"]);
        assert!(!register(&mut ui, dir.path(), &foreign, false).unwrap());
        assert_eq!(
            fs::read_to_string(config_path(dir.path())).unwrap(),
            EXISTING
        );

        let mut ui = answers(&["y"]);
        assert!(register(&mut ui, dir.path(), &foreign, false).unwrap());
        let text = fs::read_to_string(config_path(dir.path())).unwrap();
        assert!(!text.contains("localhost:9903"), "{text}");
        assert!(text.contains("[mcp_servers.rustore]"), "{text}");
    }

    #[test]
    fn rejects_non_table_mcp_servers() {
        let mut doc: DocumentMut = "mcp_servers = 1\n".parse().unwrap();
        assert!(apply_entry(&mut doc, &spec()).is_err());
    }
}
