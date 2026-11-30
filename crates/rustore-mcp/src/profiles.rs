//! Профили: настройки в `~/.config/rustore-mcp/profiles.toml`, ключ RuStore API (keyId и
//! приватный ключ) — в системном хранилище под именем профиля.
//!
//! В файле профилей нет ключей и других секретов: только MCP-клиент, имена пакетов приложений
//! по умолчанию (подсказка агенту) и настройки сервера ([`ProfileSettings::config`]): права,
//! наборы, файлы пользовательских инструментов и параметры запуска. Настройки сервера меняет
//! только `rustore-mcp ui`. keyId тоже лежит в системном хранилище вместе с ключом: так запись
//! ключа самодостаточна, а файл профилей можно показывать.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use mcp_kit::ProfileAccess;
use mcp_kit::settings::{Limits, ProfileConfig};
use serde::{Deserialize, Serialize};

/// Переменная окружения, которая переопределяет каталог конфигурации (нужна для тестов).
pub const CONFIG_DIR_ENV: &str = "RUSTORE_MCP_CONFIG_DIR";

/// Имя файла профилей в каталоге конфигурации.
pub const PROFILES_FILE: &str = "profiles.toml";

/// Профиль по умолчанию.
pub const DEFAULT_PROFILE: &str = "default";

/// Максимальная длина имени профиля.
const MAX_PROFILE_LEN: usize = 64;

/// Настройки профиля. Ключа здесь нет.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileSettings {
    /// MCP-клиент, в котором `connect` зарегистрировал профиль (`claude-code`, `codex`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Имена пакетов приложений по умолчанию: подсказка агенту в инструкциях сервера.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Разрешены операции записи.
    pub allow_write: bool,
    /// Разрешены операции уровня удаления (подразумевает запись).
    pub allow_destructive: bool,
    /// Дополнительные каталоги для локальных файлов инструментов. Абсолютные пути.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_path: Vec<PathBuf>,
    /// Включённые наборы инструментов; пустой список — наборы по умолчанию.
    pub toolsets: Vec<String>,
    /// Наборы инструментов включаются агентом по запросу.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dynamic_toolsets: bool,
    /// Файлы пользовательских инструментов, кроме `tools.toml`. Абсолютные пути.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools_file: Vec<PathBuf>,
    /// Таймаут одного запроса к API, секунды.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Предел ответа агенту, байт.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<usize>,
    /// Уровень или фильтр логов.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_level: Option<String>,
}

impl ProfileSettings {
    /// Приводит права к действующему уровню: `allow_destructive` включает `allow_write`.
    pub fn normalized(mut self) -> Self {
        self.allow_write |= self.allow_destructive;
        self
    }

    /// Настройки сервера. Права на macOS действуют в пределах одобренных
    /// (см. [`mcp_kit::approval`]).
    pub fn config(&self) -> ProfileConfig {
        ProfileConfig {
            access: ProfileAccess::new(
                mcp_kit::AccessLevel::from_flags(self.allow_write, self.allow_destructive),
                self.allow_path.clone(),
            ),
            toolsets: self.toolsets.clone(),
            dynamic_toolsets: self.dynamic_toolsets,
            tools_file: self.tools_file.clone(),
            limits: Limits {
                timeout: self.timeout,
                max_response_bytes: self.max_response_bytes,
                log_level: self.log_level.clone(),
            },
        }
    }

    /// Записывает настройки сервера. Клиент и имена пакетов не меняются.
    pub fn set_config(&mut self, config: &ProfileConfig) {
        let ProfileConfig {
            access,
            toolsets,
            dynamic_toolsets,
            tools_file,
            limits,
        } = config.clone();
        (self.allow_write, self.allow_destructive) = access.level.to_flags();
        self.allow_path = access.allow_path;
        self.toolsets = toolsets;
        self.dynamic_toolsets = dynamic_toolsets;
        self.tools_file = tools_file;
        self.timeout = limits.timeout;
        self.max_response_bytes = limits.max_response_bytes;
        self.log_level = limits.log_level;
    }
}

/// Содержимое `profiles.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfilesDocument {
    profiles: BTreeMap<String, ProfileSettings>,
}

/// Файл профилей.
#[derive(Debug, Clone)]
pub struct ProfileRepo {
    path: PathBuf,
}

