//! Сквозные тесты HTTP-режима: настоящий HTTP-сервер на loopback, RuStore API и выпуск
//! токенов подменены `wiremock`, запросы MCP отправляются вручную через `reqwest`. Ключ
//! RuStore API сгенерирован в тесте и читается из файла с правами 0600, как секрет Docker.

use std::path::Path;
use std::time::Duration;

use mcp_kit::approval::testing::MemoryStore as Approvals;
use mcp_kit::settings::{Limits, ProfileConfig};
use mcp_kit::{AccessLevel as Level, ProfileAccess};
use rustore_api::auth::MemoryStore;
use rustore_api::push::PushCredentials;
use rustore_api::testing;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const PROTOCOL_VERSION: &str = "2025-06-18";
/// JWE-токен, который выпускает подменённый `/public/auth/` по ключу сервера.
const SERVER_TOKEN: &str = "jwe-http-server-token-0123456789";

/// Токены доступа клиентов: собираются из частей, длина — не меньше минимальной.
fn access_token(name: &str) -> String {
    format!("{name}-{}", "0123456789abcdef".repeat(3))
}

/// Имя первого набора спецификации: тесты не зависят от состава наборов.
fn first_toolset() -> &'static str {
    rustore_api::spec::toolsets()[0].slug
}

fn hash_hex(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Запись `[[tokens]]` с дополнительными полями `extra`.
fn token(name: &str, extra: &str) -> String {
    format!(
        "\n[[tokens]]\nname = \"{name}\"\nsha256 = \"{}\"\n{extra}\n",
        hash_hex(&access_token(name))
    )
}

/// Токены тестового сервера.
fn tokens() -> String {
    let writer = format!("access = \"write\"\ntoolsets = [\"{}\"]", first_toolset());
    [token("reader", ""), token("writer", &writer)].concat()
}

/// Файл ключа с правами 0600 и поле `key_file` с его путём.
fn key_file(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("rustore-key.json");
    let text = json!({
        "keyId": testing::TEST_KEY_ID,
        "privateKey": testing::private_key_base64()
    });
    std::fs::write(&path, text.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    format!("key_file = {path:?}\n")
}

/// Проект и сервисный токен push из файла и из профиля.
const FILE_PUSH: &str = "file-project-b5ae1";
const PROFILE_PUSH: &str = "profile-project-b5ae1";
const PUSH_TOKEN: &str = "push-service-token-abcdef0123456789";

/// Файл push с правами 0400 и поле `push_file` с его путём.
fn push_file(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("push.json");
    let text = json!({"projectId": FILE_PUSH, "serviceToken": PUSH_TOKEN});
    std::fs::write(&path, text.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    format!("push_file = {path:?}\n")
}

fn parse(text: &str) -> HttpFile {
    HttpFile::parse(text, &HTTP_SPEC).unwrap()
}

/// Настройки без профилей и системного хранилища, как в контейнере.
fn load(text: &str) -> anyhow::Result<HttpSetup> {
    HttpSetup::load(parse(text), &MemoryStore::new(), None, None)
}

/// Текст ошибки запуска с такими настройками.
fn load_error(text: &str) -> String {
    format!("{:#}", load(text).err().unwrap())
}

struct TestServer {
    base: String,
    http: reqwest::Client,
    cancel: CancellationToken,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Сервер с доступом `write`, ключом из файла, токенами [`tokens`] и полями `extra`. RuStore
/// API и выпуск токенов — на `api`.
async fn start(api: &MockServer, extra: &str) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let mut setup = load(&format!("access = \"write\"\n{key}{extra}\n{}", tokens())).unwrap();
    setup.config.base_url = api.uri().parse().unwrap();
    setup.config.retry.max_retries = 0;
    let tokens = KeyTokens::with_base_url(testing::api_key(), &setup.config.base_url).unwrap();
    setup.config.tokens = Some(Arc::new(tokens));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut options = setup.http.clone();
    options.allowed_hosts = allowed_hosts(addr, &[]);
    let clients = setup.clients().unwrap();
    let cancel = CancellationToken::new();
    let app = router(clients, &options, cancel.clone());
    let shutdown = cancel.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
            .await;
    });
    TestServer {
        base: format!("http://{addr}"),
        http: reqwest::Client::new(),
        cancel,
    }
}

impl TestServer {
    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{MCP_PATH}", self.base))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("mcp-protocol-version", PROTOCOL_VERSION)
            .body(body.to_string())
    }

    fn authed(&self, name: &str, body: &Value) -> reqwest::RequestBuilder {
        self.post(body)
            .header("authorization", format!("Bearer {}", access_token(name)))
    }

    async fn send(request: reqwest::RequestBuilder) -> (u16, String) {
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    async fn rpc(&self, name: &str, body: &Value) -> Value {
        let (status, body) = Self::send(self.authed(name, body)).await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn tools(&self, name: &str) -> Vec<Value> {
        let message = self.rpc(name, &list_tools()).await;
        message["result"]["tools"].as_array().unwrap().clone()
    }
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    })
}

