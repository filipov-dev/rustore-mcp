//! Ключ RuStore API из файла секрета (поле `key_file` файла настроек HTTP-режима).
//!
//! Единственное исключение из правила «ключ только в системном хранилище»: в контейнере
//! (Docker, Kubernetes) системного хранилища нет, и ключ приходит файлом секрета
//! (`/run/secrets/...`). Файл должен быть обычным файлом без прав для группы и остальных
//! (0600 или 0400): ключ, который может прочитать любой пользователь хоста, — ошибка
//! запуска, а не предупреждение. Права проверяются у уже открытого файла (`fstat`), поэтому
//! подмена файла между проверкой и чтением не проходит. Символическая ссылка допускается
//! (так монтирует секреты Kubernetes): проверяется файл, на который она ведёт.
//!
//! Исключение в Linux — файл, который ACL открывает только пользователю сервера: так
//! `LoadCredential=` в systemd 254 и новее отдаёт сервису файл root с правами 0400. Из-за
//! маски ACL его права выглядят как 0440, поэтому при битах группы проверяется сам ACL
//! ([`acl`]). Без ACL файл 0440 — ошибка.
//!
//! Файл — JSON `{"keyId", "privateKey"}` или только приватный ключ; тогда keyId задаёт
//! поле `key_id`. Содержимое файла в ответы MCP не попадает; в тексте ошибки разбора — только
//! причина без фрагментов ключа ([`rustore_api::key::KeyError`]).
//!
//! Так же, с теми же проверками прав, читается файл секрета push (`push_file`): JSON
//! `{"projectId", "serviceToken"}` ([`load_push`]).

#[cfg(any(target_os = "linux", test))]
mod acl;

use std::fs::{File, Metadata};
use std::io::Read;
use std::path::Path;

use anyhow::{Context as _, anyhow, bail};
use rustore_api::ApiKey;
use rustore_api::key::MAX_KEY_FILE_BYTES;
use rustore_api::push::PushCredentials;
use zeroize::Zeroizing;