impl ProfileRepo {
    /// Файл профилей в каталоге `dir`.
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        Self {
            path: dir.as_ref().join(PROFILES_FILE),
        }
    }

    /// Файл профилей в каталоге конфигурации пользователя.
    pub fn open_default() -> anyhow::Result<Self> {
        Ok(Self::in_dir(config_dir()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> anyhow::Result<ProfilesDocument> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProfilesDocument::default());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", self.path.display()));
            }
        };
        toml::from_str(&text).with_context(|| format!("failed to parse {}", self.path.display()))
    }

    fn save(&self, document: &ProfilesDocument) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(document).context("failed to serialize profiles")?;
        fs::write(&self.path, text)
            .with_context(|| format!("failed to write {}", self.path.display()))
    }

    /// Настройки профиля, если он есть в файле.
    pub fn get(&self, name: &str) -> anyhow::Result<Option<ProfileSettings>> {
        Ok(self.load()?.profiles.remove(name))
    }

    /// Настройки профиля; если его нет в файле — по умолчанию (только чтение).
    pub fn settings(&self, name: &str) -> anyhow::Result<ProfileSettings> {
        validate_profile_name(name)?;
        Ok(self.get(name)?.unwrap_or_default())
    }

    /// Все профили файла по имени.
    pub fn list(&self) -> anyhow::Result<BTreeMap<String, ProfileSettings>> {
        Ok(self.load()?.profiles)
    }

    /// Создаёт или заменяет профиль. Права сохраняются нормализованными
    /// (см. [`ProfileSettings::normalized`]).
    pub fn upsert(&self, name: &str, settings: ProfileSettings) -> anyhow::Result<()> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        document
            .profiles
            .insert(name.to_owned(), settings.normalized());
        self.save(&document)
    }

    /// Удаляет профиль. Возвращает `true`, если профиль был.
    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        let mut document = self.load()?;
        let removed = document.profiles.remove(name).is_some();
        if removed {
            self.save(&document)?;
        }
        Ok(removed)
    }
}

/// Каталог конфигурации: `RUSTORE_MCP_CONFIG_DIR`, иначе `~/.config/rustore-mcp`.
///
/// На macOS тоже используется `~/.config`, а не `~/Library/Application Support`: так путь
/// одинаков на macOS и Linux. На Linux учитывается `XDG_CONFIG_HOME`.
pub fn config_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let base = if cfg!(target_os = "macos") {
        dirs::home_dir().map(|home| home.join(".config"))
    } else {
        dirs::config_dir()
    };
    base.map(|base| base.join("rustore-mcp"))
        .context("cannot determine the user configuration directory")
}

/// Проверяет имя профиля. Имя попадает в аргументы команд MCP-клиентов, ключи TOML и имя
/// записи в keychain, поэтому допускаются только `[A-Za-z0-9._-]` и имя не начинается с `-`.
pub fn validate_profile_name(name: &str) -> anyhow::Result<()> {
    let valid_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if name.is_empty() || name.len() > MAX_PROFILE_LEN || !valid_chars || name.starts_with('-') {
        bail!(
            "invalid profile name `{name}`: use 1-{MAX_PROFILE_LEN} characters from A-Z, a-z, 0-9, `.`, `_`, `-`, not starting with `-`"
        );
    }
    Ok(())
}