fn list_tools() -> Value {
    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
}

fn call(name: &str, args: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {"name": name, "arguments": args}
    })
}

fn names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

fn assert_no_secrets(text: &str) {
    let private = testing::private_key_base64();
    assert!(!text.contains(&private[..64]), "key material in: {text}");
    assert!(!text.contains(testing::TEST_KEY_ID), "key ID in: {text}");
    for name in ["reader", "writer"] {
        assert!(
            !text.contains(&access_token(name)),
            "access token in: {text}"
        );
    }
    assert!(!text.contains(SERVER_TOKEN), "{text}");
}

async fn mount_rustore(api: &MockServer, token_requests: u64) {
    Mock::given(method("POST"))
        .and(path("/public/auth/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": "OK",
            "body": {"jwe": SERVER_TOKEN, "ttl": 900}
        })))
        .expect(token_requests)
        .mount(api)
        .await;
    Mock::given(method("GET"))
        .and(path("/public/v1/application"))
        .and(header("public-token", SERVER_TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": "OK",
            "body": {"content": [{"packageName": "com.example.app"}], "echo": SERVER_TOKEN}
        })))
        .expect(1)
        .mount(api)
        .await;
}

#[tokio::test]
async fn health_needs_no_token() {
    let api = MockServer::start().await;
    let server = start(&api, "").await;
    let response = server
        .http
        .get(format!("{}{HEALTH_PATH}", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "rustore-mcp");
    assert_eq!(body["mcp_endpoint"], MCP_PATH);
}

#[tokio::test]
async fn missing_malformed_or_foreign_token_is_401() {
    let api = MockServer::start().await;
    let server = start(&api, "").await;

    let response = server.post(&initialize()).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 401);
    assert_eq!(
        response.headers()["www-authenticate"],
        "Bearer realm=\"rustore-mcp\""
    );
    let body = response.text().await.unwrap();
    assert!(
        body.contains("Authorization: Bearer <access token>"),
        "{body}"
    );

    let foreign = access_token("stranger");
    let short = "short-token";
    let cases = [
        (format!("Bearer {foreign}"), "invalid_token"),
        (format!("bearer {foreign}"), "invalid_token"),
        (format!("Bearer {short}"), "invalid_request"),
        (
            format!("Basic {}", access_token("reader")),
            "invalid_request",
        ),
        (access_token("reader"), "invalid_request"),
        ("Bearer".to_owned(), "invalid_request"),
    ];
    for (value, error) in cases {
        let response = server
            .post(&initialize())
            .header("authorization", value.as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401, "{value}");
        let challenge = response.headers()["www-authenticate"].to_str().unwrap();
        assert!(challenge.contains(&format!("error=\"{error}\"")), "{value}");
        let body = response.text().await.unwrap();
        assert!(!body.contains(&foreign) && !body.contains(short), "{body}");
        assert_no_secrets(&body);
    }

    // Два заголовка Authorization — неоднозначно, отклоняется.
    let response = server
        .post(&initialize())
        .header(
            "authorization",
            format!("Bearer {}", access_token("reader")),
        )
        .header(
            "authorization",
            format!("Bearer {}", access_token("writer")),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);

    // До RuStore API и выпуска токенов ничего не дошло.
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn foreign_host_and_origin_are_403_even_without_token() {
    let api = MockServer::start().await;
    let server = start(&api, "allowed_origins = [\"http://localhost:6274\"]").await;
    let (status, body) =
        TestServer::send(server.post(&initialize()).header("host", "evil.example")).await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("`allowed_hosts`"), "{body}");
    let (status, body) = TestServer::send(
        server
            .authed("reader", &initialize())
            .header("origin", "http://evil.example"),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("`allowed_origins`"), "{body}");
    let (status, _) = TestServer::send(
        server
            .authed("reader", &initialize())
            .header("origin", "http://localhost:6274"),
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn reader_calls_rustore_with_the_server_key() {
    let api = MockServer::start().await;
    mount_rustore(&api, 1).await;
    let server = start(&api, "").await;

    let message = server.rpc("reader", &initialize()).await;
    let text = message.to_string();
    let instructions = message["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("operator of the"), "{instructions}");
    assert!(!instructions.contains("auth login"), "{instructions}");
    assert_no_secrets(&text);

    let tools = server.tools("reader").await;
    let tool_names = names(&tools);
    assert!(
        tool_names.contains(&"api_request".to_owned()),
        "{tool_names:?}"
    );
    // Только чтение, без файловых аргументов и динамических наборов.
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == json!(true))
    );
    let listed = serde_json::to_string(&tools).unwrap();
    assert!(!listed.contains("\"save_to\""), "file arguments listed");
    assert!(!tool_names.contains(&"enable_toolset".to_owned()));

    let result = server
        .rpc(
            "reader",
            &call(
                "api_request",
                json!({"method": "GET", "path": "/public/v1/application"}),
            ),
        )
        .await;
    let text = result.to_string();
    assert_eq!(result["result"]["isError"], json!(false), "{text}");
    assert!(text.contains("com.example.app"), "{text}");
    assert_no_secrets(&text);

    // Ключ ушёл в RuStore только подписью: в запросах нет приватного ключа, а токен доступа
    // клиента к RuStore не уходит.
    let private = testing::private_key_base64();
    for request in api.received_requests().await.unwrap() {
        let body = String::from_utf8_lossy(&request.body).to_string();
        assert!(!body.contains(&private[..64]), "{body}");
        for (_, value) in request.headers.iter() {
            let value = value.to_str().unwrap_or_default();
            assert!(!value.contains(&access_token("reader")), "{value}");
        }
    }
}

#[tokio::test]
async fn token_settings_choose_access_and_toolsets() {
    let api = MockServer::start().await;
    let server = start(&api, "").await;
    let writer_tools = server.tools("writer").await;
    let writer = names(&writer_tools);
    assert!(
        writer_tools
            .iter()
            .any(|t| t["annotations"]["readOnlyHint"] == json!(false)),
        "{writer:?}"
    );
    let reader_tools = server.tools("reader").await;
    assert!(
        reader_tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == json!(true))
    );
    // Удалять не может никто: доступ файла — write, и подсказка называет файл настроек
    // HTTP-режима, а не флаг.
    let message = server
        .rpc(
            "writer",
            &call(
                "api_request",
                json!({"method": "DELETE", "path": "/public/v1/application/x"}),
            ),
        )
        .await
        .to_string();
    assert!(message.contains("HTTP config file"), "{message}");
    assert!(!message.contains("--allow"), "{message}");
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn large_request_body_is_413() {
    let api = MockServer::start().await;
    let server = start(&api, "max_request_bytes = 1024").await;
    let big = call("api_request", json!({"jq": "x".repeat(4096)}));
    let (status, _) = TestServer::send(server.authed("reader", &big)).await;
    assert_eq!(status, 413);
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[test]
fn settings_and_files_are_checked_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let tokens = tokens();
    let reader = token("reader", "");

    for (text, expected) in [
        ("access = \"write\"\n".to_owned(), "no access tokens"),
        // Токен с записью при сервере только на чтение — ошибка, а не понижение.
        (tokens.clone(), "token `writer` has access `write`"),
        (format!("profil = \"x\"\n{reader}"), "unknown field"),
        // Локальных файлов и наборов по запросу в HTTP-режиме нет.
        (format!("allow_path = [\"/tmp\"]\n{reader}"), "allow_path"),
        (
            format!("dynamic_toolsets = true\n{reader}"),
            "dynamic_toolsets",
        ),
        (
            token("reader", "toolsets = [\" \"]"),
            "token `reader`: `toolsets` is empty",
        ),
    ] {
        let err = HttpFile::parse(&text, &HTTP_SPEC).unwrap_err().to_string();
        assert!(err.contains(expected), "{text}: {err}");
    }

    for (text, expected) in [
        // Ключ из профиля, а каталога профилей нет — подсказка про `key_file`.
        (reader.clone(), "`key_file`"),
        (format!("{}{reader}", push_file(dir.path())), "`key_file`"),
        (
            format!("key_id = \"1\"\n{reader}"),
            "`key_id` is used only with `key_file`",
        ),
        (format!("profile = \"a/b\"\n{key}{reader}"), "a/b"),
        (
            format!("{key}toolsets = [\"nope\"]\n{reader}"),
            "unknown toolset `nope`",
        ),
        (
            format!("{key}{}", token("reader", "toolsets = [\"nope\"]")),
            "token `reader`: unknown toolset `nope`",
        ),
        (
            format!("{key}tools_file = [\"/no/tools.toml\"]\n{reader}"),
            "/no/tools.toml",
        ),
    ] {
        let err = load_error(&text);
        assert!(err.contains(expected), "{text}: {err}");
        assert_no_secrets(&err);
    }

    // Ключ, открытый другим пользователям, — ошибка запуска.
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join("rustore-key.json");
        let chmod = |mode| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        chmod(0o644);
        let err = load_error(&format!("{key}{reader}"));
        assert!(err.contains("accessible by other users"), "{err}");
        assert_no_secrets(&err);
        chmod(0o600);
    }

    let setup = load(&format!("access = \"write\"\n{key}{tokens}")).unwrap();
    assert_eq!(setup.listen.to_string(), DEFAULT_LISTEN);
    assert_eq!(setup.http.max_request_bytes, DEFAULT_MAX_REQUEST_BYTES);
    assert_eq!(setup.options.max_access, AccessLevel::Write);
    assert!(!setup.options.local_machine);
    assert!(setup.config.tokens.is_some());
    assert_eq!(setup.config.timeout, Duration::from_secs(60));
    assert_eq!(setup.config.max_response_bytes, 262_144);
    // В логах запуска — только имена токенов.
    let debug = format!("{:?}", setup.tokens);
    assert!(debug.contains("reader") && !debug.contains(&hash_hex(&access_token("reader"))));
    let clients = setup.clients().unwrap();
    assert_eq!(clients.servers.len(), 2);
    assert_eq!(clients.servers[0].options().toolsets, None);
    assert_eq!(
        clients.servers[1].options().toolsets,
        Some(vec![first_toolset().to_owned()])
    );

    // Поля файла доходят до сервера; наборы файла — по умолчанию для токенов.
    let setup = load(&format!(
        "listen = \"127.0.0.1:1234\"\nallowed_hosts = [\"mcp.example:443\"]\n\
         toolsets = [\"reviews\"]\ntimeout = 600\nmax_response_bytes = 1024\n\
         max_request_bytes = 2048\n{key}{reader}"
    ))
    .unwrap();
    assert_eq!(setup.listen.to_string(), "127.0.0.1:1234");
    assert!(
        setup
            .http
            .allowed_hosts
            .contains(&"mcp.example:443".to_owned())
    );
    assert_eq!(setup.http.max_request_bytes, 2048);
    assert_eq!(setup.config.timeout, Duration::from_secs(600));
    assert_eq!(setup.config.max_response_bytes, 1024);
    assert_eq!(
        setup.clients().unwrap().servers[0].options().toolsets,
        Some(vec!["reviews".to_owned()])
    );
}