/// Открывает файл секрета, проверяет тип и права и читает его не больше `limit` байт.
/// `what` — название файла в ошибках («key file», «push file»).
fn read_secret_file(path: &Path, what: &str, limit: usize) -> anyhow::Result<Zeroizing<String>> {
    let file =
        File::open(path).with_context(|| format!("cannot open the {what} {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("cannot read the {what} {}", path.display()))?;
    if !metadata.is_file() {
        bail!("the {what} {} is not a regular file", path.display());
    }
    check_permissions(path, what, &file, &metadata)?;
    // Лимит + 1: файл больше лимита распознаётся без чтения его целиком.
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read the {what} {}", path.display()))?;
    if bytes.len() > limit {
        bail!("the {what} {} is larger than {limit} bytes", path.display());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| anyhow!("the {what} {} is not UTF-8 text", path.display()))?;
    Ok(Zeroizing::new(text.to_owned()))
}

/// Предел файла секрета push: JSON с идентификатором проекта и сервисным токеном.
const MAX_PUSH_FILE_BYTES: usize = 8 * 1024;

/// Читает проект push и сервисный токен из файла секрета (`push_file`).
pub fn load_push(path: &Path) -> anyhow::Result<PushCredentials> {
    let text = read_secret_file(path, "push file", MAX_PUSH_FILE_BYTES)?;
    PushCredentials::from_stored(&text).map_err(|err| {
        anyhow!(
            "the push file {} is not valid: {err}; it must be JSON {{\"projectId\": ..., \
             \"serviceToken\": ...}}",
            path.display()
        )
    })
}

/// Читает и проверяет ключ RuStore API из файла секрета.
pub fn load(path: &Path, key_id: Option<&str>) -> anyhow::Result<ApiKey> {
    let text = read_secret_file(path, "key file", MAX_KEY_FILE_BYTES)?;
    match ApiKey::parse_key_file(&text, key_id) {
        Ok(Some(key)) => Ok(key),
        Ok(None) => bail!(
            "the key file {} holds only the private key: set its key ID in `key_id`",
            path.display()
        ),
        Err(err) => bail!(
            "the key file {} is not a valid RuStore API key: {err}",
            path.display()
        ),
    }
}

#[cfg(unix)]
fn check_permissions(
    path: &Path,
    what: &str,
    file: &File,
    metadata: &Metadata,
) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = metadata.permissions().mode() & 0o777;
    // Биты группы могут быть маской ACL, который открывает файл только этому пользователю.
    let closed = mode & 0o077 == 0 || (mode & 0o007 == 0 && acl_allows_only_us(file, metadata));
    if !closed {
        bail!(
            "the {what} {} is accessible by other users (mode {mode:04o}): allow access \
             only for its owner (chmod 600, or mode 0400 for a Docker secret)",
            path.display()
        );
    }
    Ok(())
}

/// Открывает ли ACL файл только пользователю этого процесса. Владелец читает файл и без
/// ACL, поэтому им может быть только этот пользователь или root. Нет ACL или его не
/// прочитать — `false`.
#[cfg(target_os = "linux")]
fn acl_allows_only_us(file: &File, metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;

    let uid = rustix::process::geteuid().as_raw();
    if metadata.uid() != uid && metadata.uid() != 0 {
        return false;
    }
    let mut value = [0_u8; acl::MAX_BYTES];
    // Атрибут длиннее буфера — ошибка `ERANGE`.
    rustix::fs::fgetxattr(file, ACL_XATTR, &mut value)
        .ok()
        .and_then(|len| value.get(..len))
        .is_some_and(|value| acl::allows_only(value, uid))
}

/// Атрибут файла с ACL.
#[cfg(target_os = "linux")]
const ACL_XATTR: &str = "system.posix_acl_access";

/// На других Unix такого ACL нет.
#[cfg(all(unix, not(target_os = "linux")))]
fn acl_allows_only_us(_file: &File, _metadata: &Metadata) -> bool {
    false
}

/// Без прав Unix проверить, что файл закрыт от других пользователей, нельзя, а файлы
/// секретов Docker и Kubernetes — механизм Linux: на других системах ключ берётся из
/// системного хранилища.
#[cfg(not(unix))]
fn check_permissions(
    path: &Path,
    what: &str,
    _file: &File,
    _metadata: &Metadata,
) -> anyhow::Result<()> {
    bail!(
        "the {what} {} is supported only on Unix (Docker and Kubernetes secrets); store the \
         credentials in the system keychain with `rustore-mcp auth login` (or `auth push \
         login`) and use the profile instead",
        path.display()
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use rustore_api::testing;

    use super::*;

    fn write(dir: &Path, name: &str, text: &str, mode: u32) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn key_json() -> String {
        serde_json::json!({
            "keyId": testing::TEST_KEY_ID,
            "privateKey": testing::private_key_base64()
        })
        .to_string()
    }

    #[test]
    fn reads_owner_only_key_file() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [0o600, 0o400] {
            let path = write(dir.path(), &format!("key-{mode:o}"), &key_json(), mode);
            let key = load(&path, None).unwrap();
            assert_eq!(key.key_id().as_str(), testing::TEST_KEY_ID);
        }
        // Ссылка на закрытый файл (так монтирует секреты Kubernetes) допускается.
        let target = dir.path().join("key-600");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(load(&link, None).is_ok());

        // Только приватный ключ: keyId из поля `key_id`.
        let path = write(dir.path(), "bare", &testing::private_key_base64(), 0o600);
        let err = load(&path, None).unwrap_err().to_string();
        assert!(err.contains("`key_id`"), "{err}");
        assert_eq!(
            load(&path, Some("field-id")).unwrap().key_id().as_str(),
            "field-id"
        );
    }

    #[test]
    fn rejects_open_or_broken_key_files() {
        let dir = tempfile::tempdir().unwrap();
        let json = key_json();
        for mode in [0o644, 0o640, 0o604, 0o660, 0o440, 0o410, 0o401] {
            let path = write(dir.path(), &format!("key-{mode:o}"), &json, mode);
            let err = load(&path, None).unwrap_err().to_string();
            assert!(err.contains("accessible by other users"), "{err}");
            assert!(err.contains(&format!("{mode:04o}")), "{err}");
        }

        let err = load(&dir.path().join("missing"), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot open the key file"), "{err}");
        let err = load(dir.path(), None).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");

        let path = write(
            dir.path(),
            "big",
            &"x".repeat(MAX_KEY_FILE_BYTES + 1),
            0o600,
        );
        let err = load(&path, None).unwrap_err().to_string();
        assert!(err.contains("larger than"), "{err}");
        assert!(err.contains("key file"), "{err}");

        // Ошибка разбора не повторяет содержимое файла.
        let broken = r#"{"keyId": "id-1", "privateKey": "AAAAsecretish"}"#;
        let path = write(dir.path(), "broken", broken, 0o600);
        let err = format!("{:#}", load(&path, None).unwrap_err());
        assert!(err.contains("not a valid RuStore API key"), "{err}");
        assert!(!err.contains("AAAAsecretish"), "{err}");
    }

    /// Файл с ACL, как его создаёт `LoadCredential=`. Владелец в тесте — сам пользователь:
    /// файл root обычный пользователь не создаст.
    #[cfg(target_os = "linux")]
    #[test]
    fn acl_may_open_a_file_only_for_this_user() {
        use rustix::fs::{XattrFlags, fsetxattr};

        let dir = tempfile::tempdir().unwrap();
        let uid = rustix::process::geteuid().as_raw();
        let set_acl = |path: &Path, uid: u32| {
            let acl = acl::tests::systemd_acl(uid);
            fsetxattr(
                File::open(path).unwrap(),
                ACL_XATTR,
                &acl,
                XattrFlags::empty(),
            )
        };
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let push = serde_json::json!({
            "projectId": "myproject-b5ae1",
            "serviceToken": "push-service-token-abcdef0123456789"
        });
        let key = write(dir.path(), "key", &key_json(), 0o400);
        let push = write(dir.path(), "push", &push.to_string(), 0o400);
        match set_acl(&key, uid) {
            Err(rustix::io::Errno::OPNOTSUPP) => {
                eprintln!("skipped: no ACL support in {}", dir.path().display());
                return;
            }
            result => result.unwrap(),
        }
        set_acl(&push, uid).unwrap();
        assert_eq!((mode(&key), mode(&push)), (0o440, 0o440));
        load(&key, None).unwrap();
        load_push(&push).unwrap();

        // ACL для другого пользователя.
        for path in [&key, &push] {
            set_acl(path, uid + 1).unwrap();
            assert_eq!(mode(path), 0o440);
        }
        for err in [load(&key, None).unwrap_err(), load_push(&push).unwrap_err()] {
            let err = err.to_string();
            assert!(err.contains("accessible by other users"), "{err}");
            assert!(err.contains("0440"), "{err}");
        }
    }

    #[test]
    fn reads_push_files_like_key_files() {
        let dir = tempfile::tempdir().unwrap();
        let token = "push-service-token-abcdef0123456789";
        let json =
            serde_json::json!({"projectId": "myproject-b5ae1", "serviceToken": token}).to_string();
        let path = write(dir.path(), "push", &json, 0o400);
        assert_eq!(load_push(&path).unwrap().project_id(), "myproject-b5ae1");

        let open = write(dir.path(), "push-open", &json, 0o644);
        let err = load_push(&open).unwrap_err().to_string();
        assert!(err.contains("push file"), "{err}");
        assert!(err.contains("accessible by other users"), "{err}");

        // Только токен без JSON — ошибка без значения токена.
        let bare = write(dir.path(), "push-bare", token, 0o600);
        let err = format!("{:#}", load_push(&bare).unwrap_err());
        assert!(err.contains("projectId"), "{err}");
        assert!(!err.contains(token), "{err}");
    }
}