/// Проверяет имя пакета приложения (`com.example.app`): буквы, цифры, `_` и точки между
/// частями. Имя попадает в инструкции агенту, поэтому лишние символы не допускаются.
pub fn validate_package_name(name: &str) -> anyhow::Result<()> {
    let valid = name.len() <= 255
        && name.contains('.')
        && name.split('.').all(|part| {
            part.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    if !valid {
        bail!(
            "invalid package name `{name}`: expected an Android package name like com.example.app"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ProfileSettings {
        ProfileSettings {
            client: Some("codex".into()),
            packages: vec!["com.example.app".into()],
            allow_write: true,
            allow_destructive: false,
            allow_path: vec![],
            toolsets: vec!["apps".into()],
            dynamic_toolsets: true,
            tools_file: vec![],
            timeout: None,
            max_response_bytes: None,
            log_level: None,
        }
    }

    #[test]
    fn config_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let mut settings = sample();
        assert_eq!(settings.config().access.level, mcp_kit::AccessLevel::Write);
        let config = ProfileConfig {
            access: ProfileAccess::new(
                mcp_kit::AccessLevel::Destructive,
                vec![dir.path().join("files")],
            ),
            toolsets: vec!["reviews".into()],
            dynamic_toolsets: false,
            tools_file: vec![dir.path().join("my-tools.toml")],
            limits: Limits {
                timeout: Some(15),
                max_response_bytes: Some(4096),
                log_level: Some("rustore_mcp=debug".into()),
            },
        };
        settings.set_config(&config);
        assert!(settings.allow_write && settings.allow_destructive);
        repo.upsert("work", settings.clone()).unwrap();
        let text = fs::read_to_string(repo.path()).unwrap();
        for field in [
            "allow_path = [",
            "tools_file = [",
            "timeout = 15",
            "max_response_bytes = 4096",
            "log_level = \"rustore_mcp=debug\"",
        ] {
            assert!(text.contains(field), "{field}: {text}");
        }
        let loaded = repo.get("work").unwrap().unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(loaded.config(), config);

        // Настройки по умолчанию убирают необязательные поля; клиент и пакеты остаются.
        settings.set_config(&ProfileConfig::default());
        repo.upsert("work", settings).unwrap();
        let text = fs::read_to_string(repo.path()).unwrap();
        for field in [
            "allow_path",
            "dynamic_toolsets",
            "tools_file",
            "timeout",
            "max_response_bytes",
            "log_level",
        ] {
            assert!(!text.contains(field), "{field}: {text}");
        }
        let loaded = repo.get("work").unwrap().unwrap();
        assert_eq!(loaded.config(), ProfileConfig::default());
        assert_eq!(loaded.client, sample().client);
        assert_eq!(loaded.packages, sample().packages);
    }

    #[test]
    fn files_of_earlier_versions_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let text = "[profiles.codex]
client = \"codex\"
packages = [\"com.example.app\"]
allow_write = true
allow_destructive = false
toolsets = [\"apps\"]
dynamic_toolsets = true
";
        fs::write(repo.path(), text).unwrap();
        let settings = repo.get("codex").unwrap().unwrap();
        assert_eq!(settings, sample());
        // Без новых настроек файл пишется так же, как прежними версиями.
        repo.upsert("codex", settings).unwrap();
        assert_eq!(fs::read_to_string(repo.path()).unwrap(), text);
    }

    #[test]
    fn missing_profile_has_default_settings() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        repo.upsert("codex", sample()).unwrap();
        assert_eq!(repo.settings("codex").unwrap(), sample());
        assert_eq!(repo.settings("new").unwrap(), ProfileSettings::default());
        assert!(repo.settings("bad name").is_err());
        assert_eq!(repo.list().unwrap().len(), 1);
    }

    #[test]
    fn round_trip_in_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("nested"));
        assert_eq!(repo.get("codex").unwrap(), None);

        repo.upsert("codex", sample()).unwrap();
        repo.upsert(DEFAULT_PROFILE, ProfileSettings::default())
            .unwrap();
        assert_eq!(repo.get("codex").unwrap(), Some(sample()));
        assert_eq!(
            repo.get(DEFAULT_PROFILE).unwrap(),
            Some(ProfileSettings::default())
        );

        let text = fs::read_to_string(repo.path()).unwrap();
        assert!(text.contains("[profiles.codex]"), "{text}");
        assert!(text.contains("allow_write = true"), "{text}");
        assert!(text.contains("packages = [\"com.example.app\"]"), "{text}");
        assert!(text.contains("dynamic_toolsets = true"), "{text}");
        // Пустые необязательные поля и выключенные динамические наборы не записываются.
        assert_eq!(text.matches("packages").count(), 1, "{text}");
        assert_eq!(text.matches("dynamic_toolsets").count(), 1, "{text}");
        assert!(!text.contains("key"), "{text}");

        assert!(repo.remove("codex").unwrap());
        assert!(!repo.remove("codex").unwrap());
        assert_eq!(repo.get("codex").unwrap(), None);
        assert!(repo.get(DEFAULT_PROFILE).unwrap().is_some());
    }

    #[test]
    fn parses_hand_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        fs::write(
            repo.path(),
            "# comment\n[profiles.ci]\nallow_write = true\npackages = [\"a.b\"]\n\n[profiles.empty]\n",
        )
        .unwrap();
        let ci = repo.get("ci").unwrap().unwrap();
        assert!(ci.allow_write);
        assert!(!ci.allow_destructive);
        assert!(ci.toolsets.is_empty());
        assert!(!ci.dynamic_toolsets);
        assert_eq!(ci.packages, ["a.b"]);
        assert_eq!(repo.get("empty").unwrap(), Some(ProfileSettings::default()));
    }

    #[test]
    fn destructive_implies_write() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        // Файл, написанный вручную: удаление без записи.
        fs::write(repo.path(), "[profiles.old]\nallow_destructive = true\n").unwrap();
        let old = repo.get("old").unwrap().unwrap();
        assert!(!old.allow_write);
        assert_eq!(old.config().access.level, mcp_kit::AccessLevel::Destructive);

        let settings = ProfileSettings {
            allow_destructive: true,
            ..ProfileSettings::default()
        };
        repo.upsert("new", settings).unwrap();
        let saved = repo.get("new").unwrap().unwrap();
        assert!(saved.allow_write);
        assert!(saved.allow_destructive);
    }

    #[test]
    fn rejects_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        for text in [
            "[profiles.ci]\ntoken = \"x\"\n",
            "[profiles.ci]\nkey_id = \"x\"\n",
            "[profiles.ci.org]\ntype = \"cloud\"\nid = \"1\"\n",
        ] {
            fs::write(repo.path(), text).unwrap();
            assert!(repo.get("ci").is_err(), "{text}");
        }
    }

    #[test]
    fn validates_profile_names() {
        for good in ["default", "claude-code", "ci_1", "a.b"] {
            validate_profile_name(good).unwrap();
        }
        for bad in ["", "-x", "a b", "a/b", "проф", &"x".repeat(65)] {
            assert!(validate_profile_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn validates_package_names() {
        for good in ["com.example.app", "ru.a_b.c1"] {
            validate_package_name(good).unwrap();
        }
        for bad in [
            "",
            "app",
            "com..app",
            "1com.app",
            "com.app-x",
            "com.app;rm",
            ".com.app",
        ] {
            assert!(validate_package_name(bad).is_err(), "{bad}");
        }
    }
}