/// keyId из поля `key_id` нужен, когда в файле только приватный ключ.
#[test]
fn key_id_completes_a_bare_key_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bare-key");
    std::fs::write(&path, testing::private_key_base64()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let text = format!("key_file = {path:?}\n{}", token("reader", ""));
    let err = load_error(&text);
    assert!(err.contains("`key_id`"), "{err}");
    assert_no_secrets(&err);
    load(&format!("key_id = \"{}\"\n{text}", testing::TEST_KEY_ID)).unwrap();
}

/// Push в HTTP-режиме: файл секрета `push_file` с теми же проверками прав; с `key_file` без
/// него push нет, системное хранилище не читается.
#[test]
fn push_file_is_read_like_the_key_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let setup = load(&format!("{key}{}", token("reader", ""))).unwrap();
    assert!(setup.config.push.is_none());

    let text = format!("{key}{}{}", push_file(dir.path()), token("reader", ""));
    let setup = load(&text).unwrap();
    let config = setup.config.push.as_ref().unwrap();
    assert_eq!(config.project_id, FILE_PUSH);
    assert!(!format!("{config:?}").contains(PUSH_TOKEN));

    let push = dir.path().join("push.json");
    std::fs::set_permissions(push, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = load_error(&text);
    assert!(err.contains("push file"), "{err}");
    assert!(err.contains("accessible by other users"), "{err}");
    assert!(!err.contains(PUSH_TOKEN), "{err}");
}

/// Профиль `team` с правом записи, ключом и push и с настройками stdio, которые в
/// HTTP-режиме не действуют.
fn team_profile(dir: &Path) -> (ProfileRepo, MemoryStore, ProfileAccess) {
    let access = ProfileAccess::new(Level::Write, Vec::new());
    let repo = ProfileRepo::in_dir(dir.join("config"));
    let mut settings = ProfileSettings {
        packages: vec!["com.example.app".into()],
        ..ProfileSettings::default()
    };
    settings.set_config(&ProfileConfig {
        access: access.clone(),
        toolsets: vec!["catalog".into()],
        dynamic_toolsets: true,
        tools_file: vec![dir.join("missing.toml")],
        limits: Limits {
            timeout: Some(7),
            max_response_bytes: Some(7),
            log_level: Some("trace".into()),
        },
    });
    repo.upsert("team", settings).unwrap();
    let store = MemoryStore::new();
    store.set("team", &testing::api_key()).unwrap();
    let push = PushCredentials::new(PROFILE_PUSH, PUSH_TOKEN).unwrap();
    store.set_push("team", &push).unwrap();
    (repo, store, access)
}

fn push_project(setup: &HttpSetup) -> Option<&str> {
    setup
        .config
        .push
        .as_ref()
        .map(|push| push.project_id.as_str())
}

/// Ключ из профиля — с push из профиля или из файла — только с правами профиля.
#[test]
fn access_is_limited_by_the_profile_of_the_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, store, access) = team_profile(dir.path());
    let push = push_file(dir.path());
    let levels = |setup: &HttpSetup| -> Vec<AccessLevel> {
        setup
            .variants
            .iter()
            .map(|variant| variant.access)
            .collect()
    };
    for (files, project) in [("", PROFILE_PUSH), (push.as_str(), FILE_PUSH)] {
        let load = |level: &str, approvals: &Approvals| {
            let text = format!(
                "access = \"{level}\"\nprofile = \"team\"\n{files}{}",
                tokens()
            );
            HttpSetup::load(parse(&text), &store, Some(&repo), Some(approvals))
        };

        // Не одобрено: только чтение, в том числе у токенов.
        let approvals = Approvals::default();
        let setup = load("write", &approvals).unwrap();
        let warning = setup.warning.as_deref().unwrap();
        assert!(warning.contains("profile `team`"), "{warning}");
        assert!(warning.contains("rustore-mcp ui"), "{warning}");
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(levels(&setup), [AccessLevel::Read; 2]);
        assert_eq!(push_project(&setup), Some(project));
        for server in setup.clients().unwrap().servers {
            assert_eq!(server.options().max_access, AccessLevel::Read);
        }

        // Одобрено другому профилю — то же самое.
        approvals.save("other", &access).unwrap();
        let setup = load("write", &approvals).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);

        // Одобрено: права файла действуют, остальные настройки stdio — нет.
        approvals.save("team", &access).unwrap();
        let setup = load("write", &approvals).unwrap();
        assert_eq!(setup.warning, None);
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert_eq!(levels(&setup), [AccessLevel::Read, AccessLevel::Write]);
        assert_eq!(setup.options.packages, ["com.example.app"]);
        assert_eq!(setup.options.toolsets, None);
        assert!(!setup.options.dynamic_toolsets);
        assert!(setup.options.custom_tools.is_empty());
        assert_eq!(setup.config.timeout, Duration::from_secs(60));
        assert_eq!(setup.config.max_response_bytes, 262_144);

        // Больше, чем в профиле, — ошибка, даже если одобрено больше.
        let more = ProfileAccess::new(Level::Destructive, Vec::new());
        approvals.save("team", &more).unwrap();
        let err = load("destructive", &approvals).err().unwrap();
        let err = format!("{err:#}");
        assert!(err.contains("asks for more than profile"), "{err}");

        // Хранилище недоступно — только чтение.
        let broken = Approvals {
            broken: true,
            ..Approvals::default()
        };
        let setup = load("write", &broken).unwrap();
        assert!(setup.warning.is_some());
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(levels(&setup), [AccessLevel::Read; 2]);
    }
}

#[test]
fn access_is_checked_before_the_credentials_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, _) = team_profile(dir.path());
    let reader = token("reader", "");
    // В хранилище ключей пусто, файла push нет, наборы неверны: первой всё равно приходит
    // ошибка о правах.
    let load = |text: &str| {
        let approvals = Approvals::default();
        let keys = MemoryStore::new();
        let setup = HttpSetup::load(parse(text), &keys, Some(&repo), Some(&approvals));
        format!("{:#}", setup.err().unwrap())
    };
    for files in ["", "push_file = \"/no/push.json\"\n"] {
        let err = load(&format!(
            "access = \"destructive\"\nprofile = \"team\"\ntoolsets = [\"nope\"]\n\
             {files}{reader}"
        ));
        assert!(err.contains("asks for more than profile"), "{err}");
        // Профиль без настроек (и профиль по умолчанию) — только чтение.
        let err = load(&format!("access = \"write\"\n{files}{reader}"));
        assert!(err.contains("profile `default`"), "{err}");
        assert!(err.contains("asks for more than profile"), "{err}");
        let err = load(&format!("{files}{reader}"));
        assert!(err.contains("cannot load profile `default`"), "{err}");
    }
}

/// Ключ из файла — с push из файла или без push: профиль даёт только имена пакетов, его
/// права и одобрение не нужны.
#[test]
fn access_of_the_file_is_enough_without_credentials_of_a_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, store, _) = team_profile(dir.path());
    let key = key_file(dir.path());
    let push = push_file(dir.path());
    let broken = Approvals {
        broken: true,
        ..Approvals::default()
    };
    // push профиля `team` есть, но с `key_file` не берётся никогда.
    for (push, project) in [("", None), (push.as_str(), Some(FILE_PUSH))] {
        for approvals in [&Approvals::default(), &broken] {
            let text = format!(
                "access = \"destructive\"\nprofile = \"team\"\n{key}{push}{}",
                tokens()
            );
            let setup = HttpSetup::load(parse(&text), &store, Some(&repo), Some(approvals));
            let setup = setup.unwrap();
            assert_eq!(setup.warning, None);
            assert_eq!(setup.options.max_access, AccessLevel::Destructive);
            assert_eq!(setup.variants[1].access, AccessLevel::Write);
            assert_eq!(setup.options.packages, ["com.example.app"]);
            assert_eq!(push_project(&setup), project);
        }
    }
}

#[test]
fn custom_tools_come_only_from_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let key = key_file(dir.path());
    let repo = ProfileRepo::in_dir(dir.path());
    // `tools.toml` пользователя не читается, даже сломанный.
    std::fs::write(dir.path().join("tools.toml"), "broken").unwrap();
    let mine = dir.path().join("my.toml");
    std::fs::write(&mine, crate::cli::tools::tests::SAMPLE).unwrap();
    let load =
        |text: &str| HttpSetup::load(parse(text), &MemoryStore::new(), Some(&repo), None).unwrap();
    let reader = token("reader", "");
    let setup = load(&format!("{key}{reader}"));
    assert!(setup.options.custom_tools.is_empty());
    let setup = load(&format!("{key}tools_file = [{mine:?}]\n{reader}"));
    assert_eq!(setup.options.custom_tools.len(), 2);
    setup.clients().unwrap();
}

#[test]
fn equal_tokens_share_settings() {
    let dir = tempfile::tempdir().unwrap();
    let text = [
        key_file(dir.path()),
        token("a", "toolsets = [\"apps\"]"),
        token("b", "toolsets = [\" apps \"]"),
        token("c", ""),
    ]
    .concat();
    let setup = load(&text).unwrap();
    assert_eq!(setup.variants[0], setup.variants[1]);
    assert_ne!(setup.variants[0], setup.variants[2]);
    assert_eq!(setup.clients().unwrap().servers.len(), 3);
}

#[test]
fn example_config_is_valid() {
    let text = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../http.example.toml"
    ));
    let file = parse(text);
    assert_eq!(file.config.access, ProfileAccess::read_only());
    assert_eq!(file.allowed_hosts, ["rustore-mcp"]);
    assert_eq!(
        file.service.key_file.as_deref(),
        Some(Path::new("/run/secrets/rustore-key"))
    );
    assert_eq!(file.tokens.clients().count(), 1);

    // Закомментированные поля тоже верны (право записи токену — при праве записи сервера).
    let is_field = |line: &str| {
        line.split_once(" = ")
            .is_some_and(|(name, _)| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
    };
    let enabled: Vec<&str> = text
        .lines()
        .map(|line| match line.strip_prefix("# ") {
            Some(field) if is_field(field) => field,
            _ => line,
        })
        .collect();
    let enabled = enabled
        .join("\n")
        .replacen("access = \"read\"", "access = \"write\"", 1);
    let file = parse(&enabled);
    assert_eq!(file.config.access.level, Level::Write);
    assert!(file.service.push_file.is_some() && file.service.key_id.is_some());
}

#[test]
fn host_matching() {
    let check = |host: &str, allowed: &[&str]| {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_str(host).unwrap());
        let allowed: Vec<String> = allowed.iter().map(|h| (*h).to_owned()).collect();
        check_host(&headers, &allowed)
    };
    let loopback = LOOPBACK_HOSTS;
    for host in [
        "localhost:8766",
        "127.0.0.1:1",
        "[::1]:8766",
        "[::1]",
        "LOCALHOST",
    ] {
        assert_eq!(check(host, loopback), Ok(()), "{host}");
    }
    assert_eq!(
        check("evil.example:8766", loopback),
        Err(Rejection::HostNotAllowed)
    );
    assert_eq!(
        check("mcp.example.com:443", &["mcp.example.com:443"]),
        Ok(())
    );
    assert_eq!(
        check("mcp.example.com:8443", &["mcp.example.com:443"]),
        Err(Rejection::HostNotAllowed)
    );
    assert_eq!(check("", loopback), Err(Rejection::HostMissing));
    assert_eq!(
        check_host(&HeaderMap::new(), &["localhost".to_owned()]),
        Err(Rejection::HostMissing)
    );
}

#[test]
fn origin_matching() {
    let check = |origin: &str, allowed: &[&str]| {
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
        let allowed: Vec<String> = allowed.iter().map(|h| (*h).to_owned()).collect();
        check_origin(&headers, &allowed).is_ok()
    };
    assert!(check_origin(&HeaderMap::new(), &[]).is_ok());
    assert!(!check("http://localhost:6274", &[]));
    assert!(check("http://localhost:6274", &["http://localhost:6274"]));
    assert!(check("https://app.example", &["https://app.example:443"]));
    assert!(check("https://app.example:443", &["https://app.example"]));
    assert!(!check("https://app.example:8443", &["https://app.example"]));
    assert!(check("http://localhost:1234", &["http://localhost:*"]));
    assert!(!check("https://localhost:1234", &["http://localhost:*"]));
    assert!(check("null", &["null"]));
    assert!(!check("null", &["http://localhost:*"]));
    assert!(!check("not an origin", &["http://localhost:*"]));
}

#[test]
fn allowed_hosts_include_specific_listen_address() {
    let loopback = allowed_hosts("127.0.0.1:8766".parse().unwrap(), &[]);
    assert_eq!(loopback, LOOPBACK_HOSTS);
    let any = allowed_hosts(
        "0.0.0.0:8766".parse().unwrap(),
        &["rustore-mcp".into(), " ".into(), "localhost".into()],
    );
    assert_eq!(any, ["localhost", "127.0.0.1", "::1", "rustore-mcp"]);
    let specific = allowed_hosts("10.0.0.5:8766".parse().unwrap(), &[]);
    assert_eq!(specific, ["localhost", "127.0.0.1", "::1", "10.0.0.5"]);
}
